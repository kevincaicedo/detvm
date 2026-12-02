//! The KVM interface, written out by hand.
//!
//! These are the request numbers and structures from the kernel's `include/uapi/linux/kvm.h`
//! and `arch/x86/include/uapi/asm/kvm.h`, limited to what milestone M0 uses. The names are the
//! kernel's, so they can be searched for in its documentation.
//!
//! The structures are pure data, so this module builds on every machine. The checks at the
//! bottom compare each size and request number with the kernel's own value: a mistake in a
//! layout fails the build instead of corrupting a guest.

#![allow(non_camel_case_types, missing_docs)]

use std::mem::{offset_of, size_of};

// ---- Request numbers ------------------------------------------------------------------------
//
// An `ioctl` request number packs four things: a direction (does the kernel read our
// structure, write it, or neither), the size of the structure, a letter for the subsystem and
// a number for the call. KVM's letter is 0xAE.

const KVMIO: u32 = 0xAE;
const IOC_NONE: u32 = 0;
const IOC_WRITE: u32 = 1;
const IOC_READ: u32 = 2;

const fn ioc(direction: u32, nr: u32, size: usize) -> u32 {
    (direction << 30) | ((size as u32) << 16) | (KVMIO << 8) | nr
}

/// A request with no structure: the argument is a plain number, or unused.
const fn io(nr: u32) -> u32 {
    ioc(IOC_NONE, nr, 0)
}

/// A request where the kernel reads a `T` from us.
const fn iow<T>(nr: u32) -> u32 {
    ioc(IOC_WRITE, nr, size_of::<T>())
}

/// A request where the kernel writes a `T` for us.
const fn ior<T>(nr: u32) -> u32 {
    ioc(IOC_READ, nr, size_of::<T>())
}

/// How many bytes of ours the kernel reads or writes for `request`.
#[must_use]
pub const fn request_size(request: u32) -> usize {
    ((request >> 16) & 0x3FFF) as usize
}

/// A request where the kernel reads a `T` from us and writes one back.
const fn iowr<T>(nr: u32) -> u32 {
    ioc(IOC_READ | IOC_WRITE, nr, size_of::<T>())
}

// On the `/dev/kvm` descriptor.
pub const KVM_GET_API_VERSION: u32 = io(0x00);
pub const KVM_CREATE_VM: u32 = io(0x01);
pub const KVM_GET_VCPU_MMAP_SIZE: u32 = io(0x04);
pub const KVM_GET_SUPPORTED_CPUID: u32 = iowr::<kvm_cpuid2>(0x05);

// On a VM descriptor.
pub const KVM_CREATE_VCPU: u32 = io(0x41);
pub const KVM_SET_USER_MEMORY_REGION: u32 = iow::<kvm_userspace_memory_region>(0x46);
pub const KVM_SET_TSS_ADDR: u32 = io(0x47);

// On a vCPU descriptor.
pub const KVM_RUN: u32 = io(0x80);
pub const KVM_GET_REGS: u32 = ior::<kvm_regs>(0x81);
pub const KVM_SET_REGS: u32 = iow::<kvm_regs>(0x82);
pub const KVM_GET_SREGS: u32 = ior::<kvm_sregs>(0x83);
pub const KVM_SET_SREGS: u32 = iow::<kvm_sregs>(0x84);
pub const KVM_INTERRUPT: u32 = iow::<kvm_interrupt>(0x86);
pub const KVM_SET_CPUID2: u32 = iow::<kvm_cpuid2>(0x90);

/// The only API version KVM has had since 2007. Anything else means "not the KVM we know".
pub const KVM_API_VERSION: i32 = 12;

// ---- Exit reasons ---------------------------------------------------------------------------

pub const KVM_EXIT_IO: u32 = 2;
pub const KVM_EXIT_HLT: u32 = 5;
pub const KVM_EXIT_MMIO: u32 = 6;
pub const KVM_EXIT_IRQ_WINDOW_OPEN: u32 = 7;
pub const KVM_EXIT_SHUTDOWN: u32 = 8;
pub const KVM_EXIT_FAIL_ENTRY: u32 = 9;
pub const KVM_EXIT_INTR: u32 = 10;
pub const KVM_EXIT_INTERNAL_ERROR: u32 = 17;

