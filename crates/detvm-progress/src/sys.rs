//! The kernel's interface to performance counters, written out by hand.
//!
//! This is the part of `include/uapi/linux/perf_event.h` that detvm uses. The names are the
//! kernel's, so they can be searched for in `man perf_event_open`.
//!
//! The structure is pure data, so this module builds on every machine. The checks at the
//! bottom compare its layout with the kernel's.

#![allow(non_camel_case_types, missing_docs)]

use std::mem::{offset_of, size_of};

/// What `perf_event_open` is told about the counter it should create.
///
/// This is the first published version of the structure, 64 bytes. The kernel has added
/// fields after it since, and reads a shorter structure as one with zeroes there. Every
/// field detvm sets is in these 64 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct perf_event_attr {
    /// Which counting unit the event belongs to: one of the fixed numbers below, or the
    /// number a unit publishes in `/sys/bus/event_source/devices/<name>/type`.
    pub type_: u32,
    /// The size of this structure, so the kernel knows which version it is reading.
    pub size: u32,
    /// The event, in the unit's own encoding.
    pub config: u64,
    /// For a sampling event: how many events pass between two samples.
    pub sample_period: u64,
    pub sample_type: u64,
    /// What a `read` of the counter returns besides the count.
    pub read_format: u64,
    /// The switches, one bit each. See the `FLAG_` constants.
    pub flags: u64,
    pub wakeup_events: u32,
    pub bp_type: u32,
    pub config1: u64,
}

/// The size of [`perf_event_attr`]: the kernel's `PERF_ATTR_SIZE_VER0`.
pub const PERF_ATTR_SIZE_VER0: u32 = 64;

/// An event every CPU has under one name, such as "instructions". The kernel translates it.
pub const PERF_TYPE_HARDWARE: u32 = 0;
/// An event in the CPU's own encoding: the event number in bits 0 to 7 and the unit mask in
/// bits 8 to 15, on Intel and AMD alike.
pub const PERF_TYPE_RAW: u32 = 4;

/// For [`PERF_TYPE_HARDWARE`]: CPU cycles.
pub const PERF_COUNT_HW_CPU_CYCLES: u64 = 0;
/// For [`PERF_TYPE_HARDWARE`]: cycles of a clock that does not change with the CPU's speed.
pub const PERF_COUNT_HW_REF_CPU_CYCLES: u64 = 9;

/// `read` also returns how long the event has been enabled, in nanoseconds.
pub const PERF_FORMAT_TOTAL_TIME_ENABLED: u64 = 1 << 0;
/// `read` also returns how long the event has been on a hardware counter. When this is less
/// than the time enabled, the kernel shared the counter out and the count is not complete.
pub const PERF_FORMAT_TOTAL_TIME_RUNNING: u64 = 1 << 1;

/// The event starts switched off.
pub const FLAG_DISABLED: u64 = 1 << 0;
/// The event must be on a hardware counter whenever its thread runs. If the kernel cannot
/// arrange that, the event goes into an error state, and a `read` returns nothing. Without
/// this switch the kernel may take turns between events, and a count is then an estimate.
pub const FLAG_PINNED: u64 = 1 << 2;
/// Do not count in user mode.
pub const FLAG_EXCLUDE_USER: u64 = 1 << 4;
/// Do not count in kernel mode.
pub const FLAG_EXCLUDE_KERNEL: u64 = 1 << 5;
/// Do not count in the hypervisor. On x86 this means nothing: the host's kernel is "kernel".
pub const FLAG_EXCLUDE_HV: u64 = 1 << 6;
/// Do not count while the CPU runs the host: count in guest mode only. On Intel the kernel
/// does this by having the CPU itself switch the counter on at every entry into the guest
/// and off at every exit, in the same step as the entry and the exit.
pub const FLAG_EXCLUDE_HOST: u64 = 1 << 19;
/// Do not count while the CPU runs a guest.
pub const FLAG_EXCLUDE_GUEST: u64 = 1 << 20;

/// For the `flags` argument of `perf_event_open`: close the descriptor in a program this
/// one starts.
pub const PERF_FLAG_FD_CLOEXEC: u64 = 1 << 3;

/// The `ioctl` that sets a counter's period: how many events pass between two interrupts.
/// It takes a pointer to a `u64`. In the kernel's header it is `_IOW('$', 4, __u64)`.
pub const PERF_EVENT_IOC_PERIOD: u32 = 0x4008_2404;

/// For `fcntl`: which signal the kernel sends when a descriptor has news. From the kernel's
/// `asm-generic/fcntl.h`, like the three below. The `libc` crate does not have them.
pub const F_SETSIG: i32 = 10;
/// For `fcntl`: who gets that signal, given as an [`f_owner_ex`].
pub const F_SETOWN_EX: i32 = 15;
/// For [`f_owner_ex`]: one thread, by its thread id, and no other thread of its process.
pub const F_OWNER_TID: i32 = 0;

/// Who gets the signals of a descriptor.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct f_owner_ex {
    /// What kind of owner `pid` names: [`F_OWNER_TID`] for a thread.
    pub type_: i32,
    pub pid: i32,
}

/// What a `read` returns with both `PERF_FORMAT_TOTAL_TIME_` switches on.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct read_format {
    pub value: u64,
    pub time_enabled: u64,
    pub time_running: u64,
}

const _: () = {
    assert!(size_of::<perf_event_attr>() == PERF_ATTR_SIZE_VER0 as usize);
    assert!(offset_of!(perf_event_attr, config) == 8);
    assert!(offset_of!(perf_event_attr, sample_period) == 16);
    assert!(offset_of!(perf_event_attr, read_format) == 32);
    assert!(offset_of!(perf_event_attr, flags) == 40);
    assert!(offset_of!(perf_event_attr, wakeup_events) == 48);
    assert!(offset_of!(perf_event_attr, config1) == 56);
    assert!(size_of::<read_format>() == 24);
    assert!(size_of::<f_owner_ex>() == 8);
};
