//! What an orchestrator asks of a machine, and what comes back.
//!
//! Every command goes to the worker that owns the machine, and the worker serves it
//! between two bursts. Most commands find the machine at rest. Three are also served in
//! the middle of a run, at its next burst boundary: [`Command::Stop`], [`Command::Look`]
//! and [`Command::Snapshot`]. Any other command for a machine that is running waits for
//! the run to end.
//!
//! Two things that a list of commands might be expected to have are not commands:
//!
//! * **Dropping a snapshot.** A snapshot is a value. Whoever holds the last copy lets go
//!   of it, and the pages it alone held are freed.
//! * **Choosing a thread.** A machine belongs to the worker that made it. To have it on
//!   another worker, seal a snapshot of it and branch there.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use detvm_core::{Seeds, Stop};

use crate::engine::{Engine, Point, Seen};

/// The name of a machine on its worker. Another worker does not know it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MachineId(pub(crate) u64);

impl fmt::Display for MachineId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "machine {}", self.0)
    }
}

/// How far a run is to go. A run stops at a burst boundary: the first one at which what
/// is asked for holds. It is always at least one burst long.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Until {
    /// This many bursts.
    Bursts(u64),
    /// The guest's time has moved on by this many nanoseconds.
    Time(u64),
    /// The guest has done this much more work.
    Work(u64),
    /// The guest has caused this many more exits. A burst is a fixed number of exits, so
    /// this names a burst boundary exactly: it is how a recipe says where a snapshot was
    /// taken.
    Exits(u64),
    /// The guest had nothing to do, and its clock skipped this many nanoseconds or more
    /// within one burst.
    Idle(u64),
    /// The guest has told the monitor something: a line for the journal, an assertion,
    /// that its set-up is complete.
    Reports,
    /// The guest has said something that is news to a campaign ([`crate::run::is_news`]).
    /// What a guest says that is not costs the campaign nothing: the worker reads it and
    /// runs on.
    News(Arc<Known>),
    /// The guest has said that its set-up is complete.
    SetupComplete,
    /// The run is over.
    End,
}

/// What a campaign knows that its guest can say: each thing with the guest's time before
/// which it is worth hearing again, because the place would be an earlier one than the
/// campaign has. 0 is never.
pub type Known = BTreeMap<String, u64>;

/// Why a run stopped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Why {
    /// What was asked for holds.
    Reached,
    /// The run is over, and this is how it ended.
    Ended(Stop),
    /// The guest's time ran out before what was asked for held.
    OutOfTime,
    /// A [`Command::Stop`] arrived.
    Stopped,
}

/// What a run came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ran {
    /// Why it stopped.
    pub why: Why,
    /// How many bursts it was.
    pub bursts: u64,
    /// Where the machine stands now.
    pub point: Point,
    /// What the guest has reported by now.
    pub seen: Seen,
    /// How far faults made the machine's clock jump while it ran: time of the guest's
    /// that a budget leaves out. See [`crate::engine::Machine::jumped_ns`].
    pub jumped_ns: u64,
}

