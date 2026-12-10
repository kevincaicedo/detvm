//! Milestone M8, step 1, on real machines: every command drives a VM under KVM.
//!
//! These tests need `/dev/kvm`. The guests are the built-in ones, of a few hundred or a
//! few thousand exits, and one of 27 bytes that speaks to the monitor. The same commands
//! on machines made of arithmetic, where a test can hold a machine inside a burst, are in
//! the crate's own tests.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::sync::Arc;

use detvm_core::faults::Kind;
use detvm_core::guest::{CPUID, Devices, FlatImage, HELLO64, HELLO64_TEXT, MSR, Mode, TICK, TSC};
use detvm_core::{
    ExitKind, Fault, Menu, Preempt, Recording, RunRecord, Seed, Seeds, Stop, first_difference,
};
use detvm_devices::PcBoard;
use detvm_explore::kvm::{Forget, Guest, OnKvm, Started};
use detvm_explore::{Command, Engine, Error as Refused, Machine, Point, Reply, Until, Why, Worker};
use detvm_kvm::{Counter, Error, Setup, Stops, cores_for_guests, flat_machine, on_cpu};

/// A built-in guest as a campaign's guest.
struct Flat {
    image: FlatImage,
    how: Recording,
}

impl Guest for Flat {
    fn start(&self, _cpu: usize) -> Result<Started, Error> {
        let machine = flat_machine(&self.image.image(), self.image.mode, Setup::best_here()?)?;
        Ok(Started { board: PcBoard::new(), clock: machine.clock(), machine })
    }

    fn setup(&self) -> Result<Setup, Error> {
        Setup::best_here()
    }

    fn recording(&self) -> Recording {
        self.how
    }
}

/// A burst short enough that these guests have many boundaries.
const HOW: Recording = Recording::every(1_000_000, 7);

fn cores() -> Vec<usize> {
    cores_for_guests().expect("the kernel says where this thread may run")
}

fn engine(image: FlatImage, how: Recording) -> Arc<OnKvm<Flat>> {
    Arc::new(OnKvm::new(Flat { image, how }))
}

fn worker(image: FlatImage, how: Recording, cpu: usize) -> Worker<OnKvm<Flat>> {
    Worker::start(engine(image, how), cpu).expect("a thread")
}

/// What this host can do for a guest.
fn host() -> Setup {
    on_cpu(cores()[0], Setup::best_here).expect("KVM answers")
}

/// The guests every host can run the same way twice, and those that need the patch.
fn guests() -> Vec<FlatImage> {
    let mut guests = vec![MSR, CPUID, HELLO64];
    let host = host();
    if host.counter == Counter::Virtual {
        guests.push(TSC);
    }
    if host.stops == Stops::Exact {
        guests.push(TICK);
    }
    guests
}

/// [`HOW`], with a shorter burst for the guests of a handful of exits.
fn how_for(guest: &FlatImage) -> Recording {
    let burst = match guest.name {
        "tsc" => 1,
        "hello64" => 3,
        _ => HOW.burst,
    };
    Recording { burst, ..HOW }
}

/// The record of a run from the boot to the end with no worker and no command: one
/// machine, burst after burst, on a thread of its own.
fn plain(image: FlatImage, how: Recording) -> RunRecord {
    let cpu = cores()[0];
    on_cpu(cpu, move || {
        let mut machine = OnKvm::new(Flat { image, how }).boot(cpu)?;
        loop {
            if let Some(stop) = machine.burst()? {
                return machine.finish(stop);
            }
        }
    })
    .expect("the guest ran under KVM")
}

fn same(what: &str, one: &RunRecord, two: &RunRecord) {
    assert_eq!(first_difference(one, two), None, "{what}");
    assert_eq!(one.fingerprint(), two.fingerprint(), "{what}");
}

