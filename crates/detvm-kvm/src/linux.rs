//! The three KVM objects (system, VM, vCPU), guest memory, and the loader for flat guests.

use std::fmt;
use std::fs::OpenOptions;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::ptr::{self, NonNull};
use std::rc::Rc;
use std::slice;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use detvm_boot::cpuid::CpuidEntry;
use detvm_boot::linux::BootError;
use detvm_boot::long_mode::{LongMode, Segment};
use detvm_core::{Exit, MsrReply, Regs, StateBytes, StatePart, Vcpu, msr};
use detvm_progress::{Alarm, Approach, GuestCounter, StopStats, approach};

use crate::ram::{GuestRam, MemoryTracker, SealedMemory};
use crate::stall::{Progress, StallGuard};
use crate::stats::VcpuStats;
use crate::sys;

/// The bit of the APIC base register that switches the local interrupt controller on.
const APIC_BASE_ENABLE: u64 = 1 << 11;

/// Three pages of guest address space that Intel CPUs need set aside for KVM's own use. They
/// must lie below 4 GiB and must not overlap guest memory. This is the address Firecracker
/// uses. A modern CPU runs real-mode code without touching them, and on AMD the call does
/// nothing, but the KVM documentation asks for it on every Intel host.
const TSS_ADDR: libc::c_ulong = 0xFFFB_D000;

/// The size of the floating-point and vector state when the kernel does not say: one page.
const XSAVE_LEN: usize = 4096;

/// Where the header of an `XSAVE` area starts: after the 512 bytes that hold the x87 and SSE
/// registers.
const XSAVE_HEADER: usize = 512;

/// Where the registers beyond SSE start in an `XSAVE` area: after the 64-byte header.
const XSAVE_EXTENDED: usize = 576;

/// The largest range of register numbers one entry of the filter covers here. The kernel
/// allows more. Our lists are short and close together.
const FILTER_RANGE_SPAN: u32 = 4096;

/// What became of the VM's virtual performance counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pmu {
    /// This host gives no guest any: there was nothing to switch off.
    #[default]
    AbsentOnHost,
    /// The host would have given the guest counters, and detvm switched them off.
    SwitchedOff,
}

/// What can go wrong between this crate and KVM.
#[derive(Debug)]
pub enum Error {
    /// A system call failed.
    Os {
        /// The call, by its kernel name.
        call: &'static str,
        /// What the kernel answered.
        source: io::Error,
    },
    /// `/dev/kvm` reports an API version other than 12.
    ApiVersion(i32),
    /// The requested amount of guest memory is zero or not a whole number of pages.
    RamLen(usize),
    /// A read or write falls outside guest memory.
    OutOfRam {
        /// Where the access starts.
        addr: u64,
        /// How many bytes it covers.
        len: usize,
    },
    /// A flat image does not fit in the 64 KiB that 16-bit code can reach.
    ImageTooLarge(usize),
    /// The page shared with the kernel describes an exit we cannot make sense of.
    BadRunPage(&'static str),
    /// This kernel's KVM lacks something detvm cannot do without.
    Missing(&'static str),
    /// This kernel's KVM cannot hand the guest's time-stamp counter to detvm: it is the stock
    /// KVM, without the patch in `host/patches`.
    NoCounterExit,
    /// The kernel to boot could not be loaded into guest memory.
    Boot(BootError),
    /// The hardware counter of guest work could not be opened or read.
    Counter(detvm_progress::Error),
    /// The guest ran for a long time without causing one exit, and its guard stopped it.
    /// See [`KvmVcpu::guard_against_stall`].
    Stalled {
        /// How long the guard waited, in seconds of real time.
        seconds: u64,
        /// Where the guest was when it was stopped.
        rip: u64,
    },
    /// This kernel's KVM cannot run a guest one instruction at a time without the guest
    /// noticing: the second part of the patch in `host/patches` is missing, or the CPU is
    /// not an Intel one.
    NoStepExit,
    /// A CPU was asked to stop its guest at exact counts of work, and does not count work.
    StopsNeedWork,
    /// The guest was to be stopped at a count of work, and when the monitor got it back it
    /// had done more. The counter's interrupt came later than the margin allows for, or one
    /// single step added more than one instruction should. The run cannot go on: whatever
    /// was due at that count can no longer be delivered there.
    Missed {
        /// The count the guest was to be stopped at.
        target: u64,
        /// The count it had when the monitor got it back.
        at: u64,
    },
    /// A CPU's state was asked for, or handed back, at a point where that cannot be done.
    /// The words say which and why.
    Unsettled(&'static str),
    /// The hash of guest memory that is kept up to date page by page is not the hash of
    /// guest memory: a write went unnoted. See [`crate::with_memory`].
    StaleMemoryHash,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Os { call, source } => write!(f, "{call}: {source}"),
            Self::ApiVersion(version) => {
                write!(f, "KVM reports API version {version}, expected {}", sys::KVM_API_VERSION)
            }
            Self::RamLen(len) => {
                write!(f, "guest memory must be a whole number of 4 KiB pages, got {len} bytes")
            }
            Self::OutOfRam { addr, len } => {
                write!(f, "{len} bytes at {addr:#x} fall outside guest memory")
            }
            Self::ImageTooLarge(len) => {
                write!(f, "a flat image of {len} bytes does not fit below 64 KiB")
            }
            Self::BadRunPage(what) => write!(f, "the shared run page is not as expected: {what}"),
            Self::Missing(what) => write!(f, "this kernel's KVM cannot {what}"),
            Self::NoCounterExit => f.write_str(
                "this host's KVM cannot hand the guest's time-stamp counter to detvm: the \
                 patch is missing. A guest would read the host's counter, and no run could \
                 be repeated. Load the patched KVM modules (host/README.md)",
            ),
            Self::Boot(error) => write!(f, "{error}"),
            Self::Counter(error) => write!(f, "counting the guest's work: {error}"),
            Self::Stalled { seconds, rip } => write!(
                f,
                "the guest ran for {seconds} s of real time without one exit, and was stopped \
                 at rip={rip:#x}. On a host that cannot stop a guest at a chosen instruction, \
                 the guest's clock moves when the guest exits or halts, so a guest that spins \
                 while it waits for an interrupt waits for ever. --stall-seconds sets how \
                 long detvm watches, and 0 means for ever"
            ),
            Self::NoStepExit => f.write_str(
                "this host's KVM cannot run a guest one instruction at a time without the \
                 guest noticing: the second part of the patch is missing (host/README.md), \
                 or the CPU is not an Intel one. Without it a guest cannot be stopped at a \
                 chosen instruction",
            ),
            Self::StopsNeedWork => f.write_str(
                "a guest can be stopped at a chosen count of its work only on a machine that \
                 counts that work",
            ),
            Self::Unsettled(why) => {
                write!(f, "the CPU's state cannot be saved or put back here: {why}")
            }
            Self::StaleMemoryHash => f.write_str(
                "the hash of guest memory that is kept page by page is not the hash of guest \
                 memory: a write to it went unnoted, and no state hash of this run can be \
                 trusted. This is a bug in detvm",
            ),
            Self::Missed { target, at } if at == target => write!(
                f,
                "the guest was to be stopped after {target} units of work, and the counter's \
                 interrupt brought it back with exactly that count, at a point the host chose. \
                 The interrupt came later than detvm allows for (experiment E2 measures by \
                 how much it can)"
            ),
            Self::Missed { target, at } => write!(
                f,
                "the guest was to be stopped after {target} units of work and had done {at} \
                 when the monitor got it back, {} too many. The counter's interrupt came \
                 later than detvm allows for (experiment E2 measures by how much it can)",
                at - target
            ),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Os { source, .. } => Some(source),
            Self::Counter(error) => Some(error),
            _ => None,
        }
    }
}

impl From<BootError> for Error {
    fn from(error: BootError) -> Self {
        Self::Boot(error)
    }
}

impl From<detvm_progress::Error> for Error {
    fn from(error: detvm_progress::Error) -> Self {
        Self::Counter(error)
    }
}

pub(crate) fn os_error(call: &'static str) -> Error {
    Error::Os { call, source: io::Error::last_os_error() }
}

/// An `ioctl` whose argument is a plain number, or unused.
fn ioctl(fd: &OwnedFd, call: &'static str, request: u32, arg: libc::c_ulong) -> Result<i32, Error> {
    assert_eq!(sys::request_size(request), 0, "{call} takes a structure: use ioctl_with");
    // SAFETY: the request number encodes that the kernel reads no memory of ours (checked
    // above), so the argument is only ever used as a number.
    let ret = unsafe { libc::ioctl(fd.as_raw_fd(), request as libc::Ioctl, arg) };
    if ret < 0 { Err(os_error(call)) } else { Ok(ret) }
}

/// An `ioctl` whose argument is a structure the kernel reads, writes, or both.
pub(crate) fn ioctl_with<T>(
    fd: &OwnedFd,
    call: &'static str,
    request: u32,
    arg: &mut T,
) -> Result<(), Error> {
    assert_eq!(sys::request_size(request), size_of::<T>(), "{call} called with the wrong type");
    // SAFETY: the request number encodes how many bytes the kernel touches behind the
    // pointer, and that is exactly the size of `T` (checked above). `arg` is a live, exclusive
    // reference for the whole call.
    let ret = unsafe { libc::ioctl(fd.as_raw_fd(), request as libc::Ioctl, ptr::from_mut(arg)) };
    if ret < 0 { Err(os_error(call)) } else { Ok(()) }
}

/// The KVM subsystem: an open `/dev/kvm`.
#[derive(Debug)]
pub struct Kvm {
    fd: OwnedFd,
}

impl Kvm {
    /// Opens `/dev/kvm` and checks that it speaks the API version we know.
    ///
    /// # Errors
    ///
    /// Fails when the device is missing (no KVM on this host), when this user may not open
    /// it (usually: not in the `kvm` group), or when the version is not 12.
    pub fn open() -> Result<Self, Error> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/kvm")
            .map_err(|source| Error::Os { call: "open /dev/kvm", source })?;
        let kvm = Self { fd: file.into() };
        let version = ioctl(&kvm.fd, "KVM_GET_API_VERSION", sys::KVM_GET_API_VERSION, 0)?;
        if version != sys::KVM_API_VERSION {
            return Err(Error::ApiVersion(version));
        }
        Ok(kvm)
    }

    /// Whether this host's KVM can hand the guest's time-stamp counter to the monitor: the
    /// `rdtsc` and `rdtscp` instructions exit, and the monitor supplies the value. Stock KVM
    /// cannot. The patch in `host/patches` adds it.
    ///
    /// # Errors
    ///
    /// Fails when KVM refuses the question.
    pub fn has_counter_exit(&self) -> Result<bool, Error> {
        Ok(check_extension(&self.fd, sys::KVM_CAP_X86_RDTSC_EXIT)? > 0)
    }

    /// Whether this host's KVM can run a guest one instruction at a time without the guest
    /// noticing: see [`KvmVcpu::step`]. Stock KVM cannot. The second part of the patch in
    /// `host/patches` adds it, for Intel CPUs.
    ///
    /// # Errors
    ///
    /// Fails when KVM refuses the question.
    pub fn has_step_exit(&self) -> Result<bool, Error> {
        Ok(check_extension(&self.fd, sys::KVM_CAP_X86_STEP_EXIT)? > 0)
    }

    /// The `CPUID` answers this host can give a guest: the real CPU's, minus what KVM cannot
    /// virtualize, plus what it emulates.
    ///
    /// # Errors
    ///
    /// Fails when KVM refuses the call.
    pub fn supported_cpuid(&self) -> Result<Vec<CpuidEntry>, Error> {
        let mut table = empty_cpuid_table();
        table.header.nent = sys::KVM_MAX_CPUID_ENTRIES as u32;
        ioctl_cpuid(&self.fd, "KVM_GET_SUPPORTED_CPUID", sys::KVM_GET_SUPPORTED_CPUID, &mut table)?;
        let count = usize::try_from(table.header.nent)
            .ok()
            .filter(|count| *count <= table.entries.len())
            .ok_or(Error::BadRunPage("KVM returned more CPUID entries than it has room for"))?;
        Ok(table.entries[..count]
            .iter()
            .map(|entry| CpuidEntry {
                function: entry.function,
                index: entry.index,
                flags: entry.flags,
                eax: entry.eax,
                ebx: entry.ebx,
                ecx: entry.ecx,
                edx: entry.edx,
            })
            .collect())
    }
}

