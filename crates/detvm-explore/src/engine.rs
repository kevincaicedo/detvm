//! What the orchestrator needs of a machine, and of the engine that makes machines.
//!
//! A machine runs in bursts. Between two bursts the guest stands still, and that is the
//! only time anything is asked of it or done to it.

use std::fmt;

use detvm_core::twin::Hash;
use detvm_core::{Seeds, Stop};

/// Where a machine stands between two bursts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Point {
    /// The guest's time, in nanoseconds.
    pub now_ns: u64,
    /// W: how much work the guest has done.
    pub work: u64,
    /// How many exits the guest has caused.
    pub exits: u64,
    /// Of the guest's time, how much the clock skipped because the guest had nothing to do.
    pub idle_ns: u64,
}

impl fmt::Display for Point {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "t={}ns exits={} w={}", self.now_ns, self.exits, self.work)
    }
}

/// What the guest has told the monitor so far, as counts. A count that moved between two
/// bursts means that the guest reported something in the burst.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    /// Whether the guest has said that its set-up is complete.
    pub setup_complete: bool,
    /// How many things it has said in all: the length of the run's journal, which
    /// [`Machine::said`] reads.
    pub lines: u64,
    /// How many times an assertion held.
    pub held: u64,
    /// How many times an assertion did not hold.
    pub failed: u64,
    /// The exit code the guest ended the run with, once it has.
    pub exit_code: Option<u8>,
}

/// One machine, on the thread that made it.
pub trait Machine {
    /// The machine at one moment, whole: see [`Engine::Snapshot`].
    type Snapshot;
    /// What is left of a run when the machine is closed: see [`Engine::Record`].
    type Record;
    /// What can go wrong on the host's side.
    type Error;

    /// Runs the guest for one burst. Answers how the run ended, if it did.
    ///
    /// # Errors
    ///
    /// Fails only when the host side fails.
    fn burst(&mut self) -> Result<Option<Stop>, Self::Error>;

    /// Where the machine stands.
    fn point(&self) -> Point;

    /// How far faults have moved the machine's clock on at a stroke, in all (milestone
    /// M9). That time passed for the guest, and the guest spent it on nothing: a run's
    /// budget of time does not count it, or one jump of an hour would end every run it
    /// happens in.
    fn jumped_ns(&self) -> u64 {
        0
    }

    /// What the guest has reported so far.
    fn seen(&self) -> Seen;

    /// What the guest has told the monitor, one line for each thing it said, from the
    /// `from`-th on, counted from 0. A line is what was said and not when: `log TEXT`,
    /// `assertion held: NAME`, `assertion FAILED: NAME`. Two runs that say the same thing
    /// at different times give the same line.
    fn said(&self, from: u64) -> Vec<String>;

    /// Takes a snapshot of the machine as it stands. The machine goes on afterwards as if
    /// nothing had been.
    ///
    /// Answers `None` when the machine is not at a place where it can be saved whole. The
    /// next burst boundary almost always is one.
    ///
    /// # Errors
    ///
    /// Fails only when the host side fails.
    fn snapshot(&mut self) -> Result<Option<Self::Snapshot>, Self::Error>;

    /// Puts a snapshot back: the machine is what it was when the snapshot was taken. The
    /// snapshot is one of this machine's, or of the machine it is a branch of.
    ///
    /// With `seeds` the machine goes another way from there than it went the first time,
    /// and the same seeds give the same way again.
    ///
    /// # Errors
    ///
    /// Fails only when the host side fails.
    fn restore(&mut self, to: &Self::Snapshot, seeds: Option<Seeds>) -> Result<(), Self::Error>;

    /// Ends the machine's run, which ended with `stop`, and gives its record.
    ///
    /// The machine itself stays. Its run is over, and nothing of it is left to ask for:
    /// the one thing still to do with it is to make it the machine of another run, with
    /// [`Engine::rebase`].
    ///
    /// # Errors
    ///
    /// Fails only when the host side fails.
    fn finish(&mut self, stop: Stop) -> Result<Self::Record, Self::Error>;
}

/// What makes machines: one guest, and the way to boot it and to branch it.
///
/// An engine is shared by every worker. A machine is not: it stays on the thread that
/// made it.
pub trait Engine: Send + Sync + 'static {
    /// The machines it makes.
    type Machine: Machine<Snapshot = Self::Snapshot, Record = Self::Record, Error = Self::Error>;
    /// A machine at one moment, whole. Plain data: any thread may hold it.
    type Snapshot: Send + Sync + 'static;
    /// A snapshot made ready to branch, on any thread and any number of times.
    type Sealed: Send + Sync + 'static;
    /// What is left of a run: enough to say whether two runs were the same run.
    type Record: Send + 'static;
    /// What can go wrong on the host's side.
    type Error: Send + 'static;

    /// Boots the guest: a new machine at its first instruction, on the calling thread,
    /// which is to stay on CPU `cpu`.
    ///
    /// # Errors
    ///
    /// Fails only when the host side fails.
    fn boot(&self, cpu: usize) -> Result<Self::Machine, Self::Error>;

    /// Makes a snapshot ready to branch.
    ///
    /// # Errors
    ///
    /// Fails only when the host side fails.
    fn seal(&self, snapshot: &Self::Snapshot) -> Result<Self::Sealed, Self::Error>;

    /// Starts a branch: a new machine on the calling thread, which is to stay on CPU
    /// `cpu`, as the sealed snapshot holds it.
    ///
    /// Without `seeds` the branch does what the first machine did from there. With them
    /// it goes its own way, and the same seeds give the same way again.
    ///
    /// # Errors
    ///
    /// Fails only when the host side fails.
    fn branch(
        &self,
        from: &Self::Sealed,
        cpu: usize,
        seeds: Option<Seeds>,
    ) -> Result<Self::Machine, Self::Error>;

    /// Makes a machine whose run is over into a branch: the machine [`Engine::branch`]
    /// would have made new from `from` with `seeds`, in the place of the old one. The
    /// machine is one of this engine's, on the thread that made it.
    ///
    /// The run that follows is the run of a new branch, exit for exit. What it saves is
    /// the host's time: a new machine has to be made and the old one taken apart, and
    /// under KVM those two cost more than a short run does.
    ///
    /// # Errors
    ///
    /// Fails only when the host side fails. The machine is then good for nothing.
    fn rebase(
        &self,
        machine: &mut Self::Machine,
        from: &Self::Sealed,
        seeds: Option<Seeds>,
    ) -> Result<(), Self::Error>;

    /// How many bytes of the host's memory a sealed snapshot holds for as long as it is
    /// kept. The same for the same snapshot on every host.
    fn size(&self, sealed: &Self::Sealed) -> u64;

    /// One hash that stands for where a run ended: the machine's whole state then, how
    /// the run stopped, and how much the guest had done. Two runs that came to the same
    /// end have the same, whether the machine was booted or began as a branch.
    fn fingerprint(&self, record: &Self::Record) -> Hash;
}
