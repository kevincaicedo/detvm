//! Milestone M7 on small guests: a machine saved, put back in place, and branched.
//!
//! These tests need `/dev/kvm`. The guests are the built-in ones, of a few hundred exits
//! each, so every burst boundary of a run can be a snapshot. The same checks on a Linux
//! guest under a database's workload are made by the command: see `scripts/snapshots.sh`.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use detvm_core::guest::{CPUID, FlatImage, HELLO64, MSR, TICK, TSC};
use detvm_core::spins::{self, SpinState};
use detvm_core::twin::Checkpoint;
use detvm_core::{
    Clock as _, Exit, ExitKind, Fault, Preempt, Recorder, Recording, RunRecord, Seed, Stop,
    TraceEvent, Vcpu, VirtualClock, first_difference,
};
use detvm_devices::PcBoard;
use detvm_kvm::{
    Counter, Error, Machine, Setup, Stops, cores_for_guests, flat_machine, on_cpu, with_memory,
};
use detvm_progress::MARGIN;
use detvm_snap::{Forget, PutBack, Sealed, Seeds, Snapshot, Snapshots, record_through_power_cuts};

fn cores() -> Vec<usize> {
    cores_for_guests().expect("the kernel says where this thread may run")
}

/// Whether this host can stop a guest at an exact count of work. Prints a note when it
/// cannot: the guests that a timer interrupts need it.
fn stopping(test: &str) -> bool {
    let setup = on_cpu(cores()[0], Setup::best_here).expect("KVM answers");
    if setup.stops != Stops::Exact {
        eprintln!(
            "note: {test}: this host cannot stop a guest at an exact count of work. The part \
             of the test that needs it is left out."
        );
    }
    setup.stops == Stops::Exact
}

/// The guests every host can run the same way twice, and those that need the patch.
fn guests() -> Vec<FlatImage> {
    let mut guests = vec![MSR, CPUID, HELLO64];
    let setup = on_cpu(cores()[0], Setup::best_here).expect("KVM answers");
    if setup.counter == Counter::Virtual {
        guests.push(TSC);
    }
    if setup.stops == Stops::Exact {
        guests.push(TICK);
    }
    guests
}

/// A machine with a board, a clock and a recording: a run that can be saved and put back.
struct Run {
    machine: Machine,
    board: PcBoard,
    clock: VirtualClock,
    recorder: Recorder,
    snapshots: Snapshots,
}

impl Run {
    fn start(guest: &FlatImage, how: Recording) -> Result<Self, Error> {
        let machine = flat_machine(&guest.image(), guest.mode, Setup::best_here()?)?;
        Ok(Self {
            board: PcBoard::new(),
            clock: machine.clock(),
            recorder: Recorder::new(how),
            snapshots: Snapshots::of(&machine.vcpu),
            machine,
        })
    }

    /// A branch of `sealed`, on the calling thread.
    fn branch(sealed: &Sealed, how: Recording, seeds: Option<Seeds>) -> Result<Self, Error> {
        let branch = sealed.branch(Setup::best_here()?, seeds, &[])?;
        Ok(Self {
            machine: branch.machine,
            board: branch.board,
            clock: branch.clock,
            recorder: Recorder::from_mark(how, &branch.mark),
            snapshots: branch.snapshots,
        })
    }

    fn burst(&mut self) -> Result<Option<Stop>, Error> {
        self.recorder.burst(&mut self.machine.vcpu, &mut self.board, &mut self.clock)
    }

    /// Runs `bursts` bursts, or to the end of the run if that comes first.
    fn bursts(&mut self, bursts: usize) -> Result<Option<Stop>, Error> {
        for _ in 0..bursts {
            if let Some(stop) = self.burst()? {
                return Ok(Some(stop));
            }
        }
        Ok(None)
    }

    fn take(&mut self) -> Result<Option<(Snapshot, usize)>, Error> {
        Ok(self
            .snapshots
            .take(&mut self.machine.vcpu, &self.board, &self.clock, &self.recorder)?
            .map(|taken| (taken.snapshot, taken.pages)))
    }

    fn restore(&mut self, to: &Snapshot, forget: Forget) -> Result<PutBack, Error> {
        self.snapshots.restore(
            to,
            &mut self.machine.vcpu,
            &mut self.board,
            &mut self.clock,
            &mut self.recorder,
            forget,
        )
    }