/// Sorts register numbers into groups that lie close together, with one bitmap per group:
/// the first number of the group, and a bitmap in which bit n stands for that number plus n.
/// A one allows the register.
fn filter_groups(allowed: &[u32]) -> Vec<(u32, Vec<u8>)> {
    let mut indexes = allowed.to_vec();
    indexes.sort_unstable();
    indexes.dedup();

    let mut groups: Vec<(u32, Vec<u8>)> = Vec::new();
    for index in indexes {
        match groups.last_mut() {
            Some((base, bitmap)) if index - *base < FILTER_RANGE_SPAN => {
                let bit = (index - *base) as usize;
                if bitmap.len() <= bit / 8 {
                    bitmap.resize(bit / 8 + 1, 0);
                }
                bitmap[bit / 8] |= 1 << (bit % 8);
            }
            _ => groups.push((index, vec![1])),
        }
    }
    // The kernel reads a bitmap in units of eight bytes, so each is filled up to a whole
    // number of them. The added bits are zero: registers that stay denied.
    for (_, bitmap) in &mut groups {
        bitmap.resize(bitmap.len().next_multiple_of(8), 0);
    }
    groups
}

/// Asks whether the kernel has a capability. Zero means no. What another number means
/// depends on the capability.
fn check_extension(fd: &OwnedFd, capability: u32) -> Result<i32, Error> {
    ioctl(fd, "KVM_CHECK_EXTENSION", sys::KVM_CHECK_EXTENSION, libc::c_ulong::from(capability))
}

fn empty_cpuid_table() -> Box<sys::kvm_cpuid2_full> {
    Box::new(sys::kvm_cpuid2_full {
        header: sys::kvm_cpuid2::default(),
        entries: [sys::kvm_cpuid_entry2::default(); sys::KVM_MAX_CPUID_ENTRIES],
    })
}

/// An `ioctl` that passes a `CPUID` table. The request number counts only the table's header,
/// so the size check of [`ioctl_with`] does not fit.
fn ioctl_cpuid(
    fd: &OwnedFd,
    call: &'static str,
    request: u32,
    table: &mut sys::kvm_cpuid2_full,
) -> Result<(), Error> {
    assert_eq!(
        sys::request_size(request),
        size_of::<sys::kvm_cpuid2>(),
        "{call} is not a CPUID call"
    );
    assert!(table.header.nent as usize <= table.entries.len(), "{call}: nent beyond the table");
    // SAFETY: the kernel reads the header, then reads or writes at most `nent` entries after
    // it. `nent` is no larger than the array that follows the header (checked above), and the
    // two are laid out back to back, as the build-time checks in `sys` confirm. `table` is a
    // live, exclusive reference for the whole call.
    let ret = unsafe { libc::ioctl(fd.as_raw_fd(), request as libc::Ioctl, ptr::from_mut(table)) };
    if ret < 0 { Err(os_error(call)) } else { Ok(()) }
}

/// A virtual machine: an empty computer with memory and no CPU yet.
#[derive(Debug)]
pub struct Vm {
    // Field order is drop order. The VM descriptor must close before the memory is unmapped,
    // so that the guest can never see addresses that have gone back to our process.
    fd: OwnedFd,
    /// Shared with the board, whose devices read and write it. Whoever lets go last unmaps
    /// it, and by then the descriptor above is closed either way.
    ram: Rc<GuestRam>,
    /// The notes of which pages of the memory changed, and the hash of memory that is kept
    /// up to date with them.
    memory: MemoryTracker,
    run_len: usize,
    /// How many bytes the floating-point and vector state of a CPU of this VM takes.
    xsave_len: usize,
}

impl Vm {
    /// Creates a VM with `ram_len` bytes of memory at guest physical address 0, all zeroes.
    ///
    /// No interrupt controller is created in the kernel. That choice matters later: it is why
    /// a halted guest returns to us instead of sleeping inside the kernel.
    ///
    /// # Errors
    ///
    /// Fails when `ram_len` is not a whole number of pages, or when KVM refuses a call.
    pub fn new(kvm: &Kvm, ram_len: usize) -> Result<Self, Error> {
        Self::over(kvm, GuestRam::new(ram_len)?, None)
    }

    /// Creates a VM whose memory starts as a copy of `memory`: a branch of the VM the
    /// sealed memory was taken from. The copy is private. The two VMs share every page
    /// until one of them writes to it, and neither ever sees the other's writes.
    ///
    /// # Errors
    ///
    /// Fails when the memory cannot be mapped, or when KVM refuses a call.
    pub fn branch(kvm: &Kvm, memory: &SealedMemory) -> Result<Self, Error> {
        Self::over(kvm, GuestRam::copy_of(memory)?, Some(memory))
    }

    /// A VM over `ram`, which holds what `from` holds, or zeroes.
    ///
    /// **Every write to the memory is noted from the first moment**: the slot is registered
    /// with KVM's dirty logging, and the memory keeps its own list of what the monitor
    /// writes. The guest cannot tell. KVM takes a page away for writing and gives it back
    /// at the first write, inside the host. The guest does run about 1% slower, because
    /// its memory is then mapped in small pages only (measured in milestone M6).
    fn over(kvm: &Kvm, ram: GuestRam, from: Option<&SealedMemory>) -> Result<Self, Error> {
        let ram_len = ram.len();
        let run_len = ioctl(&kvm.fd, "KVM_GET_VCPU_MMAP_SIZE", sys::KVM_GET_VCPU_MMAP_SIZE, 0)?;
        let run_len = usize::try_from(run_len)
            .ok()
            .filter(|len| *len >= size_of::<sys::kvm_run>())
            .ok_or(Error::BadRunPage("the kernel reports a run page smaller than its header"))?;

        let raw = ioctl(&kvm.fd, "KVM_CREATE_VM", sys::KVM_CREATE_VM, 0)?;
        // SAFETY: the kernel just returned this descriptor to us, and nothing else owns it.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };

        ioctl(&fd, "KVM_SET_TSS_ADDR", sys::KVM_SET_TSS_ADDR, TSS_ADDR)?;

        let ram = Rc::new(ram);
        let mut region = sys::kvm_userspace_memory_region {
            slot: 0,
            flags: sys::KVM_MEM_LOG_DIRTY_PAGES,
            guest_phys_addr: 0,
            memory_size: ram_len as u64,
            userspace_addr: ram.addr(),
        };
        ioctl_with(
            &fd,
            "KVM_SET_USER_MEMORY_REGION",
            sys::KVM_SET_USER_MEMORY_REGION,
            &mut region,
        )?;

        // Zero means the kernel has no KVM_GET_XSAVE2, and the state then fits in one page.
        let xsave_len = usize::try_from(check_extension(&fd, sys::KVM_CAP_XSAVE2)?)
            .ok()
            .filter(|len| *len >= XSAVE_LEN && len.is_multiple_of(4))
            .unwrap_or(XSAVE_LEN);

        let second =
            fd.try_clone().map_err(|source| Error::Os { call: "dup the VM descriptor", source })?;
        let memory = MemoryTracker::new(second, Rc::clone(&ram), from);
        Ok(Self { fd, ram, memory, run_len, xsave_len })
    }

    /// Switches a capability of this VM on.
    fn enable_cap(&self, call: &'static str, capability: u32, arg: u64) -> Result<(), Error> {
        let mut request =
            sys::kvm_enable_cap { cap: capability, flags: 0, args: [arg, 0, 0, 0], pad: [0; 64] };
        ioctl_with(&self.fd, call, sys::KVM_ENABLE_CAP, &mut request)
    }

    /// Takes the guest's time-stamp counter away from the host: from here on `rdtsc` and
    /// `rdtscp` in the guest exit as [`Exit::Tsc`], and the run loop answers them from its
    /// clock. Call this before the CPU is created.
    ///
    /// The counter can also be read as a register. That way is closed by
    /// [`Vm::deny_msrs_except`], which every detvm machine calls.
    ///
    /// # Errors
    ///
    /// [`Error::NoCounterExit`] on a host whose KVM lacks the patch. Otherwise fails when KVM
    /// refuses the call.
    pub fn take_over_counter(&self) -> Result<(), Error> {
        if check_extension(&self.fd, sys::KVM_CAP_X86_RDTSC_EXIT)? <= 0 {
            return Err(Error::NoCounterExit);
        }
        self.enable_cap("KVM_ENABLE_CAP(X86_RDTSC_EXIT)", sys::KVM_CAP_X86_RDTSC_EXIT, 1)
    }

