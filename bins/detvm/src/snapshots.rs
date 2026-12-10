//! The snapshot commands: `rewind` and `branch` (milestone M7).
//!
//! Both drive a run burst by burst, and do something to the machine between two bursts.
//! `rewind` takes a snapshot, lets the guest run ahead, puts the snapshot back and lets it
//! run the same stretch again. `branch` seals one snapshot and starts many machines from
//! it at once. Each compares what it got with what it must be, and says where they part.

use std::process::ExitCode;
use std::time::{Duration, Instant};

use detvm_core::twin::{Checkpoint, short};
use detvm_core::{
    ExitKind, Recorder, RunRecord, Seed, StatePart, Stop, Trace, TraceEvent, VirtualClock,
    first_difference,
};
use detvm_devices::PcBoard;
use detvm_kvm::{Error, Machine, StallGuard};
use detvm_snap::{Forget, PutBack, Sealed, Seeds, Snapshot, Snapshots};

use crate::{
    DIFFERENT, Guest, Kind, Options, RunMode, SnapshotLeak, devices, kvm_error, on_kvm, report,
    run_guest, summary,
};

/// A machine with its board, its clock and its recording: a run that this module drives.
struct Session {
    // The guard first: it must be gone before the CPU it watches.
    _guard: Option<StallGuard>,
    machine: Machine,
    board: PcBoard,
    clock: VirtualClock,
    recorder: Recorder,
    snapshots: Snapshots,
    /// The machine before its first instruction, when it can lose its power: what the
    /// power comes back to.
    cold: Option<Snapshot>,
    cpu: usize,
    /// How many times a snapshot had to wait for the next burst boundary, because the CPU
    /// was not at a clean point.
    waited: u64,
}

impl Session {
    /// The guest's machine, new, on CPU `cpu`, to which the calling thread is pinned.
    fn start(guest: &Guest, mode: RunMode, cpu: usize) -> Result<Self, Error> {
        detvm_kvm::pin_to_cpu(cpu)?;
        let (mut machine, board) = on_kvm::start(guest, mode, cpu)?;
        let clock = VirtualClock::on_work(mode.pace, mode.ns_per_exit);
        let recorder = Recorder::new(on_kvm::recording_of(mode));
        let mut snapshots = Snapshots::of(&machine.vcpu);
        let cold = if guest.has_power_cut() {
            let taken = snapshots.take(&mut machine.vcpu, &board, &clock, &recorder)?;
            Some(taken.map(|taken| taken.snapshot).ok_or(Error::Unsettled(
                "a machine that has not run could not be saved for its power cuts",
            ))?)
        } else {
            None
        };
        Ok(Self {
            _guard: on_kvm::guard(&machine, mode)?,
            clock,
            recorder,
            snapshots,
            cold,
            machine,
            board,
            cpu,
            waited: 0,
        })
    }

    /// A branch of `sealed` on CPU `cpu`, to which the calling thread is pinned. `cold`
    /// is the first machine before its first instruction, when it can lose its power.
    fn branch(
        sealed: &Sealed,
        cold: Option<&Snapshot>,
        mode: RunMode,
        cpu: usize,
        seeds: Option<Seeds>,
    ) -> Result<Self, Error> {
        detvm_kvm::pin_to_cpu(cpu)?;
        let branch = sealed.branch(on_kvm::setup_of(mode), seeds, &[])?;
        Ok(Self {
            _guard: on_kvm::guard(&branch.machine, mode)?,
            recorder: Recorder::from_mark(on_kvm::recording_of(mode), &branch.mark),
            machine: branch.machine,
            board: branch.board,
            clock: branch.clock,
            snapshots: branch.snapshots,
            cold: cold.cloned(),
            cpu,
            waited: 0,
        })
    }

    /// The guest's time, in nanoseconds.
    fn now_ns(&self) -> u64 {
        self.board.now_ns()
    }

    /// One burst. A power cut is not the end of the run: the machine boots again with
    /// what its disks kept, and the run goes on.
    fn burst(&mut self) -> Result<Option<Stop>, Error> {
        let stop = self.recorder.burst(&mut self.machine.vcpu, &mut self.board, &mut self.clock)?;
        if stop == Some(Stop::PowerCut)
            && let Some(cold) = &self.cold
        {
            self.snapshots.power_cycle(
                cold,
                &mut self.machine.vcpu,
                &mut self.board,
                &mut self.clock,
                &mut self.recorder,
            )?;
            return Ok(None);
        }
        Ok(stop)
    }