/// Done-when 1 for `boot`, `run`, `look`, `snapshot`, `restore` and `close`: a machine
/// that is run in pieces, looked at and saved between them, sent back to its middle and
/// run to its end again has done the plain run.
#[test]
fn a_machine_driven_by_commands_did_the_plain_run() {
    for guest in guests() {
        let how = how_for(&guest);
        let plain = plain(guest, how);
        let worker = worker(guest, how, cores()[0]);
        let machine = worker.boot().expect("booted");

        let mut snapshots = Vec::new();
        let end = loop {
            let ran = worker.run(machine, Until::Bursts(1)).expect("ran");
            let (point, _, running) = worker.look(machine).expect("looked");
            assert_eq!((point, running), (ran.point, false), "`{}`", guest.name);
            match ran.why {
                Why::Reached => {
                    assert_eq!(ran.bursts, 1, "`{}`", guest.name);
                    // A guest can end on the way to a place where it can be saved.
                    if let Ok((snapshot, at)) = worker.snapshot(machine) {
                        assert!(at.exits >= ran.point.exits, "`{}`", guest.name);
                        snapshots.push((snapshot, at));
                    }
                }
                Why::Ended(stop) => {
                    assert_eq!(stop, plain.stop, "`{}`", guest.name);
                    break ran.point;
                }
                other => panic!("`{}`: the run stopped for another reason: {other:?}", guest.name),
            }
        };
        assert_eq!(end.exits, plain.exits, "`{}`", guest.name);
        assert!(!snapshots.is_empty(), "`{}` has too few burst boundaries", guest.name);

        // Back to the middle, and to the end again.
        let (middle, at) = &snapshots[snapshots.len() / 2];
        assert_eq!(worker.restore(machine, middle, None).expect("put back"), *at);
        let ran = worker.run(machine, Until::End).expect("ran");
        assert_eq!((ran.why, ran.point), (Why::Ended(plain.stop.clone()), end));

        let record = worker.close(machine).expect("closed");
        same(guest.name, &record, &plain);
    }
    // What the plain run is measured against: the guest's own text.
    let record = plain(HELLO64, how_for(&HELLO64));
    assert_eq!((record.console.as_slice(), record.stop), (HELLO64_TEXT, Stop::Halted));
}

/// Done-when 1 for `seal` and `branch`: a branch on another worker, on another core, is
/// the first machine from the snapshot on.
#[test]
fn a_branch_on_another_worker_is_the_first_machine_from_the_snapshot_on() {
    let cores = cores();
    for guest in guests() {
        let how = how_for(&guest);
        let engine = engine(guest, how);
        let first = Worker::start(Arc::clone(&engine), cores[0]).expect("a thread");
        let second = Worker::start(engine, cores[cores.len() - 1]).expect("a thread");

        let machine = first.boot().expect("booted");
        let ran = first.run(machine, Until::Bursts(3)).expect("ran");
        assert_eq!((ran.why, ran.point.exits), (Why::Reached, 3 * how.burst), "`{}`", guest.name);
        let (snapshot, at) = first.snapshot(machine).expect("saved");
        let sealed = second.seal(&snapshot).expect("sealed");
        first.run(machine, Until::End).expect("ran");
        let whole = first.close(machine).expect("closed");

        let branch = second.branch(&sealed, None).expect("branched");
        let (point, _, _) = second.look(branch).expect("looked");
        assert_eq!(point, at, "`{}`: the branch begins where the snapshot was taken", guest.name);
        let ran = second.run(branch, Until::End).expect("ran");
        assert_eq!(ran.why, Why::Ended(whole.stop.clone()), "`{}`", guest.name);
        let tail = second.close(branch).expect("closed");

        // The branch's record holds what came after the snapshot. Its end is the first
        // machine's end, piece by piece, and its state hashes are that run's last ones.
        assert_eq!(tail.end, whole.end, "`{}`", guest.name);
        assert_eq!((tail.exits, tail.work), (whole.exits, whole.work), "`{}`", guest.name);
        assert_eq!(tail.console, whole.console, "`{}`", guest.name);
        assert!(whole.checkpoints.ends_with(&tail.checkpoints), "`{}`", guest.name);
        assert!(tail.checkpoints.len() < whole.checkpoints.len(), "`{}`", guest.name);
    }
}

/// Done-when 1 for `seeds`, and for `restore` and `branch` with seeds. The guest is the
/// one a timer interrupts, with preemption points drawn from a seed: they make the timer
/// fire early, so a seed shows in what the guest does. That takes a host that can stop a
/// guest at an exact count of its work.
#[test]
fn other_seeds_give_another_run_by_any_of_the_three_ways() {
    if host().stops != Stops::Exact {
        eprintln!(
            "note: this host cannot stop a guest at an exact count of work, so a seed does \
             not show in these guests. The test is left out."
        );
        return;
    }
    let cores = cores();
    let how = Recording { preempt: Some(Preempt { seed: Seed(1), mean_gap: 20_000 }), ..HOW };
    let engine = engine(TICK, how);
    let first = Worker::start(Arc::clone(&engine), cores[0]).expect("a thread");
    let second = Worker::start(engine, cores[cores.len() - 1]).expect("a thread");
    let seeds = |seed: u64| Seeds {
        seed: Seed(seed),
        timing: Seed(seed),
        preempt: Seed(seed),
        faults: Seed(0),
    };

    // One machine to a snapshot, and from there with seed 11: put back in place.
    let machine = first.boot().expect("booted");
    first.run(machine, Until::Bursts(3)).expect("ran");
    let (snapshot, at) = first.snapshot(machine).expect("saved");
    first.run(machine, Until::Bursts(4)).expect("ran");
    assert_eq!(first.restore(machine, &snapshot, Some(seeds(11))).expect("put back"), at);
    first.run(machine, Until::End).expect("ran");
    let put_back = first.close(machine).expect("closed");

    // A second machine to the same place, given seed 11 where it stands.
    let machine = first.boot().expect("booted");
    first.run(machine, Until::Bursts(3)).expect("ran");
    assert_eq!(first.reseed(machine, seeds(11)).expect("reseeded"), at);
    first.run(machine, Until::End).expect("ran");
    let reseeded = first.close(machine).expect("closed");
    same("seeds given in place, and by a restore", &reseeded, &put_back);

    // A branch with seed 11, on another core.
    let sealed = first.seal(&snapshot).expect("sealed");
    let run_branch = |seed: u64| {
        let branch = second.branch(&sealed, Some(seeds(seed))).expect("branched");
        second.run(branch, Until::End).expect("ran");
        second.close(branch).expect("closed")
    };
    let branched = run_branch(11);
    assert_eq!(branched.end, put_back.end, "a branch with the seeds, and a restore with them");
    assert_eq!(branched.console, put_back.console);

    // Another seed is another run, and the same seed the same run again.
    let other = run_branch(12);
    assert_ne!(other.end, branched.end, "two seeds, one run");
    same("one seed, twice", &run_branch(12), &other);
}