    /// Makes the guest's `pause` instruction stay in the guest, always.
    ///
    /// KVM otherwise watches for a guest that executes `pause` in a tight loop, and takes
    /// it out of guest mode when the loop has lasted long enough. That helps a guest with
    /// several CPUs, and detvm's guests have one. What it costs here: whether a loop "lasted
    /// long enough" is measured in real time, so the host would decide, differently on every
    /// run, whether a given `pause` is finished by the guest or by KVM. A count of the
    /// instructions the guest finished would then differ by one. Call this before the CPU is
    /// created.
    ///
    /// Returns whether this host could do it.
    ///
    /// # Errors
    ///
    /// Fails when KVM refuses the call.
    pub fn keep_pause_in_guest(&self) -> Result<bool, Error> {
        let can = check_extension(&self.fd, sys::KVM_CAP_X86_DISABLE_EXITS)?;
        if u64::try_from(can).is_ok_and(|can| can & sys::KVM_X86_DISABLE_EXITS_PAUSE != 0) {
            self.enable_cap(
                "KVM_ENABLE_CAP(X86_DISABLE_EXITS)",
                sys::KVM_CAP_X86_DISABLE_EXITS,
                sys::KVM_X86_DISABLE_EXITS_PAUSE,
            )?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Has KVM say exactly which exception a CPU is waiting to take.
    ///
    /// When the monitor refuses a guest's access to a model-specific register, KVM notes a
    /// general-protection fault for the guest: **pending**, to be delivered when the guest
    /// is next entered. Asked for the CPU's events, KVM by default calls that fault
    /// *injected*, a different thing: an exception whose delivery had begun and is to be
    /// repeated as it was. Handed the answer back, it then delivers the fault without the
    /// one step a pending fault gets, setting the resume flag in the flags the guest finds
    /// on its stack. A guest restored at such a point would see one bit that a guest never
    /// stopped does not. With this capability the two are told apart, and a pending fault
    /// goes back as pending. Call this before the CPU is created.
    ///
    /// # Errors
    ///
    /// [`Error::Missing`] on a kernel older than 4.20, which cannot. Otherwise fails when
    /// KVM refuses the call.
    pub fn tell_pending_exceptions_apart(&self) -> Result<(), Error> {
        if check_extension(&self.fd, sys::KVM_CAP_EXCEPTION_PAYLOAD)? <= 0 {
            return Err(Error::Missing(
                "KVM_CAP_EXCEPTION_PAYLOAD: KVM cannot say whether an exception is pending \
                 or was being delivered (Linux 4.20 or newer)",
            ));
        }
        self.enable_cap("KVM_ENABLE_CAP(EXCEPTION_PAYLOAD)", sys::KVM_CAP_EXCEPTION_PAYLOAD, 1)
    }

    /// Makes sure the guest gets no performance counters.
    ///
    /// A counter counts real events on the real CPU: cache misses, branches, cycles. What it
    /// reads depends on everything else the host is doing. Call this before the CPU is
    /// created.
    ///
    /// # Errors
    ///
    /// Fails when KVM refuses the call.
    pub fn switch_off_pmu(&self) -> Result<Pmu, Error> {
        // The answer is the set of things the capability can do here. It is empty on a host
        // that gives no guest counters at all, such as one with two kinds of core.
        let can = check_extension(&self.fd, sys::KVM_CAP_PMU_CAPABILITY)?;
        if u64::try_from(can).is_ok_and(|can| can & sys::KVM_PMU_CAP_DISABLE != 0) {
            self.enable_cap(
                "KVM_ENABLE_CAP(PMU_CAPABILITY)",
                sys::KVM_CAP_PMU_CAPABILITY,
                sys::KVM_PMU_CAP_DISABLE,
            )?;
            return Ok(Pmu::SwitchedOff);
        }
        Ok(Pmu::AbsentOnHost)
    }

    /// Denies the guest every model-specific register except `allowed`, and has the denied
    /// accesses handed to us as exits.
    ///
    /// Two calls, and both are needed. The filter alone would make a denied access fault
    /// inside the guest. The second call turns that fault into an exit, so the monitor can
    /// decide: a fixed value, or the fault after all.
    ///
    /// # Errors
    ///
    /// Fails when this kernel has no filter, or when KVM refuses a call.
    pub fn deny_msrs_except(&self, allowed: &[u32]) -> Result<(), Error> {
        if check_extension(&self.fd, sys::KVM_CAP_X86_MSR_FILTER)? == 0
            || check_extension(&self.fd, sys::KVM_CAP_X86_USER_SPACE_MSR)? == 0
        {
            return Err(Error::Missing("filter model-specific registers (needs Linux 5.10)"));
        }

        let mut groups = filter_groups(allowed);
        if groups.len() > sys::KVM_MSR_FILTER_MAX_RANGES {
            return Err(Error::Missing("filter this many separate groups of registers"));
        }

        let empty =
            sys::kvm_msr_filter_range { flags: 0, nmsrs: 0, base: 0, bitmap: ptr::null_mut() };
        let mut filter = sys::kvm_msr_filter {
            flags: sys::KVM_MSR_FILTER_DEFAULT_DENY,
            ranges: [empty; sys::KVM_MSR_FILTER_MAX_RANGES],
        };
        for (range, (base, bitmap)) in filter.ranges.iter_mut().zip(&mut groups) {
            *range = sys::kvm_msr_filter_range {
                flags: sys::KVM_MSR_FILTER_READ | sys::KVM_MSR_FILTER_WRITE,
                nmsrs: (bitmap.len() * 8) as u32,
                base: *base,
                bitmap: bitmap.as_mut_ptr(),
            };
        }
        // The kernel copies each bitmap during the call: `nmsrs` bits, rounded up to units
        // of eight bytes, which is exactly the length of the vector the pointer leads to.
        // `groups` outlives the call.
        ioctl_with(&self.fd, "KVM_X86_SET_MSR_FILTER", sys::KVM_X86_SET_MSR_FILTER, &mut filter)?;

        self.enable_cap(
            "KVM_ENABLE_CAP(X86_USER_SPACE_MSR)",
            sys::KVM_CAP_X86_USER_SPACE_MSR,
            u64::from(sys::KVM_MSR_EXIT_REASON_FILTER),
        )
    }

    /// The VM's memory.
    #[must_use]
    pub fn ram(&self) -> &GuestRam {
        &self.ram
    }

    /// The VM's memory, for a board whose devices work in it.
    #[must_use]
    pub fn shared_ram(&self) -> Rc<GuestRam> {
        Rc::clone(&self.ram)
    }

    /// The notes of which pages of the VM's memory changed. The handle can be asked while
    /// the CPU is lent out to a run loop, as long as the guest is not running at that
    /// moment.
    #[must_use]
    pub fn memory(&self) -> MemoryTracker {
        self.memory.clone()
    }

    /// Gives the VM its CPU. detvm guests have exactly one, so the CPU takes the VM with it.
    ///
    /// # Errors
    ///
    /// Fails when KVM cannot create the CPU or share its run page.
    pub fn into_vcpu(self) -> Result<KvmVcpu, Error> {
        let raw = ioctl(&self.fd, "KVM_CREATE_VCPU", sys::KVM_CREATE_VCPU, 0)?;
        // SAFETY: the kernel just returned this descriptor to us, and nothing else owns it.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };

        // SAFETY: a new shared mapping of the vCPU descriptor at an address the kernel
        // chooses touches no memory that exists already.
        let run = unsafe {
            libc::mmap(
                ptr::null_mut(),
                self.run_len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if run == libc::MAP_FAILED {
            return Err(os_error("mmap the vCPU run page"));
        }
        let run = NonNull::new(run.cast::<sys::kvm_run>())
            .ok_or(Error::BadRunPage("mmap returned a null address for the run page"))?;

        Ok(KvmVcpu {
            fd,
            run,
            vm: self,
            progress: Arc::default(),
            counter: None,
            work: 0,
            seen: 0,
            mid_flight: false,
            stepping: false,
            stopper: None,
            refused: false,
            second_tries: 0,
            work_offset: 0,
            view: None,
            waiting: None,
        })
    }
}

/// How a CPU brings its guest to a count of work it was asked to stop at.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Stops {
    /// It does not: the guest runs from exit to exit, and what is due in between is
    /// delivered at the later exit. This is all a host can do that does not count the
    /// guest's work, or cannot step a guest. It is deterministic, and late.
    #[default]
    AtExits,
    /// At the exact count: the counter's interrupt a margin early, then one instruction at
    /// a time.
    Exact,
    /// A margin early, wherever the counter's interrupt happened to leave the guest, and
    /// reported as the exact count. Where that is differs from run to run. It is a leak,
    /// planted to show that the twin check catches it.
    AtAlarm,
}

/// What a CPU needs to stop its guest at a chosen count of work.
#[derive(Debug)]
struct Stopper {
    alarm: Alarm,
    how: Stops,
    /// How far before the count the alarm is set.
    margin: u64,
    /// The count the alarm was last set to go off at, while a free run is under way.
    alarm_at: Option<u64>,
    /// How many single steps the stop under way has taken so far.
    steps: u64,
    /// By how much this CPU's W is ahead of the truth. Always zero, except with the planted
    /// leak [`Stops::AtAlarm`], which adds to it at every stop.
    drift: u64,
    stats: StopStats,
}

/// How one `KVM_RUN` ended, before anything is read from the run page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Left {
    /// A signal: the host took the thread out of the guest.
    Interrupted,
    /// The guest executed one instruction, and stepping was on.
    Stepped,
    /// The guest caused an exit, with this reason.
    Guest(u32),
}

/// What one call of [`KvmVcpu::step`] did.
#[derive(Debug)]
pub enum Stepped<'a> {
    /// The guest executed one instruction, or one round of a repeated one, or was handed a
    /// fault or an interrupt and now stands at the first instruction of its handler.
    Instruction,
    /// The host interrupted the thread before the guest got anywhere.
    Nothing,
    /// The instruction was one that leaves the guest, and this is its exit.
    Exit(Exit<'a>),
}

/// A virtual CPU, together with the VM it belongs to.
///
/// It holds raw pointers, so the compiler will not let it move to another thread. That suits
/// the design: one thread runs the CPU and every device.
#[derive(Debug)]
pub struct KvmVcpu {
    // Field order is drop order: the CPU's descriptor closes before the VM's.
    fd: OwnedFd,
    /// The page shared with the kernel, `vm.run_len` bytes long.
    run: NonNull<sys::kvm_run>,
    vm: Vm,
    /// What this CPU tells a guard against a guest that never exits.
    progress: Arc<Progress>,
    /// The hardware counter of the guest's work, when this CPU counts it.
    counter: Option<GuestCounter>,
    /// W as the monitor has been told: at the last exit the guest caused, or at the last
    /// count the guest was stopped at.
    work: u64,
    /// W as the counter last read it, which is after every return from the guest, whatever
    /// the reason. Between two exits this is ahead of `work`. It never leaves this CPU
    /// except as `work`: how far the guest had got when the host interrupted it is the
    /// host's timing.
    seen: u64,
    /// Whether the host took the guest out of guest mode at a point of the host's choosing
    /// since the guest last stood at a point of its own: after an exit, or after a single
    /// step. A guest in that state can stand in the middle of an instruction that takes
    /// many rounds, with a count that does not show it.
    mid_flight: bool,
    /// Whether KVM is set to return after one guest instruction.
    stepping: bool,
    /// What stops the guest at a chosen W, when this CPU can.
    stopper: Option<Stopper>,
    /// Whether the last `KVM_RUN` ended with KVM refusing an instruction as one met in the
    /// middle of an event's delivery, and the instruction is being tried once more.
    refused: bool,
    /// How many instructions went through at such a second try.
    second_tries: u64,
    /// What is added to the hardware counter's reading to give W, with wrap-around. Zero
    /// until a state is put back: the counter cannot be set to a value, so W is the
    /// counter and a correction.
    work_offset: u64,
    /// What the monitor may see of the CPU while it stands at a clean point: see
    /// [`KvmVcpu::settle`].
    view: Option<View>,
    /// An exit the guest's last instruction went on to cause when the monitor had it
    /// finished ahead of time. The next [`Vcpu::run`] hands it over without entering the
    /// guest, which is what the kernel would have done.
    waiting: Option<u32>,
}

/// What the run loop asks about the CPU between two runs, as the guest's last exit left it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct View {
    /// See [`Vcpu::ready_for_interrupt`].
    ready: bool,
    /// See [`Vcpu::interrupts_enabled`].
    interrupts_on: bool,
    /// See [`Vcpu::regs`]. The run loop writes the instruction pointer into the trace
    /// when it hands the guest an interrupt, and after a port access that pointer is
    /// still on the instruction. At a clean point the kernel has moved it past.
    regs: Regs,
}

/// Everything of a virtual CPU that a snapshot holds: what KVM keeps for the guest, and
/// what this crate keeps beside it.
///
/// It is plain data. It can go to another thread, and into another CPU of the same kind:
/// one made with the same [`Setup`](crate::Setup), on the same host.
#[derive(Clone, Debug)]
pub struct CpuState {
    mp_state: sys::kvm_mp_state,
    regs: sys::kvm_regs,
    sregs: sys::kvm_sregs,
    /// The floating-point and vector registers, as many words as this VM's `XSAVE` area has.
    xsave: Vec<u32>,
    xcrs: sys::kvm_xcrs,
    debug: sys::kvm_debugregs,
    /// The registers of [`msr::IN_KERNEL`] that this host has, each with its value.
    msrs: Vec<(u32, u64)>,
    events: sys::kvm_vcpu_events,
    /// W: the work the guest had done.
    work: u64,
    view: View,
}

impl CpuState {
    /// W: how much work the guest had done when the state was saved.
    #[must_use]
    pub fn work(&self) -> u64 {
        self.work
    }

    /// Where the guest stood: its instruction pointer.
    #[must_use]
    pub fn rip(&self) -> u64 {
        self.regs.rip
    }

    /// The state without one of its pieces, which is then left as the CPU has it when the
    /// state is put back: the general registers. A planted leak, to show that a check of
    /// a restore catches a piece that was forgotten.
    #[must_use]
    pub fn without_general_registers(mut self, now: &Regs) -> Self {
        self.regs = to_kvm_regs(now);
        self
    }
}

impl KvmVcpu {
    /// The VM this CPU belongs to.
    #[must_use]
    pub fn vm(&self) -> &Vm {
        &self.vm
    }

    /// Makes this CPU count its guest's work with `counter`: from here on [`Vcpu::run`]
    /// reports W. The counter must have been opened on the thread that runs this CPU,
    /// and no other guest may run on that thread while the counter is open: it counts
    /// whatever guest the thread is in.
    ///
    /// Call it before the guest first runs, so that W counts from the guest's first
    /// instruction.
    pub fn count_work(&mut self, counter: GuestCounter) {
        self.counter = Some(counter);
    }

