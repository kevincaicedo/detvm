//! Twin runs: run the same guest twice and compare everything.
//!
//! This is how detvm measures determinism. A deterministic machine gives two identical
//! records. When the records differ, the first difference says where to look.
//!
//! A record holds two kinds of evidence:
//!
//! - **The trace**: every exit, in order. It shows what the guest *did*. Its first differing
//!   line is where the two runs visibly parted.
//! - **State hashes**: at fixed points (every so many exits) the run stops and every piece of
//!   the machine's state is hashed. They show what the guest *is*. Two runs can do the same
//!   things for a while and already be in different states, for example with a different
//!   random number sitting in a register. The hashes catch that before the trace does.
//!
//! The hash is BLAKE3. It is fast enough to hash all of guest memory at the end of a run,
//! and two different states giving the same hash is not something that happens by accident.

use std::fmt;
use std::sync::Arc;

use crate::clock::Clock;
use crate::devices::{Board, Journal};
use crate::exit::{Regs, StatePart, Vcpu};
use crate::machine::{Limits, Stop, run_limited};
use crate::preempt::Preemption;
use crate::seed::Seed;
use crate::trace::{Trace, TraceEvent, TraceMark};

/// A BLAKE3 hash.
pub type Hash = [u8; 32];

/// The first 16 hex digits of a hash: enough for a person to compare two by eye.
#[must_use]
pub fn short(hash: &Hash) -> String {
    hash[..8].iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The hash of one piece of state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PartHash {
    /// What the piece is.
    pub name: &'static str,
    /// The hash of its bytes.
    pub hash: Hash,
}

impl PartHash {
    /// Hashes `bytes` under the name `name`.
    #[must_use]
    pub fn of(name: &'static str, bytes: &[u8]) -> Self {
        Self { name, hash: *blake3::hash(bytes).as_bytes() }
    }
}

impl From<&StatePart> for PartHash {
    fn from(part: &StatePart) -> Self {
        Self::of(part.name, &part.bytes)
    }
}

/// Every piece of the machine's state: the CPU's first, then the clock, then the devices',
/// and last the points of seeded preemption still to come, in a run that has them.
fn machine_state<V: Vcpu, B: Board, C: Clock>(
    vcpu: &V,
    board: &B,
    clock: &C,
    preemption: Option<&Preemption>,
) -> Result<Vec<StatePart>, V::Error> {
    let mut parts = vcpu.state()?;
    parts.push(clock.state());
    parts.extend(board.state());
    parts.extend(preemption.map(Preemption::state));
    Ok(parts)
}

/// The state of the whole machine at one moment between two exits, as one hash per piece.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checkpoint {
    /// How many exits the guest had caused.
    pub exits: u64,
    /// How many trace events had been recorded: the exits, plus the injected interrupts.
    /// Zero when the run keeps no trace.
    pub events: usize,
    /// W: how much work the guest had done. Zero on a CPU that does not count.
    pub work: u64,
    /// The pieces: the CPU's first, then the clock, then the devices'.
    pub parts: Vec<PartHash>,
}

impl Checkpoint {
    /// Reads and hashes the state of `vcpu`, `clock` and `board`.
    ///
    /// # Errors
    ///
    /// Fails when the host cannot read the CPU's state.
    pub fn take<V: Vcpu, B: Board, C: Clock>(
        vcpu: &V,
        board: &B,
        clock: &C,
        exits: u64,
        events: usize,
    ) -> Result<Self, V::Error> {
        Ok(Self::of(&machine_state(vcpu, board, clock, None)?, exits, events, vcpu.work()))
    }

    /// The hashes of `parts`, the pieces of a machine's state.
    #[must_use]
    pub fn of(parts: &[StatePart], exits: u64, events: usize, work: u64) -> Self {
        Self { exits, events, work, parts: parts.iter().map(PartHash::from).collect() }
    }

    /// The names of the pieces whose hash is not the same in `other`. A piece that only one
    /// of the two has counts as differing.
    #[must_use]
    pub fn differing_parts(&self, other: &Self) -> Vec<&'static str> {
        let mut names: Vec<&'static str> = Vec::new();
        for part in &self.parts {
            if !other.parts.contains(part) {
                names.push(part.name);
            }
        }
        for part in &other.parts {
            if !self.parts.iter().any(|mine| mine.name == part.name) {
                names.push(part.name);
            }
        }
        names
    }
}

impl fmt::Display for Checkpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "exits={} events={} w={}", self.exits, self.events, self.work)?;
        for part in &self.parts {
            write!(f, "  {}={}", part.name.replace(' ', "-"), short(&part.hash))?;
        }
        Ok(())
    }
}

/// Everything observable about one finished run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunRecord {
    /// Why the run ended.
    pub stop: Stop,
    /// How many exits the guest caused.
    pub exits: u64,
    /// W at the end: how much work the guest did. Zero on a CPU that does not count.
    pub work: u64,
    /// Every exit, in order.
    pub trace: Trace,
    /// The state hashes taken along the way.
    pub checkpoints: Vec<Checkpoint>,
    /// The state at the end, as hashes.
    pub end: Checkpoint,
    /// The state at the end, in full, except for memory. The pieces of [`RunRecord::end`]
    /// are the hashes of these. They are kept so that a comparison can name the register
    /// that differs, and not only the piece it is in.
    pub end_state: Vec<StatePart>,
    /// The general registers at the end.
    pub regs: Regs,
    /// What the guest sent to the serial port.
    pub console: Vec<u8>,
    /// The lists the board kept: every packet through its switch, every message the guest
    /// sent the monitor. Empty on a board that keeps none.
    pub journals: Vec<Journal>,
    /// The guest's memory at the end. Empty when the run did not keep it.
    pub memory: Vec<u8>,
}

