//! The KVM interface, written out by hand.
//!
//! These are the request numbers and structures from the kernel's `include/uapi/linux/kvm.h`
//! and `arch/x86/include/uapi/asm/kvm.h`, limited to what detvm uses. The names are the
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

// On the `/dev/kvm` descriptor or on a VM descriptor.
pub const KVM_CHECK_EXTENSION: u32 = io(0x03);

// On a VM descriptor.
pub const KVM_CREATE_VCPU: u32 = io(0x41);
pub const KVM_GET_DIRTY_LOG: u32 = iow::<kvm_dirty_log>(0x42);
pub const KVM_SET_USER_MEMORY_REGION: u32 = iow::<kvm_userspace_memory_region>(0x46);
pub const KVM_SET_TSS_ADDR: u32 = io(0x47);
pub const KVM_ENABLE_CAP: u32 = iow::<kvm_enable_cap>(0xa3);
pub const KVM_X86_SET_MSR_FILTER: u32 = iow::<kvm_msr_filter>(0xc6);

// On a vCPU descriptor.
pub const KVM_RUN: u32 = io(0x80);
pub const KVM_GET_REGS: u32 = ior::<kvm_regs>(0x81);
pub const KVM_SET_REGS: u32 = iow::<kvm_regs>(0x82);
pub const KVM_GET_SREGS: u32 = ior::<kvm_sregs>(0x83);
pub const KVM_SET_SREGS: u32 = iow::<kvm_sregs>(0x84);
pub const KVM_INTERRUPT: u32 = iow::<kvm_interrupt>(0x86);
pub const KVM_GET_MSRS: u32 = iowr::<kvm_msrs>(0x88);
pub const KVM_SET_MSRS: u32 = iow::<kvm_msrs>(0x89);
/// Whether the CPU is running, halted, or waiting to be started.
pub const KVM_GET_MP_STATE: u32 = ior::<kvm_mp_state>(0x98);
pub const KVM_SET_MP_STATE: u32 = iow::<kvm_mp_state>(0x99);
pub const KVM_SET_CPUID2: u32 = iow::<kvm_cpuid2>(0x90);
pub const KVM_GET_VCPU_EVENTS: u32 = ior::<kvm_vcpu_events>(0x9f);
pub const KVM_SET_VCPU_EVENTS: u32 = iow::<kvm_vcpu_events>(0xa0);
pub const KVM_GET_DEBUGREGS: u32 = ior::<kvm_debugregs>(0xa1);
pub const KVM_SET_DEBUGREGS: u32 = iow::<kvm_debugregs>(0xa2);
pub const KVM_GET_XSAVE: u32 = ior::<kvm_xsave>(0xa4);
/// The request number says 4096 bytes. On a VM whose `KVM_CAP_XSAVE2` reports more, the
/// kernel reads that many, as it writes that many for [`KVM_GET_XSAVE2`].
pub const KVM_SET_XSAVE: u32 = iow::<kvm_xsave>(0xa5);
pub const KVM_GET_XCRS: u32 = ior::<kvm_xcrs>(0xa6);
pub const KVM_SET_XCRS: u32 = iow::<kvm_xcrs>(0xa7);
/// Like [`KVM_GET_XSAVE`], for a state larger than 4096 bytes: the kernel writes as many
/// bytes as [`KVM_CAP_XSAVE2`] reports, whatever size the request number encodes.
pub const KVM_GET_XSAVE2: u32 = ior::<kvm_xsave>(0xcf);
/// Returns a descriptor from which the CPU's statistics can be read: how often the guest
/// was left, and why. See [`kvm_stats_header`].
pub const KVM_GET_STATS_FD: u32 = io(0xce);

// ---- Capabilities ---------------------------------------------------------------------------
//
// A capability is a number. `KVM_CHECK_EXTENSION` says whether this kernel has it, and
// `KVM_ENABLE_CAP` switches on the ones that are off by default.