    /// The counter of this CPU's guest work, when it has one.
    #[must_use]
    pub fn counter(&self) -> Option<&GuestCounter> {
        self.counter.as_ref()
    }

    /// Makes this CPU able to stop its guest at a chosen W: from here on [`Vcpu::run`]
    /// honours `stop_at`, in the way `how` says. `alarm` must count what the CPU's counter
    /// of work counts, and must have been opened on the thread that runs this CPU. `margin`
    /// is how far before the count the alarm is set: [`detvm_progress::MARGIN`] unless an
    /// experiment wants another.
    ///
    /// # Errors
    ///
    /// [`Error::StopsNeedWork`] when the CPU does not count its guest's work, and
    /// [`Error::NoStepExit`] when this host's KVM cannot step a guest. Asking for
    /// [`Stops::AtExits`] takes the ability away again, and cannot fail.
    pub fn stop_at_work(&mut self, alarm: Alarm, how: Stops, margin: u64) -> Result<(), Error> {
        if how == Stops::AtExits {
            self.stopper = None;
            return Ok(());
        }
        if self.counter.is_none() {
            return Err(Error::StopsNeedWork);
        }
        if check_extension(&self.vm.fd, sys::KVM_CAP_X86_STEP_EXIT)? <= 0 {
            return Err(Error::NoStepExit);
        }
        self.stopper = Some(Stopper {
            alarm,
            how,
            margin,
            alarm_at: None,
            steps: 0,
            drift: 0,
            stats: StopStats::default(),
        });
        Ok(())
    }

    /// What this CPU's stops at exact counts have come to so far: how many, the skid of
    /// the counter's interrupt, the single steps. `None` on a CPU that does not stop.
    #[must_use]
    pub fn stop_stats(&self) -> Option<&StopStats> {
        self.stopper.as_ref().map(|stopper| &stopper.stats)
    }

    /// How far before a count the alarm is set, on a CPU that stops at a chosen W.
    #[must_use]
    pub fn stop_margin(&self) -> Option<u64> {
        self.stopper.as_ref().map(|stopper| stopper.margin)
    }

    /// Sets how far before a count the alarm is set. For experiments: a larger margin
    /// allows for a later interrupt and costs more single steps. Does nothing on a CPU
    /// that does not stop.
    pub fn set_stop_margin(&mut self, margin: u64) {
        if let Some(stopper) = &mut self.stopper {
            stopper.margin = margin;
        }
    }

    /// What the alarm's own counter has counted, on a CPU that stops at a chosen W. It
    /// counts what the counter of W counts.
    ///
    /// How many reads of the counter of W had to be made twice, because the kernel's two
    /// times for it disagreed once: see [`detvm_progress::GuestCounter::rereads`]. Zero on
    /// a CPU that counts nothing.
    #[must_use]
    pub fn counter_rereads(&self) -> u64 {
        self.counter.as_ref().map_or(0, detvm_progress::GuestCounter::rereads)
    }

    /// # Errors
    ///
    /// Fails when the kernel took the counter away.
    pub fn alarm_counted(&self) -> Result<Option<u64>, Error> {
        Ok(match &self.stopper {
            Some(stopper) => Some(stopper.alarm.counted()?),
            None => None,
        })
    }

    /// Switches KVM's single step on or off, when it is not already as wanted.
    fn set_stepping(&mut self, on: bool) -> Result<(), Error> {
        if self.stepping == on {
            return Ok(());
        }
        let mut request = sys::kvm_enable_cap {
            cap: sys::KVM_CAP_X86_STEP_EXIT,
            flags: 0,
            args: [u64::from(on), 0, 0, 0],
            pad: [0; 64],
        };
        // A kernel without the capability answers "invalid argument" to the request.
        ioctl_with(&self.fd, "KVM_ENABLE_CAP(X86_STEP_EXIT)", sys::KVM_ENABLE_CAP, &mut request)
            .map_err(|error| match error {
                Error::Os { source, .. } if source.raw_os_error() == Some(libc::EINVAL) => {
                    Error::NoStepExit
                }
                other => other,
            })?;
        self.stepping = on;
        Ok(())
    }

    /// Lets the guest execute one instruction, and returns W with what that came to.
    ///
    /// The step is the CPU's own "monitor trap": after one instruction the CPU leaves the
    /// guest, and nothing the guest can see is changed to make it do so. (KVM's own single
    /// step sets the trap flag in the guest's flags register, where the guest can read it.)
    /// What counts as one instruction is the CPU's definition. A repeated string
    /// instruction is stepped one round at a time. An instruction that faults is "done"
    /// when the fault has been delivered. An instruction that leaves the guest for a reason
    /// of its own arrives as that exit. And one that KVM finishes in the kernel without
    /// telling anybody, such as `cpuid`, is followed by the next before the step ends.
    ///
    /// [`Vcpu::run`] steps by itself on the way to a count of work. This function is for
    /// experiments and tests that want to see every step.
    ///
    /// # Errors
    ///
    /// [`Error::NoStepExit`] on a host whose KVM cannot do this. Otherwise as for
    /// [`Vcpu::run`].
    pub fn step(&mut self) -> Result<(u64, Stepped<'_>), Error> {
        self.set_stepping(true)?;
        let left = self.enter()?;
        self.read_work()?;
        self.mid_flight = left == Left::Interrupted;
        self.work = self.seen;
        let work = self.work;
        Ok((
            work,
            match left {
                Left::Stepped => Stepped::Instruction,
                Left::Interrupted => Stepped::Nothing,
                Left::Guest(reason) => Stepped::Exit(self.exit_of(reason)?),
            },
        ))
    }

    /// Reads the counter of the guest's work into `seen`, on a CPU that has one.
    fn read_work(&mut self) -> Result<(), Error> {
        if let Some(counter) = &mut self.counter {
            let drift = self.stopper.as_ref().map_or(0, |stopper| stopper.drift);
            self.seen = counter.read()?.wrapping_add(self.work_offset) + drift;
        }
        Ok(())
    }

    /// One `KVM_RUN`, or two: see [`KvmVcpu::second_tries`].
    fn enter(&mut self) -> Result<Left, Error> {
        // From here on the kernel's own answers describe the CPU again.
        self.view = None;
        loop {
            // A guard gave up on this guest. It stays stopped.
            if self.progress.stalled.load(Ordering::Relaxed) {
                return Err(self.stalled());
            }
            self.progress.in_guest.store(true, Ordering::Relaxed);
            // SAFETY: KVM_RUN takes no argument. The kernel writes its answer into the run
            // page, which we mapped for exactly that.
            let ret = unsafe { libc::ioctl(self.fd.as_raw_fd(), sys::KVM_RUN as libc::Ioctl, 0) };
            // Read before anything else can change it.
            let source = io::Error::last_os_error();
            self.progress.in_guest.store(false, Ordering::Relaxed);
            self.progress.runs.fetch_add(1, Ordering::Relaxed);
            if ret < 0 {
                if source.raw_os_error() == Some(libc::EINTR) {
                    if self.progress.stalled.load(Ordering::Relaxed) {
                        return Err(self.stalled());
                    }
                    return Ok(Left::Interrupted);
                }
                return Err(Error::Os { call: "KVM_RUN", source });
            }
            // SAFETY: the run page is at least as long as its header (checked in
            // `Vm::new`), and KVM_RUN has returned, so the kernel is not writing it.
            let reason = unsafe { (*self.run.as_ptr()).exit_reason };
            if reason == sys::KVM_EXIT_INTR {
                return Ok(Left::Interrupted);
            }
            if reason == sys::KVM_EXIT_INTERNAL_ERROR && !self.refused {
                // SAFETY: as above, and `internal` is the member the kernel filled in for
                // this exit reason.
                let suberror = unsafe { (*self.run.as_ptr()).exit.internal.suberror };
                if suberror == sys::KVM_INTERNAL_ERROR_DELIVERY_EV {
                    // KVM changed nothing of the guest. The guest stands before the
                    // instruction, and the next `KVM_RUN` gives it to the CPU again.
                    self.refused = true;
                    continue;
                }
            }
            if self.refused && reason != sys::KVM_EXIT_INTERNAL_ERROR {
                self.second_tries += 1;
            }
            self.refused = false;
            return Ok(match reason {
                sys::KVM_EXIT_X86_STEP => Left::Stepped,
                reason => Left::Guest(reason),
            });
        }
    }

    /// How many times an instruction of the guest's went through at a second try, after KVM
    /// had refused it with `KVM_INTERNAL_ERROR_DELIVERY_EV`.
    ///
    /// KVM refuses to emulate an instruction when the CPU says that the guest left guest
    /// mode in the middle of an interrupt's or exception's delivery. On AMD's side it reads
    /// that from a field of the CPU's report without looking at the field's "valid" bit. A
    /// real CPU clears the whole field. QEMU's emulated one leaves the kind of the last
    /// exception it delivered in it, so there KVM now and then refuses a guest's plain
    /// write to a device's register (seen in milestone M6, the first with such registers).
    /// KVM changes nothing of the guest when it refuses, and the emulator clears the field
    /// as the guest leaves, so one more `KVM_RUN` runs the instruction as if nothing had
    /// been. An instruction that is refused twice with nothing in between is a guest whose
    /// event really cannot be delivered, and that ends the run as before.
    ///
    /// The guest cannot tell: the instruction runs once. It is no exit, moves no clock and
    /// is in no trace. The number is for people.
    #[must_use]
    pub fn second_tries(&self) -> u64 {
        self.second_tries
    }

    /// Starts a guard that ends the run when the guest executes for `limit` of real time
    /// without one exit. The CPU's next [`Vcpu::run`] then fails with [`Error::Stalled`].
    /// Call it on the thread that runs the CPU, and keep what it returns for as long as the
    /// guard should watch.
    ///
    /// The guard never changes what a guest sees. It exists because, until a guest can be
    /// stopped at a chosen instruction (milestone M5), a guest that spins without exits
    /// cannot be given the interrupt it may be waiting for.
    ///
    /// # Errors
    ///
    /// Fails when the host refuses the signal handler or the thread.
    pub fn guard_against_stall(&self, limit: Duration) -> Result<StallGuard, Error> {
        StallGuard::start(Arc::clone(&self.progress), limit)
    }

    /// Opens KVM's own statistics of this CPU: how often the guest was left, and why.
    ///
    /// # Errors
    ///
    /// Fails when this kernel has no such statistics (before Linux 5.14), or refuses.
    pub fn stats(&self) -> Result<VcpuStats, Error> {
        if check_extension(&self.vm.fd, sys::KVM_CAP_BINARY_STATS_FD)? == 0 {
            return Err(Error::Missing("report its statistics (needs Linux 5.14)"));
        }
        let raw = ioctl(&self.fd, "KVM_GET_STATS_FD", sys::KVM_GET_STATS_FD, 0)?;
        // SAFETY: the kernel just returned this descriptor to us, and nothing else owns it.
        VcpuStats::open(unsafe { OwnedFd::from_raw_fd(raw) })
    }

    /// The error for a guest its guard gave up on.
    fn stalled(&self) -> Error {
        Error::Stalled {
            seconds: self.progress.limit_seconds.load(Ordering::Relaxed),
            rip: self.regs().map_or(0, |regs| regs.rip),
        }
    }

    /// Reads the special registers.
    ///
    /// # Errors
    ///
    /// Fails when KVM refuses the call.
    pub fn sregs(&self) -> Result<sys::kvm_sregs, Error> {
        let mut sregs = sys::kvm_sregs::default();
        ioctl_with(&self.fd, "KVM_GET_SREGS", sys::KVM_GET_SREGS, &mut sregs)?;
        Ok(sregs)
    }