impl RunRecord {
    /// One hash that stands for the whole record.
    ///
    /// Equal records give equal fingerprints. Comparing runs is still done with
    /// [`first_difference`], which says where they differ.
    #[must_use]
    pub fn fingerprint(&self) -> Hash {
        let mut hasher = blake3::Hasher::new();
        let mut field = |name: &str, bytes: &[u8]| {
            // Every field is written with its name and its length, so that no two different
            // records can produce the same stream of bytes.
            hasher.update(&(name.len() as u64).to_le_bytes());
            hasher.update(name.as_bytes());
            hasher.update(&(bytes.len() as u64).to_le_bytes());
            hasher.update(bytes);
        };
        field("stop", self.stop.to_string().as_bytes());
        field("exits", &self.exits.to_le_bytes());
        field("work", &self.work.to_le_bytes());
        field("trace", self.trace.to_string().as_bytes());
        for checkpoint in self.checkpoints.iter().chain([&self.end]) {
            field("checkpoint", &checkpoint.exits.to_le_bytes());
            field("checkpoint work", &checkpoint.work.to_le_bytes());
            for part in &checkpoint.parts {
                field(part.name, &part.hash);
            }
        }
        field("console", &self.console);
        for journal in &self.journals {
            field("journal", journal.name.as_bytes());
            field("journal lines", &(journal.lines.len() as u64).to_le_bytes());
            for line in &journal.lines {
                field("journal line", line.as_bytes());
            }
        }
        field("memory", &self.memory);
        *hasher.finalize().as_bytes()
    }
}

/// Seeded preemption for a run: see [`Preemption`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preempt {
    /// The seed the points are drawn from.
    pub seed: Seed,
    /// How far apart they are on average, in units of the guest's work.
    pub mean_gap: u64,
}

/// How [`record`] should run a guest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Recording {
    /// The most exits the guest may cause.
    pub max_exits: u64,
    /// How many exits pass between two stops. At each stop the caller gets to look at the
    /// board, and a checkpoint is taken if they are wanted.
    pub burst: u64,
    /// Keep every exit. Costs one read of the instruction pointer per exit.
    pub trace: bool,
    /// Take a state hash at every stop.
    pub checkpoints: bool,
    /// The most work the guest may do, counted since the machine was created. The run ends
    /// there with [`Stop::WorkLimit`]. This is the budget that ends a guest which never
    /// exits. See [`Limits::max_work`] for what a CPU makes of it.
    pub max_work: Option<u64>,
    /// Seeded preemption, when the run should have it.
    pub preempt: Option<Preempt>,
}

impl Recording {
    /// A run of at most `max_exits` exits that keeps its trace and takes a state hash
    /// every `burst` exits, with no budget of work and no preemption.
    #[must_use]
    pub const fn every(max_exits: u64, burst: u64) -> Self {
        Self { max_exits, burst, trace: true, checkpoints: true, max_work: None, preempt: None }
    }
}

/// A run that is being recorded, one burst at a time.
///
/// [`record`] runs a guest to its stop in one call. This is the same thing in pieces, for a
/// caller that does something to the machine between two bursts: takes a snapshot of it, or
/// puts one back. The guest stands still between bursts, and a burst boundary is where
/// every state hash of a record is taken, so a snapshot taken there lines up with them.
///
/// **A recording holds one path.** A machine that is put back to a snapshot and runs on
/// leaves the path it was on. The recording follows it: see [`Recorder::rewind`].
#[derive(Clone, Debug)]
pub struct Recorder {
    how: Recording,
    trace: Trace,
    preemption: Option<Preemption>,
    checkpoints: Vec<Checkpoint>,
    exits: u64,
    /// How many exits were recorded before this recording began, by the machine this one
    /// is a branch of. A state hash says how far its run's trace had got, and counts these
    /// in, so that a branch's hashes can be compared with the first machine's.
    events_before: usize,
    /// The path the recording is on, as its stretches: each began where the machine was
    /// put back to a mark, and the first where the recording began. A stretch is known by
    /// its token, and holds the trace from the given length up to where the next begins.
    path: Vec<(Arc<()>, usize)>,
}

/// Where a [`Recorder`] stood at some burst boundary: what a snapshot keeps of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecorderMark {
    trace: TraceMark,
    preemption: Option<Preemption>,
    checkpoints: usize,
    exits: u64,
    events_before: usize,
    /// The stretch of its recording's path that the mark was taken on.
    on: Arc<()>,
}

impl RecorderMark {
    /// How many exits the guest had caused.
    #[must_use]
    pub fn exits(&self) -> u64 {
        self.exits
    }

    /// How many exits the run's trace held, a first machine's part counted in.
    #[must_use]
    pub fn events(&self) -> usize {
        self.events_before + self.trace.len()
    }

    /// How many state hashes the recording the mark was taken from held.
    #[must_use]
    pub fn checkpoints(&self) -> usize {
        self.checkpoints
    }

    /// The same place, with other preemption points from here on: those of `seed`, counted
    /// from `work`, where the guest stands. For a branch that is to go its own way. Does
    /// nothing in a run without preemption.
    #[must_use]
    pub fn reseeded(mut self, seed: Seed, work: u64) -> Self {
        if let Some(preemption) = &mut self.preemption {
            *preemption = Preemption::starting_at(seed, preemption.mean_gap(), work);
        }
        self
    }
}

impl Recorder {
    /// A recording that has not begun.
    #[must_use]
    pub fn new(how: Recording) -> Self {
        Self {
            how,
            trace: if how.trace { Trace::new() } else { Trace::off() },
            preemption: how.preempt.map(|plan| Preemption::new(plan.seed, plan.mean_gap)),
            checkpoints: Vec::new(),
            exits: 0,
            events_before: 0,
            path: vec![(Arc::new(()), 0)],
        }
    }

    /// A recording that goes on from `mark`, with nothing recorded before it: for a machine
    /// that starts its life at a snapshot. Its exits are counted on from the mark's, so
    /// its state hashes fall where the first machine's would and say the same. Its trace
    /// and its list of state hashes hold only what comes after the mark.
    #[must_use]
    pub fn from_mark(how: Recording, mark: &RecorderMark) -> Self {
        let mut recorder = Self::new(how);
        recorder.preemption.clone_from(&mark.preemption);
        recorder.exits = mark.exits;
        recorder.events_before = mark.events();
        recorder.path = vec![(Arc::new(()), mark.events())];
        recorder
    }

    /// How far the run's trace has got, a first machine's part counted in.
    fn events(&self) -> usize {
        self.events_before + self.trace.len()
    }