/// The tail of a branch of `sealed` on `worker`: its record, from the snapshot to the end.
fn tail(
    worker: &Worker<OnKvm<Flat>>,
    sealed: &Arc<<OnKvm<Flat> as Engine>::Sealed>,
    seeds: Option<Seeds>,
) -> RunRecord {
    let branch = worker.branch(sealed, seeds).expect("branched");
    worker.run(branch, Until::End).expect("ran");
    worker.close(branch).expect("closed")
}

/// A worker keeps the machine of a run that was closed and puts the next branch into it
/// (milestone M9, for the cost M8 measured: making and unmaking a VM was two thirds of a
/// short run). The run of a machine that is used again is the run of a new machine: the
/// same record, whatever the machine did before.
#[test]
fn a_machine_that_is_used_again_runs_the_run_of_a_new_one() {
    let cores = cores();
    for guest in guests() {
        let how = how_for(&guest);
        let engine = engine(guest, how);
        let first = Worker::start(Arc::clone(&engine), cores[0]).expect("a thread");
        let second = Worker::start(Arc::clone(&engine), cores[cores.len() - 1]).expect("a thread");

        // The first worker's machine runs to the end of the guest, and is closed there:
        // as far from the snapshot as a machine of this guest gets.
        let machine = first.boot().expect("booted");
        first.run(machine, Until::Bursts(3)).expect("ran");
        let (snapshot, _) = first.snapshot(machine).expect("saved");
        let sealed = first.seal(&snapshot).expect("sealed");
        first.run(machine, Until::End).expect("ran");
        first.close(machine).expect("closed");

        // A new machine on the second worker, which has made none yet. Then the first
        // worker's used one, and the second worker's, now used as well.
        let new = tail(&second, &sealed, None);
        same(guest.name, &tail(&first, &sealed, None), &new);
        same(guest.name, &tail(&second, &sealed, None), &new);
        same(guest.name, &tail(&first, &sealed, None), &new);
    }
}

/// The same with seeds, and the planted leak. The guest is the one a timer interrupts,
/// with preemption points from a seed, so both a seed and the timer chip show in what it
/// does. That takes a host that can stop a guest at an exact count of its work.
#[test]
fn a_used_machine_follows_its_seeds_and_a_stale_timer_shows() {
    if host().stops != Stops::Exact {
        eprintln!(
            "note: this host cannot stop a guest at an exact count of work, so a seed does \
             not show in these guests. The test is left out."
        );
        return;
    }
    let cores = cores();
    let how = Recording { preempt: Some(Preempt { seed: Seed(1), mean_gap: 20_000 }), ..HOW };
    let seeds = |seed: u64| {
        Some(Seeds { seed: Seed(seed), timing: Seed(seed), preempt: Seed(seed), faults: Seed(0) })
    };
    // What a machine did before a run: nothing, a run with other seeds, or two.
    let runs = |engine: Arc<OnKvm<Flat>>| {
        let first = Worker::start(Arc::clone(&engine), cores[0]).expect("a thread");
        let second = Worker::start(Arc::clone(&engine), cores[cores.len() - 1]).expect("a thread");
        let machine = first.boot().expect("booted");
        first.run(machine, Until::Bursts(3)).expect("ran");
        let (snapshot, _) = first.snapshot(machine).expect("saved");
        let sealed = first.seal(&snapshot).expect("sealed");
        // The second worker's first branch is a new machine. The boot's machine stays
        // open, so the first worker's first branch is a new machine too.
        let new = tail(&second, &sealed, seeds(11));
        let other = tail(&first, &sealed, seeds(12));
        let after_one = tail(&first, &sealed, seeds(11));
        tail(&second, &sealed, seeds(13));
        let after_two = tail(&second, &sealed, seeds(11));
        first.close(machine).expect("closed");
        (new, other, after_one, after_two)
    };

    let (new, other, after_one, after_two) = runs(engine(TICK, how));
    assert_ne!(other.end, new.end, "two seeds, one run");
    same("after a run with other seeds", &after_one, &new);
    same("after two runs", &after_two, &new);

    // The planted leak: a used machine keeps its timer chip as its last run left it.
    let leaking = Arc::new(OnKvm::new(Flat { image: TICK, how }).keeping(Forget::Timer));
    let (new, _, after_one, after_two) = runs(leaking);
    assert!(
        first_difference(&after_one, &new).is_some()
            || first_difference(&after_two, &new).is_some(),
        "a machine that kept its timer from the run before ran the run of a new machine"
    );
}

