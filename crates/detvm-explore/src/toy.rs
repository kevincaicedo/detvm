//! A machine made of arithmetic, for trying the orchestrator where there is no KVM.
//!
//! A toy machine has what the orchestrator needs to see of a real one and nothing else. A
//! burst turns one number into the next, by a rule that its three seeds are part of. Now
//! and then the number makes the "guest" report a line or an assertion, or leaves its
//! clock idle. After a set number of bursts the run ends.
//!
//! **A toy guest can have a bug planted in it** ([`Toy::rare`], [`Toy::deep`]). Now and
//! then, by its number, the guest goes one level deeper and says so. At the level
//! [`Toy::deep`] an assertion does not hold and the run ends with exit code 1. Each level
//! is rare, so a run that starts at the boot almost never gets through several of them,
//! and a search that goes on from the runs that got one level further gets there.
//!
//! It is as deterministic as a machine can be: the same seeds give the same numbers. So
//! whatever differs between two runs of the orchestrator on toy machines is the
//! orchestrator's own doing.
//!
//! A [`Gate`] lets a test decide when a toy machine's next burst may begin, which is how
//! a test puts a command in the middle of a run without a race.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use detvm_core::twin::Hash;
use detvm_core::{Seed, Seeds, Stop};

use crate::engine::{Engine, Machine, Point, Seen};

/// The burst after which a toy guest says that its set-up is complete.
pub const SETUP_AT: u64 = 3;

/// The name of the assertion that a toy guest's planted bug breaks.
pub const PROPERTY: &str = "the guest never gets to the last level";

/// How many exits a toy machine's burst counts as.
pub const EXITS_A_BURST: u64 = 100;

/// A guest made of arithmetic, and the engine that makes its machines.
#[derive(Clone, Debug)]
pub struct Toy {
    /// How many bursts a run lasts, counted from its boot.
    pub length: u64,
    /// The seeds of a machine that is booted.
    pub seeds: Seeds,
    /// Every so many bursts the machine stands at a place where it cannot be saved. 0 is
    /// never.
    pub unclean_every: u64,
    /// The burst in which the engine fails, for trying what the orchestrator makes of
    /// that. Counted from the boot, from 1.
    pub breaks_in: Option<u64>,
    /// The burst in which the machine panics, and its worker's thread with it.
    pub panics_in: Option<u64>,
    /// One burst in this many takes the guest a level deeper. 0 is never.
    pub rare: u64,
    /// The level at which the guest's assertion does not hold, and the run ends with exit
    /// code 1.
    pub deep: u64,
    /// Makes a burst take the host a while, longer for some numbers than for others, so
    /// that the runs of a plan do not finish in the plan's order. 0 is no time at all.
    pub slow: u64,
    /// What holds a machine back before each burst, when a test wants to.
    pub gate: Option<Arc<Gate>>,
    /// A planted leak: a machine that is used for a second run keeps one bit of its
    /// first. See [`Engine::rebase`].
    pub stale: bool,
}

impl Toy {
    /// A guest whose runs are `length` bursts long, with seeds 1, 2 and 3.
    #[must_use]
    pub fn new(length: u64) -> Self {
        Self {
            length,
            seeds: Seeds { seed: Seed(1), timing: Seed(2), preempt: Seed(3), faults: Seed(0) },
            unclean_every: 0,
            breaks_in: None,
            panics_in: None,
            rare: 0,
            deep: 0,
            slow: 0,
            gate: None,
            stale: false,
        }
    }

    /// The record of a run from the boot to the end with nothing done to the machine on
    /// the way: what any run with commands in it has to come to as well.
    #[must_use]
    pub fn plain(&self) -> ToyRecord {
        let mut machine = ToyMachine::booted(&Self { gate: None, ..self.clone() });
        loop {
            match machine.burst() {
                Ok(Some(stop)) => return ToyRecord { steps: machine.now.steps, stop },
                Ok(None) => {}
                // A guest that breaks has no plain run. What it did up to there is it.
                Err(_) => return ToyRecord { steps: machine.now.steps, stop: Stop::Shutdown },
            }
        }
    }
}

/// A toy machine at one moment, whole.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToySnapshot {
    bursts: u64,
    value: u64,
    seeds: Seeds,
    idle_ns: u64,
    seen: Seen,
    /// How deep the guest has got towards its planted bug.
    level: u64,
    /// The number after every burst so far: the run's record.
    steps: Vec<u64>,
    /// What the guest has said.
    journal: Vec<String>,
}

impl ToySnapshot {
    /// How many bursts the machine had run.
    #[must_use]
    pub fn bursts(&self) -> u64 {
        self.bursts
    }
}

/// A toy snapshot made ready to branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToySealed(ToySnapshot);

/// What is left of a toy machine's run: the number after every burst, and how it ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToyRecord {
    /// The number after every burst.
    pub steps: Vec<u64>,
    /// How the run ended.
    pub stop: Stop,
}

/// The one way a toy engine fails: on purpose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Broke {
    /// The burst it failed in.
    pub burst: u64,
}