    /// Runs the guest for one burst. Returns why the run ended, when it did. Otherwise the
    /// guest stands at a burst boundary, and a state hash has been taken if the recording
    /// takes them.
    ///
    /// # Errors
    ///
    /// Fails only when the host side fails.
    pub fn burst<V: Vcpu, B: Board, C: Clock>(
        &mut self,
        vcpu: &mut V,
        board: &mut B,
        clock: &mut C,
    ) -> Result<Option<Stop>, V::Error> {
        let limits = Limits {
            max_exits: self.how.burst.max(1).min(self.how.max_exits.saturating_sub(self.exits)),
            max_work: self.how.max_work,
            preemption: self.preemption.as_mut(),
        };
        let (stop, ran) = run_limited(vcpu, board, clock, &mut self.trace, limits)?;
        self.exits += ran;
        if stop != Stop::ExitLimit || self.exits >= self.how.max_exits {
            return Ok(Some(stop));
        }
        if self.how.checkpoints {
            let state = machine_state(vcpu, board, clock, self.preemption.as_ref())?;
            self.checkpoints.push(Checkpoint::of(&state, self.exits, self.events(), vcpu.work()));
        }
        Ok(None)
    }

    /// The state hashes of the machine as it stands, as a checkpoint: what
    /// [`Recorder::burst`] takes at a burst boundary, for a caller that wants one of its
    /// own.
    ///
    /// # Errors
    ///
    /// Fails when the CPU's state cannot be read.
    pub fn checkpoint<V: Vcpu, B: Board, C: Clock>(
        &self,
        vcpu: &V,
        board: &B,
        clock: &C,
    ) -> Result<Checkpoint, V::Error> {
        let state = machine_state(vcpu, board, clock, self.preemption.as_ref())?;
        Ok(Checkpoint::of(&state, self.exits, self.events(), vcpu.work()))
    }

    /// Every piece of the machine's state as it stands, in full: what
    /// [`Recorder::checkpoint`] takes the hashes of. For a caller that wants to name the
    /// field in which two states differ.
    ///
    /// # Errors
    ///
    /// Fails when the CPU's state cannot be read.
    pub fn state<V: Vcpu, B: Board, C: Clock>(
        &self,
        vcpu: &V,
        board: &B,
        clock: &C,
    ) -> Result<Vec<StatePart>, V::Error> {
        machine_state(vcpu, board, clock, self.preemption.as_ref())
    }

    /// How many exits the guest has caused.
    #[must_use]
    pub fn exits(&self) -> u64 {
        self.exits
    }

    /// The exits recorded so far.
    #[must_use]
    pub fn trace(&self) -> &Trace {
        &self.trace
    }

    /// The state hashes taken so far.
    #[must_use]
    pub fn checkpoints(&self) -> &[Checkpoint] {
        &self.checkpoints
    }

    /// Where the recording stands, for a snapshot taken now.
    #[must_use]
    pub fn mark(&self) -> RecorderMark {
        RecorderMark {
            trace: self.trace.mark(),
            preemption: self.preemption.clone(),
            checkpoints: self.checkpoints.len(),
            exits: self.exits,
            events_before: self.events_before,
            on: Arc::clone(&self.path[self.path.len() - 1].0),
        }
    }

    /// Which stretch of the path `mark` lies on, when it lies on the path at all: it was
    /// taken from this recording, and the recording has not left the place since.
    fn stretch_of(&self, mark: &RecorderMark) -> Option<usize> {
        let at = mark.events();
        self.path.iter().enumerate().position(|(index, (token, from))| {
            Arc::ptr_eq(token, &mark.on)
                && *from <= at
                && self.path.get(index + 1).is_none_or(|(_, next)| at <= *next)
        })
    }

    /// Follows a machine that has been put back to the snapshot `mark` was taken with. The
    /// exits are counted on from the mark's, and the preemption points are the ones that
    /// were still to come then.
    ///
    /// When the mark lies **on the path** the recording is on, everything recorded since
    /// is forgotten, and the answer is `true`. The recording is still that of one whole
    /// run: of the run that went straight from the mark to wherever the machine goes now.
    ///
    /// When it does not, the machine has gone to a place this recording never passed
    /// through or has left since: a snapshot of another branch, or one from a path that
    /// was given up. What led there is not here to keep. The recording then **starts
    /// afresh** at the mark, as [`Recorder::from_mark`] does, and the answer is `false`:
    /// its trace and its state hashes hold only what comes after.
    pub fn rewind(&mut self, mark: &RecorderMark) -> bool {
        self.preemption.clone_from(&mark.preemption);
        self.exits = mark.exits;
        let on_the_path = self.stretch_of(mark);
        match on_the_path {
            Some(stretch) => {
                self.trace.rewind(&mark.trace);
                self.checkpoints.truncate(mark.checkpoints);
                self.path.truncate(stretch + 1);
            }
            None => {
                self.trace = if self.how.trace { Trace::new() } else { Trace::off() };
                self.checkpoints.clear();
                self.events_before = mark.events();
                self.path.clear();
            }
        }
        // From here on the machine may go another way: a new stretch.
        self.path.push((Arc::new(()), mark.events()));
        on_the_path.is_some()
    }

    /// Follows a machine that lost its power and boots again: its count of work begins
    /// again at `work`, where a cold machine of the guest stands. The recording goes on.
    /// Its exits are counted on, its trace holds both boots, and the preemption points
    /// are counted from `work`.
    pub fn power_cycled(&mut self, work: u64) {
        if let Some(preemption) = &mut self.preemption {
            preemption.begin_again_at(work);
        }
    }

    /// The record of the run, which ended with `stop`.
    ///
    /// The record's `memory` is left empty: the core does not know where guest memory is.
    /// The caller fills it in.
    ///
    /// # Errors
    ///
    /// Fails when the CPU's state cannot be read.
    pub fn finish<V: Vcpu, B: Board, C: Clock>(
        self,
        stop: Stop,
        vcpu: &V,
        board: &B,
        clock: &C,
    ) -> Result<RunRecord, V::Error> {
        let end_state = machine_state(vcpu, board, clock, self.preemption.as_ref())?;
        Ok(RunRecord {
            stop,
            exits: self.exits,
            work: vcpu.work(),
            end: Checkpoint::of(&end_state, self.exits, self.events(), vcpu.work()),
            end_state,
            checkpoints: self.checkpoints,
            regs: vcpu.regs()?,
            console: board.console().to_vec(),
            journals: board.journals(),
            memory: Vec::new(),
            trace: self.trace,
        })
    }
}

