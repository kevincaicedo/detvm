//! A virtual CPU on Linux KVM.
//!
//! KVM is the part of the Linux kernel that runs guest code on the real CPU. A program talks
//! to it through three file descriptors, each obtained from the one before:
//!
//! 1. `/dev/kvm`, the whole system: "which version are you?", "create a virtual machine".
//! 2. A **VM**: its memory, and "create a virtual CPU".
//! 3. A **vCPU**: its registers, and "run".
//!
//! "Run" is one system call, `KVM_RUN`. It returns when the guest does something the kernel
//! cannot finish alone, such as writing to an I/O port. That return is a *VM exit*. The kernel
//! describes the exit in a page of memory it shares with us, and we handle it and call
//! `KVM_RUN` again. The whole monitor is that loop.
//!
//! This crate talks to KVM by hand: the request numbers and structures are in [`sys`], copied
//! from the kernel's interface and checked against its values when the crate is built, and
//! every call is a plain `ioctl`.
//!
//! Everything except [`sys`] exists only on Linux on x86-64.

pub mod sys;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod count;
mod leaky_clock;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod linux;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod machines;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod ram;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod stall;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod stats;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod stops;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use count::{CountPlan, CountReport, Tally, WrongRound, count};
pub use leaky_clock::LeakyClock;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use linux::{
    CpuState, Error, Kvm, KvmVcpu, Pmu, Stepped, Stops, Vm, cores_for_guests, is_small_core,
    pin_to_cpu,
};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use machines::{
    CHECKPOINT_EVERY, Counter, FLAT_RAM_LEN, FLAT64_RAM_LEN, HostReport, LinuxBoot, Machine, Setup,
    Work, branch_machine, check_memory, flat_machine, flat_machine_with_ram, linux_machine, on_cpu,
    record_flat, record_flat_on, run_flat, run_flat64, with_memory,
};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use ram::{DirtyPages, GuestRam, MemoryTracker, SealedMemory};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use stall::StallGuard;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use stats::{HostExits, VcpuStats};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use stops::{Gaps, StopPlan, StopReport, WrongStop, stops};