/// Exits that KVM takes for its own purposes can be switched off for a VM. Checked, the
/// answer is the set of exits that can be: see the `KVM_X86_DISABLE_EXITS_` constants.
pub const KVM_CAP_X86_DISABLE_EXITS: u32 = 143;
/// A register access that KVM will not finish alone can be handed to us as an exit.
pub const KVM_CAP_X86_USER_SPACE_MSR: u32 = 188;
/// [`KVM_GET_STATS_FD`] exists.
pub const KVM_CAP_BINARY_STATS_FD: u32 = 203;
/// The VM can be told which model-specific registers its guest may reach.
pub const KVM_CAP_X86_MSR_FILTER: u32 = 189;
/// Whether KVM can tell an exception the guest has been handed and has not begun to take
/// (pending) from one whose delivery was begun and cut short (injected).
pub const KVM_CAP_EXCEPTION_PAYLOAD: u32 = 164;
/// `KVM_GET_XSAVE2` exists. Checked on a VM, the answer is the size of the state in bytes.
pub const KVM_CAP_XSAVE2: u32 = 208;
/// The VM's virtual performance counters can be switched off.
pub const KVM_CAP_PMU_CAPABILITY: u32 = 212;

/// **Not in mainline Linux: the detvm patch** (`host/patches`). The guest's `rdtsc` and
/// `rdtscp` instructions can be handed to us as an exit, and we supply the value. The number
/// is far from the ones mainline hands out, so that no later capability can take it.
pub const KVM_CAP_X86_RDTSC_EXIT: u32 = 0x6476_0001;

/// **Not in mainline Linux: the detvm patch, part 2** (`host/patches`). A vCPU can be made
/// to end `KVM_RUN` after one guest instruction, with [`KVM_EXIT_X86_STEP`]. Switched on and
/// off per vCPU. Checked, the answer is 1 on an Intel CPU that can do it and 0 elsewhere.
pub const KVM_CAP_X86_STEP_EXIT: u32 = 0x6476_0002;

/// For [`KVM_CAP_PMU_CAPABILITY`]: no performance counters for this VM.
pub const KVM_PMU_CAP_DISABLE: u64 = 1 << 0;

/// For [`KVM_CAP_X86_DISABLE_EXITS`]: the guest's `pause` instruction never exits. Without
/// this KVM watches for a guest that executes `pause` in a tight loop, a sign that it waits
/// for a lock another virtual CPU holds, and takes the guest out to run that other CPU.
pub const KVM_X86_DISABLE_EXITS_PAUSE: u64 = 1 << 2;

/// For [`KVM_CAP_X86_USER_SPACE_MSR`]: exit when the register number or the value is not valid.
pub const KVM_MSR_EXIT_REASON_INVAL: u32 = 1 << 0;
/// For [`KVM_CAP_X86_USER_SPACE_MSR`]: exit when KVM does not know the register.
pub const KVM_MSR_EXIT_REASON_UNKNOWN: u32 = 1 << 1;
/// For [`KVM_CAP_X86_USER_SPACE_MSR`]: exit when the filter denies the access.
pub const KVM_MSR_EXIT_REASON_FILTER: u32 = 1 << 2;

/// In a filter range: the bitmap decides reads.
pub const KVM_MSR_FILTER_READ: u32 = 1 << 0;
/// In a filter range: the bitmap decides writes.
pub const KVM_MSR_FILTER_WRITE: u32 = 1 << 1;
/// In the filter: a register that no range covers is denied.
pub const KVM_MSR_FILTER_DEFAULT_DENY: u32 = 1 << 0;
/// The most ranges a filter may have.
pub const KVM_MSR_FILTER_MAX_RANGES: usize = 16;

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
/// The `suberror` of a [`KVM_EXIT_INTERNAL_ERROR`] that says: the guest left guest mode while
/// an interrupt or exception was being delivered to it, for an instruction KVM would have
/// to emulate, and KVM will not emulate one in that state.
pub const KVM_INTERNAL_ERROR_DELIVERY_EV: u32 = 3;
pub const KVM_EXIT_X86_RDMSR: u32 = 29;
pub const KVM_EXIT_X86_WRMSR: u32 = 30;
/// The guest executed `rdtsc` or `rdtscp`. Only with [`KVM_CAP_X86_RDTSC_EXIT`] switched on.
pub const KVM_EXIT_X86_RDTSC: u32 = 0x6476_0001;
/// The guest executed one instruction. Only with [`KVM_CAP_X86_STEP_EXIT`] switched on for
/// the vCPU. The exit has no data.
pub const KVM_EXIT_X86_STEP: u32 = 0x6476_0002;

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