    /// The special registers as a state hash and a snapshot hold them: with the one field
    /// left out that the CPU does not define.
    ///
    /// A segment register loaded with the null selector is one the CPU marks **not
    /// usable**. Of such a register only the selector and the mark mean anything. The
    /// CPU's manual calls the rest undefined, and nothing the guest can execute reads it:
    /// outside 64-bit mode every use of the segment faults, and in 64-bit mode its
    /// attributes are not consulted.
    ///
    /// One of those undefined fields does not survive being put back. KVM sets the
    /// "accessed" bit in the type of every segment it is handed (`__vmx_set_segment`, for
    /// the sake of old QEMU versions). In a usable segment the bit is set anyway. In one
    /// that is not usable the CPU had left the type at 0, and after a restore it reads 1.
    /// A Linux guest early in its boot has three such segments, and its first restore
    /// showed the difference in the state hash while the guest did exactly what it had
    /// done before (milestone M7). So the type of a segment that is not usable is read as
    /// 0 here, whatever it is.
    fn defined_sregs(&self) -> Result<sys::kvm_sregs, Error> {
        let mut sregs = self.sregs()?;
        let sys::kvm_sregs { cs, ds, es, fs, gs, ss, tr, ldt, .. } = &mut sregs;
        for segment in [cs, ds, es, fs, gs, ss, tr, ldt] {
            if segment.unusable != 0 {
                segment.type_ = 0;
            }
        }
        Ok(sregs)
    }

    /// The events as a state hash and a snapshot hold them: with nothing in the fields that
    /// describe an exception when there is none.
    ///
    /// KVM reports the number and the error code of the exception it queued last, whether
    /// or not one is waiting or on its way now (`kvm_vcpu_ioctl_x86_get_vcpu_events`). With
    /// neither, the two are leftovers, and nothing uses them. They are leftovers of the
    /// host's doing as much as of the guest's: when a guest's own exception is cut short
    /// by an exit, a page the host had not mapped yet for one, KVM queues that exception
    /// to hand it over again, and its number stays behind.
    ///
    /// A machine that was put back is mapped differently from one that ran straight
    /// there, and so the leftovers differed, with every exit and every other piece of
    /// state the same. That was seen in a virtual machine on the reference box, where KVM
    /// keeps track of written pages by taking the right to write away: the first restore
    /// of a Linux guest was red for these two fields alone (milestone M7). On the box
    /// itself it was not seen in 22,706 restores. So with no exception waiting and none on
    /// its way, the fields that describe one read as zero here.
    fn defined_events(&self) -> Result<sys::kvm_vcpu_events, Error> {
        let mut events = sys::kvm_vcpu_events::default();
        ioctl_with(&self.fd, "KVM_GET_VCPU_EVENTS", sys::KVM_GET_VCPU_EVENTS, &mut events)?;
        if events.exception_injected == 0 && events.exception_pending == 0 {
            events.exception_nr = 0;
            events.exception_has_error_code = 0;
            events.exception_error_code = 0;
            events.exception_has_payload = 0;
            events.exception_payload = 0;
        }
        Ok(events)
    }

    /// Writes the special registers.
    ///
    /// # Errors
    ///
    /// Fails when KVM refuses the values.
    pub fn set_sregs(&self, sregs: &sys::kvm_sregs) -> Result<(), Error> {
        let mut sregs = *sregs;
        ioctl_with(&self.fd, "KVM_SET_SREGS", sys::KVM_SET_SREGS, &mut sregs)
    }

    /// Writes the general registers.
    ///
    /// # Errors
    ///
    /// Fails when KVM refuses the call.
    pub fn set_regs(&self, regs: &Regs) -> Result<(), Error> {
        let mut regs = to_kvm_regs(regs);
        ioctl_with(&self.fd, "KVM_SET_REGS", sys::KVM_SET_REGS, &mut regs)
    }

    /// Points a freshly created CPU at 16-bit code at `entry`.
    ///
    /// A new CPU is in real mode already, as a real one is after reset, and like a real one
    /// it would start executing just below 4 GiB, where a PC keeps its firmware. We have no
    /// firmware, so the code segment is moved to address 0 and the instruction pointer to
    /// `entry`. Every other register keeps its reset value.
    ///
    /// # Errors
    ///
    /// Fails when KVM refuses the registers.
    pub fn start_in_real_mode(&self, entry: u64) -> Result<(), Error> {
        let mut sregs = self.sregs()?;
        sregs.cs.base = 0;
        sregs.cs.selector = 0;
        self.set_sregs(&sregs)?;
        // Bit 1 of the flags register is always set on x86. With every other flag clear,
        // interrupts are off and string instructions move upwards.
        self.set_regs(&Regs { rip: entry, rflags: 0x2, ..Regs::default() })
    }

    /// Tells the CPU what to answer when the guest executes `CPUID`.
    ///
    /// # Errors
    ///
    /// Fails when there are more entries than KVM allows, or when KVM refuses the table.
    pub fn set_cpuid(&self, entries: &[CpuidEntry]) -> Result<(), Error> {
        let mut table = empty_cpuid_table();
        if entries.len() > table.entries.len() {
            return Err(Error::BadRunPage("more CPUID entries than KVM allows"));
        }
        table.header.nent = entries.len() as u32;
        for (slot, entry) in table.entries.iter_mut().zip(entries) {
            *slot = sys::kvm_cpuid_entry2 {
                function: entry.function,
                index: entry.index,
                flags: entry.flags,
                eax: entry.eax,
                ebx: entry.ebx,
                ecx: entry.ecx,
                edx: entry.edx,
                padding: [0; 3],
            };
        }
        ioctl_cpuid(&self.fd, "KVM_SET_CPUID2", sys::KVM_SET_CPUID2, &mut table)
    }

    /// Switches the CPU's local interrupt controller off, the way firmware does on a board
    /// that has none.
    ///
    /// Removing the controller from the `CPUID` table is not enough. A CPU reports the
    /// controller in `CPUID` for as long as it is switched on in this register, whatever the
    /// table says, and KVM does the same. A new CPU has it switched on.
    ///
    /// # Errors
    ///
    /// Fails when KVM refuses the register.
    pub fn switch_off_local_apic(&self) -> Result<(), Error> {
        let mut sregs = self.sregs()?;
        sregs.apic_base &= !APIC_BASE_ENABLE;
        self.set_sregs(&sregs)
    }

    /// Puts a freshly created CPU straight into 64-bit mode, with the tables `state` refers
    /// to already in guest memory, and sets its general registers.
    ///
    /// Registers `state` does not mention keep their reset values.
    ///
    /// # Errors
    ///
    /// Fails when KVM refuses the registers.
    pub fn enter_long_mode(&self, state: &LongMode, regs: &Regs) -> Result<(), Error> {
        let mut sregs = self.sregs()?;
        let data = to_kvm_segment(&state.data);
        sregs.cs = to_kvm_segment(&state.code);
        sregs.ds = data;
        sregs.es = data;
        sregs.fs = data;
        sregs.gs = data;
        sregs.ss = data;
        sregs.tr = to_kvm_segment(&state.task);
        sregs.gdt =
            sys::kvm_dtable { base: state.gdt_base, limit: state.gdt_limit, padding: [0; 3] };
        // No interrupt table. Interrupts are off, and a fault this early should stop the run
        // where it happened and not wander into whatever a table of zeroes points at.
        sregs.idt = sys::kvm_dtable::default();
        sregs.cr0 = state.cr0;
        sregs.cr3 = state.cr3;
        sregs.cr4 = state.cr4;
        sregs.efer = state.efer;
        self.set_sregs(&sregs)?;
        self.set_regs(regs)
    }

    /// Reads the values of model-specific registers, as the host holds them. `None` marks a
    /// register this host's KVM does not have.
    ///
    /// This is the monitor asking, not the guest, so the filter does not apply.
    ///
    /// # Errors
    ///
    /// Fails when KVM refuses the call.
    pub fn msrs(&self, indexes: &[u32]) -> Result<Vec<Option<u64>>, Error> {
        let mut values = Vec::with_capacity(indexes.len());
        // The kernel reads the list in order and stops at the first register it does not
        // know. So ask for what is left, note the one it stopped at, and go on after it.
        while values.len() < indexes.len() {
            let wanted = &indexes[values.len()..];
            let count = wanted.len().min(sys::MSRS_FULL_LEN);
            let mut list = Box::new(sys::kvm_msrs_full::default());
            list.header.nmsrs = count as u32;
            for (entry, index) in list.entries.iter_mut().zip(wanted) {
                entry.index = *index;
            }
            assert_eq!(sys::request_size(sys::KVM_GET_MSRS), size_of::<sys::kvm_msrs>());
            // SAFETY: the kernel reads the header, then reads and writes `nmsrs` entries
            // after it. `nmsrs` is at most the length of the array that follows the header,
            // and the two are laid out back to back, as the build-time checks in `sys`
            // confirm. `list` is a live, exclusive reference for the whole call.
            let read = unsafe {
                libc::ioctl(
                    self.fd.as_raw_fd(),
                    sys::KVM_GET_MSRS as libc::Ioctl,
                    ptr::from_mut(list.as_mut()),
                )
            };
            let read = usize::try_from(read).map_err(|_| os_error("KVM_GET_MSRS"))?.min(count);
            values.extend(list.entries[..read].iter().map(|entry| Some(entry.data)));
            if read < count {
                values.push(None);
            }
        }
        Ok(values)
    }

    /// Reads the floating-point and vector registers, in the layout of the CPU's own `XSAVE`
    /// instruction.
    fn xsave(&self) -> Result<Vec<u32>, Error> {
        let mut area = vec![0u32; self.vm.xsave_len / 4];
        let (call, request) = if self.vm.xsave_len > XSAVE_LEN {
            ("KVM_GET_XSAVE2", sys::KVM_GET_XSAVE2)
        } else {
            ("KVM_GET_XSAVE", sys::KVM_GET_XSAVE)
        };
        // SAFETY: KVM_GET_XSAVE writes 4096 bytes, and KVM_GET_XSAVE2 as many as
        // KVM_CAP_XSAVE2 reported for this VM. `area` is that long in either case (see
        // `Vm::new`), and is a live, exclusive buffer for the whole call.
        let ret =
            unsafe { libc::ioctl(self.fd.as_raw_fd(), request as libc::Ioctl, area.as_mut_ptr()) };
        if ret < 0 { Err(os_error(call)) } else { Ok(area) }
    }

    /// The header of the page shared with the kernel.
    fn run_header(&self) -> &sys::kvm_run {
        // SAFETY: the mapping is at least as long as the header (checked in `Vm::new`) and
        // lives as long as `self`. The kernel writes it only while this thread is inside
        // KVM_RUN, which it is not while this reference exists.
        unsafe { self.run.as_ref() }
    }