    /// Runs bursts until the guest's time is `until_ns` or later, and at least one. Returns
    /// how the run ended, if it did, and how many bursts that was.
    fn run_until(&mut self, until_ns: u64) -> Result<(Option<Stop>, u64), Error> {
        let mut bursts = 0;
        loop {
            bursts += 1;
            if let Some(stop) = self.burst()? {
                return Ok((Some(stop), bursts));
            }
            if self.now_ns() >= until_ns {
                return Ok((None, bursts));
            }
        }
    }

    /// Runs `bursts` bursts, or to the end of the run if that comes first.
    fn run_bursts(&mut self, bursts: u64) -> Result<Option<Stop>, Error> {
        for _ in 0..bursts {
            if let Some(stop) = self.burst()? {
                return Ok(Some(stop));
            }
        }
        Ok(None)
    }

    /// Takes a snapshot at this burst boundary, or at the first one after it where the CPU
    /// is at a clean point. Returns how the run ended instead, if it ended on the way.
    fn snapshot(&mut self) -> Result<Result<(Snapshot, usize, Duration), Stop>, Error> {
        loop {
            let started = now();
            let taken = self.snapshots.take(
                &mut self.machine.vcpu,
                &self.board,
                &self.clock,
                &self.recorder,
            )?;
            if let Some(taken) = taken {
                return Ok(Ok((taken.snapshot, taken.pages, started.elapsed())));
            }
            self.waited += 1;
            if let Some(stop) = self.burst()? {
                return Ok(Err(stop));
            }
        }
    }

    fn restore(&mut self, to: &Snapshot, forget: Forget) -> Result<(PutBack, Duration), Error> {
        let started = now();
        let back = self.snapshots.restore(
            to,
            &mut self.machine.vcpu,
            &mut self.board,
            &mut self.clock,
            &mut self.recorder,
            forget,
        )?;
        Ok((back, started.elapsed()))
    }

    /// The record of the run, which ended with `stop`. Memory is read whole once, to check
    /// the hash that was kept page by page. `keep_memory` says whether the record then
    /// holds every byte of it, as the record of a twin run does, or lets it go: the hash
    /// stands for it, and many branches at once would hold many memories.
    fn finish(self, stop: Stop, keep_memory: bool) -> Result<RunRecord, Error> {
        on_kvm::note_second_tries(&self.machine.vcpu);
        let record = self.recorder.finish(stop, &self.machine.vcpu, &self.board, &self.clock)?;
        let mut record = if keep_memory {
            detvm_kvm::with_memory(record, &self.machine.vcpu)?
        } else {
            detvm_kvm::check_memory(&self.machine.vcpu)?;
            record
        };
        on_kvm::add_disks(&mut record, &devices::Report::of(&self.board, false));
        Ok(record)
    }

    /// Runs to the end of the run, or until the guest's time is `until_ns`, and gives the
    /// record.
    fn run_out(mut self, until_ns: Option<u64>) -> Result<RunRecord, Error> {
        let stop = loop {
            if let Some(stop) = self.burst()? {
                break stop;
            }
            if until_ns.is_some_and(|until| self.now_ns() >= until) {
                break Stop::ExitLimit;
            }
        };
        self.finish(stop, false)
    }
}

/// The time on the host's clock. For people only: how long a snapshot took reaches no
/// guest and decides nothing.
#[allow(clippy::disallowed_methods)]
fn now() -> Instant {
    Instant::now()
}

fn ms(ns: u64) -> String {
    format!("{}.{:03}", ns / 1_000_000, ns % 1_000_000 / 1_000)
}

fn micros(time: Duration) -> u64 {
    u64::try_from(time.as_micros()).unwrap_or(u64::MAX)
}

/// The smallest, the middle and the largest of some numbers.
fn spread(mut values: Vec<u64>) -> (u64, u64, u64) {
    values.sort_unstable();
    match values.as_slice() {
        [] => (0, 0, 0),
        [first, .., last] => (*first, values[values.len() / 2], *last),
        [only] => (*only, *only, *only),
    }
}