pub const KVM_EXIT_IO_IN: u8 = 0;
pub const KVM_EXIT_IO_OUT: u8 = 1;

// ---- Structures -----------------------------------------------------------------------------

/// "These bytes of my address space are this range of guest physical memory."
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct kvm_userspace_memory_region {
    pub slot: u32,
    pub flags: u32,
    pub guest_phys_addr: u64,
    pub memory_size: u64,
    pub userspace_addr: u64,
}

/// The general registers.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct kvm_regs {
    pub rax: u64,
    pub rbx: u64,
    pub rcx: u64,
    pub rdx: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub rsp: u64,
    pub rbp: u64,
    pub r8: u64,
    pub r9: u64,
    pub r10: u64,
    pub r11: u64,
    pub r12: u64,
    pub r13: u64,
    pub r14: u64,
    pub r15: u64,
    pub rip: u64,
    pub rflags: u64,
}

/// One segment register: the selector the guest loaded, and the hidden part the CPU keeps
/// with it (where the segment starts, how long it is, what it may be used for).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct kvm_segment {
    pub base: u64,
    pub limit: u32,
    pub selector: u16,
    pub type_: u8,
    pub present: u8,
    pub dpl: u8,
    pub db: u8,
    pub s: u8,
    pub l: u8,
    pub g: u8,
    pub avl: u8,
    pub unusable: u8,
    pub padding: u8,
}

/// A descriptor table register (GDT or IDT): where the table is and how long.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct kvm_dtable {
    pub base: u64,
    pub limit: u16,
    pub padding: [u16; 3],
}

/// The "special" registers: segments, descriptor tables and control registers. These decide
/// which mode the CPU is in.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct kvm_sregs {
    pub cs: kvm_segment,
    pub ds: kvm_segment,
    pub es: kvm_segment,
    pub fs: kvm_segment,
    pub gs: kvm_segment,
    pub ss: kvm_segment,
    pub tr: kvm_segment,
    pub ldt: kvm_segment,
    pub gdt: kvm_dtable,
    pub idt: kvm_dtable,
    pub cr0: u64,
    pub cr2: u64,
    pub cr3: u64,
    pub cr4: u64,
    pub cr8: u64,
    pub efer: u64,
    pub apic_base: u64,
    pub interrupt_bitmap: [u64; 4],
}

/// One answer of the `CPUID` instruction.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct kvm_cpuid_entry2 {
    pub function: u32,
    pub index: u32,
    pub flags: u32,
    pub eax: u32,
    pub ebx: u32,
    pub ecx: u32,
    pub edx: u32,
    pub padding: [u32; 3],
}

/// The most entries a `CPUID` table may have.
pub const KVM_MAX_CPUID_ENTRIES: usize = 256;

/// The header of a `CPUID` table. In the kernel's definition `nent` entries follow it
/// directly, and the request numbers are computed from this header alone.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct kvm_cpuid2 {
    pub nent: u32,
    pub padding: u32,
}

/// A `CPUID` table with room for the most entries KVM allows: the header, then the entries,
/// laid out as the kernel expects.
#[repr(C)]
pub struct kvm_cpuid2_full {
    pub header: kvm_cpuid2,
    pub entries: [kvm_cpuid_entry2; KVM_MAX_CPUID_ENTRIES],
}

/// "Deliver this interrupt vector to the guest."
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct kvm_interrupt {
    pub irq: u32,
}

/// The start of the page a vCPU shares with us. After `KVM_RUN` returns, `exit_reason` says
/// why, and `exit` holds the details for that reason.
///
/// The kernel's structure goes on after `exit` with fields M0 does not use. We only ever reach
/// it through a pointer into the shared page, so declaring the start is enough.
#[repr(C)]
pub struct kvm_run {
    pub request_interrupt_window: u8,
    pub immediate_exit: u8,
    pub padding1: [u8; 6],
    pub exit_reason: u32,
    pub ready_for_interrupt_injection: u8,
    pub if_flag: u8,
    pub flags: u16,
    pub cr8: u64,
    pub apic_base: u64,
    pub exit: kvm_run_exit,
}

