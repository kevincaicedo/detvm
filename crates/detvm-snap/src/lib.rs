//! Snapshots: a running machine saved, put back, and branched.
//!
//! A snapshot is everything a machine is at one moment, so that it can be that machine
//! again: the CPU's registers, every device with what it has in flight, the clock, the
//! queue of events to come, the generators, the count of the guest's work, and all of
//! memory. Saving one and going back to it turns one long run into a tree of states to
//! explore (milestone M7).
//!
//! * [`image`] is the memory of a snapshot: copies of pages, shared between snapshots, so
//!   that a snapshot costs what changed since the last one and not the size of memory.
//!   It is plain data, and builds and is tested on any machine.
//! * [`Snapshots`] takes snapshots of a machine under KVM and puts them back **in place**:
//!   the same VM goes back to an earlier state, and only the pages that differ are
//!   written.
//! * [`Sealed`] is a snapshot made ready to **branch**: its memory is in a sealed file,
//!   and any number of new VMs map it privately and go on from there, each on its own
//!   thread and core, each with seeds of its own.
//! * A **power cut** (milestone M9) is a snapshot put back in part: the CPU and the
//!   memory of the machine before its first instruction, with the disks and the clock of
//!   the machine as it stands. See [`Snapshots::power_cycle`].

#![forbid(unsafe_code)]

pub mod image;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod machine;

pub use image::{MemoryImage, PageCopy};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use machine::{
    Branch, Forget, PutBack, Sealed, Snapshot, Snapshots, Taken, record_through_power_cuts,
};

/// The seeds of a branch that is to go its own way.
pub use detvm_core::Seeds;
