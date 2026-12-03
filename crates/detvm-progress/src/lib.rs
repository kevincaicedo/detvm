//! Counting the work a guest has done.
//!
//! detvm's guest time is a function of **W**, the guest's work: how many instructions (or
//! conditional branches) the guest has finished. W comes from a hardware counter of the CPU,
//! set up so that it runs only while the CPU is in guest mode. Whatever the host does in
//! between, an interrupt, a page fault, the monitor's own code, is not counted.
//!
//! Three things live here:
//!
//! - [`GuestCounter`]: the counter itself. It counts in one of two units, instructions or
//!   conditional branches: [`detvm_core::WorkUnit`].
//! - [`HostCpu`]: which CPU this is. A count is exact on one model with one microcode, as
//!   far as an experiment can show, so every record of a run names both.
//! - [`Meter`] and [`Storm`]: tools for experiment E1, which asks whether the count is
//!   exact. They measure and disturb, and never reach a guest.
//! - [`measured`]: what E1 found on the CPUs it has been run on.
//!
//! The kernel's interface is `perf_event_open`, written out by hand in [`sys`]. Everything
//! except [`sys`] exists only on Linux on x86-64.
//!
//! Milestone M5 adds the other half of this crate's name: stopping the guest at a chosen W.

pub mod sys;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod counter;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod host;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod measured;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use counter::{Error, GuestCounter, Meter, Scope, Storm};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use host::{CoreKind, HostCpu};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use measured::{Measured, measured};