/// A toy machine.
#[derive(Debug)]
pub struct ToyMachine {
    length: u64,
    unclean_every: u64,
    breaks_in: Option<u64>,
    panics_in: Option<u64>,
    rare: u64,
    deep: u64,
    slow: u64,
    gate: Option<Arc<Gate>>,
    now: ToySnapshot,
}

impl ToyMachine {
    fn booted(toy: &Toy) -> Self {
        let now = ToySnapshot {
            bursts: 0,
            value: 0x6465_7476_6d21_2121,
            seeds: toy.seeds,
            idle_ns: 0,
            seen: Seen::default(),
            level: 0,
            steps: Vec::new(),
            journal: Vec::new(),
        };
        Self::at(toy, now)
    }

    fn at(toy: &Toy, now: ToySnapshot) -> Self {
        Self {
            length: toy.length,
            unclean_every: toy.unclean_every,
            breaks_in: toy.breaks_in,
            panics_in: toy.panics_in,
            rare: toy.rare,
            deep: toy.deep,
            slow: toy.slow,
            gate: toy.gate.clone(),
            now,
        }
    }
}

/// One step of a toy guest: the next number, from the last one, the seeds and how far the
/// run has got. A generator in the manner of SplitMix64.
fn next(value: u64, seeds: Seeds, burst: u64) -> u64 {
    // The fourth seed is 0 in a run without faults, and then changes nothing here.
    let seeds = seeds.seed.0
        ^ seeds.timing.0.rotate_left(21)
        ^ seeds.preempt.0.rotate_left(42)
        ^ seeds.faults.0.rotate_left(7);
    let mut mixed = value
        .wrapping_add(0x9e37_79b9_7f4a_7c15)
        .wrapping_add(seeds.wrapping_mul(0xbf58_476d_1ce4_e5b9))
        .wrapping_add(burst);
    mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    mixed ^ (mixed >> 31)
}

impl Machine for ToyMachine {
    type Snapshot = ToySnapshot;
    type Record = ToyRecord;
    type Error = Broke;

    fn burst(&mut self) -> Result<Option<Stop>, Broke> {
        if let Some(gate) = &self.gate {
            gate.pass();
        }
        let burst = self.now.bursts + 1;
        if self.breaks_in == Some(burst) {
            return Err(Broke { burst });
        }
        assert!(self.panics_in != Some(burst), "a toy machine failed on purpose, in burst {burst}");
        let now = &mut self.now;
        now.bursts = burst;
        now.value = next(now.value, now.seeds, now.bursts);
        now.steps.push(now.value);

        // The host's time, and nothing of the guest's.
        for _ in 0..(now.value % 64) * self.slow {
            std::hint::spin_loop();
        }

        // What the guest "does" in the burst follows from the number.
        if now.bursts == SETUP_AT {
            now.seen.setup_complete = true;
            now.journal.push("setup complete".to_owned());
        }
        if now.value.is_multiple_of(4) {
            // One of a few lines, the later ones rarer: a run seldom says a new one.
            let which = (now.value >> 2).trailing_zeros().min(12);
            now.journal.push(format!("log the number ended in {which} zeroes"));
        }
        if now.value % 8 == 1 {
            now.seen.held += 1;
            now.journal.push("assertion held: the number is odd".to_owned());
        }
        if now.value % 16 == 3 {
            now.idle_ns += 5_000_000;
        }
        // The planted bug. Its own bits of the number decide, so that it is rare on its
        // own account.
        if self.rare > 0 && (now.value >> 20).is_multiple_of(self.rare) {
            now.level += 1;
            if now.level >= self.deep {
                now.seen.failed += 1;
                now.journal.push(format!("assertion FAILED: {PROPERTY}"));
                now.journal.push("exit 1".to_owned());
                now.seen.lines = now.journal.len() as u64;
                now.seen.exit_code = Some(1);
                return Ok(Some(Stop::Exited { code: 1 }));
            }
            now.journal.push(format!("log the guest is at level {}", now.level));
        }
        if now.bursts >= self.length {
            now.journal.push("exit 0".to_owned());
            now.seen.lines = now.journal.len() as u64;
            now.seen.exit_code = Some(0);
            return Ok(Some(Stop::Exited { code: 0 }));
        }
        now.seen.lines = now.journal.len() as u64;
        Ok(None)
    }

    fn point(&self) -> Point {
        Point {
            now_ns: self.now.bursts * 1_000_000 + self.now.idle_ns,
            work: self.now.bursts * 10_000,
            exits: self.now.bursts * EXITS_A_BURST,
            idle_ns: self.now.idle_ns,
        }
    }

    fn seen(&self) -> Seen {
        self.now.seen
    }

    fn said(&self, from: u64) -> Vec<String> {
        let from = usize::try_from(from).unwrap_or(usize::MAX).min(self.now.journal.len());
        self.now.journal[from..].to_vec()
    }

    fn snapshot(&mut self) -> Result<Option<ToySnapshot>, Broke> {
        let unclean = self.unclean_every > 0
            && self.now.bursts > 0
            && self.now.bursts.is_multiple_of(self.unclean_every);
        Ok((!unclean).then(|| self.now.clone()))
    }

