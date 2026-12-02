//! The three KVM objects (system, VM, vCPU), guest memory, and the loader for flat guests.

use std::fmt;
use std::fs::OpenOptions;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::ptr::{self, NonNull};
use std::slice;

use detvm_boot::cpuid::CpuidEntry;
use detvm_boot::linux::BootError;
use detvm_boot::long_mode::{LongMode, Segment};
use detvm_boot::{GuestMemory, OutOfRange};
use detvm_core::{Exit, Regs, Vcpu};

use crate::sys;

/// The bit of the APIC base register that switches the local interrupt controller on.
const APIC_BASE_ENABLE: u64 = 1 << 11;

/// Guest memory is handed to KVM in whole pages.
const PAGE_LEN: usize = 4096;

/// Three pages of guest address space that Intel CPUs need set aside for KVM's own use. They
/// must lie below 4 GiB and must not overlap guest memory. This is the address Firecracker
/// uses. A modern CPU runs real-mode code without touching them, and on AMD the call does
/// nothing, but the KVM documentation asks for it on every Intel host.
const TSS_ADDR: libc::c_ulong = 0xFFFB_D000;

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
    /// The kernel to boot could not be loaded into guest memory.
    Boot(BootError),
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
            Self::Boot(error) => write!(f, "{error}"),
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

impl From<BootError> for Error {
    fn from(error: BootError) -> Self {
        Self::Boot(error)
    }
}