    fn checkpoint(&self) -> Result<Checkpoint, Error> {
        self.recorder.checkpoint(&self.machine.vcpu, &self.board, &self.clock)
    }

    /// Runs to the end and gives the record, memory included.
    fn finish(mut self) -> Result<RunRecord, Error> {
        let stop = loop {
            if let Some(stop) = self.burst()? {
                break stop;
            }
        };
        self.finish_with(stop)
    }

    fn finish_with(self, stop: Stop) -> Result<RunRecord, Error> {
        let record = self.recorder.finish(stop, &self.machine.vcpu, &self.board, &self.clock)?;
        with_memory(record, &self.machine.vcpu)
    }
}

/// A burst short enough that these guests have many boundaries.
const HOW: Recording = Recording::every(1_000_000, 7);

/// [`HOW`], with a shorter burst for the guests of a handful of exits.
fn how_for(guest: &FlatImage) -> Recording {
    let burst = match guest.name {
        "tsc" => 1,
        "hello64" => 3,
        _ => HOW.burst,
    };
    Recording { burst, ..HOW }
}

fn plain(guest: &FlatImage, how: Recording) -> RunRecord {
    on_cpu(cores()[0], || Run::start(guest, how)?.finish()).expect("the guest ran under KVM")
}

// ---- Restore in place ------------------------------------------------------------------

/// Done-when 1 and 2 on small guests. At every burst boundary a snapshot is taken. Then
/// the guest runs on for a few bursts and its state hash is taken, it is put back, runs
/// the same bursts again, and the hash must be the same. Then it is put back once more and
/// goes on. The record of the whole run must be the record of a run nobody touched.
#[test]
fn a_run_with_snapshots_and_restores_in_it_is_the_run_without() {
    for guest in guests() {
        let how = how_for(&guest);
        let untouched = plain(&guest, how);
        assert!(untouched.checkpoints.len() >= 3, "`{}` is too short a guest", guest.name);

        let (record, restores, pages) = on_cpu(cores()[0], || {
            let mut run = Run::start(&guest, how)?;
            let (mut restores, mut pages) = (0, Vec::new());
            let stop = loop {
                if let Some(stop) = run.burst()? {
                    break stop;
                }
                let Some((snapshot, copied)) = run.take()? else {
                    continue;
                };
                pages.push(copied);
                // Ahead, a hash, back. Ahead again, the same hash, back.
                let ahead = 1 + restores % 3;
                let mut seen = Vec::new();
                for _ in 0..2 {
                    let stop = run.bursts(ahead)?;
                    seen.push((stop, run.checkpoint()?, run.recorder.trace().clone()));
                    let back = run.restore(&snapshot, Forget::Nothing)?;
                    assert!(back.on_the_path, "a snapshot of this run, just taken");
                    restores += 1;
                }
                assert_eq!(seen[0].0, seen[1].0, "`{}`: how the stretch ended", guest.name);
                assert_eq!(seen[0].1, seen[1].1, "`{}`: the hash after a restore", guest.name);
                assert_eq!(seen[0].2, seen[1].2, "`{}`: the trace after a restore", guest.name);
            };
            Ok((run.finish_with(stop)?, restores, pages))
        })
        .expect("the guest ran under KVM");

        assert!(restores >= 6, "`{}` was put back {restores} times", guest.name);
        assert_eq!(first_difference(&untouched, &record), None, "`{}`", guest.name);
        assert_eq!(untouched.fingerprint(), record.fingerprint(), "`{}`", guest.name);
        // The first snapshot holds what loading the guest wrote. Every later one holds a
        // few pages: these guests write little.
        assert!(pages[0] >= 1, "`{}`: {pages:?}", guest.name);
        assert!(
            pages[1..].iter().all(|copied| *copied <= pages[0] + 8),
            "`{}`: {pages:?}",
            guest.name
        );
    }
}