    fn restore(&mut self, to: &ToySnapshot, seeds: Option<Seeds>) -> Result<(), Broke> {
        self.now = to.clone();
        if let Some(seeds) = seeds {
            self.now.seeds = seeds;
        }
        Ok(())
    }

    fn finish(&mut self, stop: Stop) -> Result<ToyRecord, Broke> {
        Ok(ToyRecord { steps: self.now.steps.clone(), stop })
    }
}

impl Engine for Toy {
    type Machine = ToyMachine;
    type Snapshot = ToySnapshot;
    type Sealed = ToySealed;
    type Record = ToyRecord;
    type Error = Broke;

    // A toy machine is the same on every CPU.
    fn boot(&self, _cpu: usize) -> Result<ToyMachine, Broke> {
        Ok(ToyMachine::booted(self))
    }

    fn seal(&self, snapshot: &ToySnapshot) -> Result<ToySealed, Broke> {
        Ok(ToySealed(snapshot.clone()))
    }

    fn branch(
        &self,
        from: &ToySealed,
        _cpu: usize,
        seeds: Option<Seeds>,
    ) -> Result<ToyMachine, Broke> {
        let mut now = from.0.clone();
        if let Some(seeds) = seeds {
            now.seeds = seeds;
        }
        Ok(ToyMachine::at(self, now))
    }

    fn rebase(
        &self,
        machine: &mut ToyMachine,
        from: &ToySealed,
        seeds: Option<Seeds>,
    ) -> Result<(), Broke> {
        // What a toy machine keeps of its last run, when it is told to: a planted leak.
        let stale = machine.now.value & 1;
        machine.restore(&from.0, seeds)?;
        if self.stale {
            machine.now.value ^= stale;
        }
        Ok(())
    }

    // What a toy snapshot holds grows with the run it is of.
    fn size(&self, sealed: &ToySealed) -> u64 {
        1_000 + 8 * sealed.0.steps.len() as u64
    }

    fn fingerprint(&self, record: &ToyRecord) -> Hash {
        // No hash function: a toy's last number, how long it ran and how it ended say
        // which run it was.
        let mut hash = [0; 32];
        hash[..8].copy_from_slice(&record.steps.last().copied().unwrap_or(0).to_le_bytes());
        hash[8..16].copy_from_slice(&(record.steps.len() as u64).to_le_bytes());
        hash[16] = match record.stop {
            Stop::Exited { code } => code,
            _ => 0xff,
        };
        hash
    }
}

/// Holds a toy machine back before each burst until a test lets it go on.
///
/// A burst that waits at the gate has begun as far as the worker is concerned: the worker
/// is inside it and serves nothing. So a test that waits until the machine is held, sends
/// a command, and then lets one burst pass knows that the command arrived during that
/// burst, and at which boundary it has to be served.
#[derive(Debug, Default)]
pub struct Gate {
    state: Mutex<GateState>,
    moved: Condvar,
}

#[derive(Debug, Default)]
struct GateState {
    /// How many more bursts may begin. `u64::MAX` is all of them.
    allowed: u64,
    /// Whether a machine stands before a burst it may not begin.
    held: bool,
}

impl Gate {
    /// A gate that lets nothing through yet.
    #[must_use]
    pub fn closed() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn state(&self) -> MutexGuard<'_, GateState> {
        // A test that failed while it held the lock has left nothing half done in it.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lets `bursts` more bursts begin.
    pub fn open(&self, bursts: u64) {
        let mut state = self.state();
        state.allowed = state.allowed.saturating_add(bursts);
        self.moved.notify_all();
    }

    /// Lets every burst from now on begin.
    pub fn open_for_good(&self) {
        self.state().allowed = u64::MAX;
        self.moved.notify_all();
    }

    /// Waits until a machine stands before a burst that it may not begin: every burst
    /// that was let through is over, and the next has been asked for.
    pub fn wait_until_held(&self) {
        let mut state = self.state();
        while !(state.held && state.allowed == 0) {
            state = self.moved.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Opens the gate for good when the answer is dropped. A test declares it after its
    /// workers, so that a test which fails does not leave a worker waiting at the gate
    /// while the test waits for the worker.
    #[must_use]
    pub fn open_at_the_end(self: &Arc<Self>) -> OpenAtTheEnd {
        OpenAtTheEnd(Arc::clone(self))
    }

    /// A machine's side: waits until its next burst may begin.
    fn pass(&self) {
        let mut state = self.state();
        state.held = true;
        self.moved.notify_all();
        while state.allowed == 0 {
            state = self.moved.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
        if state.allowed != u64::MAX {
            state.allowed -= 1;
        }
        state.held = false;
    }
}

/// See [`Gate::open_at_the_end`].
#[derive(Debug)]
pub struct OpenAtTheEnd(Arc<Gate>);

impl Drop for OpenAtTheEnd {
    fn drop(&mut self) {
        self.0.open_for_good();
    }
}