fn os_error(call: &'static str) -> Error {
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
fn ioctl_with<T>(fd: &OwnedFd, call: &'static str, request: u32, arg: &mut T) -> Result<(), Error> {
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

/// Guest physical memory: a piece of our own address space that KVM shows to the guest.
///
/// The guest can change these bytes at any moment while it runs, so this type never hands out
/// a reference to them. Reads and writes copy.
#[derive(Debug)]
pub struct GuestRam {
    start: NonNull<u8>,
    len: usize,
}

impl GuestRam {
    fn new(len: usize) -> Result<Self, Error> {
        if len == 0 || !len.is_multiple_of(PAGE_LEN) {
            return Err(Error::RamLen(len));
        }
        // SAFETY: an anonymous private mapping at an address the kernel chooses touches no
        // memory that exists already. The kernel hands the pages out zeroed, which is what
        // "fresh memory on every boot" needs.
        let start = unsafe {
            libc::mmap(
                ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };
        if start == libc::MAP_FAILED {
            return Err(os_error("mmap guest memory"));
        }
        let start = NonNull::new(start.cast::<u8>())
            .ok_or(Error::BadRunPage("mmap returned a null address for guest memory"))?;
        Ok(Self { start, len })
    }

    /// The size of guest memory in bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether guest memory is empty. It never is: creation refuses a size of zero.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The offset of `addr` in the mapping, when `len` bytes from there fit.
    fn offset(&self, addr: u64, len: usize) -> Result<usize, Error> {
        usize::try_from(addr)
            .ok()
            .filter(|start| start.checked_add(len).is_some_and(|end| end <= self.len))
            .ok_or(Error::OutOfRam { addr, len })
    }

    /// Copies `bytes` into guest memory at guest physical address `addr`.
    ///
    /// # Errors
    ///
    /// Fails when the bytes do not fit inside guest memory.
    pub fn write(&self, addr: u64, bytes: &[u8]) -> Result<(), Error> {
        let offset = self.offset(addr, bytes.len())?;
        // SAFETY: `offset + bytes.len()` lies inside the mapping (checked by `offset`), and
        // `bytes` cannot overlap it because no reference into the mapping ever exists.
        unsafe {
            ptr::copy_nonoverlapping(bytes.as_ptr(), self.start.as_ptr().add(offset), bytes.len());
        }
        Ok(())
    }

    /// Copies guest memory at guest physical address `addr` into `buf`.
    ///
    /// # Errors
    ///
    /// Fails when the range does not lie inside guest memory.
    pub fn read(&self, addr: u64, buf: &mut [u8]) -> Result<(), Error> {
        let offset = self.offset(addr, buf.len())?;
        // SAFETY: as in `write`, with the copy going the other way.
        unsafe {
            ptr::copy_nonoverlapping(self.start.as_ptr().add(offset), buf.as_mut_ptr(), buf.len());
        }
        Ok(())
    }

    /// A copy of all of guest memory.
    #[must_use]
    pub fn to_vec(&self) -> Vec<u8> {
        let mut copy = vec![0; self.len];
        // SAFETY: the mapping is `len` bytes long and `copy` is a separate allocation of the
        // same length.
        unsafe { ptr::copy_nonoverlapping(self.start.as_ptr(), copy.as_mut_ptr(), self.len) };
        copy
    }
}

/// Loading writes through a shared reference, like every other write to guest memory.
impl GuestMemory for &GuestRam {
    fn size(&self) -> u64 {
        self.len as u64
    }

    fn write(&mut self, addr: u64, bytes: &[u8]) -> Result<(), OutOfRange> {
        GuestRam::write(self, addr, bytes).map_err(|_| OutOfRange { addr, len: bytes.len() as u64 })
    }
}

impl Drop for GuestRam {
    fn drop(&mut self) {
        // SAFETY: this is the mapping `new` created, and nothing else refers to it. The VM
        // that used it is gone by now: see the field order of `Vm` and `KvmVcpu`.
        unsafe { libc::munmap(self.start.as_ptr().cast(), self.len) };
    }
}

/// A virtual machine: an empty computer with memory and no CPU yet.
#[derive(Debug)]
pub struct Vm {
    // Field order is drop order. The VM descriptor must close before the memory is unmapped,
    // so that the guest can never see addresses that have gone back to our process.
    fd: OwnedFd,
    ram: GuestRam,
    run_len: usize,
}

impl Vm {
    /// Creates a VM with `ram_len` bytes of memory at guest physical address 0.
    ///
    /// No interrupt controller is created in the kernel. That choice matters later: it is why
    /// a halted guest returns to us instead of sleeping inside the kernel.
    ///
    /// # Errors
    ///
    /// Fails when `ram_len` is not a whole number of pages, or when KVM refuses a call.
    pub fn new(kvm: &Kvm, ram_len: usize) -> Result<Self, Error> {
        let run_len = ioctl(&kvm.fd, "KVM_GET_VCPU_MMAP_SIZE", sys::KVM_GET_VCPU_MMAP_SIZE, 0)?;
        let run_len = usize::try_from(run_len)
            .ok()
            .filter(|len| *len >= size_of::<sys::kvm_run>())
            .ok_or(Error::BadRunPage("the kernel reports a run page smaller than its header"))?;

        let raw = ioctl(&kvm.fd, "KVM_CREATE_VM", sys::KVM_CREATE_VM, 0)?;
        // SAFETY: the kernel just returned this descriptor to us, and nothing else owns it.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };

        ioctl(&fd, "KVM_SET_TSS_ADDR", sys::KVM_SET_TSS_ADDR, TSS_ADDR)?;

        let ram = GuestRam::new(ram_len)?;
        let mut region = sys::kvm_userspace_memory_region {
            slot: 0,
            flags: 0,
            guest_phys_addr: 0,
            memory_size: ram_len as u64,
            userspace_addr: ram.start.as_ptr() as u64,
        };
        ioctl_with(
            &fd,
            "KVM_SET_USER_MEMORY_REGION",
            sys::KVM_SET_USER_MEMORY_REGION,
            &mut region,
        )?;

        Ok(Self { fd, ram, run_len })
    }

    /// The VM's memory.
    #[must_use]
    pub fn ram(&self) -> &GuestRam {
        &self.ram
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

        Ok(KvmVcpu { fd, run, vm: self })
    }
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
}

impl KvmVcpu {
    /// The VM this CPU belongs to.
    #[must_use]
    pub fn vm(&self) -> &Vm {
        &self.vm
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

impl Vcpu for KvmVcpu {
    type Error = Error;

    fn run(&mut self) -> Result<Exit<'_>, Error> {
        // SAFETY: KVM_RUN takes no argument. The kernel writes its answer into the run page,
        // which we mapped for exactly that.
        let ret = unsafe { libc::ioctl(self.fd.as_raw_fd(), sys::KVM_RUN as libc::Ioctl, 0) };
        if ret < 0 {
            let source = io::Error::last_os_error();
            if source.raw_os_error() == Some(libc::EINTR) {
                return Ok(Exit::Interrupted);
            }
            return Err(Error::Os { call: "KVM_RUN", source });
        }

        let run = self.run.as_ptr();
        // SAFETY: `run` points at the shared page, which is at least as long as the header
        // (checked in `Vm::new`), and KVM_RUN has returned, so the kernel is not writing it.
        let reason = unsafe { (*run).exit_reason };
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
            sys::KVM_EXIT_HLT => Exit::Hlt,
            sys::KVM_EXIT_IRQ_WINDOW_OPEN => Exit::InterruptWindow,
            sys::KVM_EXIT_SHUTDOWN => Exit::Shutdown,
            sys::KVM_EXIT_INTR => Exit::Interrupted,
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

    fn regs(&self) -> Result<Regs, Error> {
        let mut regs = sys::kvm_regs::default();
        ioctl_with(&self.fd, "KVM_GET_REGS", sys::KVM_GET_REGS, &mut regs)?;
        Ok(from_kvm_regs(&regs))
    }

    fn ready_for_interrupt(&self) -> bool {
        self.run_header().ready_for_interrupt_injection != 0
    }

    fn interrupts_enabled(&self) -> bool {
        self.run_header().if_flag != 0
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