/// The details of an exit. Which member is valid depends on `kvm_run::exit_reason`.
#[repr(C)]
#[derive(Clone, Copy)]
pub union kvm_run_exit {
    pub io: kvm_run_io,
    pub mmio: kvm_run_mmio,
    pub fail_entry: kvm_run_fail_entry,
    pub internal: kvm_run_internal,
    pub padding: [u8; 256],
}

/// `KVM_EXIT_IO`: the guest executed `in` or `out`.
///
/// The data is not in this structure. It is in the same shared page, `data_offset` bytes from
/// its start: `count` items of `size` bytes each.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct kvm_run_io {
    pub direction: u8,
    pub size: u8,
    pub port: u16,
    pub count: u32,
    pub data_offset: u64,
}

/// `KVM_EXIT_MMIO`: the guest touched an address that no memory region backs.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct kvm_run_mmio {
    pub phys_addr: u64,
    pub data: [u8; 8],
    pub len: u32,
    pub is_write: u8,
}

/// `KVM_EXIT_FAIL_ENTRY`: the CPU refused the state we loaded.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct kvm_run_fail_entry {
    pub hardware_entry_failure_reason: u64,
    pub cpu: u32,
}

/// `KVM_EXIT_INTERNAL_ERROR`: KVM itself could not go on.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct kvm_run_internal {
    pub suberror: u32,
    pub ndata: u32,
    pub data: [u64; 16],
}

// ---- Checks against the kernel's values -----------------------------------------------------

const _: () = {
    assert!(size_of::<kvm_userspace_memory_region>() == 32);
    assert!(size_of::<kvm_regs>() == 144);
    assert!(size_of::<kvm_segment>() == 24);
    assert!(size_of::<kvm_dtable>() == 16);
    assert!(size_of::<kvm_sregs>() == 312);

    assert!(size_of::<kvm_cpuid_entry2>() == 40);
    assert!(size_of::<kvm_cpuid2>() == 8);
    assert!(offset_of!(kvm_cpuid2_full, entries) == 8);
    assert!(size_of::<kvm_interrupt>() == 4);

    assert!(offset_of!(kvm_run, request_interrupt_window) == 0);
    assert!(offset_of!(kvm_run, ready_for_interrupt_injection) == 12);
    assert!(offset_of!(kvm_run, if_flag) == 13);
    assert!(offset_of!(kvm_run, exit_reason) == 8);
    assert!(offset_of!(kvm_run, cr8) == 16);
    assert!(offset_of!(kvm_run, exit) == 32);
    assert!(size_of::<kvm_run_exit>() == 256);
    assert!(offset_of!(kvm_run_io, port) == 2);
    assert!(offset_of!(kvm_run_io, data_offset) == 8);
    assert!(offset_of!(kvm_run_mmio, len) == 16);
    assert!(offset_of!(kvm_run_mmio, is_write) == 20);

    // The request numbers as they appear in the kernel headers and in `strace` output.
    assert!(KVM_GET_API_VERSION == 0xAE00);
    assert!(KVM_CREATE_VM == 0xAE01);
    assert!(KVM_GET_VCPU_MMAP_SIZE == 0xAE04);
    assert!(KVM_GET_SUPPORTED_CPUID == 0xC008_AE05);
    assert!(KVM_SET_CPUID2 == 0x4008_AE90);
    assert!(KVM_INTERRUPT == 0x4004_AE86);
    assert!(KVM_CREATE_VCPU == 0xAE41);
    assert!(KVM_SET_USER_MEMORY_REGION == 0x4020_AE46);
    assert!(KVM_SET_TSS_ADDR == 0xAE47);
    assert!(KVM_RUN == 0xAE80);
    assert!(KVM_GET_REGS == 0x8090_AE81);
    assert!(KVM_SET_REGS == 0x4090_AE82);
    assert!(KVM_GET_SREGS == 0x8138_AE83);
    assert!(KVM_SET_SREGS == 0x4138_AE84);

    assert!(request_size(KVM_SET_SREGS) == size_of::<kvm_sregs>());
    assert!(request_size(KVM_RUN) == 0);
};