fn forget_of(options: &Options) -> Forget {
    match options.leaks.snapshot {
        None => Forget::Nothing,
        Some(SnapshotLeak::Timer) => Forget::Timer,
        Some(SnapshotLeak::Registers) => Forget::Registers,
        Some(SnapshotLeak::DevicePages) => Forget::DeviceWrites,
    }
}

/// The guest of a snapshot command. A flat guest gets the devices of a PC around it
/// whatever it was written for: a snapshot is of that board.
fn guest_of(options: &Options) -> Result<Guest, String> {
    let mut guest = options.guest()?;
    if let Guest::Flat { devices, .. } = &mut guest {
        *devices = detvm_core::guest::Devices::Pc;
    }
    Ok(guest)
}

/// Why the snapshot commands cannot run with these options, if they cannot.
fn refused(options: &Options) -> Option<String> {
    if options.leaks.host_time {
        return Some(
            "a snapshot holds the guest's clock, and --leak host-time puts the host's in it: \
             the two do not go together"
                .to_owned(),
        );
    }
    None
}

/// What a guest did over one stretch of a run.
struct Stretch {
    stop: Option<Stop>,
    events: Vec<TraceEvent>,
    checkpoints: Vec<Checkpoint>,
    /// The state at the end of the stretch, as hashes.
    end: Checkpoint,
    /// The same state in full, to name the field that differs.
    end_state: Vec<StatePart>,
}

impl Stretch {
    /// What `session` recorded since it held `events` exits and `checkpoints` state hashes.
    fn of(
        session: &Session,
        stop: Option<Stop>,
        events: usize,
        checkpoints: usize,
    ) -> Result<Self, Error> {
        let (vcpu, board, clock) = (&session.machine.vcpu, &session.board, &session.clock);
        Ok(Self {
            stop,
            events: session.recorder.trace().events()[events..].to_vec(),
            checkpoints: session.recorder.checkpoints()[checkpoints..].to_vec(),
            end: session.recorder.checkpoint(vcpu, board, clock)?,
            end_state: session.recorder.state(vcpu, board, clock)?,
        })
    }

    /// Where the second time through differs from the first, in words. Empty when it does
    /// not.
    fn differences(&self, again: &Self) -> Vec<String> {
        let mut found = Vec::new();
        let events = self.events.iter().zip(&again.events).position(|(one, two)| one != two);
        match events {
            Some(index) => found.push(format!(
                "exit {} of the stretch: the first time `{}`, the second time `{}`",
                index + 1,
                self.events[index],
                again.events[index]
            )),
            None if self.events.len() != again.events.len() => found.push(format!(
                "the first time {} exits and injected interrupts, the second time {}",
                self.events.len(),
                again.events.len()
            )),
            None => {}
        }
        let hashes = self
            .checkpoints
            .iter()
            .zip(&again.checkpoints)
            .find(|(one, two)| one != two)
            .map(|(one, two)| (one.exits, one.differing_parts(two)));
        if let Some((exits, parts)) = hashes {
            found.push(format!(
                "the state hash after {exits} exits: the pieces that differ are {}",
                if parts.is_empty() { "none, the counts do".to_owned() } else { parts.join(", ") }
            ));
        }
        if self.end != again.end {
            let parts = self.end.differing_parts(&again.end);
            found.push(format!(
                "the state at the end of the stretch (first time {} exits and w={}, second \
                 time {} and w={}): the pieces that differ are {}",
                self.end.exits,
                self.end.work,
                again.end.exits,
                again.end.work,
                if parts.is_empty() { "none".to_owned() } else { parts.join(", ") }
            ));
            for (one, two) in self.end_state.iter().zip(&again.end_state) {
                let fields = one.differing_fields(two);
                if !fields.is_empty() {
                    found.push(format!("  in {}: {}", one.name, fields.join(", ")));
                }
            }
        }
        if self.stop != again.stop {
            let words = |stop: &Option<Stop>| {
                stop.as_ref().map_or_else(|| "the guest ran on".to_owned(), Stop::to_string)
            };
            found.push(format!(
                "the first time {}, the second time {}",
                words(&self.stop),
                words(&again.stop)
            ));
        }
        found
    }
}