/// A flag of [`kvm_userspace_memory_region`]: keep a note of every page the guest writes to.
pub const KVM_MEM_LOG_DIRTY_PAGES: u32 = 1;

/// "Give me the notes of which pages of this memory slot the guest wrote to, and start
/// over." `dirty_bitmap` is the address of our buffer: one bit per page.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct kvm_dirty_log {
    pub slot: u32,
    pub padding: u32,
    pub dirty_bitmap: u64,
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

/// "Switch this capability on", with up to four arguments whose meaning depends on it.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct kvm_enable_cap {
    pub cap: u32,
    pub flags: u32,
    pub args: [u64; 4],
    pub pad: [u8; 64],
}

/// One range of register numbers in a filter. Bit `n` of the bitmap stands for register
/// `base + n`: a one allows the kinds of access named in `flags`, a zero denies them.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct kvm_msr_filter_range {
    pub flags: u32,
    /// How many registers the bitmap covers.
    pub nmsrs: u32,
    pub base: u32,
    pub bitmap: *mut u8,
}

/// Which model-specific registers the guest may reach without us.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct kvm_msr_filter {
    pub flags: u32,
    pub ranges: [kvm_msr_filter_range; KVM_MSR_FILTER_MAX_RANGES],
}

/// One model-specific register and its value.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct kvm_msr_entry {
    pub index: u32,
    pub reserved: u32,
    pub data: u64,
}

/// The header of a list of registers. In the kernel's definition `nmsrs` entries follow it
/// directly, and the request numbers are computed from this header alone.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct kvm_msrs {
    pub nmsrs: u32,
    pub pad: u32,
}

/// The most registers [`kvm_msrs_full`] has room for. detvm reads a handful.
pub const MSRS_FULL_LEN: usize = 32;

/// A list of registers with room for [`MSRS_FULL_LEN`] of them: the header, then the entries,
/// laid out as the kernel expects.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct kvm_msrs_full {
    pub header: kvm_msrs,
    pub entries: [kvm_msr_entry; MSRS_FULL_LEN],
}

/// `KVM_GET_MP_STATE` and `KVM_SET_MP_STATE`: 0 for a CPU that runs, 3 for a halted one. A
/// detvm guest's CPU always runs here: with no interrupt controller in the kernel, a `hlt`
/// comes to the monitor as an exit and KVM never parks the CPU itself.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct kvm_mp_state {
    pub mp_state: u32,
}

/// The debug registers: four breakpoint addresses, their status and their control.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct kvm_debugregs {
    pub db: [u64; 4],
    pub dr6: u64,
    pub dr7: u64,
    pub flags: u64,
    pub reserved: [u64; 9],
}

/// The floating-point and vector registers, in the layout the CPU's own `XSAVE` instruction
/// writes: 512 bytes of x87 and SSE state, a 64-byte header, then one area per newer
/// extension.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct kvm_xsave {
    pub region: [u32; 1024],
}

/// One extended control register. Number 0 says which parts of the vector state are in use.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct kvm_xcr {
    pub xcr: u32,
    pub reserved: u32,
    pub value: u64,
}

/// The extended control registers.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct kvm_xcrs {
    pub nr_xcrs: u32,
    pub flags: u32,
    pub xcrs: [kvm_xcr; 16],
    pub padding: [u64; 16],
}