/// Done-when 1, second half, on a real machine: a command that arrives while the guest
/// runs is served at a burst boundary, and the run is the plain run all the same.
///
/// Nothing holds a real guest inside a burst, so whether a command arrives in the middle
/// of the run is the host's doing. The run is tried until one does.
#[test]
fn a_command_that_arrives_while_the_guest_runs_is_served_between_two_bursts() {
    let cores = cores();
    let plain = plain(MSR, HOW);
    let engine = engine(MSR, HOW);
    let first = Worker::start(Arc::clone(&engine), cores[0]).expect("a thread");
    let second = Worker::start(engine, cores[cores.len() - 1]).expect("a thread");

    let (mut looked, mut saved, mut stopped) = (0, 0, 0);
    for attempt in 0..50u32 {
        // A look and a snapshot in the middle of a run to the end. The commands are sent a
        // little later each time, so that they do not all arrive before the first burst.
        let machine = first.boot().expect("booted");
        let run = first.send(Command::Run { machine, until: Until::End, at_most_ns: None });
        for _ in 0..attempt * 20_000 {
            std::hint::spin_loop();
        }
        let look = first.send(Command::Look { machine });
        let snapshot = first.send(Command::Snapshot { machine });
        let Ok(Reply::Seen { point, running, .. }) = look.wait() else {
            panic!("a look answers with what it saw")
        };
        if running {
            assert_eq!(point.exits % HOW.burst, 0, "a look inside a burst");
            assert!(point.exits < plain.exits);
            // Before the first burst is between two bursts too, and says little.
            looked += u32::from(point.exits > 0);
        }
        let snapshot = snapshot.wait();
        let Ok(Reply::Ran(ran)) = run.wait() else { panic!("a run answers with what it came to") };
        assert_eq!(ran.why, Why::Ended(plain.stop.clone()));
        same("a run with commands in its middle", &first.close(machine).expect("closed"), &plain);
        match snapshot {
            Ok(Reply::Snapshot { snapshot, point }) => {
                saved += u32::from(point.exits > 0);
                assert_eq!(point.exits % HOW.burst, 0, "a snapshot inside a burst");
                // It is a snapshot of the plain run: a branch of it comes to that run's end.
                let sealed = second.seal(&snapshot).expect("sealed");
                let branch = second.branch(&sealed, None).expect("branched");
                second.run(branch, Until::End).expect("ran");
                assert_eq!(second.close(branch).expect("closed").end, plain.end);
            }
            // The run was over before the snapshot could be taken.
            Err(Refused::Over(stop)) => assert_eq!(stop, plain.stop),
            _ => panic!("a snapshot answers with the snapshot, or says that the run is over"),
        }

        // A stop in the middle of a run, and the machine goes on to its end afterwards.
        let machine = first.boot().expect("booted");
        let run = first.send(Command::Run { machine, until: Until::End, at_most_ns: None });
        for _ in 0..attempt * 20_000 {
            std::hint::spin_loop();
        }
        let was_running = first.stop(machine).expect("stopped");
        let Ok(Reply::Ran(ran)) = run.wait() else { panic!("a run answers with what it came to") };
        if was_running {
            stopped += u32::from(ran.point.exits > 0);
            assert_eq!(ran.why, Why::Stopped);
            assert_eq!(ran.point.exits % HOW.burst, 0, "a stop inside a burst");
            let ran = first.run(machine, Until::End).expect("ran");
            assert_eq!(ran.why, Why::Ended(plain.stop.clone()));
        }
        same("a run that was stopped and went on", &first.close(machine).expect("closed"), &plain);

        if looked > 0 && saved > 0 && stopped > 0 {
            break;
        }
    }
    assert!(looked > 0, "in fifty runs no look arrived between the guest's first and last burst");
    assert!(saved > 0, "in fifty runs no snapshot was taken between the first and last burst");
    assert!(stopped > 0, "in fifty runs no stop arrived between the first and last burst");
}

