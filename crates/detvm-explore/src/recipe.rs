//! The path of a run through the tree, and the replay of it from the boot.
//!
//! A run of a campaign began at a node, and the node was left by a run that began at
//! another, back to the root, which the first machine came to from its boot. Written
//! down, that is a list of steps: with these seeds, as far as this place. A machine that
//! is booted and taken through the steps does what the run did, exit for exit, and ends
//! where the run ended.
//!
//! A place is named by its count of exits. A burst is a fixed number of exits, so a count
//! names a burst boundary exactly, and the machine's time and work there are checked
//! against what the path says. The replay gives the machine its seeds where it stands,
//! and the campaign gave them to a branch of a sealed snapshot. Those are the same thing
//! by milestone M7: a snapshot put back with seeds is a branch with them.
//!
//! This is the part of a recipe that does not depend on what the guest is. The files of
//! the guest and the options of its machine belong to whoever makes the engine.

use std::fmt;

use detvm_core::twin::Hash;
use detvm_core::{Seeds, Stop};

use crate::command::{Command, Error, MachineId, Reply, Until, Why};
use crate::engine::{Engine, Point};
use crate::run::{End, Verdict, verdict};
use crate::worker::Worker;

/// One step of a path: with these seeds, as far as this place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Step {
    /// The seeds. Without them the machine goes on with the ones it has.
    pub seeds: Option<Seeds>,
    /// Where the step ends: where a node's snapshot was taken.
    pub to: Point,
}

/// The way from the boot to the end of one run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Path {
    /// Where the first machine stood when the root's snapshot was taken.
    pub root: Point,
    /// From the root to the node the run began at, node by node.
    pub steps: Vec<Step>,
    /// The run's own seeds, from that node on.
    pub last: Option<Seeds>,
    /// How many things the guest had said at that node.
    pub lines: u64,
    /// Where the run ended: how far the last stretch goes.
    pub end: Point,
}

/// What a run came to: in the campaign, and again in a replay. A replay was the run when
/// the two are equal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ending {
    /// How the run went.
    pub verdict: Verdict,
    /// Where it ended.
    pub end: Point,
    /// What stands for its end: see [`Engine::fingerprint`].
    pub fingerprint: Hash,
}

/// Why a replay did not get to the end of its path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Astray<E> {
    /// A worker could not do what it was asked.
    Worker(Error<E>),
    /// The machine was not where the path says it is after a step. Step 0 is the way from
    /// the boot to the root.
    Elsewhere {
        /// Which step.
        step: usize,
        /// Where the path says.
        wanted: Point,
        /// Where the machine was.
        found: Point,
    },
    /// The guest's run ended before the path did.
    Ended {
        /// In which step.
        step: usize,
        /// How.
        stop: Stop,
    },
}

impl<E: fmt::Display> fmt::Display for Astray<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Worker(error) => write!(f, "{error}"),
            Self::Elsewhere { step, wanted, found } => write!(
                f,
                "after step {step} the machine is not where the path says: it is at {found}, \
                 and the path says {wanted}"
            ),
            Self::Ended { step, stop } => {
                write!(f, "the guest's run ended in step {step}, before the path did: {stop}")
            }
        }
    }
}

impl<E: fmt::Debug + fmt::Display> std::error::Error for Astray<E> {}

impl<E> From<Error<E>> for Astray<E> {
    fn from(error: Error<E>) -> Self {
        Self::Worker(error)
    }
}

/// Boots the guest on `worker` and takes it along `path`. Answers what the run came to
/// this time, to be compared with what it came to in the campaign, and the record of the
/// whole run from the boot.
///
/// # Errors
///
/// Fails when the worker fails, and when the machine leaves the path before its last
/// stretch: after a step it is not where the path says, or its run is over.
pub fn replay<E: Engine>(
    engine: &E,
    worker: &Worker<E>,
    path: &Path,
) -> Result<(Ending, E::Record), Astray<E::Error>> {
    let machine = worker.boot()?;
    let gone = along(worker, machine, path);
    // The machine is closed whatever happened: a worker keeps what nobody closes.
    let seen = worker.look(machine);
    let said = worker.said(machine, path.lines);
    let record = worker.close(machine);
    let (end, (point, seen, _), said, record) = (gone?, seen?, said?, record?);

    let broken = said.iter().find_map(|line| line.strip_prefix("assertion FAILED: "));
    let ending = Ending {
        verdict: verdict(seen.failed > 0, broken.map(str::to_owned), end),
        end: point,
        fingerprint: engine.fingerprint(&record),
    };
    Ok((ending, record))
}

/// Runs a machine to the place `to`, which is `step` steps into the path.
fn stretch<E: Engine>(
    worker: &Worker<E>,
    machine: MachineId,
    step: usize,
    here: Point,
    to: Point,
) -> Result<(), Astray<E::Error>> {
    let mut found = here;
    if to.exits > here.exits {
        let until = Until::Exits(to.exits - here.exits);
        let run = Command::Run { machine, until, at_most_ns: None };
        let Reply::Ran(ran) = worker.ask(run)? else { return Err(Error::Confused.into()) };
        if let Why::Ended(stop) = ran.why {
            return Err(Astray::Ended { step, stop });
        }
        found = ran.point;
    }
    if found == to { Ok(()) } else { Err(Astray::Elsewhere { step, wanted: to, found }) }
}

/// The way itself: to the root, through the steps, and the last stretch to the end.
fn along<E: Engine>(
    worker: &Worker<E>,
    machine: MachineId,
    path: &Path,
) -> Result<End, Astray<E::Error>> {
    let (start, _, _) = worker.look(machine)?;
    stretch(worker, machine, 0, start, path.root)?;
    let mut here = path.root;
    for (index, step) in path.steps.iter().enumerate() {
        if let Some(seeds) = step.seeds {
            worker.reseed(machine, seeds)?;
        }
        stretch(worker, machine, index + 1, here, step.to)?;
        here = step.to;
    }

    // The last stretch is the run itself. It goes as far as the run went: to the guest's
    // end of it, or to where the run's budget of time cut it off.
    if let Some(seeds) = path.last {
        worker.reseed(machine, seeds)?;
    }
    if path.end.exits <= here.exits {
        return Ok(End::OutOfTime);
    }
    let until = Until::Exits(path.end.exits - here.exits);
    let run = Command::Run { machine, until, at_most_ns: None };
    let Reply::Ran(ran) = worker.ask(run)? else { return Err(Error::Confused.into()) };
    Ok(match ran.why {
        Why::Ended(stop) => End::Guest(stop),
        _ => End::OutOfTime,
    })
}