/// A snapshot other than the latest: the machine goes back past snapshots taken since, and
/// forward again to one of them.
#[test]
fn a_machine_goes_to_any_of_its_snapshots_in_any_order() {
    let guest = MSR;
    let untouched = plain(&guest, HOW);
    let (record, at) = on_cpu(cores()[0], || {
        let mut run = Run::start(&guest, HOW)?;
        // Five snapshots, a few bursts apart, each with where the recording stood.
        let mut kept = Vec::new();
        while kept.len() < 5 {
            assert_eq!(run.bursts(3)?, None, "the guest ended early");
            let Some((snapshot, _)) = run.take()? else {
                continue;
            };
            kept.push((snapshot, run.recorder.trace().len(), run.recorder.checkpoints().len()));
        }
        // The hash two bursts after a snapshot, from wherever the machine is.
        let after = |run: &mut Run, snapshot: &Snapshot| -> Result<Checkpoint, Error> {
            run.restore(snapshot, Forget::Nothing)?;
            assert_eq!(run.machine.vcpu.work(), snapshot.work());
            assert_eq!(run.recorder.exits(), snapshot.exits());
            assert_eq!(run.bursts(2)?, None);
            run.checkpoint()
        };
        // Latest first: each of these lies on the path the recording is on.
        let mut first = Vec::new();
        for (snapshot, ..) in kept.iter().rev() {
            first.push(after(&mut run, snapshot)?);
        }
        first.reverse();
        // Back and forth across them. Going forward leaves the recording's path, and the
        // hashes say the same all the same.
        for index in [4, 0, 3, 1, 2, 2, 0, 4] {
            assert_eq!(after(&mut run, &kept[index].0)?, first[index], "snapshot {index}");
        }
        // And on from the middle one to the end.
        let (middle, events, checkpoints) = &kept[2];
        let back = run.restore(middle, Forget::Nothing)?;
        assert!(!back.on_the_path, "the recording went back past this snapshot long ago");
        Ok((run.finish()?, (*events, *checkpoints)))
    })
    .expect("the guest ran under KVM");
    // The recording started afresh at the snapshot: it is the run from there on.
    assert_eq!(format!("{:?}", tail(&record, 0, 0)), format!("{:?}", tail(&untouched, at.0, at.1)));
}

/// Done-when 6: a restore that leaves one piece of state out is seen.
#[test]
fn a_restore_that_forgets_a_piece_of_state_is_seen() {
    // The general registers, on any host: the guest goes on from where it stood.
    let differing = |guest: &FlatImage, forget: Forget| -> Vec<&'static str> {
        on_cpu(cores()[0], || {
            let mut run = Run::start(guest, HOW)?;
            assert_eq!(run.bursts(3)?, None);
            let (snapshot, _) = run.take()?.expect("a clean point");
            assert_eq!(run.bursts(2)?, None);
            let honest = run.checkpoint()?;
            run.restore(&snapshot, Forget::Nothing)?;
            assert_eq!(run.bursts(2)?, None);
            assert_eq!(run.checkpoint()?, honest, "a whole restore");
            run.restore(&snapshot, forget)?;
            let ended = run.bursts(2)?;
            let leaky = run.checkpoint()?;
            Ok(if ended.is_some() { vec!["the run ended"] } else { honest.differing_parts(&leaky) })
        })
        .expect("the guest ran under KVM")
    };
    let registers = differing(&MSR, Forget::Registers);
    assert!(!registers.is_empty(), "a restore without the registers went unseen");

    // The timer, where a guest has one that counts.
    if stopping("a_restore_that_forgets_a_piece_of_state_is_seen") {
        let timer = differing(&TICK, Forget::Timer);
        assert!(timer.contains(&"timer chip") || timer == ["the run ended"], "{timer:?}");
    }
}

// ---- Branches --------------------------------------------------------------------------

/// What of a branch's record must equal the first machine's from the snapshot on.
fn tail(record: &RunRecord, events: usize, checkpoints: usize) -> impl PartialEq + std::fmt::Debug {
    (
        record.stop.clone(),
        record.exits,
        record.work,
        record.trace.events()[events..].to_vec(),
        record.checkpoints[checkpoints..].to_vec(),
        record.end.clone(),
        record.regs,
        record.console.clone(),
        record.memory.clone(),
    )
}

