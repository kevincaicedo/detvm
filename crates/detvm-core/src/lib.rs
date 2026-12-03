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
pub mod events;
pub mod exit;
pub mod guest;
pub mod machine;
pub mod msr;
pub mod scripted;
pub mod seed;
pub mod state;
pub mod trace;
pub mod twin;
pub mod work;

pub use clock::{Clock, ManualClock, VirtualClock};
pub use devices::{Board, FirstBoard, PortIo};
pub use events::{EventId, EventQueue};
pub use exit::{Exit, MsrReply, Regs, StatePart, Vcpu};
pub use machine::{Stop, run, run_counted};
pub use seed::Seed;
pub use state::StateBytes;
pub use trace::{ExitKind, Trace, TraceEvent};
pub use twin::{Checkpoint, Difference, Recording, RunRecord, first_difference, record};
pub use work::{Pace, WorkUnit};
