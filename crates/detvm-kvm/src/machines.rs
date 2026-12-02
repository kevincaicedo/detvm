//! Ready-made guests: the pieces of this crate put together for the three kinds of guest
//! detvm can start.

use detvm_boot::{cpuid, layout, linux, long_mode};
use detvm_core::guest::LOAD_ADDR;
use detvm_core::{FirstBoard, ManualClock, Regs, RunRecord, Trace, Vcpu};

use crate::linux::{Error, Kvm, KvmVcpu, Vm};

// The core crate names the load address of a 64-bit flat guest without depending on the boot
// crate. The two must agree.
const _: () = assert!(detvm_core::guest::LOAD_ADDR_64 == layout::HIGH_MEMORY_START);

/// Guest memory for a flat 16-bit guest: the first mebibyte, all that real mode can address.
pub const FLAT_RAM_LEN: usize = 1 << 20;

/// Guest memory for a flat 64-bit guest: room for the boot tables below 1 MiB and the guest
/// above it.
pub const FLAT64_RAM_LEN: usize = 4 << 20;

/// Runs a flat 16-bit guest from start to stop in a fresh VM, and returns everything
/// observable about the run.
///
/// The image is copied to [`LOAD_ADDR`] in [`FLAT_RAM_LEN`] bytes of zeroed memory, and the
/// CPU starts at its first byte in real mode.
///
/// # Errors
///
/// Fails when the image is too large for 16-bit code to reach, or when KVM fails.
pub fn run_flat(image: &[u8], max_exits: u64) -> Result<RunRecord, Error> {
    // 16-bit code with its segment at 0 reaches addresses below 64 KiB.
    let reach = 0x1_0000 - LOAD_ADDR;
    if u64::try_from(image.len()).is_ok_and(|len| len > reach) {
        return Err(Error::ImageTooLarge(image.len()));
    }

    let kvm = Kvm::open()?;
    let vm = Vm::new(&kvm, FLAT_RAM_LEN)?;
    vm.ram().write(LOAD_ADDR, image)?;
    let vcpu = vm.into_vcpu()?;
    vcpu.start_in_real_mode(LOAD_ADDR)?;
    finish(vcpu, max_exits)
}

/// Runs a flat 64-bit guest from start to stop in a fresh VM.
///
/// The image is copied to 1 MiB in [`FLAT64_RAM_LEN`] bytes of zeroed memory. The CPU starts
/// at its first byte, already in long mode, with the first gibibyte of addresses mapped to
/// themselves. No kernel is involved: this is the CPU set-up of a Linux boot, on its own.
///
/// # Errors
///
/// Fails when the image does not fit in guest memory, or when KVM fails.
pub fn run_flat64(image: &[u8], max_exits: u64) -> Result<RunRecord, Error> {
    let kvm = Kvm::open()?;
    let vm = Vm::new(&kvm, FLAT64_RAM_LEN)?;
    vm.ram().write(layout::HIGH_MEMORY_START, image)?;
    let state = long_mode::set_up(&mut vm.ram()).map_err(linux::BootError::from)?;
    let vcpu = vm.into_vcpu()?;
    describe_cpu(&kvm, &vcpu)?;
    let regs = Regs {
        rip: layout::HIGH_MEMORY_START,
        rsp: layout::BOOT_STACK,
        rflags: 0x2,
        ..Regs::default()
    };
    vcpu.enter_long_mode(&state, &regs)?;
    finish(vcpu, max_exits)
}

/// Runs a flat guest on M0's board, with a clock that does not move, and collects the record.
fn finish(mut vcpu: KvmVcpu, max_exits: u64) -> Result<RunRecord, Error> {
    let mut board = FirstBoard::new();
    let mut trace = Trace::new();
    let stop =
        detvm_core::run(&mut vcpu, &mut board, &mut ManualClock::new(), &mut trace, max_exits)?;

    let regs = vcpu.regs()?;
    let memory = vcpu.vm().ram().to_vec();
    Ok(RunRecord { stop, trace, regs, console: board.into_console(), memory })
}

/// Creates a VM with a Linux kernel loaded and its CPU ready to execute the kernel's first
/// instruction.
///
/// `kernel` is the contents of a `vmlinux` file. The CPU's `CPUID` table is the host's, with
/// the local interrupt controller and every sign of a hypervisor removed.
///
/// # Errors
///
/// Fails when the kernel cannot be loaded into `ram_len` bytes, or when KVM fails.
pub fn linux_vcpu(
    kernel: &[u8],
    initrd: Option<&[u8]>,
    cmdline: &str,
    ram_len: usize,
) -> Result<KvmVcpu, Error> {
    let kvm = Kvm::open()?;
    let vm = Vm::new(&kvm, ram_len)?;
    let loaded = linux::load(&mut vm.ram(), kernel, initrd, cmdline)?;

    let vcpu = vm.into_vcpu()?;
    describe_cpu(&kvm, &vcpu)?;
    vcpu.enter_long_mode(&loaded.long_mode, &loaded.regs)?;
    Ok(vcpu)
}

/// Gives a new CPU its `CPUID` table: the host's, with the local interrupt controller and
/// every sign of a hypervisor removed. The controller is also switched off in the CPU, or
/// `CPUID` would go on reporting it.
///
/// This has to come before the CPU is put in long mode. A CPU with no table claims no
/// features at all, 64-bit mode included, and KVM then refuses the long-mode registers.
fn describe_cpu(kvm: &Kvm, vcpu: &KvmVcpu) -> Result<(), Error> {
    let mut table = kvm.supported_cpuid()?;
    cpuid::for_first_boot(&mut table);
    vcpu.set_cpuid(&table)?;
    vcpu.switch_off_local_apic()
}