/// One round of `rewind`, for the table.
struct Round {
    at_ns: u64,
    copied: usize,
    take: Duration,
    restored: usize,
    restore: Duration,
    exits: u64,
    /// How much work lay between the snapshot and the first time the monitor stopped the
    /// guest at an exact count of its work after the snapshot was put back, if it did in
    /// this stretch.
    first_stop: Option<u64>,
}

/// `detvm rewind`: a run with snapshots and restores in it.
pub fn rewind(options: &Options) -> Result<ExitCode, String> {
    if let Some(why) = refused(options) {
        return Err(why);
    }
    let guest = guest_of(options)?;
    let forget = forget_of(options);
    let snap = options.snap;
    let (every_ns, from_ns) = (snap.every_ms * 1_000_000, snap.from_ms * 1_000_000);
    let ahead_ns = snap.ahead_ms.unwrap_or(snap.every_ms) * 1_000_000;

    // The run nobody touches.
    let plain = run_guest(&guest, options.mode(&guest, 0, Kind::Twin))?;
    eprintln!("detvm: the plain run on CPU {}: {}", plain.cpu, summary(&plain.record));

    // The same run again, on another core, with snapshots and restores in it.
    let mode = options.mode(&guest, 1, Kind::Twin);
    let cpu = on_kvm::choose_cpu(mode).map_err(|error| kvm_error(&error))?;
    let outcome = (|| -> Result<_, Error> {
        let mut session = Session::start(&guest, mode, cpu)?;
        let mut rounds: Vec<Round> = Vec::new();
        let mut next_ns = from_ns;
        let stop = loop {
            if let Some(stop) = session.burst()? {
                break stop;
            }
            let wanted = snap.times.is_none_or(|times| (rounds.len() as u64) < times);
            if !wanted || session.now_ns() < next_ns {
                continue;
            }
            let (snapshot, copied, take) = match session.snapshot()? {
                Ok(taken) => taken,
                Err(stop) => break stop,
            };
            let at_ns = session.now_ns();
            let held = (session.recorder.trace().len(), session.recorder.checkpoints().len());

            // Ahead, and what the guest did there.
            let (stop, bursts) = session.run_until(at_ns + ahead_ns)?;
            let first = Stretch::of(&session, stop, held.0, held.1)?;
            // Back, and the same stretch again.
            let (back, restore) = session.restore(&snapshot, forget)?;
            let stop = session.run_bursts(bursts)?;
            let again = Stretch::of(&session, stop.clone(), held.0, held.1)?;

            rounds.push(Round {
                at_ns,
                copied,
                take,
                restored: back.pages,
                restore,
                exits: first.end.exits - snapshot.exits(),
                first_stop: again
                    .events
                    .iter()
                    .find(|event| matches!(event.kind, ExitKind::Stopped | ExitKind::Preempted))
                    .map(|event| event.work - snapshot.work()),
            });
            let differences = first.differences(&again);
            if !differences.is_empty() {
                return Ok(Err((rounds, differences)));
            }
            if let Some(stop) = stop {
                break stop;
            }
            next_ns = at_ns + every_ns;
        };
        let numbers = (session.machine.vcpu.vm().memory().pages_hashed(), session.waited);
        Ok(Ok((session.finish(stop, true)?, rounds, numbers)))
    })()
    .map_err(|error| kvm_error(&error))?;

    let table = |rounds: &[Round]| {
        println!("round      at ms   copied  took us  restored  took us  exits ahead");
        for (index, round) in rounds.iter().enumerate() {
            println!(
                "{:>5} {:>10} {:>8} {:>8} {:>9} {:>8} {:>12}",
                index + 1,
                ms(round.at_ns),
                round.copied,
                micros(round.take),
                round.restored,
                micros(round.restore),
                round.exits,
            );
        }
    };
    let (record, rounds, (hashed, waited)) = match outcome {
        Ok(whole) => whole,
        Err((rounds, differences)) => {
            table(&rounds);
            println!(
                "DIFFERENT: round {}, the snapshot at {} ms of the guest's time: the guest did \
                 not do the same again after the snapshot was put back.",
                rounds.len(),
                ms(rounds[rounds.len() - 1].at_ns)
            );
            for difference in differences {
                println!("  {difference}");
            }
            return Ok(ExitCode::from(DIFFERENT));
        }
    };
    eprintln!("detvm: the run with snapshots on CPU {cpu}: {}", summary(&record));
    table(&rounds);
    if rounds.is_empty() {
        return Err("no snapshot was taken: the run ended before --from-ms".to_owned());
    }

    // Everything but the first snapshot, which holds all the guest wrote since it was
    // made, and not what it wrote in one stretch.
    let later = &rounds[1.min(rounds.len() - 1)..];
    let pages =
        |of: fn(&Round) -> usize| spread(later.iter().map(|round| of(round) as u64).collect());
    let times =
        |of: fn(&Round) -> Duration| spread(later.iter().map(|round| micros(of(round))).collect());
    let (copied, took) = (pages(|round| round.copied), times(|round| round.take));
    let (restored, put) = (pages(|round| round.restored), times(|round| round.restore));
    println!(
        "snapshots: {} taken. The first copied {} pages in {} us. The others: {} pages in the \
         middle ({} to {}), {} us in the middle ({} to {}).",
        rounds.len(),
        rounds[0].copied,
        micros(rounds[0].take),
        copied.1,
        copied.0,
        copied.2,
        took.1,
        took.0,
        took.2
    );
    println!(
        "restores: {} made, each followed by the same stretch again with the same hashes. \
         The first wrote {} pages in {} us. The others: {} pages in the middle ({} to {}), {} \
         us in the middle ({} to {}).",
        rounds.len(),
        rounds[0].restored,
        micros(rounds[0].restore),
        restored.1,
        restored.0,
        restored.2,
        put.1,
        put.0,
        put.2
    );
    println!(
        "memory: {hashed} pages hashed over the run, for {} state hashes.",
        record.checkpoints.len() + 1
    );
    let stops: Vec<u64> = rounds.iter().filter_map(|round| round.first_stop).collect();
    if !stops.is_empty() {
        let (nearest, middle, farthest) = spread(stops.clone());
        println!(
            "stops: after {} of the {} restores the guest was stopped at an exact count of its \
             work before the stretch was over. The first such stop came {middle} counts after \
             the snapshot in the middle ({nearest} to {farthest}), each time at the count and \
             the instruction it had come at before the snapshot was put back.",
            stops.len(),
            rounds.len(),
        );
    }
    if waited > 0 {
        println!(
            "clean points: {waited} times the CPU was in the middle of an instruction that \
             goes on to another exit, and the snapshot was taken one burst later."
        );
    }

    let plain = plain.record;
    if let Some(difference) = first_difference(&plain, &record) {
        println!(
            "DIFFERENT: the run with snapshots and restores in it is not the plain run. First \
             difference: {difference}"
        );
        print!("{}", report::differences(&plain, &record, 2, options.context));
        return Ok(ExitCode::from(DIFFERENT));
    }
    println!(
        "identical: the run with {} snapshots and {} restores in it is the plain run, {} state \
         hashes, fingerprint {}",
        rounds.len(),
        rounds.len(),
        record.checkpoints.len() + 1,
        short(&record.fingerprint()),
    );
    Ok(ExitCode::SUCCESS)
}