/// Runs a guest from where it stands to its stop, in bursts, and collects the record.
///
/// `after_burst` is called at every stop, with the guest standing still. It is where a
/// caller copies the console out.
///
/// The record's `memory` is left empty: the core does not know where guest memory is. The
/// caller fills it in.
///
/// # Errors
///
/// Fails only when the host side fails.
pub fn record<V: Vcpu, B: Board, C: Clock>(
    vcpu: &mut V,
    board: &mut B,
    clock: &mut C,
    how: Recording,
    mut after_burst: impl FnMut(&B),
) -> Result<RunRecord, V::Error> {
    let mut recorder = Recorder::new(how);
    let stop = loop {
        let stop = recorder.burst(vcpu, board, clock)?;
        after_burst(board);
        if let Some(stop) = stop {
            break stop;
        }
    };
    recorder.finish(stop, vcpu, board, clock)
}

/// The first place where two runs of the same guest disagree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Difference {
    /// The traces differ at `index`. `None` means that run's trace had already ended.
    Trace {
        /// Position in the trace.
        index: usize,
        /// The first run's exit.
        first: Option<TraceEvent>,
        /// The second run's exit.
        second: Option<TraceEvent>,
    },
    /// The state hashes differ at a checkpoint, while the traces still agreed.
    State {
        /// Which checkpoint, counting from zero.
        checkpoint: usize,
        /// How many exits the guest had caused by then.
        exits: u64,
        /// The pieces of state that differ.
        parts: Vec<&'static str>,
    },
    /// The runs ended for different reasons.
    Stop {
        /// Why the first run ended.
        first: Stop,
        /// Why the second run ended.
        second: Stop,
    },
    /// The runs ended after different numbers of exits.
    Exits {
        /// The first run's count.
        first: u64,
        /// The second run's count.
        second: u64,
    },
    /// The guests did different amounts of work, at a checkpoint or at the end, while
    /// everything else still agreed. The count of guest work is not exact.
    Work {
        /// How many exits the guest had caused by then.
        exits: u64,
        /// W in the first run.
        first: u64,
        /// W in the second run.
        second: u64,
    },
    /// A register ended with different values.
    Register {
        /// The register's name.
        name: &'static str,
        /// Its value in the first run.
        first: u64,
        /// Its value in the second run.
        second: u64,
    },
    /// A piece of state other than the general registers differs at the end.
    EndState {
        /// The pieces that differ.
        parts: Vec<&'static str>,
    },
    /// The serial output differs from byte `offset` on, or one output is longer.
    Console {
        /// Position of the first differing byte.
        offset: usize,
    },
    /// One of the board's lists differs at line `index`: the packets through the switch,
    /// the messages the guest sent the monitor. `None` means that run's list had ended.
    Journal {
        /// Which list.
        name: &'static str,
        /// Position in the list.
        index: usize,
        /// The first run's line.
        first: Option<String>,
        /// The second run's line.
        second: Option<String>,
    },
    /// Guest memory differs at `addr`, or one memory is larger.
    Memory {
        /// The first differing guest physical address.
        addr: usize,
    },
}

impl fmt::Display for Difference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Trace { index, first, second } => {
                write!(f, "exit {index}: ")?;
                write_event(f, first.as_ref())?;
                f.write_str("  vs  ")?;
                write_event(f, second.as_ref())
            }
            Self::State { checkpoint, exits, parts } => {
                write!(f, "state at checkpoint {checkpoint} (after {exits} exits): ")?;
                f.write_str(&parts.join(", "))
            }
            Self::Stop { first, second } => write!(f, "stop reason: {first}  vs  {second}"),
            Self::Exits { first, second } => write!(f, "number of exits: {first}  vs  {second}"),
            Self::Work { exits, first, second } => {
                write!(f, "guest work after {exits} exits: w={first}  vs  w={second}")
            }
            Self::Register { name, first, second } => {
                write!(f, "register {name}: {first:#x}  vs  {second:#x}")
            }
            Self::EndState { parts } => write!(f, "state at the end: {}", parts.join(", ")),
            Self::Console { offset } => write!(f, "serial output from byte {offset}"),
            Self::Journal { name, index, first, second } => {
                let line = |line: &Option<String>| {
                    line.clone().unwrap_or_else(|| "(the list had ended)".to_owned())
                };
                write!(f, "{name}, line {index}: {}  vs  {}", line(first), line(second))
            }
            Self::Memory { addr } => write!(f, "guest memory at {addr:#x}"),
        }
    }
}

fn write_event(f: &mut fmt::Formatter<'_>, event: Option<&TraceEvent>) -> fmt::Result {
    match event {
        Some(event) => write!(f, "{event}"),
        None => f.write_str("(the trace had ended)"),
    }
}

/// Where the traces of two runs first differ, or `None` when they are the same.
#[must_use]
pub fn trace_difference(first: &RunRecord, second: &RunRecord) -> Option<Difference> {
    let (a, b) = (first.trace.events(), second.trace.events());
    first_mismatch(a, b).map(|index| Difference::Trace {
        index,
        first: a.get(index).cloned(),
        second: b.get(index).cloned(),
    })
}

/// One checkpoint that both runs took, compared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointComparison {
    /// Which checkpoint, counting from zero.
    pub checkpoint: usize,
    /// How many exits the guest had caused by then. The same in both runs.
    pub exits: u64,
    /// How many trace events the first run had recorded by then.
    pub events: usize,
    /// W by then, in the first run and in the second.
    pub work: (u64, u64),
    /// The pieces of state that differ. Empty when the two machines were in the same state.
    pub differing: Vec<&'static str>,
}

/// Compares the checkpoints two runs have in common, in order.
#[must_use]
pub fn compare_checkpoints(first: &RunRecord, second: &RunRecord) -> Vec<CheckpointComparison> {
    first
        .checkpoints
        .iter()
        .zip(&second.checkpoints)
        .enumerate()
        .map(|(checkpoint, (a, b))| CheckpointComparison {
            checkpoint,
            exits: a.exits,
            events: a.events,
            work: (a.work, b.work),
            differing: a.differing_parts(b),
        })
        .collect()
}