    /// A slice of the shared run page.
    fn run_page_bytes(&mut self, offset: usize, len: usize) -> Result<&mut [u8], Error> {
        if offset.checked_add(len).is_none_or(|end| end > self.vm.run_len) {
            return Err(Error::BadRunPage("exit data lies outside the page"));
        }
        // SAFETY: the range lies inside the mapping of `run_len` bytes (checked above). The
        // kernel writes the page only while this thread is inside KVM_RUN, and `&mut self`
        // keeps any second slice from existing.
        Ok(unsafe { slice::from_raw_parts_mut(self.run.as_ptr().cast::<u8>().add(offset), len) })
    }
}

impl KvmVcpu {
    /// Reads what the run page says about an exit the guest caused.
    fn exit_of(&mut self, reason: u32) -> Result<Exit<'_>, Error> {
        let run = self.run.as_ptr();
        Ok(match reason {
            sys::KVM_EXIT_IO => {
                // SAFETY: as above. The exit reason says that `io` is the member the kernel
                // filled in.
                let io = unsafe { (*run).exit.io };
                if !matches!(io.size, 1 | 2 | 4) {
                    return Err(Error::BadRunPage("port access of an impossible width"));
                }
                let len = usize::try_from(io.count)
                    .ok()
                    .and_then(|count| count.checked_mul(usize::from(io.size)))
                    .ok_or(Error::BadRunPage("port access of an impossible length"))?;
                let offset = usize::try_from(io.data_offset)
                    .map_err(|_| Error::BadRunPage("exit data lies outside the page"))?;
                let data = self.run_page_bytes(offset, len)?;
                match io.direction {
                    sys::KVM_EXIT_IO_OUT => Exit::PortOut { port: io.port, size: io.size, data },
                    sys::KVM_EXIT_IO_IN => Exit::PortIn { port: io.port, size: io.size, data },
                    _ => return Err(Error::BadRunPage("port access with no direction")),
                }
            }
            sys::KVM_EXIT_MMIO => {
                // SAFETY: as above, with `mmio` the member the kernel filled in. `&mut self`
                // makes this the only reference into the page.
                let mmio = unsafe { &mut (*run).exit.mmio };
                let len = usize::try_from(mmio.len)
                    .ok()
                    .filter(|len| *len <= mmio.data.len())
                    .ok_or(Error::BadRunPage("memory access wider than 8 bytes"))?;
                if mmio.is_write == 0 {
                    Exit::MmioRead { addr: mmio.phys_addr, data: &mut mmio.data[..len] }
                } else {
                    Exit::MmioWrite { addr: mmio.phys_addr, data: &mmio.data[..len] }
                }
            }
            sys::KVM_EXIT_X86_RDMSR | sys::KVM_EXIT_X86_WRMSR => {
                // SAFETY: as above, with `msr` the member the kernel filled in. `&mut self`
                // makes this the only reference into the page.
                let access = unsafe { &mut (*run).exit.msr };
                let (index, value) = (access.index, access.data);
                // The kernel reads these two fields back when the CPU runs again.
                let reply = MsrReply::new(&mut access.data, &mut access.error);
                if reason == sys::KVM_EXIT_X86_RDMSR {
                    Exit::MsrRead { index, reply }
                } else {
                    Exit::MsrWrite { index, value, reply }
                }
            }
            sys::KVM_EXIT_X86_RDTSC => {
                // SAFETY: as above, with `rdtsc` the member the kernel filled in. `&mut self`
                // makes this the only reference into the page.
                let read = unsafe { &mut (*run).exit.rdtsc };
                // The kernel reads `tsc` back when the CPU runs again.
                Exit::Tsc { rdtscp: read.rdtscp != 0, value: &mut read.tsc }
            }
            sys::KVM_EXIT_HLT => Exit::Hlt,
            sys::KVM_EXIT_IRQ_WINDOW_OPEN => Exit::InterruptWindow,
            sys::KVM_EXIT_SHUTDOWN => Exit::Shutdown,
            sys::KVM_EXIT_FAIL_ENTRY => {
                // SAFETY: as above, with `fail_entry` the member the kernel filled in.
                let fail = unsafe { (*run).exit.fail_entry };
                Exit::FailEntry { hardware_reason: fail.hardware_entry_failure_reason }
            }
            sys::KVM_EXIT_INTERNAL_ERROR => {
                // SAFETY: as above, with `internal` the member the kernel filled in.
                let internal = unsafe { (*run).exit.internal };
                Exit::InternalError { suberror: internal.suberror }
            }
            reason => Exit::Unhandled { reason },
        })
    }
}

/// How often the kernel is asked to finish an instruction of a guest that is being thrown
/// away, before the monitor gives up. One instruction can take this many rounds only if it
/// is a string instruction over more ports than a guest has memory for.
const DISCARD_ROUNDS: u32 = 1 << 20;

impl KvmVcpu {
    /// One `KVM_RUN` that does not enter the guest: the kernel finishes what the guest's
    /// last exit left half done, and comes straight back. Returns the reason of the exit
    /// that finishing it caused, when it caused one.
    fn finish_instruction(&mut self) -> Result<Option<u32>, Error> {
        // SAFETY: the run page is at least as long as its header, and `&mut self` makes
        // this the only reference into it. The kernel reads this byte at the start of
        // `KVM_RUN`.
        unsafe { self.run.as_mut() }.immediate_exit = 1;
        // SAFETY: KVM_RUN takes no argument. The kernel writes its answer into the run
        // page, which we mapped for exactly that.
        let ret = unsafe { libc::ioctl(self.fd.as_raw_fd(), sys::KVM_RUN as libc::Ioctl, 0) };
        // Read before anything else can change it.
        let source = io::Error::last_os_error();
        // SAFETY: as above.
        unsafe { self.run.as_mut() }.immediate_exit = 0;
        if ret < 0 {
            return if source.raw_os_error() == Some(libc::EINTR) {
                Ok(None)
            } else {
                Err(Error::Os { call: "KVM_RUN, to finish an instruction", source })
            };
        }
        Ok(match self.run_header().exit_reason {
            sys::KVM_EXIT_INTR => None,
            reason => Some(reason),
        })
    }

    /// The general registers as the kernel holds them at this moment. Away from a clean
    /// point these are what [`Vcpu::regs`] gives. At one, the kernel has finished the
    /// guest's last instruction, and that one goes on answering as the exit left them.
    ///
    /// # Errors
    ///
    /// Fails when KVM refuses the call.
    pub fn regs_now(&self) -> Result<Regs, Error> {
        let mut regs = sys::kvm_regs::default();
        ioctl_with(&self.fd, "KVM_GET_REGS", sys::KVM_GET_REGS, &mut regs)?;
        Ok(from_kvm_regs(&regs))
    }

    /// Brings the CPU to a **clean point**: a place between two instructions, with nothing
    /// half done inside the kernel. Returns whether it is at one now.
    ///
    /// After most exits it is not. A port access, a read of the time-stamp counter or an
    /// access to a device's register leaves the guest *before* the instruction is over: the
    /// monitor's answer sits in the page shared with the kernel, and the kernel takes it
    /// from there, and moves the guest past the instruction, at the start of the next
    /// `KVM_RUN`. None of that is in the registers the kernel shows. So before a state is
    /// read, the kernel is asked to do that part alone: one `KVM_RUN` with the flag that
    /// says "do not enter the guest".
    ///
    /// The guest cannot tell, and a run that settles here is the run that does not: the
    /// same thing happens a moment earlier, no instruction is executed, and W does not
    /// move. Two things keep it so. What the run loop asks of the CPU between two runs,
    /// [`Vcpu::ready_for_interrupt`], [`Vcpu::interrupts_enabled`] and [`Vcpu::regs`], goes
    /// on being answered as the guest's last exit left it, although the kernel's own
    /// answer is newer now. The third was found by a run: an interrupt handed over at a
    /// burst boundary is a line in the trace with the guest's instruction pointer, and in
    /// one run of six under a database's workload such a line came right after a snapshot,
    /// three bytes further on than in the run without snapshots (milestone M7). And an instruction that goes on to *another* exit when it is finished, as
    /// a string of port writes too long for one exit does, is not swallowed: that exit
    /// waits, the next [`Vcpu::run`] returns it, and until then this answers `false`. Take
    /// one more exit and ask again.
    ///
    /// # Errors
    ///
    /// [`Error::Unsettled`] when the host took the guest out of the middle of its work, by
    /// a signal, and it has not been back to a point of its own. Otherwise fails when the
    /// kernel refuses the call.
    pub fn settle(&mut self) -> Result<bool, Error> {
        if self.waiting.is_some() {
            return Ok(false);
        }
        if self.view.is_some() {
            return Ok(true);
        }
        if self.mid_flight {
            return Err(Error::Unsettled(
                "the host interrupted the guest, and the guest has not been back to an \
                 exit or a stop of its own",
            ));
        }
        let view = View {
            ready: self.ready_for_interrupt(),
            interrupts_on: self.interrupts_enabled(),
            regs: self.regs_now()?,
        };
        match self.finish_instruction()? {
            None => {
                self.view = Some(view);
                Ok(true)
            }
            Some(reason) => {
                self.waiting = Some(reason);
                Ok(false)
            }
        }
    }

    /// The CPU's whole state, for a snapshot. The CPU must stand at a clean point:
    /// [`KvmVcpu::settle`] has answered `true` and the guest has not run since.
    ///
    /// The calls are made in the order Firecracker makes them, which its authors found by
    /// reading what each one does on the kernel's side: whether the CPU runs first, the
    /// events it has been handed last.
    ///
    /// # Errors
    ///
    /// [`Error::Unsettled`] away from a clean point. Otherwise fails when KVM refuses a
    /// call.
    pub fn save(&self) -> Result<CpuState, Error> {
        let Some(view) = self.view else {
            return Err(Error::Unsettled("the CPU is not at a clean point: settle it first"));
        };
        let mut mp_state = sys::kvm_mp_state::default();
        ioctl_with(&self.fd, "KVM_GET_MP_STATE", sys::KVM_GET_MP_STATE, &mut mp_state)?;
        let mut regs = sys::kvm_regs::default();
        ioctl_with(&self.fd, "KVM_GET_REGS", sys::KVM_GET_REGS, &mut regs)?;
        let sregs = self.defined_sregs()?;
        let xsave = self.xsave()?;
        let mut xcrs = sys::kvm_xcrs::default();
        ioctl_with(&self.fd, "KVM_GET_XCRS", sys::KVM_GET_XCRS, &mut xcrs)?;
        let mut debug = sys::kvm_debugregs::default();
        ioctl_with(&self.fd, "KVM_GET_DEBUGREGS", sys::KVM_GET_DEBUGREGS, &mut debug)?;
        let indexes: Vec<u32> = msr::IN_KERNEL.iter().map(|register| register.index).collect();
        let msrs = indexes
            .iter()
            .zip(self.msrs(&indexes)?)
            .filter_map(|(index, value)| value.map(|value| (*index, value)))
            .collect();
        let events = self.defined_events()?;
        Ok(CpuState {
            mp_state,
            regs,
            sregs,
            xsave,
            xcrs,
            debug,
            msrs,
            events,
            work: self.work,
            view,
        })
    }

    /// Puts a saved state back: this CPU becomes the CPU the state was read from, at the
    /// clean point it stood at, with W where it was. Whatever the CPU was in the middle of
    /// is given up.
    ///
    /// The state may come from this CPU or from another of the same kind. The calls are
    /// made in Firecracker's order: whether the CPU runs, the general registers, the
    /// segment and control registers, the vector state and the register that says which
    /// parts of it are in use, the debug registers, the model-specific registers, and last
    /// the events the CPU has been handed.
    ///
    /// **W goes on from the saved count.** The hardware counter cannot be set to a value,
    /// so from here on W is the counter and a correction. The alarm that stops the guest
    /// at a count is set from W each time, and needs none.
    ///
    /// # Errors
    ///
    /// Fails when KVM refuses a call, or when the instruction this CPU was in the middle
    /// of does not come to an end.
    pub fn restore(&mut self, state: &CpuState) -> Result<(), Error> {
        // What this CPU was in the middle of must not be finished later, on top of the
        // state that is put back: the kernel would move the restored guest past an
        // instruction it never executed.
        let mut rounds = 0;
        while self.finish_instruction()?.is_some() {
            rounds += 1;
            if rounds == DISCARD_ROUNDS {
                return Err(Error::Unsettled(
                    "the instruction the CPU was in the middle of does not come to an end",
                ));
            }
        }

        let mut mp_state = state.mp_state;
        ioctl_with(&self.fd, "KVM_SET_MP_STATE", sys::KVM_SET_MP_STATE, &mut mp_state)?;
        let mut regs = state.regs;
        ioctl_with(&self.fd, "KVM_SET_REGS", sys::KVM_SET_REGS, &mut regs)?;
        self.set_sregs(&state.sregs)?;
        let mut xsave = state.xsave.clone();
        if xsave.len() * 4 != self.vm.xsave_len {
            return Err(Error::Unsettled("the state is of a CPU with another vector state"));
        }
        // SAFETY: KVM_SET_XSAVE reads as many bytes as KVM_CAP_XSAVE2 reported for this VM,
        // or 4096 on a kernel without it. `xsave` is that long (checked above, against the
        // size `Vm::new` asked for), and lives for the whole call.
        let ret = unsafe {
            libc::ioctl(self.fd.as_raw_fd(), sys::KVM_SET_XSAVE as libc::Ioctl, xsave.as_mut_ptr())
        };
        if ret < 0 {
            return Err(os_error("KVM_SET_XSAVE"));
        }
        let mut xcrs = state.xcrs;
        ioctl_with(&self.fd, "KVM_SET_XCRS", sys::KVM_SET_XCRS, &mut xcrs)?;
        let mut debug = state.debug;
        ioctl_with(&self.fd, "KVM_SET_DEBUGREGS", sys::KVM_SET_DEBUGREGS, &mut debug)?;
        self.set_msrs(&state.msrs)?;
        let mut events = state.events;
        ioctl_with(&self.fd, "KVM_SET_VCPU_EVENTS", sys::KVM_SET_VCPU_EVENTS, &mut events)?;

        // This crate's own side of the CPU.
        if let Some(stopper) = &mut self.stopper {
            stopper.alarm.clear()?;
            stopper.alarm_at = None;
            stopper.steps = 0;
            stopper.drift = 0;
        }
        if let Some(counter) = &mut self.counter {
            self.work_offset = state.work.wrapping_sub(counter.read()?);
        }
        self.work = state.work;
        self.seen = state.work;
        self.mid_flight = false;
        self.refused = false;
        self.waiting = None;
        self.view = Some(state.view);
        self.request_interrupt_window(false);
        Ok(())
    }