/// Step 4 of the milestone: two branches of one snapshot run at the same time on two
/// cores, and each does what the first machine did from the snapshot on.
#[test]
fn two_branches_of_a_snapshot_run_at_once_and_each_is_the_first_machine_again() {
    let cores = cores();
    for guest in guests() {
        let how = how_for(&guest);
        let untouched = plain(&guest, how);
        // The first machine: to the middle, a snapshot, sealed, and on to the end.
        let (sealed, record, at) = on_cpu(cores[0], || {
            let mut run = Run::start(&guest, how)?;
            let snapshot = loop {
                assert_eq!(run.bursts(2)?, None, "the guest ended early");
                if let Some((snapshot, _)) = run.take()? {
                    break snapshot;
                }
            };
            let at = (run.recorder.trace().len(), run.recorder.checkpoints().len());
            let sealed = snapshot.seal()?;
            Ok((sealed, run.finish()?, at))
        })
        .expect("the guest ran under KVM");
        assert_eq!(
            first_difference(&untouched, &record),
            None,
            "`{}`: sealing changed the run",
            guest.name
        );
        assert!(!sealed.memory().accepts_a_write(), "the sealed memory took a write");
        assert_eq!(sealed.memory().held_pages(), sealed.snapshot().memory().held());

        let branches: Vec<RunRecord> = std::thread::scope(|scope| {
            let threads: Vec<_> = [cores[0], cores[cores.len() - 1]]
                .into_iter()
                .map(|core| {
                    let sealed = &sealed;
                    scope.spawn(move || {
                        on_cpu(core, || Run::branch(sealed, how, None)?.finish())
                            .expect("the branch ran under KVM")
                    })
                })
                .collect();
            threads.into_iter().map(|thread| thread.join().expect("a branch's thread")).collect()
        });
        for branch in &branches {
            assert_eq!(
                format!("{:?}", tail(branch, 0, 0)),
                format!("{:?}", tail(&untouched, at.0, at.1)),
                "`{}`: a branch and the first machine from the snapshot on",
                guest.name
            );
        }
    }
}

/// Done-when 4 on a small guest: branches with seeds of their own go different ways, and
/// each goes the same way again when it is run alone.
#[test]
fn a_branch_with_a_seed_of_its_own_goes_its_own_way_and_the_same_way_again() {
    if !stopping("a_branch_with_a_seed_of_its_own_goes_its_own_way_and_the_same_way_again") {
        return;
    }
    let cores = cores();
    // Preemption points make the timer fire early, so the seed shows in the guest.
    let how = Recording { preempt: Some(Preempt { seed: Seed(1), mean_gap: 20_000 }), ..HOW };
    let sealed = on_cpu(cores[0], || {
        let mut run = Run::start(&TICK, how)?;
        loop {
            assert_eq!(run.bursts(3)?, None, "the guest ended early");
            if let Some((snapshot, _)) = run.take()? {
                return snapshot.seal();
            }
        }
    })
    .expect("the guest ran under KVM");

    let seeds = |seed: u64| Seeds {
        seed: Seed(seed),
        timing: Seed(seed),
        preempt: Seed(seed),
        faults: Seed(0),
    };
    let branch = |core: usize, seed: u64| -> RunRecord {
        on_cpu(core, || Run::branch(&sealed, how, Some(seeds(seed)))?.finish())
            .expect("the branch ran under KVM")
    };
    // Four at once, on four cores.
    let at_once: Vec<RunRecord> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..4u64)
            .map(|index| {
                let core = cores[index as usize % cores.len()];
                let branch = &branch;
                scope.spawn(move || branch(core, 10 + index))
            })
            .collect();
        threads.into_iter().map(|thread| thread.join().expect("a branch's thread")).collect()
    });
    let prints: Vec<_> = at_once.iter().map(RunRecord::fingerprint).collect();
    for (index, print) in prints.iter().enumerate() {
        assert!(!prints[..index].contains(print), "two seeds, one run: {index}");
    }
    // Each alone, later, on another core: the same run.
    for (index, first) in at_once.iter().enumerate() {
        let alone = branch(cores[cores.len() - 1], 10 + index as u64);
        assert_eq!(first_difference(first, &alone), None, "branch {index}");
        assert_eq!(first.fingerprint(), alone.fingerprint(), "branch {index}");
    }
}

// ---- W across a restore ----------------------------------------------------------------