/// Compares two runs and returns the first difference, or `None` when they are identical.
///
/// The trace and the checkpoints are ordered in time, so they are looked at first, and
/// whichever of the two differs earlier is the answer. End state comes after.
#[must_use]
pub fn first_difference(first: &RunRecord, second: &RunRecord) -> Option<Difference> {
    let trace = trace_difference(first, second);
    let state = compare_checkpoints(first, second)
        .into_iter()
        .find(|c| !c.differing.is_empty() || c.work.0 != c.work.1);
    let traces_part_at = match &trace {
        Some(Difference::Trace { index, .. }) => *index,
        _ => usize::MAX,
    };
    // A checkpoint counts as earlier when every event before it was still the same.
    if let Some(state) = state
        && state.events <= traces_part_at
    {
        // The work alone, with every piece of state the same: possible only on a clock that
        // work does not move, and then it is the counter that is off, not the guest.
        if state.differing.is_empty() {
            return Some(Difference::Work {
                exits: state.exits,
                first: state.work.0,
                second: state.work.1,
            });
        }
        return Some(Difference::State {
            checkpoint: state.checkpoint,
            exits: state.exits,
            parts: state.differing,
        });
    }
    if trace.is_some() {
        return trace;
    }

    if first.stop != second.stop {
        return Some(Difference::Stop { first: first.stop.clone(), second: second.stop.clone() });
    }
    if first.exits != second.exits {
        return Some(Difference::Exits { first: first.exits, second: second.exits });
    }
    if first.work != second.work {
        return Some(Difference::Work {
            exits: first.exits,
            first: first.work,
            second: second.work,
        });
    }
    for ((name, a), (_, b)) in first.regs.named().into_iter().zip(second.regs.named()) {
        if a != b {
            return Some(Difference::Register { name, first: a, second: b });
        }
    }
    let parts = first.end.differing_parts(&second.end);
    if !parts.is_empty() {
        return Some(Difference::EndState { parts });
    }
    if let Some(offset) = first_mismatch(&first.console, &second.console) {
        return Some(Difference::Console { offset });
    }
    if let Some(journal) = journal_difference(first, second) {
        return Some(journal);
    }
    first_mismatch(&first.memory, &second.memory).map(|addr| Difference::Memory { addr })
}

/// Where the lists two boards kept first differ, or `None` when they are the same. A list
/// that only one run has differs at its first line.
#[must_use]
pub fn journal_difference(first: &RunRecord, second: &RunRecord) -> Option<Difference> {
    let empty: &[String] = &[];
    let lines_of = |record: &'_ RunRecord, name: &str| -> Option<usize> {
        record.journals.iter().position(|journal| journal.name == name)
    };
    let names = first.journals.iter().chain(&second.journals).map(|journal| journal.name);
    for name in names {
        let a = lines_of(first, name).map_or(empty, |at| first.journals[at].lines.as_slice());
        let b = lines_of(second, name).map_or(empty, |at| second.journals[at].lines.as_slice());
        if let Some(index) = first_mismatch(a, b) {
            return Some(Difference::Journal {
                name,
                index,
                first: a.get(index).cloned(),
                second: b.get(index).cloned(),
            });
        }
    }
    None
}

/// The first index where two slices differ. A missing element differs from a present one.
fn first_mismatch<T: PartialEq>(a: &[T], b: &[T]) -> Option<usize> {
    match a.iter().zip(b).position(|(x, y)| x != y) {
        Some(index) => Some(index),
        None if a.len() != b.len() => Some(a.len().min(b.len())),
        None => None,
    }
}