/// Sixteen-bit code that tells the monitor five things through its channel and ends the
/// run with exit code 7. Every `out` is one exit.
const REPORTER: FlatImage = FlatImage {
    name: "reporter",
    about: "writes a line, says its set-up is complete, reports two assertions and exits with 7",
    mode: Mode::Real,
    devices: Devices::First,
    #[rustfmt::skip]
    code: &[
        0xBA, 0x50, 0x0D, // mov  dx, 0xd50   the channel's data port
        0xB0, 0x61,       // mov  al, 'a'
        0xEE,             // out  dx, al      exit 1: one byte of a message
        0x42,             // inc  dx          the channel's command port
        0xB0, 0x03,       // mov  al, 3
        0xEE,             // out  dx, al      exit 2: a line for the journal
        0xB0, 0x02,       // mov  al, 2
        0xEE,             // out  dx, al      exit 3: the set-up is complete
        0x4A,             // dec  dx
        0xB0, 0x70,       // mov  al, 'p'
        0xEE,             // out  dx, al      exit 4
        0x42,             // inc  dx
        0xB0, 0x04,       // mov  al, 4
        0xEE,             // out  dx, al      exit 5: the assertion "p" held
        0x4A,             // dec  dx
        0xB0, 0x66,       // mov  al, 'f'
        0xEE,             // out  dx, al      exit 6
        0x42,             // inc  dx
        0xB0, 0x05,       // mov  al, 5
        0xEE,             // out  dx, al      exit 7: the assertion "f" did not hold
        0x4A,             // dec  dx
        0xB0, 0x07,       // mov  al, 7
        0xEE,             // out  dx, al      exit 8: the exit code
        0x42,             // inc  dx
        0xB0, 0x06,       // mov  al, 6
        0xEE,             // out  dx, al      exit 9: the run is over
        0xF4,             // hlt
    ],
    data: &[],
};

/// `run` until the guest reports, and what `look` says of a guest that speaks to the
/// monitor. One exit to a burst, so that every exit is a boundary.
#[test]
fn a_run_can_last_until_the_guest_tells_the_monitor_something() {
    let how = Recording { burst: 1, ..HOW };
    let worker = worker(REPORTER, how, cores()[0]);

    let machine = worker.boot().expect("booted");
    let ran = worker.run(machine, Until::Reports).expect("ran");
    assert_eq!((ran.why.clone(), ran.point.exits, ran.seen.lines), (Why::Reached, 2, 1));
    let ran = worker.run(machine, Until::SetupComplete).expect("ran");
    assert_eq!((ran.why.clone(), ran.point.exits), (Why::Reached, 3));
    assert!(ran.seen.setup_complete);
    let ran = worker.run(machine, Until::Reports).expect("ran");
    assert_eq!((ran.point.exits, ran.seen.held, ran.seen.failed), (5, 1, 0));
    let ran = worker.run(machine, Until::Reports).expect("ran");
    assert_eq!((ran.point.exits, ran.seen.held, ran.seen.failed), (7, 1, 1));
    let ran = worker.run(machine, Until::Reports).expect("ran");
    assert_eq!(ran.why, Why::Ended(Stop::Exited { code: 7 }));
    assert_eq!((ran.seen.lines, ran.seen.exit_code), (5, Some(7)));

    // What the guest said, one line for each thing and without its time.
    let said = worker.said(machine, 0).expect("said");
    let all = ["log a", "setup complete", "assertion held: p", "assertion FAILED: f", "exit 7"];
    assert_eq!(said, all);
    assert_eq!(worker.said(machine, 3).expect("said"), all[3..]);
    assert_eq!(worker.said(machine, 99).expect("said"), [""; 0]);

    // The run is over, and says how it ended to whoever asks for more of it.
    let over = |refused| matches!(refused, Some(Refused::Over(Stop::Exited { code: 7 })));
    assert!(over(worker.run(machine, Until::End).err()));
    assert!(over(worker.snapshot(machine).err()));
    let record = worker.close(machine).expect("closed");
    assert_eq!(record.stop, Stop::Exited { code: 7 });
    assert!(matches!(worker.look(machine), Err(Refused::NoMachine(gone)) if gone == machine));

    // A run to an exact count of exits, and a run that goes on through what a campaign
    // knows: the line and the assertion that held are known, so the first news is the
    // assertion that did not hold, at the guest's seventh exit.
    let machine = worker.boot().expect("booted");
    let ran = worker.run(machine, Until::Exits(3)).expect("ran");
    assert_eq!((ran.why.clone(), ran.point.exits), (Why::Reached, 3));
    let known = [("log a".to_owned(), 0), ("assertion held: p".to_owned(), 0)];
    let ran = worker.run(machine, Until::News(Arc::new(known.into()))).expect("ran");
    assert_eq!((ran.why.clone(), ran.point.exits, ran.seen.failed), (Why::Reached, 7, 1));
    // A thing that is known is news again at a place earlier than the one it is known
    // at: here the line, which the guest writes at 2,000 ns of its time.
    let machine = worker.boot().expect("booted");
    let (at, _, _) = {
        worker.run(machine, Until::Exits(2)).expect("ran");
        worker.look(machine).expect("looked")
    };
    for (before, exits) in [(at.now_ns + 1, 2), (at.now_ns, 7)] {
        let machine = worker.boot().expect("booted");
        let known = [("log a".to_owned(), before), ("assertion held: p".to_owned(), 0)];
        let ran = worker.run(machine, Until::News(Arc::new(known.into()))).expect("ran");
        assert_eq!(ran.point.exits, exits, "news before {before} ns, said at {} ns", at.now_ns);
    }

    // A guest that never says its set-up is complete runs to its end.
    let worker = self::worker(HELLO64, how_for(&HELLO64), cores()[0]);
    let machine = worker.boot().expect("booted");
    let ran = worker.run(machine, Until::SetupComplete).expect("ran");
    assert_eq!(ran.why, Why::Ended(Stop::Halted));
    assert_eq!(ran.seen, detvm_explore::Seen::default());
}