/// Runs the guest until it has done exactly `target` units of work.
fn stop_at(machine: &mut Machine, target: u64) -> Result<(), Error> {
    loop {
        match machine.vcpu.run(Some(target))? {
            (work, Exit::WorkReached) => {
                assert_eq!(work, target, "the stop did not land on its count");
                return Ok(());
            }
            (_, Exit::Interrupted) => {}
            (work, other) => {
                panic!("the guest left at w={work} in a way it never should: {other:?}")
            }
        }
    }
}

/// Done-when 5: W goes on from the saved count after a restore, in the same machine and in
/// a branch. The spinning guests have a model that says what the registers are after any
/// number of instructions, so a stop that lands one instruction off is seen.
#[test]
fn the_first_stop_after_a_restore_lands_on_its_count() {
    if !stopping("the_first_stop_after_a_restore_lands_on_its_count") {
        return;
    }
    let cores = cores();
    const SAVED_AT: u64 = 10_007;
    // The first stop after a restore: one instruction on, inside the margin, just past
    // it, and far past it.
    let firsts = [SAVED_AT + 1, SAVED_AT + 100, SAVED_AT + MARGIN + 3, 60_013];
    for spin in spins::ALL {
        let guest = spin.flat();
        let (sealed, start) = on_cpu(cores[0], || {
            let mut run = Run::start(&guest, HOW)?;
            let start = SpinState::of(&run.machine.vcpu.regs()?);
            let at = |run: &Run| -> Result<SpinState, Error> {
                Ok(SpinState::of(&run.machine.vcpu.regs()?))
            };
            stop_at(&mut run.machine, SAVED_AT)?;
            assert_eq!(at(&run)?, spin.state_at(SAVED_AT, &start), "`{}`", spin.name);
            let (snapshot, _) = run.take()?.expect("a stopped guest is at a clean point");
            assert_eq!(snapshot.work(), SAVED_AT);

            for first in firsts {
                // Far ahead, so that the hardware counter is nowhere near the saved count.
                stop_at(&mut run.machine, 250_001)?;
                run.restore(&snapshot, Forget::Nothing)?;
                assert_eq!(run.machine.vcpu.work(), SAVED_AT);
                assert_eq!(at(&run)?, spin.state_at(SAVED_AT, &start), "`{}`", spin.name);
                stop_at(&mut run.machine, first)?;
                assert_eq!(at(&run)?, spin.state_at(first, &start), "`{}` at {first}", spin.name);
                // And the stops after the first.
                stop_at(&mut run.machine, first + 1_001)?;
                assert_eq!(at(&run)?, spin.state_at(first + 1_001, &start), "`{}`", spin.name);
            }
            Ok((snapshot.seal()?, start))
        })
        .expect("the guest ran under KVM");

        // A branch has a counter of its own, which starts at zero.
        for first in firsts {
            on_cpu(cores[cores.len() - 1], || {
                let mut run = Run::branch(&sealed, HOW, None)?;
                assert_eq!(run.machine.vcpu.work(), SAVED_AT);
                stop_at(&mut run.machine, first)?;
                let state = SpinState::of(&run.machine.vcpu.regs()?);
                assert_eq!(state, spin.state_at(first, &start), "`{}` at {first}", spin.name);
                Ok(())
            })
            .expect("the branch ran under KVM");
        }
    }
}

/// The trace a guest leaves is not touched by taking snapshots of it, on any host.
#[test]
fn taking_snapshots_changes_nothing() {
    for guest in guests() {
        let how = how_for(&guest);
        let untouched = plain(&guest, how);
        let (record, taken) = on_cpu(cores()[0], || {
            let mut run = Run::start(&guest, how)?;
            let mut taken = 0;
            let stop = loop {
                if let Some(stop) = run.burst()? {
                    break stop;
                }
                taken += usize::from(run.take()?.is_some());
            };
            Ok((run.finish_with(stop)?, taken))
        })
        .expect("the guest ran under KVM");
        assert_eq!(taken, untouched.checkpoints.len(), "`{}`", guest.name);
        let events: &[TraceEvent] = record.trace.events();
        assert_eq!(events, untouched.trace.events(), "`{}`", guest.name);
        assert_eq!(first_difference(&untouched, &record), None, "`{}`", guest.name);
    }
}

