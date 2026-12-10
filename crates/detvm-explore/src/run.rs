//! One run of a campaign: a branch of a snapshot, from there to the end of the test.
//!
//! The run is driven by commands, from any thread, on the worker that will own its
//! machine. It stops wherever the guest tells the monitor something that the campaign had
//! not seen when it planned the run, and a snapshot is taken there: a place a later run
//! can go on from.
//!
//! Nothing here follows from how fast the host was. A run stops at burst boundaries that
//! the guest decides, by what it reports and by its own time, so the same task gives the
//! same outcome on every worker.

use std::fmt;
use std::sync::Arc;

use detvm_core::twin::Hash;
use detvm_core::{Seeds, Stop};

use crate::command::{Command, Error, Known, MachineId, Reply, Until, Why};
use crate::engine::{Engine, Point};
use crate::worker::{Fallible, Worker};

/// The most places at which one run leaves a snapshot. A guest that says something new
/// with every line it writes would otherwise leave one for every line.
pub const MOST_CANDIDATES: usize = 4;

/// What a search can steer by, of a line the guest's reports left: the line itself when
/// it is one the guest's programs chose to write, a line for the log or an assertion that
/// held or did not. The rest is the same in every run or different in every run: that
/// set-up is complete, the exit code, a random number the guest asked for.
#[must_use]
pub fn feature(line: &str) -> Option<&str> {
    (line.starts_with("log ") || line.starts_with("assertion ")).then_some(line)
}

/// Whether a line the guest's reports left is news to a campaign that knows `known`, at
/// `now_ns` of the guest's time: something a search steers by that the campaign has not
/// heard, or has heard only at later places than this one.
#[must_use]
pub fn is_news(line: &str, known: &Known, now_ns: u64) -> bool {
    feature(line).is_some() && known.get(line).is_none_or(|&before| now_ns < before)
}

/// How a run went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The guest ended the test with exit code 0, and every assertion it reported held.
    Passed,
    /// Anything else.
    Failed(Failure),
}

/// Why a run counts as failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// An assertion did not hold. The name is that of the first one.
    Assertion(String),
    /// The guest ended the test with this exit code, which is not 0.
    ExitCode(u8),
    /// The run stopped, and not because the guest ended the test: a halt, a reset, a
    /// shutdown, a limit of the monitor's.
    Stopped(Stop),
    /// The test did not end within the run's budget of the guest's time.
    OutOfTime,
}

impl fmt::Display for Verdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Passed => f.write_str("passed"),
            Self::Failed(failure) => write!(f, "FAILED: {failure}"),
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Assertion(name) => write!(f, "an assertion did not hold: {name}"),
            Self::ExitCode(code) => write!(f, "the test ended with exit code {code}"),
            Self::Stopped(stop) => write!(f, "the guest stopped before the test ended: {stop}"),
            Self::OutOfTime => f.write_str("the test did not end within its budget of time"),
        }
    }
}

/// One run, as a campaign plans it.
pub struct Task<E: Engine> {
    /// The sealed snapshot the run begins at.
    pub from: Arc<E::Sealed>,
    /// Where the machine stood when that snapshot was taken.
    pub at: Point,
    /// How many things the guest had said by then.
    pub lines: u64,
    /// The run's seeds. Without them the run does what the first machine did.
    pub seeds: Option<Seeds>,
    /// How much of the guest's time the run may take, from the snapshot on.
    pub budget_ns: u64,
    /// What the campaign knew when it planned the run.
    pub known: Arc<Known>,
    /// Whether to take a snapshot where the guest says something that is news.
    pub keep: bool,
}

/// A place in a run that a later run could go on from: the guest had just said something
/// that the campaign did not know.
pub struct Candidate<E: Engine> {
    /// The machine there.
    pub snapshot: Arc<E::Snapshot>,
    /// Where it stood.
    pub point: Point,
    /// How many things the guest had said by then.
    pub lines: u64,
    /// What it said that was news, since the run's last such place: things the campaign
    /// had not heard, and things it had heard only at later places.
    pub news: Vec<String>,
}

/// What a run came to.
pub struct Outcome<E: Engine> {
    /// How it went.
    pub verdict: Verdict,
    /// Where it ended.
    pub end: Point,
    /// What stands for its end: see [`Engine::fingerprint`].
    pub fingerprint: Hash,
    /// Everything the guest said that the campaign had not heard at all, in the order it
    /// was said, each thing once.
    pub news: Vec<String>,
    /// The places a later run could go on from, in the order the run came to them.
    pub candidates: Vec<Candidate<E>>,
}

/// How a run's last stretch ended.
pub(crate) enum End {
    /// The guest's run is over.
    Guest(Stop),
    /// The run's budget of the guest's time is.
    OutOfTime,
}

/// How a run went, from what the guest reported and how the run ended.
pub(crate) fn verdict(failed: bool, broken: Option<String>, end: End) -> Verdict {
    match (failed, end) {
        (true, _) => {
            let name = broken.unwrap_or_else(|| "(its name was not read)".to_owned());
            Verdict::Failed(Failure::Assertion(name))
        }
        (false, End::OutOfTime) => Verdict::Failed(Failure::OutOfTime),
        (false, End::Guest(Stop::Exited { code: 0 })) => Verdict::Passed,
        (false, End::Guest(Stop::Exited { code })) => Verdict::Failed(Failure::ExitCode(code)),
        (false, End::Guest(stop)) => Verdict::Failed(Failure::Stopped(stop)),
    }
}