/// What the CPU has been handed and has not acted on yet: an exception, an interrupt, a
/// non-maskable interrupt. Between two instructions this is part of the CPU's state.
///
/// The kernel's definition groups the bytes into small structures. Here they are flat, at
/// the same offsets.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct kvm_vcpu_events {
    pub exception_injected: u8,
    pub exception_nr: u8,
    pub exception_has_error_code: u8,
    pub exception_pending: u8,
    pub exception_error_code: u32,
    pub interrupt_injected: u8,
    pub interrupt_nr: u8,
    pub interrupt_soft: u8,
    pub interrupt_shadow: u8,
    pub nmi_injected: u8,
    pub nmi_pending: u8,
    pub nmi_masked: u8,
    pub nmi_pad: u8,
    pub sipi_vector: u32,
    pub flags: u32,
    pub smi_smm: u8,
    pub smi_pending: u8,
    pub smi_smm_inside_nmi: u8,
    pub smi_latched_init: u8,
    pub triple_fault_pending: u8,
    pub reserved: [u8; 26],
    pub exception_has_payload: u8,
    pub exception_payload: u64,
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
    pub msr: kvm_run_msr,
    pub rdtsc: kvm_run_rdtsc,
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

/// `KVM_EXIT_X86_RDMSR` and `KVM_EXIT_X86_WRMSR`: the guest reached for a model-specific
/// register that KVM leaves to us.
///
/// For a read we put the answer in `data`. For either we may set `error`, and the guest gets
/// a general-protection fault in place of the access.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct kvm_run_msr {
    pub error: u8,
    pub pad: [u8; 7],
    /// Why KVM did not handle the access: one of the `KVM_MSR_EXIT_REASON` bits.
    pub reason: u32,
    pub index: u32,
    pub data: u64,
}

/// `KVM_EXIT_X86_RDTSC`: the guest reads its time-stamp counter, and we say what it shows.
///
/// We put the counter's value in `tsc`. For `rdtscp` the kernel has put the CPU's number, as
/// the guest set it, in `aux`, and we leave it there.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct kvm_run_rdtsc {
    pub tsc: u64,
    pub aux: u32,
    /// 1 for `rdtscp`, 0 for `rdtsc`.
    pub rdtscp: u8,
    pub pad: [u8; 3],
}

// ---- Checks against the kernel's values -----------------------------------------------------

/// The start of a statistics file: where its two tables are.
///
/// The file has four parts. This header. A name for the VM or CPU. A table of descriptors,
/// one per statistic, each [`kvm_stats_desc`] followed by the statistic's name in
/// `name_size` bytes. And the data: the statistics themselves, each one or more `u64`.
/// The header and the descriptors never change, so they are read once. The data is read
/// again whenever fresh numbers are wanted.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct kvm_stats_header {
    pub flags: u32,
    /// How many bytes every name takes, ending zero included.
    pub name_size: u32,
    /// How many statistics there are.
    pub num_desc: u32,
    pub id_offset: u32,
    /// Where the table of descriptors starts in the file.
    pub desc_offset: u32,
    /// Where the data starts in the file.
    pub data_offset: u32,
}

/// One statistic: where its data is, and how many numbers it has. Its name follows.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct kvm_stats_desc {
    pub flags: u32,
    pub exponent: i16,
    /// How many `u64` the statistic has.
    pub size: u16,
    /// Where they are, counted from the start of the data.
    pub offset: u32,
    pub bucket_size: u32,
}