// ---- Power cuts (milestone M9) ---------------------------------------------------------

fn fault(line: &str) -> Fault {
    Fault::parse(line).expect("a line of a schedule")
}

/// How many times a record's machine lost its power.
fn power_cuts(record: &RunRecord) -> usize {
    record.trace.events().iter().filter(|event| event.kind == ExitKind::PowerCut).count()
}

/// The `tick` guest with a power cut in the middle of its fourth millisecond, run from
/// before its first instruction to its end. With the record: how many times the board
/// lost its power, and what the clock read at the end.
fn through_a_power_cut(cpu: usize) -> (RunRecord, u64, u64) {
    on_cpu(cpu, || {
        let mut run = Run::start(&TICK, HOW)?;
        run.board.plant(&[fault("at 3500us power cut for 2ms")]);
        let record = record_through_power_cuts(
            &mut run.machine.vcpu,
            &mut run.board,
            &mut run.clock,
            HOW,
            |_| {},
        )?;
        let cuts = run.board.power_cuts();
        Ok((with_memory(record, &run.machine.vcpu)?, cuts, run.clock.now_ns()))
    })
    .expect("the guest ran under KVM")
}

/// A machine that loses its power is the machine from before its first instruction
/// again, and the run goes on: the guest starts over, and the clock does not.
#[test]
fn a_guest_that_loses_its_power_starts_over_and_the_clock_goes_on() {
    if !stopping("a_guest_that_loses_its_power_starts_over_and_the_clock_goes_on") {
        return;
    }
    let untouched = plain(&TICK, HOW);
    let lines: Vec<&[u8]> = untouched.console.split_inclusive(|byte| *byte == b'\n').collect();
    assert_eq!(lines.len(), detvm_core::guest::TICK_TICKS);

    let (record, cuts, ended_ns) = through_a_power_cut(cores()[0]);
    assert_eq!((record.stop.clone(), cuts, power_cuts(&record)), (Stop::Halted, 1, 1));
    // Three ticks came before the cut, a millisecond apart. Then all of the run, again:
    // the same lines, since the second boot is the first one a while later.
    let expected: Vec<u8> =
        lines[..3].iter().chain(&lines).flat_map(|line| line.to_vec()).collect();
    assert_eq!(
        String::from_utf8_lossy(&record.console),
        String::from_utf8_lossy(&expected),
        "the console holds both boots"
    );
    // The clock: what it read at the cut, the time without power, and one whole run.
    let untouched_ns = on_cpu(cores()[0], || {
        let mut run = Run::start(&TICK, HOW)?;
        while run.burst()?.is_none() {}
        Ok(run.clock.now_ns())
    })
    .expect("the guest ran under KVM");
    assert_eq!(ended_ns, 3_500_000 + 2_000_000 + untouched_ns);
    // W is the cold machine's again, and the run ends with one boot's work.
    assert_eq!(record.work, untouched.work);

    // And all of that is one run: the same on another core.
    let cores = cores();
    let (again, ..) = through_a_power_cut(cores[cores.len() - 1]);
    assert_eq!(first_difference(&record, &again), None);
    assert_eq!(record.fingerprint(), again.fingerprint());
}