/// Sixteen-bit code that sets the timer of a PC to tick about every millisecond of the
/// guest's time and sleeps between the ticks: `hlt` with interrupts on. After eight ticks
/// it halts for good. A guest that sleeps has its clock moved to its next tick, so nearly
/// all of this guest's time is time that was skipped.
const SLEEPER: FlatImage = FlatImage {
    name: "sleeper",
    about: "sleeps between the ticks of a timer, and halts after eight of them",
    mode: Mode::Real,
    devices: Devices::Pc,
    #[rustfmt::skip]
    code: &[
        0xFA,                               // 1000  cli
        0xBC, 0x00, 0x10,                   // 1001  mov  sp, 0x1000        a stack, below the code
        0xC7, 0x06, 0x20, 0x00, 0x36, 0x10, // 1004  mov  word [0x20], 0x1036   interrupt 8: the handler
        0xC7, 0x06, 0x22, 0x00, 0x00, 0x00, // 100a  mov  word [0x22], 0
        0xB0, 0x11, 0xE6, 0x20,             // 1010  the interrupt controller: start its set-up
        0xB0, 0x08, 0xE6, 0x21,             // 1014    its lines are interrupts 8 to 15
        0xB0, 0x04, 0xE6, 0x21,             // 1018    the second chip is on line 2
        0xB0, 0x01, 0xE6, 0x21,             // 101c    the mode of a PC
        0xB0, 0xFE, 0xE6, 0x21,             // 1020    listen to line 0 only: the timer
        0xB0, 0x34, 0xE6, 0x43,             // 1024  the timer: counter 0, a tick every N counts
        0xB0, 0xA9, 0xE6, 0x40,             // 1028    N = 1193 = 0x04a9: about a millisecond
        0xB0, 0x04, 0xE6, 0x40,             // 102c
        0x31, 0xED,                         // 1030  xor  bp, bp            ticks seen
        0xFB,                               // 1032  sti
        0xF4,                               // 1033  hlt                    asleep until a tick
        0xEB, 0xFD,                         // 1034  jmp  0x1033
        0xB0, 0x20, 0xE6, 0x20,             // 1036  the handler: tell the controller it is done
        0x45,                               // 103a  inc  bp
        0x83, 0xFD, 0x08,                   // 103b  cmp  bp, 8
        0x73, 0x01,                         // 103e  jae  0x1041
        0xCF,                               // 1040  iret
        0xF4,                               // 1041  hlt                    interrupts are off here: the end
    ],
    data: &[],
};

