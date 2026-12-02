//! Ready-made machines: the pieces of this crate put together for the kinds of guest detvm
//! can start.
//!
//! Every machine made here has the same CPU, whatever the guest: the fixed `CPUID` table, no
//! model-specific register beyond the allow list, no performance counters. A flat guest of
//! twenty bytes gets it as much as a kernel does, which is what lets small guests test it.

use detvm_boot::cpuid::{self, Leak, Shortfall};
use detvm_boot::{layout, linux, long_mode};
use detvm_core::guest::{LOAD_ADDR, Mode};
use detvm_core::twin::PartHash;
use detvm_core::{FirstBoard, ManualClock, Recording, Regs, RunRecord, msr};

use crate::linux::{Error, Kvm, KvmVcpu, Pmu, Vm, cores_for_guests, pin_to_cpu};

// The core crate names the load address of a 64-bit flat guest without depending on the boot
// crate. The two must agree.
const _: () = assert!(detvm_core::guest::LOAD_ADDR_64 == layout::HIGH_MEMORY_START);

/// Guest memory for a flat 16-bit guest: the first mebibyte, all that real mode can address.
pub const FLAT_RAM_LEN: usize = 1 << 20;

/// Guest memory for a flat 64-bit guest: room for the boot tables below 1 MiB and the guest
/// above it.
pub const FLAT64_RAM_LEN: usize = 4 << 20;

/// How many exits pass between two state hashes when nothing else is asked for.
pub const CHECKPOINT_EVERY: u64 = 100;

/// What setting a machine up found out about the host it runs on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostReport {
    /// Whether the host's CPU is an Intel one. Only an Intel host can make `RDRAND` and
    /// `RDSEED` fault: AMD's virtualization has no way to intercept the two instructions.
    pub intel: bool,
    /// The features of the fixed CPU that this host lacks. Empty on the reference CPU. When
    /// it is not empty, the guest's CPU is not the fixed one, and the run is not comparable
    /// with one made on the reference CPU.
    pub shortfalls: Vec<Shortfall>,
    /// What became of the guest's performance counters.
    pub pmu: Pmu,
}

/// A machine ready to run: its CPU, and what was learned about the host on the way.
#[derive(Debug)]
pub struct Machine {
    /// The CPU, with the VM and its memory.
    pub vcpu: KvmVcpu,
    /// What the host is like.
    pub host: HostReport,
}

/// A VM with nothing in it yet, and the rules every detvm machine has: no performance
/// counters, and no model-specific register beyond the allow list.
fn new_vm(kvm: &Kvm, ram_len: usize) -> Result<(Vm, Pmu), Error> {
    let vm = Vm::new(kvm, ram_len)?;
    let pmu = vm.switch_off_pmu()?;
    let allowed: Vec<u32> = msr::IN_KERNEL.iter().map(|register| register.index).collect();
    vm.deny_msrs_except(&allowed)?;
    Ok((vm, pmu))
}

/// Gives a new CPU its `CPUID` table: the fixed one, or a leaking one when a test asks. The
/// local interrupt controller is also switched off in the CPU, or `CPUID` would go on
/// reporting it.
///
/// This has to come before the CPU is put in long mode. A CPU with no table claims no
/// features at all, 64-bit mode included, and KVM then refuses the long-mode registers.
fn describe_cpu(
    kvm: &Kvm,
    vcpu: &KvmVcpu,
    leak: Option<Leak>,
    pmu: Pmu,
) -> Result<HostReport, Error> {
    let host = kvm.supported_cpuid()?;
    let (table, shortfalls) = cpuid::for_guest(&host, leak);
    vcpu.set_cpuid(&table)?;
    vcpu.switch_off_local_apic()?;
    Ok(HostReport { intel: cpuid::is_intel(&host), shortfalls, pmu })
}

/// Creates a VM with a flat guest loaded and its CPU ready to execute the first byte.
///
/// The machine runs on whatever thread calls it. Pin that thread first: see [`on_cpu`].
///
/// A 16-bit image is copied to [`LOAD_ADDR`] in [`FLAT_RAM_LEN`] bytes of zeroed memory, and
/// the CPU starts there in real mode. A 64-bit image is copied to 1 MiB in [`FLAT64_RAM_LEN`]
/// bytes, and the CPU starts there already in long mode, with the first gibibyte of addresses
/// mapped to themselves: the CPU set-up of a Linux boot, with no kernel.
///
/// # Errors
///
/// Fails when the image does not fit, or when KVM fails.
pub fn flat_machine(image: &[u8], mode: Mode, leak: Option<Leak>) -> Result<Machine, Error> {
    let kvm = Kvm::open()?;
    match mode {
        Mode::Real => {
            // 16-bit code with its segment at 0 reaches addresses below 64 KiB.
            let reach = 0x1_0000 - LOAD_ADDR;
            if u64::try_from(image.len()).is_ok_and(|len| len > reach) {
                return Err(Error::ImageTooLarge(image.len()));
            }
            let (vm, pmu) = new_vm(&kvm, FLAT_RAM_LEN)?;
            vm.ram().write(LOAD_ADDR, image)?;
            let vcpu = vm.into_vcpu()?;
            let host = describe_cpu(&kvm, &vcpu, leak, pmu)?;
            vcpu.start_in_real_mode(LOAD_ADDR)?;
            Ok(Machine { vcpu, host })
        }
        Mode::Long => {
            let (vm, pmu) = new_vm(&kvm, FLAT64_RAM_LEN)?;
            vm.ram().write(layout::HIGH_MEMORY_START, image)?;
            let state = long_mode::set_up(&mut vm.ram()).map_err(linux::BootError::from)?;
            let vcpu = vm.into_vcpu()?;
            let host = describe_cpu(&kvm, &vcpu, leak, pmu)?;
            let regs = Regs {
                rip: layout::HIGH_MEMORY_START,
                rsp: layout::BOOT_STACK,
                rflags: 0x2,
                ..Regs::default()
            };
            vcpu.enter_long_mode(&state, &regs)?;
            Ok(Machine { vcpu, host })
        }
    }
}