/// A snapshot from before a power cut can be put back after it: the machine loses its
/// power a second time, at the same instruction, and comes to the same state.
#[test]
fn a_snapshot_from_before_a_power_cut_is_put_back_after_it() {
    if !stopping("a_snapshot_from_before_a_power_cut_is_put_back_after_it") {
        return;
    }
    let (expected, ..) = through_a_power_cut(cores()[0]);
    let record = on_cpu(cores()[0], || {
        let mut run = Run::start(&TICK, HOW)?;
        run.board.plant(&[fault("at 3500us power cut for 2ms")]);
        let (cold, _) = run.take()?.expect("a machine that has not run can be saved");

        // To somewhere in the second millisecond, and a snapshot there.
        while run.board.now_ns() < 1_500_000 {
            assert_eq!(run.burst()?, None);
        }
        let before = loop {
            match run.take()? {
                Some((snapshot, _)) => break snapshot,
                None => assert_eq!(run.burst()?, None),
            }
        };

        // Through the cut and well into the second boot, twice from the snapshot.
        let mut hashes = Vec::new();
        for _ in 0..2 {
            let mut cuts = 0;
            while run.board.now_ns() < 8_000_000 {
                match run.burst()? {
                    Some(Stop::PowerCut) => {
                        cuts += 1;
                        let cycled = run.snapshots.power_cycle(
                            &cold,
                            &mut run.machine.vcpu,
                            &mut run.board,
                            &mut run.clock,
                            &mut run.recorder,
                        )?;
                        assert!(cycled.is_some());
                    }
                    Some(other) => panic!("the run ended early: {other}"),
                    None => {}
                }
            }
            assert_eq!(cuts, 1);
            hashes.push(run.checkpoint()?);
            run.restore(&before, Forget::Nothing)?;
        }
        assert_eq!(hashes[0], hashes[1], "the same stretch twice, power cut and all");

        // Put back once more, the run goes to its end as the run nobody rewound.
        let stop = loop {
            match run.burst()? {
                Some(Stop::PowerCut) => {
                    run.snapshots.power_cycle(
                        &cold,
                        &mut run.machine.vcpu,
                        &mut run.board,
                        &mut run.clock,
                        &mut run.recorder,
                    )?;
                }
                Some(stop) => break stop,
                None => {}
            }
        };
        run.finish_with(stop)
    })
    .expect("the guest ran under KVM");
    assert_eq!(first_difference(&expected, &record), None);
}

/// A branch is given faults of its own, and loses its power where they say. What it
/// comes back to is the first machine before its first instruction.
#[test]
fn a_branch_loses_its_power_where_its_own_faults_say() {
    if !stopping("a_branch_loses_its_power_where_its_own_faults_say") {
        return;
    }
    let untouched = plain(&TICK, HOW);
    let lines: Vec<&[u8]> = untouched.console.split_inclusive(|byte| *byte == b'\n').collect();

    // The first machine: saved cold, and sealed somewhere in its second millisecond.
    let (cold, sealed) = on_cpu(cores()[0], || {
        let mut run = Run::start(&TICK, HOW)?;
        let (cold, _) = run.take()?.expect("a machine that has not run can be saved");
        while run.board.now_ns() < 1_500_000 {
            assert_eq!(run.burst()?, None);
        }
        let at = loop {
            match run.take()? {
                Some((snapshot, _)) => break snapshot,
                None => assert_eq!(run.burst()?, None),
            }
        };
        Ok((cold, at.seal()?))
    })
    .expect("the guest ran under KVM");

    let branch = |faults: &[Fault]| {
        on_cpu(cores()[0], || {
            let made = sealed.branch(Setup::best_here()?, None, faults)?;
            let mut run = Run {
                machine: made.machine,
                board: made.board,
                clock: made.clock,
                recorder: Recorder::from_mark(HOW, &made.mark),
                snapshots: made.snapshots,
            };
            let stop = loop {
                match run.burst()? {
                    Some(Stop::PowerCut) => {
                        run.snapshots.power_cycle(
                            &cold,
                            &mut run.machine.vcpu,
                            &mut run.board,
                            &mut run.clock,
                            &mut run.recorder,
                        )?;
                    }
                    Some(stop) => break stop,
                    None => {}
                }
            };
            let cuts = run.board.power_cuts();
            Ok((run.finish_with(stop)?, cuts))
        })
        .expect("the branch ran under KVM")
    };

    // Without faults it is the first machine, to its end.
    let (quiet, cuts) = branch(&[]);
    assert_eq!((quiet.stop.clone(), cuts), (Stop::Halted, 0));
    assert_eq!(quiet.console, untouched.console);

    // With a power cut in its fifth millisecond: four lines, and then the run again.
    let (cut, cuts) = branch(&[fault("at 4500us power cut")]);
    assert_eq!((cut.stop.clone(), cuts, power_cuts(&cut)), (Stop::Halted, 1, 1));
    let expected: Vec<u8> =
        lines[..4].iter().chain(&lines).flat_map(|line| line.to_vec()).collect();
    assert_eq!(String::from_utf8_lossy(&cut.console), String::from_utf8_lossy(&expected));
    // The same branch again is the same run.
    let (again, _) = branch(&[fault("at 4500us power cut")]);
    assert_eq!(cut.fingerprint(), again.fingerprint());
}