/// The part of `record` that came after its trace held `events` exits and it had taken
/// `checkpoints` state hashes: what a branch started there records.
fn tail_of(record: &RunRecord, events: usize, checkpoints: usize) -> RunRecord {
    let mut trace = Trace::new();
    for event in &record.trace.events()[events..] {
        trace.push(event.clone());
    }
    RunRecord { trace, checkpoints: record.checkpoints[checkpoints..].to_vec(), ..record.clone() }
}

/// One branch that ran.
struct Ran {
    record: RunRecord,
    cpu: usize,
    /// How long it took to make the branch's machine.
    start: Duration,
    /// How long the branch then ran.
    run: Duration,
}

/// Runs one branch of `sealed` on CPU `cpu`, on a thread of its own, to the end of the run
/// or until the guest's time is `until_ns`.
fn run_branch(
    sealed: &Sealed,
    cold: Option<&Snapshot>,
    mode: RunMode,
    cpu: usize,
    seeds: Option<Seeds>,
    until_ns: Option<u64>,
) -> Result<Ran, Error> {
    let started = now();
    let session = Session::branch(sealed, cold, mode, cpu, seeds)?;
    let start = started.elapsed();
    let cpu = session.cpu;
    let started = now();
    let record = session.run_out(until_ns)?;
    Ok(Ran { record, cpu, start, run: started.elapsed() })
}

