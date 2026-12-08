//! The orchestrator: one program that drives many machines (milestone M8).
//!
//! A campaign tries many runs of one guest at once. Each run is a machine on a thread of
//! its own, and what the orchestrator wants of a machine it says in one type, a
//! [`Command`]: run for a while, take a snapshot, go back to one, branch.
//!
//! * [`engine`] is what the orchestrator needs to know of a machine, as two traits. The
//!   rest of the crate is written against them and knows nothing of KVM.
//! * [`command`] is the commands and their replies.
//! * [`worker`] is a thread that owns machines and serves commands for them. **A command
//!   is served between two bursts and never inside one:** the guest stands still, at a
//!   place where a state hash is taken, whenever anything is done to it.
//! * [`run`] is one run of a campaign, driven by commands: a branch of a snapshot, from
//!   there to the end of the test, with a verdict.
//! * [`campaign`] is the search: a tree of snapshots, and runs planned in generations
//!   from the campaign's seed. **The results of a generation are taken in the order of
//!   its plan,** so the same seed gives the same campaign on one worker and on eight.
//! * [`recipe`] is the path of a run through the tree, and the replay of it from the boot.
//! * [`toy`] is a machine made of arithmetic. The orchestrator's own logic is tried on it,
//!   on any system and without a guest.
//! * [`kvm`] is the real thing: machines under KVM, on Linux.
//!
//! Nothing in this crate reads the host's clock. What a campaign does must follow from
//! its seed and from what its guests did, and from nothing else.

#![forbid(unsafe_code)]

pub mod campaign;
pub mod command;
pub mod engine;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub mod kvm;
pub mod recipe;
pub mod run;
pub mod toy;
pub mod worker;

pub use campaign::{
    Campaign, NodeLine, Options, Order, Report, Root, RunLine, Search, Stuck, explore,
};
pub use command::{Command, Error, MachineId, Ran, Reply, Until, Why};
pub use engine::{Engine, Machine, Point, Seen};
pub use recipe::{Astray, Ending, Path, Step, replay};
pub use run::{Candidate, Failure, Outcome, Task, Verdict, drive, feature};
pub use worker::{Answer, Fallible, Pending, Worker};