/// One line that only one of two texts has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineChange<'a> {
    /// Only the first text has this line.
    OnlyFirst(&'a str),
    /// Only the second text has this line.
    OnlySecond(&'a str),
}

/// The lines by which two texts differ, in order: the smallest set of lines to take out of
/// the first and put into the second to turn one into the other.
///
/// Returns `None` when the texts are too long to compare this way. The method takes time and
/// memory in proportion to the product of the two lengths, once the lines both texts start
/// and end with are set aside.
#[must_use]
pub fn line_diff<'a>(first: &[&'a str], second: &[&'a str]) -> Option<Vec<LineChange<'a>>> {
    /// The largest table this function will build, in cells.
    const MAX_CELLS: usize = 16 << 20;

    let prefix = first.iter().zip(second).take_while(|(a, b)| a == b).count();
    let (first, second) = (&first[prefix..], &second[prefix..]);
    let suffix = first.iter().rev().zip(second.iter().rev()).take_while(|(a, b)| a == b).count();
    let (first, second) = (&first[..first.len() - suffix], &second[..second.len() - suffix]);

    let (rows, columns) = (first.len() + 1, second.len() + 1);
    if rows.checked_mul(columns).is_none_or(|cells| cells > MAX_CELLS) {
        return None;
    }
    // common[i][j] is the length of the longest common subsequence of first[i..] and
    // second[j..], stored row after row.
    let mut common = vec![0u32; rows * columns];
    for i in (0..first.len()).rev() {
        for j in (0..second.len()).rev() {
            common[i * columns + j] = if first[i] == second[j] {
                common[(i + 1) * columns + j + 1] + 1
            } else {
                common[(i + 1) * columns + j].max(common[i * columns + j + 1])
            };
        }
    }

    let mut changes = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < first.len() && j < second.len() {
        if first[i] == second[j] {
            (i, j) = (i + 1, j + 1);
        } else if common[(i + 1) * columns + j] >= common[i * columns + j + 1] {
            changes.push(LineChange::OnlyFirst(first[i]));
            i += 1;
        } else {
            changes.push(LineChange::OnlySecond(second[j]));
            j += 1;
        }
    }
    changes.extend(first[i..].iter().map(|line| LineChange::OnlyFirst(line)));
    changes.extend(second[j..].iter().map(|line| LineChange::OnlySecond(line)));
    Some(changes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::ManualClock;
    use crate::devices::{COM1, FirstBoard};
    use crate::scripted::{ScriptedVcpu, Step};
    use crate::trace::ExitKind;

    fn checkpoint(exits: u64, events: usize, parts: &[(&'static str, &[u8])]) -> Checkpoint {
        Checkpoint {
            exits,
            events,
            work: 0,
            parts: parts.iter().map(|(name, bytes)| PartHash::of(name, bytes)).collect(),
        }
    }

    fn a_record() -> RunRecord {
        let mut trace = Trace::new();
        trace.push(TraceEvent {
            work: 0,
            rip: 0x100b,
            kind: ExitKind::PortOut { port: 0x3f8, size: 1, data: vec![b'a'] },
        });
        trace.push(TraceEvent { work: 0, rip: 0x100f, kind: ExitKind::Hlt });
        RunRecord {
            stop: Stop::Halted,
            exits: 2,
            work: 0,
            trace,
            checkpoints: vec![checkpoint(1, 1, &[("cpu", b"one"), ("devices", b"a")])],
            end: checkpoint(2, 2, &[("cpu", b"two"), ("devices", b"a")]),
            end_state: vec![
                StatePart::new("cpu", b"two".to_vec()),
                StatePart::new("devices", b"a".to_vec()),
            ],
            regs: Regs { rip: 0x100f, rflags: 0x2, ..Regs::default() },
            console: b"a".to_vec(),
            journals: Vec::new(),
            memory: vec![0; 64],
        }
    }

    #[test]
    fn identical_runs_have_no_difference_and_one_fingerprint() {
        let (a, b) = (a_record(), a_record());
        assert_eq!(first_difference(&a, &b), None);
        assert_eq!(a.fingerprint(), b.fingerprint());
    }

    #[test]
    fn the_hash_is_blake3() {
        // The first test vector of the BLAKE3 specification: the hash of no bytes at all.
        let empty = PartHash::of("nothing", b"");
        assert_eq!(short(&empty.hash), "af1349b9f5f9a1a6");
    }

    #[test]
    fn a_trace_difference_is_reported_before_end_state() {
        let a = a_record();
        let mut b = a_record();
        let mut trace = Trace::new();
        trace.push(TraceEvent {
            work: 0,
            rip: 0x100b,
            kind: ExitKind::PortOut { port: 0x3f8, size: 1, data: vec![b'b'] },
        });
        trace.push(TraceEvent { work: 0, rip: 0x100f, kind: ExitKind::Hlt });
        b.trace = trace;
        b.console = b"b".to_vec();
        b.regs.rax = 7;

        let difference = first_difference(&a, &b).expect("the runs differ");
        assert!(matches!(difference, Difference::Trace { index: 0, .. }), "{difference:?}");
        assert_ne!(a.fingerprint(), b.fingerprint());
    }

    #[test]
    fn a_shorter_trace_differs_where_it_ends() {
        let a = a_record();
        let mut b = a_record();
        let mut trace = Trace::new();
        trace.push(a.trace.events()[0].clone());
        b.trace = trace;

        let difference = first_difference(&a, &b).expect("the runs differ");
        assert_eq!(
            difference,
            Difference::Trace { index: 1, first: Some(a.trace.events()[1].clone()), second: None }
        );
    }

    /// The reason state hashes exist: two runs that did the same things so far and are
    /// already in different states.
    #[test]
    fn a_state_difference_is_found_while_the_traces_still_agree() {
        let a = a_record();
        let mut b = a_record();
        b.checkpoints[0] = checkpoint(1, 1, &[("cpu", b"other"), ("devices", b"a")]);

        assert_eq!(trace_difference(&a, &b), None);
        assert_eq!(
            first_difference(&a, &b),
            Some(Difference::State { checkpoint: 0, exits: 1, parts: vec!["cpu"] })
        );
        assert_ne!(a.fingerprint(), b.fingerprint());
    }

    #[test]
    fn whichever_of_trace_and_state_differs_earlier_is_reported() {
        let a = a_record();

        // The trace parts at event 1, the checkpoint was taken after one event: state first.
        let mut b = a_record();
        b.checkpoints[0] = checkpoint(1, 1, &[("cpu", b"one"), ("devices", b"b")]);
        b.trace = {
            let mut trace = Trace::new();
            trace.push(a.trace.events()[0].clone());
            trace.push(TraceEvent { work: 0, rip: 0x2000, kind: ExitKind::Hlt });
            trace
        };
        assert!(matches!(first_difference(&a, &b), Some(Difference::State { .. })));

        // The trace parts at event 0, before the checkpoint: the trace first.
        b.trace = {
            let mut trace = Trace::new();
            trace.push(TraceEvent { work: 0, rip: 0x2000, kind: ExitKind::Hlt });
            trace
        };
        assert!(matches!(first_difference(&a, &b), Some(Difference::Trace { index: 0, .. })));
    }

    #[test]
    fn end_state_differences_are_found_in_order() {
        let a = a_record();

        let mut b = a_record();
        b.stop = Stop::ExitLimit;
        b.regs.rcx = 1;
        assert!(matches!(first_difference(&a, &b), Some(Difference::Stop { .. })));

        let mut b = a_record();
        b.exits = 3;
        assert_eq!(first_difference(&a, &b), Some(Difference::Exits { first: 2, second: 3 }));

        let mut b = a_record();
        b.regs.rcx = 1;
        b.memory[9] = 1;
        assert_eq!(
            first_difference(&a, &b),
            Some(Difference::Register { name: "rcx", first: 0, second: 1 })
        );

        let mut b = a_record();
        b.end = checkpoint(2, 2, &[("cpu", b"two"), ("devices", b"z")]);
        assert_eq!(first_difference(&a, &b), Some(Difference::EndState { parts: vec!["devices"] }));

        let mut b = a_record();
        b.console.push(b'!');
        assert_eq!(first_difference(&a, &b), Some(Difference::Console { offset: 1 }));

        let mut b = a_record();
        b.memory[9] = 1;
        assert_eq!(first_difference(&a, &b), Some(Difference::Memory { addr: 9 }));
        assert_ne!(a.fingerprint(), b.fingerprint());
    }

    #[test]
    fn a_piece_only_one_run_has_counts_as_differing() {
        let a = checkpoint(1, 1, &[("cpu", b"x")]);
        let b = checkpoint(1, 1, &[("cpu", b"x"), ("devices", b"y")]);
        assert_eq!(a.differing_parts(&b), vec!["devices"]);
        assert_eq!(b.differing_parts(&a), vec!["devices"]);
    }

    fn script(text: &[u8]) -> Vec<Step> {
        let mut steps: Vec<Step> = text
            .iter()
            .map(|&byte| {
                Step::exit(0x100b, ExitKind::PortOut { port: COM1, size: 1, data: vec![byte] })
            })
            .collect();
        steps.push(Step::exit(0x100f, ExitKind::Hlt));
        steps
    }

    fn record_script(text: &[u8], how: Recording) -> (RunRecord, usize) {
        let mut vcpu = ScriptedVcpu::new(script(text));
        let mut board = FirstBoard::new();
        let mut stops = 0;
        let record = record(&mut vcpu, &mut board, &mut ManualClock::new(), how, |_| stops += 1)
            .expect("the script is long enough");
        (record, stops)
    }

    #[test]
    fn recording_takes_a_checkpoint_after_every_burst() {
        let how = Recording {
            max_exits: 100,
            burst: 2,
            trace: true,
            checkpoints: true,
            max_work: None,
            preempt: None,
        };
        let (record, stops) = record_script(b"hello", how);

        // Five bytes and a halt are six exits: bursts of two stop after 2, 4 and 6. The run
        // ends in the third burst, so that stop is the end and not a checkpoint.
        assert_eq!(record.stop, Stop::Halted);
        assert_eq!(record.exits, 6);
        assert_eq!(stops, 3);
        assert_eq!(record.checkpoints.iter().map(|c| c.exits).collect::<Vec<_>>(), vec![2, 4]);
        assert_eq!(record.checkpoints[1].events, 4);
        assert_eq!(record.end.exits, 6);
        assert_eq!(record.console, b"hello");

        // The console is device state, so the two checkpoints differ in that piece only.
        assert_eq!(
            record.checkpoints[0].differing_parts(&record.checkpoints[1]),
            vec!["serial port"]
        );
    }

    #[test]
    fn recording_stops_at_the_exit_limit() {
        let how = Recording {
            max_exits: 3,
            burst: 2,
            trace: false,
            checkpoints: true,
            max_work: None,
            preempt: None,
        };
        let (record, _) = record_script(b"hello", how);
        assert_eq!(record.stop, Stop::ExitLimit);
        assert_eq!(record.exits, 3);
        assert_eq!(record.console, b"hel");
        assert!(record.trace.is_empty());
        assert_eq!(record.checkpoints.len(), 1);
    }

    #[test]
    fn two_recordings_of_one_script_are_identical_and_another_script_is_not() {
        let how = Recording {
            max_exits: 100,
            burst: 2,
            trace: true,
            checkpoints: true,
            max_work: None,
            preempt: None,
        };
        let (a, _) = record_script(b"hello", how);
        let (b, _) = record_script(b"hello", how);
        let (c, _) = record_script(b"hellp", how);
        assert_eq!(first_difference(&a, &b), None);
        // The fifth byte is exit 4. The checkpoint after four exits still agrees.
        assert!(matches!(first_difference(&a, &c), Some(Difference::Trace { index: 4, .. })));
    }

    #[test]
    fn a_line_diff_names_the_lines_that_changed() {
        let first = ["boot", "tick 3", "done"];
        let second = ["boot", "tick 4", "extra", "done"];
        assert_eq!(
            line_diff(&first, &second),
            Some(vec![
                LineChange::OnlyFirst("tick 3"),
                LineChange::OnlySecond("tick 4"),
                LineChange::OnlySecond("extra"),
            ])
        );
        assert_eq!(line_diff(&first, &first), Some(Vec::new()));
        assert_eq!(line_diff(&[], &["a"]), Some(vec![LineChange::OnlySecond("a")]));
    }

    #[test]
    fn a_line_that_moved_is_one_removal_and_one_addition() {
        let first = ["a", "moved", "b", "c"];
        let second = ["a", "b", "c", "moved"];
        assert_eq!(
            line_diff(&first, &second),
            Some(vec![LineChange::OnlyFirst("moved"), LineChange::OnlySecond("moved")])
        );
    }

    #[test]
    fn two_runs_that_differ_in_work_alone_are_told_apart() {
        // The same exits and the same state, after another amount of work: what a counter
        // that is not exact looks like on a clock that work does not move.
        let a = a_record();

        let mut b = a_record();
        b.checkpoints[0].work = 1;
        assert_eq!(
            first_difference(&a, &b),
            Some(Difference::Work { exits: 1, first: 0, second: 1 })
        );
        assert_ne!(a.fingerprint(), b.fingerprint());

        let mut b = a_record();
        b.work = 7;
        let difference = first_difference(&a, &b).expect("the runs differ");
        assert_eq!(difference, Difference::Work { exits: 2, first: 0, second: 7 });
        assert_eq!(difference.to_string(), "guest work after 2 exits: w=0  vs  w=7");
        assert_ne!(a.fingerprint(), b.fingerprint());

        // In a trace, W is part of the line.
        let mut b = a_record();
        b.trace = {
            let mut trace = Trace::new();
            trace.push(TraceEvent { work: 3, ..a.trace.events()[0].clone() });
            trace.push(a.trace.events()[1].clone());
            trace
        };
        assert!(matches!(first_difference(&a, &b), Some(Difference::Trace { index: 0, .. })));
    }

    /// A guest that prints `text` one byte per exit, eight units of work apart, and halts.
    fn printing(text: &[u8]) -> Vec<Step> {
        let mut steps = Vec::new();
        for byte in text {
            steps.push(Step::Work(8));
            steps.push(Step::exit(
                0x100b,
                ExitKind::PortOut { port: COM1, size: 1, data: vec![*byte] },
            ));
        }
        steps.push(Step::exit(0x100f, ExitKind::Hlt));
        steps
    }

    #[test]
    fn a_recording_driven_burst_by_burst_is_the_recording_made_in_one_call() {
        use crate::clock::VirtualClock;
        use crate::work::Pace;

        let how = Recording::every(100, 2);
        let clock = || VirtualClock::on_work(Pace::new(1, 4), 100);
        let whole = record(
            &mut ScriptedVcpu::new(printing(b"snapshot")),
            &mut FirstBoard::new(),
            &mut clock(),
            how,
            |_| {},
        )
        .expect("the script is long enough");

        let (mut vcpu, mut board, mut clock) =
            (ScriptedVcpu::new(printing(b"snapshot")), FirstBoard::new(), clock());
        let mut recorder = Recorder::new(how);
        let mut bursts = 0;
        let stop = loop {
            bursts += 1;
            if let Some(stop) = recorder.burst(&mut vcpu, &mut board, &mut clock).expect("a burst")
            {
                break stop;
            }
            // Between two bursts the recording says where it stands.
            assert_eq!(recorder.exits(), 2 * bursts);
            assert_eq!(recorder.checkpoints().len() as u64, bursts);
            assert_eq!(recorder.trace().len() as u64, 2 * bursts);
            let own = recorder.checkpoint(&vcpu, &board, &clock).expect("a checkpoint");
            assert_eq!(Some(&own), recorder.checkpoints().last());
        };
        assert_eq!(stop, Stop::Halted);
        let pieces = recorder.finish(stop, &vcpu, &board, &clock).expect("the record");
        assert_eq!(first_difference(&whole, &pieces), None);
        assert_eq!(whole.fingerprint(), pieces.fingerprint());
    }

    #[test]
    fn a_recording_goes_back_to_a_mark_and_a_branch_counts_on_from_one() {
        use crate::clock::VirtualClock;
        use crate::work::Pace;

        let how = Recording {
            preempt: Some(Preempt { seed: Seed(4), mean_gap: 1_000 }),
            ..Recording::every(100, 2)
        };
        // The scripted CPU cannot go back, and need not: what is tested is the recording.
        let script = printing(b"a text long enough for every burst of this test");
        let (mut vcpu, mut board) = (ScriptedVcpu::new(script), FirstBoard::new());
        let mut clock = VirtualClock::on_work(Pace::new(1, 4), 100);
        let mut recorder = Recorder::new(how);
        assert_eq!(recorder.burst(&mut vcpu, &mut board, &mut clock).expect("a burst"), None);
        let mark = recorder.mark();
        assert_eq!((mark.exits(), mark.events(), mark.checkpoints()), (2, 2, 1));
        let kept = (recorder.trace().clone(), recorder.checkpoints().to_vec());

        // The machine goes on, and is then put back: the recording forgets what came after.
        for _ in 0..2 {
            assert_eq!(recorder.burst(&mut vcpu, &mut board, &mut clock).expect("a burst"), None);
        }
        assert_eq!((recorder.exits(), recorder.checkpoints().len()), (6, 3));
        let later = recorder.mark();
        assert!(recorder.rewind(&mark), "the mark is on the recording's own path");
        assert_eq!(recorder.mark(), mark);
        assert_eq!((recorder.trace(), recorder.checkpoints()), (&kept.0, &kept.1[..]));
        assert_eq!(recorder.trace().counts(), kept.0.counts());

        // The same mark again, and again after going on: still on the path.
        assert!(recorder.rewind(&mark));
        assert_eq!(recorder.burst(&mut vcpu, &mut board, &mut clock).expect("a burst"), None);
        assert!(recorder.rewind(&mark));
        assert_eq!((recorder.trace(), recorder.checkpoints()), (&kept.0, &kept.1[..]));

        // The mark taken ahead, on the path that was given up: the recording cannot have
        // what led there any more, so it starts afresh at that mark.
        let mut elsewhere = recorder.clone();
        assert!(!elsewhere.rewind(&later));
        assert!(elsewhere.trace().is_empty() && elsewhere.checkpoints().is_empty());
        assert_eq!((elsewhere.exits(), elsewhere.mark().events()), (later.exits(), later.events()));
        // From there it has a path again, and its own marks are on it.
        let there = elsewhere.mark();
        assert_eq!(elsewhere.burst(&mut vcpu, &mut board, &mut clock).expect("a burst"), None);
        assert!(elsewhere.rewind(&there));
        // And the first mark is not: the recording no longer holds the way to it.
        assert!(!elsewhere.rewind(&mark));

        // A branch starts with nothing recorded, and counts its exits and its trace on
        // from the mark: its first state hash is the third of the run.
        let mut branch = Recorder::from_mark(how, &mark);
        assert!(branch.trace().is_empty() && branch.checkpoints().is_empty());
        assert_eq!(branch.burst(&mut vcpu, &mut board, &mut clock).expect("a burst"), None);
        let first = &branch.checkpoints()[0];
        assert_eq!((first.exits, first.events), (mark.exits() + 2, mark.events() + 2));
        assert_eq!(branch.mark().events(), mark.events() + 2);

        // With a seed of its own a branch has other preemption points, from where it is.
        let reseeded = mark.clone().reseeded(Seed(5), 16);
        assert_ne!(reseeded, mark);
        assert_eq!(mark.clone().reseeded(Seed(5), 16), reseeded);
        assert_ne!(mark.clone().reseeded(Seed(6), 16), reseeded);
        let next_at = |mark: &RecorderMark| mark.preemption.as_ref().map(Preemption::next_at);
        assert!(next_at(&reseeded) > Some(16));
    }

    #[test]
    fn a_recording_carries_the_work_and_the_clock() {
        use crate::clock::VirtualClock;
        use crate::work::Pace;

        let steps = vec![
            Step::Work(8),
            Step::exit(0x100b, ExitKind::PortOut { port: COM1, size: 1, data: vec![b'a'] }),
            Step::Work(8),
            Step::exit(0x100b, ExitKind::PortOut { port: COM1, size: 1, data: vec![b'b'] }),
            Step::Work(4),
            Step::exit(0x100f, ExitKind::Hlt),
        ];
        let how = Recording {
            max_exits: 100,
            burst: 1,
            trace: true,
            checkpoints: true,
            max_work: None,
            preempt: None,
        };
        let run = |steps: Vec<Step>| {
            let mut clock = VirtualClock::on_work(Pace::new(1, 4), 100);
            record(&mut ScriptedVcpu::new(steps), &mut FirstBoard::new(), &mut clock, how, |_| {})
                .expect("the script is long enough")
        };
        let first = run(steps.clone());
        assert_eq!(first.work, 20);
        assert_eq!(first.checkpoints.iter().map(|c| c.work).collect::<Vec<_>>(), [8, 16]);
        assert_eq!(first.end.work, 20);
        assert!(first.end.parts.iter().any(|part| part.name == "virtual clock"));
        assert_eq!(
            first.checkpoints[0].to_string().split("  ").next(),
            Some("exits=1 events=1 w=8")
        );

        // One unit of work more before the second exit: too little to move the clock's
        // time, and still another state.
        let mut other = steps;
        other[2] = Step::Work(9);
        let second = run(other);
        let difference = first_difference(&first, &second).expect("the runs differ");
        assert!(
            matches!(difference, Difference::Trace { index: 1, .. }),
            "the first event after the extra work should differ, got: {difference}"
        );
        assert_eq!(first.checkpoints[1].differing_parts(&second.checkpoints[1]), ["virtual clock"]);
    }
}
