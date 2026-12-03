//! Hardware counters, opened through the kernel's `perf_event_open`.
//!
//! A CPU has a handful of counters that can each count one kind of event: instructions
//! finished, branches finished, cycles. The kernel hands them out. A counter opened here
//! belongs to the calling thread: it counts while that thread runs and stands still while
//! another does, whichever CPU the thread is on.

use std::fmt;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::ptr;

use detvm_core::WorkUnit;

use crate::host::{CoreKind, HostCpu};
use crate::sys;

/// Where the kernel lists the counting units of this machine.
const UNITS: &str = "/sys/bus/event_source/devices";

/// Where a counter counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scope {
    /// While the CPU runs the guest, and at no other time.
    #[default]
    Guest,
    /// While the thread runs at all: the guest, the kernel's KVM code and the monitor
    /// itself. What the host does for a guest differs from run to run, so this count does
    /// too. It is a leak, planted to show that the twin check catches it.
    GuestAndHost,
}

/// What can go wrong with a counter.
#[derive(Debug)]
pub enum Error {
    /// A system call failed.
    Os {
        /// The call, by its kernel name.
        call: &'static str,
        /// What the kernel answered.
        source: io::Error,
    },
    /// The kernel lists no counters for this CPU. Usual inside a virtual machine, and in an
    /// emulator.
    NoCounters,
    /// detvm does not know how this CPU counts conditional branches. The event has no name
    /// that all CPUs share, so each model's number has to be looked up and tried.
    UnknownBranchEvent {
        /// The CPU, in one line.
        cpu: String,
    },
    /// The count has a hole in it: for a while the thread ran and nothing counted. The
    /// kernel took the counter away (it is opened "pinned", which turns sharing into this
    /// error), or the thread ran on a kind of core its counter does not exist on.
    Lost {
        /// Which counter said so: the one W is read from, the alarm, or a meter.
        counter: &'static str,
        /// The nanoseconds the counter was switched on while its thread ran, as the kernel
        /// has them.
        enabled: u64,
        /// The nanoseconds of those that it sat on a hardware counter. Zero, like
        /// `enabled`, when the kernel answered the read with nothing at all: its way of
        /// saying that it took a pinned counter off the hardware for good.
        running: u64,
    },
    /// A `read` of the counter returned something other than three numbers.
    BadRead(usize),
    /// A description of an event in the kernel's files could not be understood.
    BadAlias {
        /// The file.
        path: String,
        /// What it held.
        text: String,
    },
    /// Experiment E1 measured this counter on this CPU and found that it is not exact. A
    /// guest's clock must not follow it.
    NotExact {
        /// What was to be counted, in words.
        unit: &'static str,
        /// The CPU, in one line, with its kind of core.
        cpu: String,
        /// What makes the count wrong.
        why: &'static str,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Os { call, source } => write!(f, "{call}: {source}"),
            Self::NoCounters => f.write_str(
                "this machine offers no hardware counters (nothing for the CPU under \
                 /sys/bus/event_source/devices)",
            ),
            Self::UnknownBranchEvent { cpu } => write!(
                f,
                "detvm does not know the conditional-branch event of this CPU ({cpu}). It \
                 knows the two kinds of core of Intel's 12th to 14th generation"
            ),
            Self::NotExact { unit, cpu, why } => write!(
                f,
                "this CPU does not count {unit} exactly ({cpu}): {why}. Measured in experiment \
                 E1"
            ),
            Self::Lost { counter, enabled, running } => {
                f.write_str(
                    "the guest's thread ran for a while with nothing counting its work, so \
                     the count is not complete. Either something else on this machine is \
                     using every hardware counter, or the thread ran on another kind of core \
                     than the one its counter was opened on",
                )?;
                if *enabled == 0 && *running == 0 {
                    write!(f, " ({counter}: the kernel took it off the hardware and reads nothing)")
                } else {
                    write!(
                        f,
                        " ({counter}: switched on for {enabled} ns, on the hardware for \
                         {running} ns of them)"
                    )
                }
            }
            Self::BadRead(len) => write!(f, "a read of the counter returned {len} bytes, not 24"),
            Self::BadAlias { path, text } => {
                write!(f, "cannot make sense of the event `{text}` in {path}")
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Os { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// One counting unit of the machine: the CPU's counters, or one kind of core's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CountingUnit {
    /// The kernel's name for it: `cpu`, or on a CPU with two kinds of core `cpu_core` and
    /// `cpu_atom`.
    pub(crate) name: String,
    /// The number `perf_event_open` knows it by.
    pub(crate) type_: u32,
}

/// Reads a list of CPU numbers such as `0-15`. `None` when the text is not one.
fn cpu_list(text: &str) -> Option<Vec<usize>> {
    let mut cpus = Vec::new();
    for part in text.trim().split(',').filter(|part| !part.is_empty()) {
        let (first, last) = part.split_once('-').unwrap_or((part, part));
        cpus.extend(first.parse::<usize>().ok()?..=last.parse::<usize>().ok()?);
    }
    Some(cpus)
}

/// The unit whose counters CPU `cpu` has.
///
/// A CPU with two kinds of core has two units, and each lists its CPUs. The counters of one
/// kind do not count on the other: an event opened on the fast cores' unit reads zero for as
/// long as its thread sits on a small core, and says nothing about it.
fn unit_of_cpu(cpu: usize) -> Result<CountingUnit, Error> {
    for name in ["cpu_core", "cpu_atom", "cpu"] {
        let Ok(type_) = std::fs::read_to_string(format!("{UNITS}/{name}/type")) else {
            continue;
        };
        let Ok(type_) = type_.trim().parse::<u32>() else { continue };
        // A unit with no list of CPUs covers them all.
        let covers = std::fs::read_to_string(format!("{UNITS}/{name}/cpus"))
            .ok()
            .and_then(|text| cpu_list(&text))
            .is_none_or(|cpus| cpus.contains(&cpu));
        if covers {
            return Ok(CountingUnit { name: name.to_owned(), type_ });
        }
    }
    Err(Error::NoCounters)
}

/// Reads an event the kernel describes by name, such as `event=0x00,umask=0x03`, and returns
/// it in the CPU's encoding: the event number in bits 0 to 7, the unit mask in bits 8 to 15.
fn named_event(unit: &CountingUnit, event: &str) -> Result<u64, Error> {
    let path = format!("{UNITS}/{}/events/{event}", unit.name);
    let text = std::fs::read_to_string(&path).map_err(|_| Error::NoCounters)?;
    let bad = || Error::BadAlias { path: path.clone(), text: text.trim().to_owned() };
    let mut config = 0u64;
    for term in text.trim().split(',') {
        let (key, value) = term.split_once('=').ok_or_else(bad)?;
        let value = u64::from_str_radix(value.trim_start_matches("0x"), 16).map_err(|_| bad())?;
        match key {
            "event" if value <= 0xFF => config |= value,
            "umask" if value <= 0xFF => config |= value << 8,
            _ => return Err(bad()),
        }
    }
    Ok(config)
}

/// The event that counts conditional branches on `cpu`, in the CPU's encoding.
///
/// These are the numbers the `rr` debugger uses for the same purpose, and Intel's event
/// lists name them `BR_INST_RETIRED.COND`.
fn branch_event(cpu: &HostCpu) -> Result<u64, Error> {
    /// Intel's 12th generation (Alder Lake) and 13th and 14th (Raptor Lake), by model number.
    const TWO_KINDS_OF_CORE: [u32; 5] = [0x97, 0x9A, 0xB7, 0xBA, 0xBF];
    let known =
        cpu.vendor == "GenuineIntel" && cpu.family == 6 && TWO_KINDS_OF_CORE.contains(&cpu.model);
    match (known, cpu.core) {
        // Event 0xC4 with unit mask 0x11: taken (0x01) and not taken (0x10).
        (true, CoreKind::Fast) => Ok(0x11C4),
        // The small cores number their masks differently: 0x7E is "every conditional jump".
        (true, CoreKind::Small) => Ok(0x7EC4),
        _ => Err(Error::UnknownBranchEvent { cpu: cpu.model_line() }),
    }
}

/// The event that counts `unit` on the CPU the calling thread is on, and the counting unit
/// it belongs to.
pub(crate) fn event_for(unit: WorkUnit) -> Result<(CountingUnit, u64), Error> {
    let cpu = HostCpu::here().map_err(|source| Error::Os { call: "sched_getcpu", source })?;
    let counters = unit_of_cpu(cpu.number)?;
    let config = match unit {
        WorkUnit::Instructions => named_event(&counters, "instructions")?,
        WorkUnit::Branches => branch_event(&cpu)?,
    };
    Ok((counters, config))
}

/// An open counter. Closing it frees the hardware counter.
#[derive(Debug)]
pub(crate) struct Event {
    fd: OwnedFd,
}

impl Event {
    /// Opens a counter for the calling thread (`cpu` is `None`), or for everything that runs
    /// on one CPU.
    pub(crate) fn open(attr: &sys::perf_event_attr, cpu: Option<usize>) -> Result<Self, Error> {
        let (pid, cpu): (libc::pid_t, libc::c_int) = match cpu {
            None => (0, -1),
            Some(cpu) => (-1, libc::c_int::try_from(cpu).unwrap_or(libc::c_int::MAX)),
        };
        let group: libc::c_int = -1;
        // SAFETY: the kernel reads `attr.size` bytes behind the pointer, which is the size of
        // the structure (the caller sets it, and `sys` checks the layout at build time). The
        // other arguments are plain numbers.
        let fd = unsafe {
            libc::syscall(
                libc::SYS_perf_event_open,
                ptr::from_ref(attr),
                pid,
                cpu,
                group,
                sys::PERF_FLAG_FD_CLOEXEC,
            )
        };
        let fd = libc::c_int::try_from(fd).ok().filter(|fd| *fd >= 0).ok_or_else(|| Error::Os {
            call: "perf_event_open",
            source: io::Error::last_os_error(),
        })?;
        // SAFETY: the kernel just returned this descriptor to us, and nothing else owns it.
        Ok(Self { fd: unsafe { OwnedFd::from_raw_fd(fd) } })
    }

    /// Makes the counter interrupt after `period` more events, counted from now, and after
    /// every `period` from then on. The kernel starts the count afresh, and switches the
    /// counter back on if it had switched it off for interrupting too often.
    pub(crate) fn set_period(&self, period: u64) -> Result<(), Error> {
        // SAFETY: the kernel reads one u64 behind the pointer, which is a live local.
        let ret = unsafe {
            libc::ioctl(
                self.fd.as_raw_fd(),
                sys::PERF_EVENT_IOC_PERIOD as libc::Ioctl,
                ptr::from_ref(&period),
            )
        };
        if ret < 0 {
            return Err(Error::Os {
                call: "PERF_EVENT_IOC_PERIOD",
                source: io::Error::last_os_error(),
            });
        }
        Ok(())
    }

    /// Has the kernel send `signal` to the calling thread, and to no other, every time the
    /// counter interrupts.
    pub(crate) fn signal_this_thread(&self, signal: libc::c_int) -> Result<(), Error> {
        let fd = self.fd.as_raw_fd();
        let failed = |call| Error::Os { call, source: io::Error::last_os_error() };
        // SAFETY: gettid takes no argument and cannot fail.
        let thread = unsafe { libc::syscall(libc::SYS_gettid) };
        let owner =
            sys::f_owner_ex { type_: sys::F_OWNER_TID, pid: i32::try_from(thread).unwrap_or(0) };
        // SAFETY: F_SETOWN_EX reads one `f_owner_ex` behind the pointer, a live local. The
        // other two calls take plain numbers.
        unsafe {
            if libc::fcntl(fd, sys::F_SETOWN_EX, ptr::from_ref(&owner)) < 0 {
                return Err(failed("fcntl(F_SETOWN_EX)"));
            }
            if libc::fcntl(fd, sys::F_SETSIG, signal) < 0 {
                return Err(failed("fcntl(F_SETSIG)"));
            }
            let flags = libc::fcntl(fd, libc::F_GETFL);
            if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_ASYNC) < 0 {
                return Err(failed("fcntl(O_ASYNC)"));
            }
        }
        Ok(())
    }

    /// The raw descriptor.
    pub(crate) fn as_raw_fd(&self) -> i32 {
        self.fd.as_raw_fd()
    }

    /// The count, and for how long the event was enabled and was on a hardware counter.
    pub(crate) fn read(&self, counter: &'static str) -> Result<sys::read_format, Error> {
        let mut out = sys::read_format::default();
        // SAFETY: the kernel writes at most `size_of::<read_format>()` bytes into `out`,
        // which is a live, exclusive value of that size.
        let len = unsafe {
            libc::read(self.fd.as_raw_fd(), ptr::from_mut(&mut out).cast(), size_of_val(&out))
        };
        match usize::try_from(len) {
            Err(_) => Err(Error::Os { call: "read a counter", source: io::Error::last_os_error() }),
            // The kernel's way of saying that a pinned event could not stay on its counter.
            Ok(0) => Err(Error::Lost { counter, enabled: 0, running: 0 }),
            Ok(len) if len == size_of_val(&out) => Ok(out),
            Ok(len) => Err(Error::BadRead(len)),
        }
    }
}

impl Event {
    /// Reads the counter and checks that it has counted for as long as it was switched on:
    /// the kernel keeps two times for an event, how long it was switched on while its
    /// thread ran, and how long it sat on a hardware counter. For a pinned event the two
    /// are the same, unless the thread ran somewhere the event cannot count: on the other
    /// kind of core of a CPU with two kinds. Nothing is counted there, and the kernel
    /// reports no error. The two times do.
    ///
    /// The second part of the answer says whether the read had to be made twice. The
    /// kernel hands out the two times one after the other, without the lock that guards
    /// them (`__perf_event_read_value` in `kernel/events/core.c`), and it can take the CPU
    /// away from the reading thread in between. The time on the hardware then includes the
    /// microseconds up to that moment, and the time switched on does not: the read says
    /// that the counter counted for longer than it was on. Measured on the reference box,
    /// that is one read in about a thousand million, 2,480 ns ahead when it was first
    /// seen. It says nothing about the count. A real hole in the count is in the kernel's
    /// own sums and is there at every later read, so a pair that disagrees is read once
    /// more, and only a second disagreement is an error.
    pub(crate) fn read_counting(
        &self,
        counter: &'static str,
    ) -> Result<(sys::read_format, bool), Error> {
        counting(counter, || self.read(counter))
    }
}

/// [`Event::read_counting`], with the reading left to the caller so that a test can say
/// what the kernel answers.
fn counting(
    counter: &'static str,
    mut read: impl FnMut() -> Result<sys::read_format, Error>,
) -> Result<(sys::read_format, bool), Error> {
    let first = read()?;
    if first.time_enabled == first.time_running {
        return Ok((first, false));
    }
    let second = read()?;
    if second.time_enabled == second.time_running {
        return Ok((second, true));
    }
    Err(Error::Lost { counter, enabled: second.time_enabled, running: second.time_running })
}

/// What the errors call the counter W is read from, and a counter of something else.
const WORK: &str = "the counter of the guest's work";
const METER: &str = "a counter of something other than work";

/// The settings every counter here shares.
pub(crate) fn attr(type_: u32, config: u64, flags: u64) -> sys::perf_event_attr {
    sys::perf_event_attr {
        type_,
        size: sys::PERF_ATTR_SIZE_VER0,
        config,
        read_format: sys::PERF_FORMAT_TOTAL_TIME_ENABLED | sys::PERF_FORMAT_TOTAL_TIME_RUNNING,
        flags,
        ..sys::perf_event_attr::default()
    }
}

/// A counter of the work one guest has done: W.
///
/// It belongs to the thread that opens it, so open it on the thread that runs the virtual
/// CPU, after that thread is pinned to its core. It counts in guest mode only: between an
/// entry into the guest and the next exit. The CPU itself switches it on and off there, so
/// what the kernel and the monitor do for the guest is not counted, and neither is anything
/// another thread does.
#[derive(Debug)]
pub struct GuestCounter {
    event: Event,
    unit: WorkUnit,
    scope: Scope,
    /// The counting unit and the event, for people.
    place: String,
    /// The counter's value at the last read.
    last: u64,
    /// The sum of every change seen so far: W.
    total: u64,
    /// How many reads had to be made twice: see [`GuestCounter::rereads`].
    rereads: u64,
}

impl GuestCounter {
    /// Opens a counter of `unit` for the calling thread.
    ///
    /// # Errors
    ///
    /// Fails when the machine has no counters, when detvm does not know the event on this
    /// CPU, or when the kernel refuses (a `perf_event_paranoid` setting above 1 refuses a
    /// plain user).
    pub fn open(unit: WorkUnit, scope: Scope) -> Result<Self, Error> {
        let (counters, config) = event_for(unit)?;
        let mut flags = sys::FLAG_PINNED;
        if scope == Scope::Guest {
            flags |= sys::FLAG_EXCLUDE_HOST;
        }
        let event = Event::open(&attr(counters.type_, config, flags), None)?;
        let place = format!("{} event {config:#x}", counters.name);
        let mut counter = Self { event, unit, scope, place, last: 0, total: 0, rereads: 0 };
        // Whatever the counter holds now is not guest work.
        counter.last = counter.event.read(WORK)?.value;
        Ok(counter)
    }

    /// W: how many units the guest has finished since the counter was opened.
    ///
    /// The hardware counter is read as a change since the last read, and the changes are
    /// added up here, so the number never wraps and never depends on where the hardware
    /// counter started.
    ///
    /// # Errors
    ///
    /// [`Error::Lost`] when the kernel took the counter away at some point: the count would
    /// have a hole in it.
    pub fn read(&mut self) -> Result<u64, Error> {
        let (now, again) = self.event.read_counting(WORK)?;
        self.rereads += u64::from(again);
        self.total += now.value.wrapping_sub(self.last);
        self.last = now.value;
        Ok(self.total)
    }

    /// How many reads had to be made twice, because the kernel's two times for the counter
    /// disagreed the first time and agreed the second. Such a read is the kernel's, caught
    /// between two numbers, and says nothing about the count.
    #[must_use]
    pub fn rereads(&self) -> u64 {
        self.rereads
    }

    /// What this counter counts.
    #[must_use]
    pub fn unit(&self) -> WorkUnit {
        self.unit
    }

    /// Where this counter counts.
    #[must_use]
    pub fn scope(&self) -> Scope {
        self.scope
    }

    /// The counter in a few words, for records: what it counts, where, and the hardware
    /// event behind it.
    #[must_use]
    pub fn describe(&self) -> String {
        let scope = match self.scope {
            Scope::Guest => "in guest mode only",
            Scope::GuestAndHost => "in the guest and in the host (a planted leak)",
        };
        format!("{} {scope} ({})", self.unit.about(), self.place)
    }
}

/// A count of something other than work, for measurements. It never reaches a guest.
#[derive(Debug)]
pub struct Meter {
    event: Event,
    last: u64,
}

impl Meter {
    /// Counts, for the calling thread and in guest mode only, the cycles of the CPU's
    /// steady clock (the one its time-stamp counter runs on). Divided by that clock's speed
    /// it is the real time the thread spent in the guest.
    ///
    /// # Errors
    ///
    /// Fails when the machine has no such counter, or the kernel refuses.
    pub fn guest_ref_cycles() -> Result<Self, Error> {
        let cpu = HostCpu::here().map_err(|source| Error::Os { call: "sched_getcpu", source })?;
        let counters = unit_of_cpu(cpu.number)?;
        let config = named_event(&counters, "ref-cycles")?;
        let flags = sys::FLAG_PINNED | sys::FLAG_EXCLUDE_HOST;
        Self::start(Event::open(&attr(counters.type_, config, flags), None)?)
    }

    /// Counts the system-management interrupts CPU `cpu` takes, whoever runs on it. Such an
    /// interrupt stops the whole CPU for the firmware's own code, and neither the kernel nor
    /// a guest sees it happen. The CPU keeps a count.
    ///
    /// # Errors
    ///
    /// Fails when the kernel does not offer the count, or refuses it to this user.
    pub fn smis_on(cpu: usize) -> Result<Self, Error> {
        let unit = std::fs::read_to_string(format!("{UNITS}/msr/type"))
            .ok()
            .and_then(|text| text.trim().parse::<u32>().ok())
            .map(|type_| CountingUnit { name: "msr".to_owned(), type_ })
            .ok_or(Error::NoCounters)?;
        let config = named_event(&unit, "smi")?;
        Self::start(Event::open(&attr(unit.type_, config, 0), Some(cpu))?)
    }

    fn start(event: Event) -> Result<Self, Error> {
        let last = event.read(METER)?.value;
        Ok(Self { event, last })
    }

    /// How much was counted since the last call, or since the meter was opened.
    ///
    /// # Errors
    ///
    /// Fails when the kernel took the counter away.
    pub fn take(&mut self) -> Result<u64, Error> {
        let now = self.event.read(METER)?.value;
        let change = now.wrapping_sub(self.last);
        self.last = now;
        Ok(change)
    }
}

/// A stream of counter interrupts on one CPU, to disturb whatever runs there.
///
/// It asks the kernel for a sample of CPU `cpu` every so many cycles. Each sample is an
/// interrupt of the kind that cannot be held off, raised by a hardware counter, on that CPU,
/// whoever runs on it. A guest on that CPU is thrown out of guest mode each time. Experiment
/// E1 uses this to ask whether such exits change a count of guest work.
#[derive(Debug)]
pub struct Storm {
    _event: Event,
}

impl Storm {
    /// Starts the interrupts on CPU `cpu`, one every `cycles` CPU cycles. The kernel thins
    /// them out above its own limit (`kernel.perf_event_max_sample_rate`).
    ///
    /// # Errors
    ///
    /// Fails when the machine has no counters, or the kernel refuses a view of a whole CPU
    /// to this user (`perf_event_paranoid` above 0).
    pub fn on(cpu: usize, cycles: u64) -> Result<Self, Error> {
        let counters = unit_of_cpu(cpu)?;
        let config = named_event(&counters, "cpu-cycles")?;
        let attr = sys::perf_event_attr {
            sample_period: cycles.max(1),
            ..attr(counters.type_, config, 0)
        };
        Ok(Self { _event: Event::open(&attr, Some(cpu))? })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_of_cpus_is_read_in_every_form_the_kernel_writes() {
        assert_eq!(cpu_list("0-3\n"), Some(vec![0, 1, 2, 3]));
        assert_eq!(cpu_list("16-17,20"), Some(vec![16, 17, 20]));
        assert_eq!(cpu_list("5"), Some(vec![5]));
        assert_eq!(cpu_list(""), Some(vec![]));
        assert_eq!(cpu_list("a-b"), None);
    }

    /// What a read answers: a count, the time switched on and the time on the hardware.
    fn answer(value: u64, time_enabled: u64, time_running: u64) -> sys::read_format {
        sys::read_format { value, time_enabled, time_running }
    }

    /// Runs `counting` against the answers given, and says how many of them it asked for.
    fn counted(answers: &[sys::read_format]) -> (Result<(sys::read_format, bool), Error>, usize) {
        let mut asked = 0;
        let result = counting("a test counter", || {
            asked += 1;
            Ok(answers[asked - 1])
        });
        (result, asked)
    }

    #[test]
    fn a_read_whose_two_times_agree_is_taken_as_it_is() {
        let (result, asked) = counted(&[answer(7, 100, 100)]);
        assert_eq!(result.ok(), Some((answer(7, 100, 100), false)));
        assert_eq!(asked, 1);
    }

    #[test]
    fn a_read_the_kernel_was_caught_in_the_middle_of_is_made_again() {
        // What the box showed: the time on the hardware 2,480 ns ahead of the time switched
        // on, in one read. The next read has both times ahead of that and the same.
        let torn = answer(7, 74_869_385_627, 74_869_388_107);
        let whole = answer(7, 74_869_390_000, 74_869_390_000);
        let (result, asked) = counted(&[torn, whole]);
        assert_eq!(result.ok(), Some((whole, true)));
        assert_eq!(asked, 2);
    }

    #[test]
    fn a_hole_in_the_count_is_still_there_at_the_second_read() {
        // The thread ran for 500 ns somewhere its counter does not exist. The kernel's sums
        // keep that for good, so the second read differs by it too.
        let (result, asked) = counted(&[answer(7, 1_500, 1_000), answer(7, 1_600, 1_100)]);
        assert!(
            matches!(result, Err(Error::Lost { enabled: 1_600, running: 1_100, .. })),
            "{result:?}"
        );
        assert_eq!(asked, 2);

        // And the message has the two times, so a person can tell a hole from a torn read.
        let text = result.err().map(|error| error.to_string()).unwrap_or_default();
        assert!(text.contains("switched on for 1600 ns, on the hardware for 1100 ns"), "{text}");
    }

    #[test]
    fn a_read_that_fails_is_not_read_again() {
        let mut asked = 0;
        let result = counting("a test counter", || {
            asked += 1;
            Err(Error::BadRead(8))
        });
        assert!(matches!(result, Err(Error::BadRead(8))), "{result:?}");
        assert_eq!(asked, 1);
    }

    fn cpu(vendor: &str, model: u32, core: CoreKind) -> HostCpu {
        HostCpu {
            vendor: vendor.to_owned(),
            family: 6,
            model,
            stepping: 1,
            brand: "a test CPU".to_owned(),
            microcode: Some(0x133),
            core,
            number: 0,
        }
    }

    #[test]
    fn the_branch_event_is_known_for_both_kinds_of_core_and_for_nothing_else() {
        let intel = "GenuineIntel";
        assert_eq!(branch_event(&cpu(intel, 0xB7, CoreKind::Fast)).ok(), Some(0x11C4));
        assert_eq!(branch_event(&cpu(intel, 0xB7, CoreKind::Small)).ok(), Some(0x7EC4));
        assert_eq!(branch_event(&cpu(intel, 0x97, CoreKind::Fast)).ok(), Some(0x11C4));
        // A model detvm has never run on, and a CPU that does not say which kind of core.
        assert!(branch_event(&cpu(intel, 0x8E, CoreKind::Only)).is_err());
        assert!(branch_event(&cpu(intel, 0xB7, CoreKind::Only)).is_err());
        assert!(branch_event(&cpu("AuthenticAMD", 0xB7, CoreKind::Fast)).is_err());
    }
}