const _: () = {
    assert!(size_of::<kvm_stats_header>() == 24);
    assert!(size_of::<kvm_stats_desc>() == 16);
    assert!(offset_of!(kvm_stats_desc, size) == 6);
    assert!(offset_of!(kvm_stats_desc, offset) == 8);
    assert!(KVM_GET_STATS_FD == 0xAECE);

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
    assert!(size_of::<kvm_dirty_log>() == 16);
    assert!(KVM_GET_DIRTY_LOG == 0x4010_AE42);
    assert!(KVM_SET_TSS_ADDR == 0xAE47);
    assert!(KVM_RUN == 0xAE80);
    assert!(KVM_GET_REGS == 0x8090_AE81);
    assert!(KVM_SET_REGS == 0x4090_AE82);
    assert!(KVM_GET_SREGS == 0x8138_AE83);
    assert!(KVM_SET_SREGS == 0x4138_AE84);

    assert!(request_size(KVM_SET_SREGS) == size_of::<kvm_sregs>());
    assert!(request_size(KVM_RUN) == 0);

    // Milestone M2. The values were printed by a C program built against the headers of
    // Linux 7.0 (`linux/kvm.h`), and are the same in 6.18.
    assert!(size_of::<kvm_enable_cap>() == 104);
    assert!(offset_of!(kvm_enable_cap, args) == 8);
    assert!(offset_of!(kvm_enable_cap, pad) == 40);
    assert!(size_of::<kvm_msr_filter_range>() == 24);
    assert!(offset_of!(kvm_msr_filter_range, nmsrs) == 4);
    assert!(offset_of!(kvm_msr_filter_range, base) == 8);
    assert!(offset_of!(kvm_msr_filter_range, bitmap) == 16);
    assert!(size_of::<kvm_msr_filter>() == 392);
    assert!(offset_of!(kvm_msr_filter, ranges) == 8);
    assert!(size_of::<kvm_msr_entry>() == 16);
    assert!(size_of::<kvm_msrs>() == 8);
    assert!(offset_of!(kvm_msrs_full, entries) == 8);
    assert!(size_of::<kvm_debugregs>() == 128);
    assert!(size_of::<kvm_xsave>() == 4096);
    assert!(size_of::<kvm_xcr>() == 16);
    assert!(size_of::<kvm_xcrs>() == 392);
    assert!(offset_of!(kvm_xcrs, xcrs) == 8);
    assert!(offset_of!(kvm_xcrs, padding) == 264);
    assert!(size_of::<kvm_vcpu_events>() == 64);
    assert!(offset_of!(kvm_vcpu_events, interrupt_injected) == 8);
    assert!(offset_of!(kvm_vcpu_events, nmi_injected) == 12);
    assert!(offset_of!(kvm_vcpu_events, sipi_vector) == 16);
    assert!(offset_of!(kvm_vcpu_events, flags) == 20);
    assert!(offset_of!(kvm_vcpu_events, smi_smm) == 24);
    assert!(offset_of!(kvm_vcpu_events, triple_fault_pending) == 28);
    assert!(offset_of!(kvm_vcpu_events, reserved) == 29);
    assert!(offset_of!(kvm_vcpu_events, exception_has_payload) == 55);
    assert!(offset_of!(kvm_vcpu_events, exception_payload) == 56);
    assert!(offset_of!(kvm_run_msr, reason) == 8);
    assert!(offset_of!(kvm_run_msr, index) == 12);
    assert!(offset_of!(kvm_run_msr, data) == 16);
    assert!(size_of::<kvm_run_rdtsc>() == 16);
    assert!(offset_of!(kvm_run_rdtsc, aux) == 8);
    assert!(offset_of!(kvm_run_rdtsc, rdtscp) == 12);

    assert!(KVM_CHECK_EXTENSION == 0xAE03);
    assert!(KVM_ENABLE_CAP == 0x4068_AEA3);
    assert!(KVM_X86_SET_MSR_FILTER == 0x4188_AEC6);
    assert!(KVM_GET_MSRS == 0xC008_AE88);
    assert!(KVM_GET_VCPU_EVENTS == 0x8040_AE9F);
    assert!(KVM_GET_DEBUGREGS == 0x8080_AEA1);
    assert!(KVM_GET_XSAVE == 0x9000_AEA4);
    assert!(KVM_GET_XSAVE2 == 0x9000_AECF);
    assert!(KVM_GET_XCRS == 0x8188_AEA6);

    // Milestone M7: the calls that put a CPU's state back. Printed the same way.
    assert!(offset_of!(kvm_run, immediate_exit) == 1);
    assert!(size_of::<kvm_mp_state>() == 4);
    assert!(KVM_GET_MP_STATE == 0x8004_AE98);
    assert!(KVM_SET_MP_STATE == 0x4004_AE99);
    assert!(KVM_SET_MSRS == 0x4008_AE89);
    assert!(KVM_SET_VCPU_EVENTS == 0x4040_AEA0);
    assert!(KVM_SET_DEBUGREGS == 0x4080_AEA2);
    assert!(KVM_SET_XSAVE == 0x5000_AEA5);
    assert!(KVM_SET_XCRS == 0x4188_AEA7);
};
