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
    Lost,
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
            Self::Lost => f.write_str(
                "the guest's thread ran for a while with nothing counting its work, so the \
                 count is not complete. Either something else on this machine is using every \
                 hardware counter, or the thread ran on another kind of core than the one \
                 its counter was opened on",
            ),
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
struct CountingUnit {
    /// The kernel's name for it: `cpu`, or on a CPU with two kinds of core `cpu_core` and
    /// `cpu_atom`.
    name: String,
    /// The number `perf_event_open` knows it by.
    type_: u32,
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

/// An open counter. Closing it frees the hardware counter.
#[derive(Debug)]
struct Event {
    fd: OwnedFd,
}

impl Event {
    /// Opens a counter for the calling thread (`cpu` is `None`), or for everything that runs
    /// on one CPU.
    fn open(attr: &sys::perf_event_attr, cpu: Option<usize>) -> Result<Self, Error> {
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

    /// The count, and for how long the event was enabled and was on a hardware counter.
    fn read(&self) -> Result<sys::read_format, Error> {
        let mut out = sys::read_format::default();
        // SAFETY: the kernel writes at most `size_of::<read_format>()` bytes into `out`,
        // which is a live, exclusive value of that size.
        let len = unsafe {
            libc::read(self.fd.as_raw_fd(), ptr::from_mut(&mut out).cast(), size_of_val(&out))
        };
        match usize::try_from(len) {
            Err(_) => Err(Error::Os { call: "read a counter", source: io::Error::last_os_error() }),
            // The kernel's way of saying that a pinned event could not stay on its counter.
            Ok(0) => Err(Error::Lost),
            Ok(len) if len == size_of_val(&out) => Ok(out),
            Ok(len) => Err(Error::BadRead(len)),
        }
    }
}

/// The settings every counter here shares.
fn attr(type_: u32, config: u64, flags: u64) -> sys::perf_event_attr {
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
        let cpu = HostCpu::here().map_err(|source| Error::Os { call: "sched_getcpu", source })?;
        let counters = unit_of_cpu(cpu.number)?;
        let config = match unit {
            WorkUnit::Instructions => named_event(&counters, "instructions")?,
            WorkUnit::Branches => branch_event(&cpu)?,
        };
        let mut flags = sys::FLAG_PINNED;
        if scope == Scope::Guest {
            flags |= sys::FLAG_EXCLUDE_HOST;
        }
        let event = Event::open(&attr(counters.type_, config, flags), None)?;
        let place = format!("{} event {config:#x}", counters.name);
        let mut counter = Self { event, unit, scope, place, last: 0, total: 0 };
        // Whatever the counter holds now is not guest work.
        counter.last = counter.event.read()?.value;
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
        let now = self.event.read()?;
        // The kernel keeps two times for an event: how long it was switched on while its
        // thread ran, and how long it sat on a hardware counter. For a pinned event the two
        // are the same, unless the thread ran somewhere the event cannot count: on the
        // other kind of core of a CPU with two kinds. Nothing is counted there, and the
        // kernel reports no error. The two times do.
        if now.time_enabled != now.time_running {
            return Err(Error::Lost);
        }
        self.total += now.value.wrapping_sub(self.last);
        self.last = now.value;
        Ok(self.total)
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
        let last = event.read()?.value;
        Ok(Self { event, last })
    }

    /// How much was counted since the last call, or since the meter was opened.
    ///
    /// # Errors
    ///
    /// Fails when the kernel took the counter away.
    pub fn take(&mut self) -> Result<u64, Error> {
        let now = self.event.read()?.value;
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