    /// Writes model-specific registers, as the host holds them for the guest.
    fn set_msrs(&self, registers: &[(u32, u64)]) -> Result<(), Error> {
        for chunk in registers.chunks(sys::MSRS_FULL_LEN) {
            let mut list = Box::new(sys::kvm_msrs_full::default());
            list.header.nmsrs = chunk.len() as u32;
            for (entry, (index, value)) in list.entries.iter_mut().zip(chunk) {
                entry.index = *index;
                entry.data = *value;
            }
            assert_eq!(sys::request_size(sys::KVM_SET_MSRS), size_of::<sys::kvm_msrs>());
            // SAFETY: the kernel reads the header and the `nmsrs` entries after it. `nmsrs`
            // is at most the length of the array that follows the header, and the two are
            // laid out back to back, as the build-time checks in `sys` confirm. `list` is
            // a live reference for the whole call.
            let written = unsafe {
                libc::ioctl(
                    self.fd.as_raw_fd(),
                    sys::KVM_SET_MSRS as libc::Ioctl,
                    ptr::from_mut(list.as_mut()),
                )
            };
            // The kernel answers how many it wrote, and stops at the first it refuses.
            if usize::try_from(written).map_err(|_| os_error("KVM_SET_MSRS"))? != chunk.len() {
                return Err(Error::Unsettled("the host refused one of the saved registers"));
            }
        }
        Ok(())
    }
}

impl Vcpu for KvmVcpu {
    type Error = Error;

    fn run(&mut self, stop_at: Option<u64>) -> Result<(u64, Exit<'_>), Error> {
        // An exit that is already there: see `settle`. The guest has executed nothing
        // since its last exit, so W is where it was.
        if let Some(reason) = self.waiting.take() {
            self.view = None;
            let work = self.work;
            return Ok((work, self.exit_of(reason)?));
        }
        let stop_at = stop_at.filter(|_| self.stopper.is_some());
        let reason = loop {
            // Where the guest stands decides how it runs next: freely with the alarm set,
            // or one instruction at a time, or not at all because it is there.
            match (stop_at, &mut self.stopper) {
                (Some(target), Some(stopper)) => {
                    match approach(self.seen, target, stopper.margin) {
                        // The count alone does not say where a guest stands that the host
                        // interrupted: an instruction of many rounds may be half done. Only
                        // a guest that got here by its own exit or by a single step stands
                        // at the count. Anything else came too far.
                        Approach::There if self.mid_flight => {
                            return Err(Error::Missed { target, at: self.seen });
                        }
                        Approach::There => {
                            stopper.stats.stops += 1;
                            stopper.stats.steps.note(stopper.steps);
                            stopper.steps = 0;
                            self.work = target;
                            return Ok((target, Exit::WorkReached));
                        }
                        Approach::Passed { .. } => {
                            return Err(Error::Missed { target, at: self.seen });
                        }
                        // The planted leak: wherever the guest stands inside the margin
                        // is called the count. From here on this CPU's W is ahead of the
                        // truth by what was left to go, which is a different amount in
                        // every run.
                        Approach::Step if stopper.how == Stops::AtAlarm => {
                            stopper.drift += target - self.seen;
                            self.seen = target;
                            // The leak's claim: this is the count, and the guest stands
                            // on an instruction.
                            self.mid_flight = false;
                            continue;
                        }
                        Approach::Step => {
                            stopper.alarm.clear()?;
                            stopper.alarm_at = None;
                            self.set_stepping(true)?;
                        }
                        Approach::Run { alarm_after } => {
                            stopper.alarm.set(alarm_after)?;
                            stopper.alarm_at = Some(self.seen + alarm_after);
                            self.set_stepping(false)?;
                        }
                    }
                }
                (_, stopper) => {
                    if let Some(stopper) = stopper {
                        stopper.alarm.clear()?;
                        stopper.alarm_at = None;
                    }
                    self.set_stepping(false)?;
                }
            }

            let before = self.seen;
            let left = self.enter()?;
            // The counter is read after every return from the guest, whatever the reason.
            // A stop needs to know where the guest stands, and the next free run sets its
            // alarm from this number. What the monitor is told is another matter: `work`
            // moves only at an exit of the guest's, and at a count that was asked for.
            self.read_work()?;
            self.mid_flight = left == Left::Interrupted;
            match left {
                // An exit of the guest's own, at or past the count it was to be stopped
                // at: the stop should have come first. The counter's interrupt was late
                // by more than the margin, and the guest got to an instruction that
                // leaves by itself before the interrupt landed. What was due at the count
                // would now go in after that instruction, in this run and not in another.
                Left::Guest(_) if stop_at.is_some_and(|target| self.seen >= target) => {
                    let target = stop_at.unwrap_or(self.seen);
                    return Err(Error::Missed { target, at: self.seen });
                }
                Left::Guest(reason) => break reason,
                Left::Stepped => {
                    if let Some(stopper) = &mut self.stopper {
                        stopper.steps += 1;
                        let added = self.seen.saturating_sub(before);
                        stopper.stats.largest_step = stopper.stats.largest_step.max(added);
                    }
                }
                Left::Interrupted => {
                    // The alarm, if the guest has got as far as it was set for. Any other
                    // signal otherwise.
                    if let Some(stopper) = &mut self.stopper
                        && let Some(alarm_at) = stopper.alarm_at.take()
                    {
                        match self.seen.checked_sub(alarm_at) {
                            Some(skid) => stopper.stats.skid.note(skid),
                            None => stopper.stats.early += 1,
                        }
                    }
                    // With no count to stop at, the caller hears of the interruption, as
                    // it always has. With one, the run goes on from where the guest is.
                    if stop_at.is_none() {
                        return Ok((self.work, Exit::Interrupted));
                    }
                }
            }
        };
        // The guest caused this exit, at a point its own instructions chose.
        self.work = self.seen;
        let work = self.work;
        Ok((work, self.exit_of(reason)?))
    }

    fn work(&self) -> u64 {
        self.work
    }

    fn stops_at_work(&self) -> bool {
        self.stopper.is_some()
    }

    fn regs(&self) -> Result<Regs, Error> {
        match self.view {
            Some(view) => Ok(view.regs),
            None => self.regs_now(),
        }
    }

    fn state(&self) -> Result<Vec<StatePart>, Error> {
        // The guest's memory, as one hash that only the pages changed since the last look
        // are read for.
        let memory = StateBytes::new()
            .name("pages")
            .u64(self.vm.memory.pages() as u64)
            .name("hash of every page")
            .raw(&self.vm.memory.hash()?)
            .part("memory");
        let sregs = self.defined_sregs()?;
        let mut special = StateBytes::new();
        for (name, segment) in [
            ("cs", &sregs.cs),
            ("ds", &sregs.ds),
            ("es", &sregs.es),
            ("fs", &sregs.fs),
            ("gs", &sregs.gs),
            ("ss", &sregs.ss),
            ("tr", &sregs.tr),
            ("ldt", &sregs.ldt),
        ] {
            special = special
                .name(name)
                .u64(segment.base)
                .u64(u64::from(segment.limit))
                .u64(u64::from(segment.selector))
                .u8(segment.type_)
                .u8(segment.present)
                .u8(segment.dpl)
                .u8(segment.db)
                .u8(segment.s)
                .u8(segment.l)
                .u8(segment.g)
                .u8(segment.avl)
                .u8(segment.unusable);
        }
        for (name, table) in [("gdt", &sregs.gdt), ("idt", &sregs.idt)] {
            special = special.name(name).u64(table.base).u64(u64::from(table.limit));
        }
        for (name, value) in [
            ("cr0", sregs.cr0),
            ("cr2", sregs.cr2),
            ("cr3", sregs.cr3),
            ("cr4", sregs.cr4),
            ("cr8", sregs.cr8),
            ("efer", sregs.efer),
            ("apic base", sregs.apic_base),
        ] {
            special = special.name(name).u64(value);
        }
        special = special.name("interrupts waiting in the CPU");
        for word in sregs.interrupt_bitmap {
            special = special.u64(word);
        }

        let mut debug = sys::kvm_debugregs::default();
        ioctl_with(&self.fd, "KVM_GET_DEBUGREGS", sys::KVM_GET_DEBUGREGS, &mut debug)?;
        let mut debug_bytes = StateBytes::new();
        let names = ["dr0", "dr1", "dr2", "dr3", "dr6", "dr7", "flags"];
        let values = debug.db.into_iter().chain([debug.dr6, debug.dr7, debug.flags]);
        for (name, value) in names.into_iter().zip(values) {
            debug_bytes = debug_bytes.name(name).u64(value);
        }

        // The vector state, and the control register that says which parts of it are in use.
        let mut xcrs = sys::kvm_xcrs::default();
        ioctl_with(&self.fd, "KVM_GET_XCRS", sys::KVM_GET_XCRS, &mut xcrs)?;
        let mut vector = StateBytes::new();
        for xcr in xcrs.xcrs.iter().take(xcrs.nr_xcrs as usize) {
            vector = vector.name(format!("xcr{}", xcr.xcr)).u64(u64::from(xcr.xcr)).u64(xcr.value);
        }
        // The XSAVE area, as the manual lays it out: 512 bytes for the x87 and SSE
        // registers, a header of 64 bytes, then the larger registers. The header's first
        // word says which groups of registers the CPU considers in use.
        let area: Vec<u8> = self.xsave()?.into_iter().flat_map(u32::to_le_bytes).collect();
        let vector = vector
            .name("size of the XSAVE area")
            .u64(area.len() as u64)
            .name("x87 and SSE registers")
            .raw(&area[..XSAVE_HEADER])
            .name("XSTATE_BV, the groups of registers in use")
            .raw(&area[XSAVE_HEADER..XSAVE_HEADER + 8])
            .name("the rest of the XSAVE header")
            .raw(&area[XSAVE_HEADER + 8..XSAVE_EXTENDED])
            .name("AVX registers and beyond")
            .raw(&area[XSAVE_EXTENDED..]);

        let indexes: Vec<u32> = msr::IN_KERNEL.iter().map(|register| register.index).collect();
        let mut registers = StateBytes::new();
        for (register, value) in msr::IN_KERNEL.iter().zip(self.msrs(&indexes)?) {
            registers = registers.name(register.name).option(value);
        }

        let events = self.defined_events()?;
        let mut pending = StateBytes::new();
        for (name, byte) in [
            ("exception injected", events.exception_injected),
            ("exception number", events.exception_nr),
            ("exception has an error code", events.exception_has_error_code),
            ("exception pending", events.exception_pending),
            ("interrupt injected", events.interrupt_injected),
            ("interrupt number", events.interrupt_nr),
            ("interrupt is a software one", events.interrupt_soft),
            ("interrupts held off for one instruction", events.interrupt_shadow),
            ("nmi injected", events.nmi_injected),
            ("nmi pending", events.nmi_pending),
            ("nmi masked", events.nmi_masked),
            ("smm", events.smi_smm),
            ("smi pending", events.smi_pending),
            ("smm inside nmi", events.smi_smm_inside_nmi),
            ("smi latched init", events.smi_latched_init),
            ("triple fault pending", events.triple_fault_pending),
            ("exception has a payload", events.exception_has_payload),
        ] {
            pending = pending.name(name).u8(byte);
        }
        let pending = pending
            .name("exception error code")
            .u64(u64::from(events.exception_error_code))
            .name("start-up vector")
            .u64(u64::from(events.sipi_vector))
            .name("exception payload")
            .u64(events.exception_payload);

        Ok(vec![
            // The state is the CPU as it is, at a clean point too.
            self.regs_now()?.to_part(),
            special.part("segment and control registers"),
            debug_bytes.part("debug registers"),
            vector.part("floating-point and vector registers"),
            registers.part("model-specific registers"),
            pending.part("pending events"),
            memory,
        ])
    }