/// Runs a flat guest's machine on M0's board, with a clock that does not move, and collects
/// the record, memory included.
///
/// # Errors
///
/// Fails when KVM fails.
pub fn record_flat(machine: &mut Machine, how: Recording) -> Result<RunRecord, Error> {
    let mut board = FirstBoard::new();
    let record =
        detvm_core::record(&mut machine.vcpu, &mut board, &mut ManualClock::new(), how, |_| {})?;
    Ok(with_memory(record, &machine.vcpu))
}

/// Adds guest memory to a record: the bytes, and their hash as one more piece of the state
/// at the end.
#[must_use]
pub fn with_memory(mut record: RunRecord, vcpu: &KvmVcpu) -> RunRecord {
    record.memory = vcpu.vm().ram().to_vec();
    record.end.parts.push(PartHash::of("memory", &record.memory));
    record
}

/// How the convenience functions below record: every exit, and a state hash every
/// [`CHECKPOINT_EVERY`] exits.
fn recording(max_exits: u64) -> Recording {
    Recording { max_exits, burst: CHECKPOINT_EVERY, trace: true, checkpoints: true }
}

/// Runs `work` on a thread of its own that stays on CPU `cpu`, and returns what it gives.
///
/// A guest should run on one known core from start to end. Where a thread runs is otherwise
/// the host's choice, and on a CPU with two kinds of core the choice shows: the two kinds
/// do not keep the floating-point registers' "in use" marks the same way, and a guest can
/// read those marks. Milestone M2's state hash found that.
///
/// The thread is a new one so that the caller keeps its own CPUs.
///
/// # Errors
///
/// Fails when the thread cannot be pinned to `cpu`, or when `work` fails.
pub fn on_cpu<T: Send>(
    cpu: usize,
    work: impl FnOnce() -> Result<T, Error> + Send,
) -> Result<T, Error> {
    std::thread::scope(|scope| {
        let thread = scope.spawn(move || {
            pin_to_cpu(cpu)?;
            work()
        });
        // A panic inside `work` is the caller's panic.
        thread.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

/// Runs a flat 16-bit guest from start to stop in a fresh VM, on the first core that is fit
/// for guests, and returns everything observable about the run.
///
/// # Errors
///
/// Fails when the image is too large for 16-bit code to reach, or when KVM fails.
pub fn run_flat(image: &[u8], max_exits: u64) -> Result<RunRecord, Error> {
    on_cpu(cores_for_guests()?[0], || {
        record_flat(&mut flat_machine(image, Mode::Real, None)?, recording(max_exits))
    })
}

/// Runs a flat 64-bit guest from start to stop in a fresh VM, on the first core that is fit
/// for guests.
///
/// # Errors
///
/// Fails when the image does not fit in guest memory, or when KVM fails.
pub fn run_flat64(image: &[u8], max_exits: u64) -> Result<RunRecord, Error> {
    on_cpu(cores_for_guests()?[0], || {
        record_flat(&mut flat_machine(image, Mode::Long, None)?, recording(max_exits))
    })
}

/// A kernel to boot, and what to hand it.
#[derive(Clone, Copy, Debug)]
pub struct LinuxBoot<'a> {
    /// The contents of a `vmlinux` file.
    pub kernel: &'a [u8],
    /// The contents of an initramfs, when there is one.
    pub initrd: Option<&'a [u8]>,
    /// The kernel command line.
    pub cmdline: &'a str,
    /// How much memory the guest gets, in bytes.
    pub ram_len: usize,
    /// The seed for the kernel's random-number generator. `None` hands it none, which only
    /// a test of the seed should do.
    pub rng_seed: Option<&'a [u8; linux::RNG_SEED_LEN]>,
    /// A leak to plant, when a test asks for one.
    pub leak: Option<Leak>,
}

/// Creates a VM with a Linux kernel loaded and its CPU ready to execute the kernel's first
/// instruction.
///
/// # Errors
///
/// Fails when the kernel cannot be loaded into the memory asked for, or when KVM fails.
pub fn linux_machine(boot: &LinuxBoot<'_>) -> Result<Machine, Error> {
    let kvm = Kvm::open()?;
    let (vm, pmu) = new_vm(&kvm, boot.ram_len)?;
    let loaded = linux::load(&mut vm.ram(), boot.kernel, boot.initrd, boot.cmdline, boot.rng_seed)?;

    let vcpu = vm.into_vcpu()?;
    let host = describe_cpu(&kvm, &vcpu, boot.leak, pmu)?;
    vcpu.enter_long_mode(&loaded.long_mode, &loaded.regs)?;
    Ok(Machine { vcpu, host })
}