/// `run` for an amount of the guest's time, for an amount of its work, and until the
/// guest has nothing to do, and a run that is given no more than some of the guest's
/// time. Where each has to stop is found by hand first: a machine is taken one burst at a
/// time, and the place after each burst is written down.
#[test]
fn a_run_can_last_for_an_amount_of_time_or_of_work_and_until_the_guest_sleeps() {
    let how = Recording { burst: 1, ..HOW };
    let plain = plain(SLEEPER, how);
    assert_eq!(plain.stop, Stop::Halted);
    let worker = worker(SLEEPER, how, cores()[0]);

    let machine = worker.boot().expect("booted");
    let mut places = vec![worker.look(machine).expect("looked").0];
    loop {
        let ran = worker.run(machine, Until::Bursts(1)).expect("ran");
        if ran.why != Why::Reached {
            assert_eq!(ran.why, Why::Ended(Stop::Halted));
            break;
        }
        places.push(ran.point);
    }
    same("a run of single bursts", &worker.close(machine).expect("closed"), &plain);
    let (start, last) = (places[0], places[places.len() - 1]);
    // Eight ticks, a millisecond apart, and the guest asleep before each.
    assert!(last.idle_ns > 6_000_000, "the guest's clock skipped {} ns in all", last.idle_ns);
    assert!(last.now_ns - last.idle_ns < 1_000_000, "the guest was awake for most of its time");

    // The first place after `from` at which `holds` is true of it and the place before.
    let first = |from: Point, holds: &dyn Fn(&Point, &Point) -> bool| -> Point {
        let pairs = places.windows(2).filter(|pair| pair[1].exits > from.exits);
        pairs
            .map(|pair| (pair[0], pair[1]))
            .find(|(before, now)| holds(before, now))
            .expect("the guest comes to such a place before it halts")
            .1
    };

    // For an amount of the guest's time, then on until it sleeps again.
    let ns = 2_500_000;
    let after_ns = first(start, &|_, now| now.now_ns - start.now_ns >= ns);
    let machine = worker.boot().expect("booted");
    let ran = worker.run(machine, Until::Time(ns)).expect("ran");
    assert_eq!((ran.why.clone(), ran.point), (Why::Reached, after_ns));
    let asleep = first(after_ns, &|before, now| now.idle_ns - before.idle_ns >= 500_000);
    let ran = worker.run(machine, Until::Idle(500_000)).expect("ran");
    assert_eq!((ran.why.clone(), ran.point), (Why::Reached, asleep));
    assert!(asleep.exits < last.exits && asleep.exits > after_ns.exits);
    // Two milliseconds are longer than any one sleep of this guest's, and what it sleeps
    // is not added up from burst to burst: such a run goes to the guest's end.
    let ran = worker.run(machine, Until::Idle(2_000_000)).expect("ran");
    assert_eq!(ran.why, Why::Ended(Stop::Halted));
    same("a run in three pieces", &worker.close(machine).expect("closed"), &plain);

    // For an amount of work. A host that cannot count a guest's work says 0 for it at
    // every place, and a run for an amount of it goes to the guest's end.
    let machine = worker.boot().expect("booted");
    if last.work > start.work {
        let work = (last.work - start.work) / 2;
        let after_work = first(start, &|_, now| now.work - start.work >= work);
        let ran = worker.run(machine, Until::Work(work)).expect("ran");
        assert_eq!((ran.why.clone(), ran.point), (Why::Reached, after_work));
        assert!(after_work.exits < last.exits);
    } else {
        let ran = worker.run(machine, Until::Work(1)).expect("ran");
        assert_eq!(ran.why, Why::Ended(Stop::Halted));
    }
    worker.close(machine).expect("closed");

    // A run to the end that may take no more than so much of the guest's time stops where
    // the time is used up, and the machine can go on from there.
    let machine = worker.boot().expect("booted");
    let run = Command::Run { machine, until: Until::End, at_most_ns: Some(ns) };
    let Ok(Reply::Ran(ran)) = worker.ask(run) else { panic!("a run answers with what it came to") };
    assert_eq!((ran.why.clone(), ran.point), (Why::OutOfTime, after_ns));
    let ran = worker.run(machine, Until::End).expect("ran");
    assert_eq!(ran.why, Why::Ended(Stop::Halted));
    same("a run that ran out of time and went on", &worker.close(machine).expect("closed"), &plain);
}

// ---- Faults (milestone M9) -------------------------------------------------------------

/// A built-in guest in which things break: faults planted in its first machine, and a
/// menu that each run's fourth seed draws more from.
struct Breaking {
    image: FlatImage,
    planted: Vec<Fault>,
    menu: Option<Menu>,
}

impl Guest for Breaking {
    fn start(&self, _cpu: usize) -> Result<Started, Error> {
        let machine = flat_machine(&self.image.image(), self.image.mode, Setup::best_here()?)?;
        let mut board = PcBoard::new();
        board.plant(&self.planted);
        Ok(Started { board, clock: machine.clock(), machine })
    }

    fn setup(&self) -> Result<Setup, Error> {
        Setup::best_here()
    }

    fn recording(&self) -> Recording {
        HOW
    }

    fn menu(&self) -> Option<&Menu> {
        self.menu.as_ref()
    }
}

/// How many times a record's machine lost its power.
fn power_cuts(record: &RunRecord) -> usize {
    record.trace.events().iter().filter(|event| event.kind == ExitKind::PowerCut).count()
}