    fn ready_for_interrupt(&self) -> bool {
        if let Some(view) = self.view {
            return view.ready;
        }
        // KVM's flag describes the CPU at the last exit. One thing can change after that
        // without the CPU running: our own answer to an access to a model-specific register.
        // A fault is turned into an exception by the next KVM_RUN. KVM injects the exception,
        // keeps the interrupt for "later", and forgets it at the next exit. So an interrupt
        // must not be handed over in the same step as a fault.
        let run = self.run_header();
        let answering_msr =
            matches!(run.exit_reason, sys::KVM_EXIT_X86_RDMSR | sys::KVM_EXIT_X86_WRMSR);
        // SAFETY: `exit_reason` says that `msr` is the member in use, and every bit pattern
        // is a valid `u8`.
        let fault_waiting = answering_msr && unsafe { run.exit.msr.error } != 0;
        run.ready_for_interrupt_injection != 0 && !fault_waiting
    }

    fn interrupts_enabled(&self) -> bool {
        match self.view {
            Some(view) => view.interrupts_on,
            None => self.run_header().if_flag != 0,
        }
    }

    fn inject_interrupt(&mut self, vector: u8) -> Result<(), Error> {
        // With no interrupt controller in the kernel, KVM keeps a single slot for an injected
        // interrupt and a second injection would overwrite the first. The run loop injects
        // only when `ready_for_interrupt` says the slot is free.
        let mut interrupt = sys::kvm_interrupt { irq: u32::from(vector) };
        ioctl_with(&self.fd, "KVM_INTERRUPT", sys::KVM_INTERRUPT, &mut interrupt)
    }

    fn request_interrupt_window(&mut self, wanted: bool) {
        // SAFETY: as in `run_header`, and `&mut self` makes this the only reference into the
        // page. The kernel reads this byte at the start of the next KVM_RUN.
        unsafe { self.run.as_mut() }.request_interrupt_window = u8::from(wanted);
    }
}

impl Drop for KvmVcpu {
    fn drop(&mut self) {
        // SAFETY: this is the mapping `Vm::into_vcpu` created, and the references handed out
        // by `run` cannot outlive `self`.
        unsafe { libc::munmap(self.run.as_ptr().cast(), self.vm.run_len) };
    }
}

fn to_kvm_segment(segment: &Segment) -> sys::kvm_segment {
    sys::kvm_segment {
        base: segment.base,
        limit: segment.limit,
        selector: segment.selector,
        type_: segment.kind,
        present: u8::from(segment.present),
        dpl: segment.dpl,
        db: u8::from(segment.db),
        s: u8::from(segment.s),
        l: u8::from(segment.l),
        g: u8::from(segment.g),
        avl: 0,
        unusable: u8::from(!segment.present),
        padding: 0,
    }
}

fn to_kvm_regs(regs: &Regs) -> sys::kvm_regs {
    sys::kvm_regs {
        rax: regs.rax,
        rbx: regs.rbx,
        rcx: regs.rcx,
        rdx: regs.rdx,
        rsi: regs.rsi,
        rdi: regs.rdi,
        rsp: regs.rsp,
        rbp: regs.rbp,
        r8: regs.r8,
        r9: regs.r9,
        r10: regs.r10,
        r11: regs.r11,
        r12: regs.r12,
        r13: regs.r13,
        r14: regs.r14,
        r15: regs.r15,
        rip: regs.rip,
        rflags: regs.rflags,
    }
}

fn from_kvm_regs(regs: &sys::kvm_regs) -> Regs {
    Regs {
        rax: regs.rax,
        rbx: regs.rbx,
        rcx: regs.rcx,
        rdx: regs.rdx,
        rsi: regs.rsi,
        rdi: regs.rdi,
        rsp: regs.rsp,
        rbp: regs.rbp,
        r8: regs.r8,
        r9: regs.r9,
        r10: regs.r10,
        r11: regs.r11,
        r12: regs.r12,
        r13: regs.r13,
        r14: regs.r14,
        r15: regs.r15,
        rip: regs.rip,
        rflags: regs.rflags,
    }
}

/// The CPUs this thread may run on now, lowest first.
fn allowed_cpus() -> Result<Vec<usize>, Error> {
    // SAFETY: an all-zero CPU set is a valid, empty one.
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    // SAFETY: the kernel writes at most `size_of::<cpu_set_t>()` bytes into `set`, which is
    // a live, exclusive reference of that size. A thread id of 0 means this thread.
    let ret = unsafe { libc::sched_getaffinity(0, size_of::<libc::cpu_set_t>(), &mut set) };
    if ret != 0 {
        return Err(os_error("sched_getaffinity"));
    }
    Ok((0..libc::CPU_SETSIZE as usize)
        // SAFETY: CPU_ISSET reads one bit of `set`, and checks the index against its size.
        .filter(|cpu| unsafe { libc::CPU_ISSET(*cpu, &set) })
        .collect())
}

/// Reads a list of CPU numbers from a kernel file, in the form `0-3,8,10-11`. `None` when
/// the file is missing or is not such a list.
fn cpu_list(path: &str) -> Option<Vec<usize>> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut cpus = Vec::new();
    for part in text.trim().split(',').filter(|part| !part.is_empty()) {
        let (first, last) = part.split_once('-').unwrap_or((part, part));
        cpus.extend(first.parse::<usize>().ok()?..=last.parse::<usize>().ok()?);
    }
    Some(cpus)
}

/// The CPUs to run guests on: one per physical core, fast cores only when the machine has
/// two kinds, limited to the CPUs this process may use. Lowest first.
///
/// A twin check runs its copies on different entries of this list.
///
/// On a CPU with two kinds of core, the fast ones are listed by the kernel in
/// `/sys/devices/cpu_core/cpus`. If the process has been confined to small cores only, those
/// are returned: the caller asked for them.
///
/// # Errors
///
/// Fails when the kernel will not say where this thread may run.
pub fn cores_for_guests() -> Result<Vec<usize>, Error> {
    let allowed = allowed_cpus()?;
    let fast = cpu_list("/sys/devices/cpu_core/cpus");
    let candidates: Vec<usize> = match &fast {
        Some(fast) if allowed.iter().any(|cpu| fast.contains(cpu)) => {
            allowed.iter().copied().filter(|cpu| fast.contains(cpu)).collect()
        }
        _ => allowed,
    };

    // Two threads of one core share everything that matters here. Keep the first of each.
    let mut cores: Vec<usize> = Vec::new();
    let mut taken: Vec<usize> = Vec::new();
    for cpu in candidates {
        if taken.contains(&cpu) {
            continue;
        }
        let siblings =
            cpu_list(&format!("/sys/devices/system/cpu/cpu{cpu}/topology/thread_siblings_list"))
                .unwrap_or_else(|| vec![cpu]);
        taken.extend(siblings);
        cores.push(cpu);
    }
    Ok(cores)
}

/// Whether `cpu` is one of the small cores of a CPU with two kinds. `false` on any other
/// machine.
#[must_use]
pub fn is_small_core(cpu: usize) -> bool {
    cpu_list("/sys/devices/cpu_core/cpus").is_some_and(|fast| !fast.contains(&cpu))
}

/// Keeps this thread on one CPU from now on.
///
/// A guest that moves between cores sees nothing of it once the CPU is fixed, but the host
/// does: the thread's data has to follow it from cache to cache, and the two kinds of core
/// run at different speeds. Pinning takes that noise out, and makes "the second run was on
/// another core" something a test can state.
///
/// # Errors
///
/// Fails when `cpu` does not exist or this process may not use it.
pub fn pin_to_cpu(cpu: usize) -> Result<(), Error> {
    if cpu >= libc::CPU_SETSIZE as usize {
        return Err(Error::Os {
            call: "sched_setaffinity",
            source: io::Error::from_raw_os_error(libc::EINVAL),
        });
    }
    // SAFETY: an all-zero CPU set is a valid, empty one.
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    // SAFETY: CPU_SET writes one bit of `set`, and `cpu` is below the set's size (checked
    // above).
    unsafe { libc::CPU_SET(cpu, &mut set) };
    // SAFETY: the kernel reads `size_of::<cpu_set_t>()` bytes from `set`, which is a live
    // reference of that size. A thread id of 0 means this thread.
    let ret = unsafe { libc::sched_setaffinity(0, size_of::<libc::cpu_set_t>(), &set) };
    if ret != 0 { Err(os_error("sched_setaffinity")) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowed_registers_are_grouped_into_bitmaps() {
        let allowed: Vec<u32> = msr::IN_KERNEL.iter().map(|register| register.index).collect();
        let groups = filter_groups(&allowed);

        // Two groups: the low numbers, and the ones at 0xc000_0000.
        assert_eq!(groups.iter().map(|(base, _)| *base).collect::<Vec<_>>(), [0x174, 0xc000_0080]);
        for (base, bitmap) in &groups {
            assert!(bitmap.len().is_multiple_of(8));
            // Exactly the allowed registers of this group have their bit set.
            let set: Vec<u32> = (0..bitmap.len() as u32 * 8)
                .filter(|bit| bitmap[(bit / 8) as usize] >> (bit % 8) & 1 == 1)
                .map(|bit| base + bit)
                .collect();
            let expected: Vec<u32> = allowed
                .iter()
                .copied()
                .filter(|index| index.wrapping_sub(*base) < FILTER_RANGE_SPAN)
                .collect();
            assert_eq!(set, expected);
        }
        assert_eq!(filter_groups(&[]), Vec::new());
        assert_eq!(filter_groups(&[5, 5, 4]), [(4, vec![0b11, 0, 0, 0, 0, 0, 0, 0])]);
    }

    #[test]
    fn this_thread_may_run_somewhere() {
        let allowed = allowed_cpus().expect("the kernel answers");
        assert!(!allowed.is_empty());
        let cores = cores_for_guests().expect("the kernel answers");
        assert!(!cores.is_empty());
        assert!(cores.iter().all(|cpu| allowed.contains(cpu)));
        assert!(cores.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn pinning_leaves_one_cpu_and_a_missing_cpu_is_refused() {
        // A thread of its own, so that the test runner's thread keeps its CPUs.
        std::thread::spawn(|| {
            let cpu = *cores_for_guests().expect("the kernel answers").last().expect("a core");
            pin_to_cpu(cpu).expect("pinning to an allowed CPU works");
            assert_eq!(allowed_cpus().expect("the kernel answers"), [cpu]);
            assert!(pin_to_cpu(libc::CPU_SETSIZE as usize).is_err());
        })
        .join()
        .expect("the thread ran");
    }
}