/// What an orchestrator asks of a worker.
pub enum Command<E: Engine> {
    /// Boot the guest: a new machine, at rest before its first instruction.
    Boot,
    /// Start a new machine as a branch of a sealed snapshot, with seeds of its own or
    /// with the first machine's.
    Branch {
        /// The snapshot to go on from.
        from: Arc<E::Sealed>,
        /// The branch's seeds. Without them it does what the first machine did.
        seeds: Option<Seeds>,
    },
    /// Run a machine. The reply comes when the run has stopped.
    Run {
        /// The machine.
        machine: MachineId,
        /// How far.
        until: Until,
        /// The most of the guest's time the run may take, in nanoseconds.
        at_most_ns: Option<u64>,
    },
    /// Stop a machine's run at its next burst boundary. The run's own reply then says
    /// [`Why::Stopped`]. A machine at rest stays at rest.
    Stop {
        /// The machine.
        machine: MachineId,
    },
    /// Say where a machine stands and what its guest has reported.
    Look {
        /// The machine.
        machine: MachineId,
    },
    /// Say what a machine's guest has told the monitor, from the `from`-th thing on.
    Said {
        /// The machine.
        machine: MachineId,
        /// How many of the things it said to leave out, from the first.
        from: u64,
    },
    /// Take a snapshot of a machine. In the middle of a run it is taken at the next burst
    /// boundary, and the run goes on as if nothing had been.
    ///
    /// Where the machine cannot be saved whole, the snapshot is taken at the first burst
    /// boundary after it where it can. The reply says where that was.
    Snapshot {
        /// The machine.
        machine: MachineId,
    },
    /// Put a snapshot back into a machine: one of its own, or of the machine it is a
    /// branch of.
    Restore {
        /// The machine.
        machine: MachineId,
        /// The snapshot.
        to: Arc<E::Snapshot>,
        /// Seeds to go another way with from there. Without them the machine does again
        /// what it did the first time.
        seeds: Option<Seeds>,
    },
    /// Give a machine other seeds from where it stands: it goes another way from here.
    Seeds {
        /// The machine.
        machine: MachineId,
        /// The seeds.
        seeds: Seeds,
    },
    /// Make a snapshot ready to branch. This is work for a worker because it costs what
    /// the snapshot holds, and so that many can be sealed at once.
    Seal {
        /// The snapshot.
        snapshot: Arc<E::Snapshot>,
    },
    /// End a machine. The reply is the record of its run.
    Close {
        /// The machine.
        machine: MachineId,
    },
}

impl<E: Engine> Command<E> {
    /// The machine the command is for, when it is for one that exists.
    #[must_use]
    pub fn machine(&self) -> Option<MachineId> {
        match self {
            Self::Boot | Self::Branch { .. } | Self::Seal { .. } => None,
            Self::Run { machine, .. }
            | Self::Stop { machine }
            | Self::Look { machine }
            | Self::Said { machine, .. }
            | Self::Snapshot { machine }
            | Self::Restore { machine, .. }
            | Self::Seeds { machine, .. }
            | Self::Close { machine } => Some(*machine),
        }
    }
}

/// What a worker answers.
pub enum Reply<E: Engine> {
    /// To [`Command::Boot`] and [`Command::Branch`]: the new machine's name.
    Machine(MachineId),
    /// To [`Command::Run`], when the run has stopped.
    Ran(Ran),
    /// To [`Command::Stop`].
    Stopping {
        /// Whether the machine was running. If so, its run stops at this burst boundary.
        was_running: bool,
    },
    /// To [`Command::Look`].
    Seen {
        /// Where the machine stands.
        point: Point,
        /// What its guest has reported.
        seen: Seen,
        /// Whether the machine is in the middle of a run.
        running: bool,
    },
    /// To [`Command::Said`]: one line for each thing, without its time.
    Said(Vec<String>),
    /// To [`Command::Snapshot`].
    Snapshot {
        /// The snapshot.
        snapshot: Arc<E::Snapshot>,
        /// Where the machine stood when it was taken.
        point: Point,
    },
    /// To [`Command::Restore`]: where the machine stands now.
    Restored(Point),
    /// To [`Command::Seeds`]: where the machine stood when it got them.
    Reseeded(Point),
    /// To [`Command::Seal`].
    Sealed(Arc<E::Sealed>),
    /// To [`Command::Close`]: the record of the machine's run.
    Closed(E::Record),
}

/// Why a command was not carried out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error<E> {
    /// The host's side failed.
    Engine(E),
    /// The worker has no machine of this name.
    NoMachine(MachineId),
    /// The machine's run is over, and this is how it ended. Only [`Command::Restore`],
    /// [`Command::Look`], [`Command::Said`] and [`Command::Close`] still mean something
    /// for it.
    Over(Stop),
    /// The worker is gone: its thread ended, or failed.
    Gone,
    /// The worker answered with the reply to another command. A fault in this crate.
    Confused,
}

impl<E: fmt::Display> fmt::Display for Error<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Engine(error) => write!(f, "{error}"),
            Self::NoMachine(machine) => write!(f, "the worker has no {machine}"),
            Self::Over(stop) => write!(f, "the machine's run is over ({stop})"),
            Self::Gone => f.write_str("the worker is gone"),
            Self::Confused => f.write_str("the worker answered another command"),
        }
    }
}

impl<E: fmt::Debug + fmt::Display> std::error::Error for Error<E> {}