/// `detvm branch`: many machines from one snapshot, at once.
pub fn branch(options: &Options) -> Result<ExitCode, String> {
    if let Some(why) = refused(options) {
        return Err(why);
    }
    options.no_snapshot_leak("branch")?;
    let guest = guest_of(options)?;
    let snap = options.snap;
    let mode = options.mode(&guest, 0, Kind::Twin);
    let cores = match &options.cpus {
        Some(cpus) => cpus.clone(),
        None => crate::guest_cores()?,
    };
    let count = usize::try_from(snap.branches).map_err(|_| "--branches is too large".to_owned())?;

    // The first machine: to the point of the snapshot, sealed there, and on to its end.
    let first = (|| -> Result<_, Error> {
        let mut session = Session::start(&guest, mode, cores[0])?;
        let reached = loop {
            if let Some(stop) = session.burst()? {
                break Err(stop);
            }
            let there = match snap.at_ms {
                Some(at_ms) => session.now_ns() >= at_ms * 1_000_000,
                None => session.board.dst.setup_complete_ns().is_some(),
            };
            if there {
                break session.snapshot()?;
            }
        };
        let (snapshot, copied, take) = match reached {
            Ok(taken) => taken,
            Err(stop) => return Ok(Err(stop)),
        };
        let held = (session.recorder.trace().len(), session.recorder.checkpoints().len());
        let started = now();
        let sealed = snapshot.seal()?;
        let seal = started.elapsed();
        let until_ns = snap.for_ms.map(|for_ms| snapshot.now_ns() + for_ms * 1_000_000);
        let cold = session.cold.clone();
        let record = session.run_out(until_ns)?;
        Ok(Ok((sealed, cold, record, held, (copied, take, seal), until_ns)))
    })()
    .map_err(|error| kvm_error(&error))?;
    let (sealed, cold, first, held, (copied, take, seal), until_ns) = match first {
        Ok(first) => first,
        Err(stop) => {
            return Err(format!(
                "the run ended before the point of the snapshot ({stop}). Give another \
                 --at-ms: without it the snapshot is taken when the guest tells the monitor \
                 that its set-up is complete, and this guest never did."
            ));
        }
    };
    let at = sealed.snapshot();
    eprintln!("detvm: the first machine on CPU {}: {}", cores[0], summary(&first));
    println!(
        "snapshot: at {} ms of the guest's time, after {} exits, w={}. It holds {} pages that \
         are not zeroes, {} MiB of the guest's {} MiB. Taking it copied {} pages in {} us. \
         Sealing it wrote the {} pages to a memory file in {} us.",
        ms(at.now_ns()),
        at.exits(),
        at.work(),
        at.memory().held(),
        at.memory().held() * 4096 / (1024 * 1024),
        at.memory().pages() * 4096 / (1024 * 1024),
        copied,
        micros(take),
        sealed.memory().held_pages(),
        micros(seal),
    );

    // A branch with the first machine's seeds is the first machine from there on.
    let own = tail_of(&first, held.0, held.1);
    let different = |what: &str, one: &RunRecord, two: &RunRecord| -> Option<ExitCode> {
        let difference = first_difference(one, two)?;
        println!("DIFFERENT: {what}. First difference: {difference}");
        print!("{}", report::differences(one, two, 2, options.context));
        Some(ExitCode::from(DIFFERENT))
    };
    let last = cores[cores.len() - 1];
    let same_seeds = std::thread::scope(|scope| {
        scope.spawn(|| run_branch(&sealed, cold.as_ref(), mode, last, None, until_ns)).join()
    })
    .map_err(|_| "a branch's thread failed".to_owned())?
    .map_err(|error| kvm_error(&error))?;
    if let Some(status) = different(
        "a branch with the first machine's seeds is not the first machine from the snapshot on",
        &own,
        &same_seeds.record,
    ) {
        return Ok(status);
    }
    println!(
        "branch with the first machine's seeds, on CPU {}: the first machine from the snapshot \
         on, {} state hashes, fingerprint {}. Its machine was made in {} us.",
        same_seeds.cpu,
        same_seeds.record.checkpoints.len() + 1,
        short(&same_seeds.record.fingerprint()),
        micros(same_seeds.start),
    );

    // The branches, each with seeds of its own, all at once.
    let seeds_of = |index: usize| {
        let step = index as u64 + 1;
        Seeds {
            seed: Seed(mode.seed.wrapping_add(step)),
            timing: Seed(mode.device_seed.wrapping_add(step)),
            preempt: Seed(
                mode.preempt.map_or(mode.seed, |preempt| preempt.seed.0).wrapping_add(step),
            ),
            // No menu: a branch's faults are the ones planted in the first machine.
            faults: Seed(0),
        }
    };
    let started = now();
    let at_once: Vec<Result<Ran, Error>> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..count)
            .map(|index| {
                let (sealed, cold, cpu) = (&sealed, cold.as_ref(), cores[index % cores.len()]);
                scope.spawn(move || {
                    run_branch(sealed, cold, mode, cpu, Some(seeds_of(index)), until_ns)
                })
            })
            .collect();
        threads
            .into_iter()
            .map(|thread| thread.join().unwrap_or(Err(Error::Missing("a branch's thread failed"))))
            .collect()
    });
    let all = started.elapsed();
    let at_once: Vec<Ran> =
        at_once.into_iter().collect::<Result<_, _>>().map_err(|error| kvm_error(&error))?;

    println!(
        "branch  seed  CPU  made in us  ran ms     exits  ended                     fingerprint"
    );
    for (index, ran) in at_once.iter().enumerate() {
        println!(
            "{:>6} {:>5} {:>4} {:>11} {:>7} {:>9}  {:<25} {}",
            index + 1,
            seeds_of(index).seed.0,
            ran.cpu,
            micros(ran.start),
            ran.run.as_millis(),
            ran.record.exits,
            ran.record.stop.to_string(),
            short(&ran.record.fingerprint()),
        );
    }
    let mut prints: Vec<_> = at_once.iter().map(|ran| ran.record.fingerprint()).collect();
    prints.sort_unstable();
    prints.dedup();
    let mut cpus: Vec<usize> = at_once.iter().map(|ran| ran.cpu).collect();
    cpus.sort_unstable();
    cpus.dedup();
    println!(
        "at once: {count} branches on {} CPUs in {} ms, {} different runs.",
        cpus.len(),
        all.as_millis(),
        prints.len()
    );

    // Each again, alone, on another core where there is one.
    let mut moved = 0;
    for (index, ran) in at_once.iter().enumerate() {
        let cpu = cores[(index + 1) % cores.len()];
        let alone = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    run_branch(&sealed, cold.as_ref(), mode, cpu, Some(seeds_of(index)), until_ns)
                })
                .join()
        })
        .map_err(|_| "a branch's thread failed".to_owned())?
        .map_err(|error| kvm_error(&error))?;
        if let Some(status) = different(
            &format!(
                "branch {} run alone on CPU {} is not the branch that ran with the others on \
                 CPU {}",
                index + 1,
                alone.cpu,
                ran.cpu
            ),
            &ran.record,
            &alone.record,
        ) {
            return Ok(status);
        }
        moved += usize::from(alone.cpu != ran.cpu);
    }
    println!(
        "identical: each of the {count} branches, run again alone{}, is the branch it was \
         among the others.",
        if moved == count { " on another CPU" } else { "" }
    );
    if moved < count {
        println!(
            "note: {} of the branches ran alone on the CPU they had run on among the others: \
             {} on offer here.",
            count - moved,
            if cores.len() == 1 {
                "one CPU is".to_owned()
            } else {
                format!("{} CPUs are", cores.len())
            }
        );
    }
    if prints.len() < count.min(2) {
        println!(
            "note: the branches' seeds made no difference in the stretch they ran. A longer \
             stretch, or a guest that takes something from its seed, would show one."
        );
    }
    Ok(ExitCode::SUCCESS)
}