/// What [`through`] gathers of a run.
struct Gathered<E: Engine> {
    end: End,
    /// What the guest said that the campaign had not heard at all.
    news: Vec<String>,
    /// What the guest said that was news of either kind.
    told: Vec<String>,
    /// The name of the first assertion that did not hold.
    broken: Option<String>,
    candidates: Vec<Candidate<E>>,
}

impl<E: Engine> Gathered<E> {
    /// Takes in lines the guest's reports left, at `now_ns` of the guest's time. Answers
    /// what of them is news: to the campaign when it planned the run, and to this run
    /// until now.
    fn read(&mut self, lines: Vec<String>, known: &Known, now_ns: u64) -> Vec<String> {
        let mut fresh = Vec::new();
        for line in lines {
            if self.broken.is_none()
                && let Some(name) = line.strip_prefix("assertion FAILED: ")
            {
                self.broken = Some(name.to_owned());
            }
            if is_news(&line, known, now_ns) && !self.told.contains(&line) {
                if !known.contains_key(&line) {
                    self.news.push(line.clone());
                }
                self.told.push(line.clone());
                fresh.push(line);
            }
        }
        fresh
    }
}

/// Runs `task` on `worker` and answers what it came to.
///
/// # Errors
///
/// Fails when the worker does: its engine failed, or it is gone.
pub fn drive<E: Engine>(engine: &E, worker: &Worker<E>, task: &Task<E>) -> Fallible<Outcome<E>, E> {
    let machine = worker.branch(&task.from, task.seeds)?;
    let gathered = through(worker, machine, task);
    // The machine is closed whatever happened: a worker keeps what nobody closes.
    let seen = worker.look(machine);
    let record = worker.close(machine);
    let (gathered, (end, seen, _), record) = (gathered?, seen?, record?);

    Ok(Outcome {
        verdict: verdict(seen.failed > 0, gathered.broken, gathered.end),
        end,
        fingerprint: engine.fingerprint(&record),
        news: gathered.news,
        candidates: gathered.candidates,
    })
}

/// The run itself, from the branch to its end.
fn through<E: Engine>(
    worker: &Worker<E>,
    machine: MachineId,
    task: &Task<E>,
) -> Fallible<Gathered<E>, E> {
    let mut gathered = Gathered {
        end: End::OutOfTime,
        news: Vec::new(),
        told: Vec::new(),
        broken: None,
        candidates: Vec::new(),
    };
    let mut here = task.at;
    let mut read = task.lines;
    // How far faults have made the clock jump in this run: not time the budget counts.
    let mut jumped_ns = 0u64;

    loop {
        let spent = here.now_ns.saturating_sub(task.at.now_ns).saturating_sub(jumped_ns);
        let left = task.budget_ns.saturating_sub(spent);
        if left == 0 {
            break;
        }
        let until = Until::News(Arc::clone(&task.known));
        let run = Command::Run { machine, until, at_most_ns: Some(left) };
        let Reply::Ran(ran) = worker.ask(run)? else { return Err(Error::Confused) };
        here = ran.point;
        jumped_ns = jumped_ns.saturating_add(ran.jumped_ns);

        // What the guest said in this stretch, and what of it nobody knew.
        let mut fresh = Vec::new();
        if ran.seen.lines > read {
            fresh = gathered.read(worker.said(machine, read)?, &task.known, here.now_ns);
            read = ran.seen.lines;
        }

        match ran.why {
            Why::Reached => {}
            Why::Ended(stop) => {
                gathered.end = End::Guest(stop);
                break;
            }
            Why::OutOfTime => break,
            // Nobody but this function sends this machine anything.
            Why::Stopped => return Err(Error::Confused),
        }
        // A place where an assertion has already failed is no place to go on from: every
        // run from there has failed before it begins.
        let whole = ran.seen.failed == 0;
        if task.keep && whole && !fresh.is_empty() && gathered.candidates.len() < MOST_CANDIDATES {
            match worker.snapshot(machine) {
                Ok((snapshot, point)) => {
                    // The snapshot may be of a few bursts later, where the machine could
                    // be saved, and the guest may have said more on the way there.
                    let (_, seen, _) = worker.look(machine)?;
                    here = point;
                    if seen.failed == 0 {
                        let (lines, news) = (seen.lines, fresh);
                        gathered.candidates.push(Candidate { snapshot, point, lines, news });
                    }
                }
                // The test ended on the way to a place where the machine could be saved.
                Err(Error::Over(stop)) => {
                    gathered.end = End::Guest(stop);
                    break;
                }
                Err(error) => return Err(error),
            }
        }
    }

    // What the guest said after the last stretch that was read: on the way to a snapshot,
    // or in the burst that ended the run.
    gathered.read(worker.said(machine, read)?, &task.known, here.now_ns);
    Ok(gathered)
}