/// A run's fourth seed draws what breaks in it, from the guest's menu, for the time from
/// where the run begins. Here the menu holds power cuts, and the guest is one that a
/// timer interrupts for eight milliseconds: a run with a fourth seed loses its power
/// once, starts over, and ends. The same seed is the same run, another seed cuts the
/// power at another moment, and a campaign without a menu draws nothing.
#[test]
fn a_runs_fourth_seed_draws_its_faults_from_the_guests_menu() {
    if host().stops != Stops::Exact {
        eprintln!(
            "note: this host cannot stop a guest at an exact count of work, so the guest \
             that a timer interrupts cannot run. The test is left out."
        );
        return;
    }
    let cores = cores();
    let menu = Menu {
        kinds: vec![Kind::PowerCut],
        most: 1,
        window_ns: 4_000_000,
        ports: 0,
        disks: 0,
        nodes: 1,
    };
    let seeds = |faults: u64| Seeds {
        seed: Seed(1),
        timing: Seed(1),
        preempt: Seed(1),
        faults: Seed(faults),
    };
    let tail_with = |menu: Option<Menu>, cpu: usize, seeds: Seeds| {
        let engine = Arc::new(OnKvm::new(Breaking { image: TICK, planted: Vec::new(), menu }));
        let worker = Worker::start(engine, cpu).expect("a thread");
        // The first machine to its second burst, and a branch from there.
        let machine = worker.boot().expect("booted");
        worker.run(machine, Until::Bursts(2)).expect("ran");
        let (snapshot, _) = worker.snapshot(machine).expect("saved");
        let sealed = worker.seal(&snapshot).expect("sealed");
        let branch = worker.branch(&sealed, Some(seeds)).expect("branched");
        let ran = worker.run(branch, Until::End).expect("ran");
        assert_eq!(ran.why, Why::Ended(Stop::Halted));
        worker.close(branch).expect("closed")
    };

    let first = tail_with(Some(menu.clone()), cores[0], seeds(7));
    assert_eq!(power_cuts(&first), 1, "the menu holds power cuts, and a run gets one fault");
    // The same seeds, on another core: the same run.
    let again = tail_with(Some(menu.clone()), cores[cores.len() - 1], seeds(7));
    same("one fourth seed, twice", &first, &again);
    // Another fourth seed, and nothing else changed: the power goes at another moment.
    let other = tail_with(Some(menu.clone()), cores[0], seeds(8));
    assert_eq!(power_cuts(&other), 1);
    assert_ne!(other.fingerprint(), first.fingerprint(), "two fourth seeds, one run");
    // The schedule is the menu's for that seed.
    let drawn = menu.draw(Seed(7), 0);
    assert_eq!(drawn.len(), 1);
    assert_ne!(drawn, menu.draw(Seed(8), 0));
    // No menu: the fourth seed draws nothing, and the run is the one of any other.
    let none = tail_with(None, cores[0], seeds(7));
    assert_eq!(power_cuts(&none), 0);
    same("no menu, two fourth seeds", &none, &tail_with(None, cores[0], seeds(8)));
}

/// A run's budget is of time the guest could do something in. When a fault makes the
/// clock jump ten seconds, a run that is given a tenth of a second still gets to its end.
#[test]
fn what_a_fault_makes_the_clock_jump_is_not_time_a_run_has_spent() {
    if host().stops != Stops::Exact {
        eprintln!(
            "note: this host cannot stop a guest at an exact count of work, so the guest \
             that a timer interrupts cannot run. The test is left out."
        );
        return;
    }
    let jump = Fault::parse("at 2ms clock jump 10s").expect("a line of a schedule");
    let engine = Arc::new(OnKvm::new(Breaking { image: TICK, planted: vec![jump], menu: None }));
    let worker = Worker::start(engine, cores()[0]).expect("a thread");
    let machine = worker.boot().expect("booted");
    let run = Command::Run { machine, until: Until::End, at_most_ns: Some(100_000_000) };
    let Ok(Reply::Ran(ran)) = worker.ask(run) else { panic!("the worker did not run") };
    assert_eq!(ran.why, Why::Ended(Stop::Halted));
    assert_eq!(ran.jumped_ns, 10_000_000_000);
    assert!(ran.point.now_ns > 10_000_000_000, "the guest's clock did jump: {}", ran.point);

    // The same budget is spent by a guest that only takes its time: the guest's eight
    // milliseconds do not fit in two.
    let machine = worker.boot().expect("booted");
    let run = Command::Run { machine, until: Until::End, at_most_ns: Some(2_000_000) };
    let Ok(Reply::Ran(ran)) = worker.ask(run) else { panic!("the worker did not run") };
    assert_eq!(ran.why, Why::OutOfTime);
}
