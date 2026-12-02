//! The parts of detvm that never touch the host.
//!
//! This crate makes no system call and knows nothing about KVM. It sees the virtual CPU only
//! through the [`Vcpu`] trait, so the same logic runs on a real CPU (`detvm-kvm`) and on a
//! scripted one ([`scripted::ScriptedVcpu`]) that replays a list of exits. That is what lets
//! the monitor's logic be tested on a machine without KVM.
//!
//! Nothing here may read a clock, ask for randomness or start a thread. Whatever reaches the
//! guest must come from the guest's own past or from an input we chose.

#![forbid(unsafe_code)]

pub mod clock;
pub mod devices;
pub mod exit;
pub mod guest;
pub mod machine;
pub mod scripted;
pub mod trace;
pub mod twin;

pub use clock::{Clock, ManualClock};
pub use devices::{Board, FirstBoard, PortIo};
pub use exit::{Exit, Regs, Vcpu};
pub use machine::{Stop, run};
pub use trace::{ExitKind, Trace, TraceEvent};
pub use twin::{Difference, RunRecord, first_difference};
