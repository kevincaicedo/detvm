//! Milestone M4 on a real CPU: the monitor counts the guest's work, and time follows it.
//!
//! These tests need `/dev/kvm`, and most of them need a host with hardware counters: a real
//! machine, not a virtual one and not an emulator. Where the host has none, a test says so
//! and leaves its checks out. A run on such a host does not count for a milestone:
//! `scripts/test-kvm.sh` says that at its end.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use detvm_core::clock::NS_PER_EXIT;
use detvm_core::guest::{COUNT, COUNT_PORT, CountWork, HELLO, HELLO_TEXT, Mode};
use detvm_core::{
    Difference, ExitKind, Pace, Recording, RunRecord, Stop, VirtualClock, WorkUnit,
    first_difference,
};
use detvm_kvm::{
    CountPlan, Counter, Setup, Work, cores_for_guests, count, flat_machine, is_small_core, on_cpu,
    pin_to_cpu, record_flat, record_flat_on,
};
use detvm_progress::{GuestCounter, HostCpu, Scope};

fn cores() -> Vec<usize> {
    cores_for_guests().expect("the kernel says where this thread may run")
}

/// Whether this host can count a guest's work. Prints a note when it cannot.
fn counting(test: &str) -> bool {
    let can = on_cpu(cores()[0], || Ok(Work::best_here().is_some())).expect("a thread");
    if !can {
        eprintln!(
            "note: {test}: this host cannot count a guest's work (no hardware counters, or a \
             CPU detvm does not know). The test is left out."
        );
    }
    can
}

/// Counts in `unit`, in the guest only, with the time-stamp counter this host can give.
fn counted_in(unit: WorkUnit) -> Setup {
    let counter = Counter::best_here().expect("KVM answers");
    Setup { counter, work: Some(Work { unit, scope: Scope::Guest }), ..Setup::default() }
}

const HOW: Recording = Recording {
    max_exits: 1_000_000,
    burst: 100,
    trace: true,
    checkpoints: true,
    max_work: None,
    preempt: None,
};

/// Runs a flat guest on CPU `cpu` with `setup`, on the machine's own clock.
fn run_on(cpu: usize, image: &[u8], mode: Mode, setup: Setup) -> RunRecord {
    on_cpu(cpu, || record_flat(&mut flat_machine(image, mode, setup)?, HOW))
        .expect("the guest ran under KVM")
}

/// W at every exit of a run, in order.
fn work_at_exits(record: &RunRecord) -> Vec<u64> {
    record.trace.events().iter().map(|event| event.work).collect()
}

/// `mov ecx, count`, then `body` and `dec ecx` until ecx is zero, then `tail`. The body must
/// leave ecx alone. 16-bit code.
fn repeat(count: u32, body: &[u8], tail: &[u8]) -> Vec<u8> {
    let mut code = vec![0x66, 0xB9];
    code.extend(count.to_le_bytes());
    code.extend(body);
    // dec ecx; jnz back to the body
    let back = u8::try_from(body.len() + 4).expect("a short body").wrapping_neg();
    code.extend([0x66, 0x49, 0x75, back]);
    code.extend(tail);
    code
}

const HLT: u8 = 0xF4;
const NOP: u8 = 0x90;

/// Done-when 4 of the milestone: the counts between the exits of `hello` are the ones its
/// listing gives.
#[test]
fn the_work_between_the_exits_of_hello_is_what_its_listing_says() {
    if !counting("the_work_between_the_exits_of_hello_is_what_its_listing_says") {
        return;
    }
    let exits = HELLO_TEXT.len() + 1;

    // The listing, in guest.rs:
    //
    //   mov si, text ; mov dx, 0x3f8              2 instructions, once
    //   lodsb ; test al, al ; jz done             3, and the jz is a conditional branch
    //   out dx, al                                the exit: the host finishes this one
    //   jmp back                                  1
    //
    // So five instructions and one conditional branch before the first `out`, then four
    // and one from each exit to the next, the last of which is the `hlt`.
    let record = run_on(cores()[0], &HELLO.image(), HELLO.mode, counted_in(WorkUnit::Instructions));
    assert_eq!(record.stop, Stop::Halted);
    let listing: Vec<u64> = (0..exits as u64).map(|exit| 5 + 4 * exit).collect();
    assert_eq!(work_at_exits(&record), listing);
    assert_eq!(record.work, 89);

    let record = run_on(cores()[0], &HELLO.image(), HELLO.mode, counted_in(WorkUnit::Branches));
    let listing: Vec<u64> = (0..exits as u64).map(|exit| 1 + exit).collect();
    assert_eq!(work_at_exits(&record), listing);
    assert_eq!(record.work, 22);
}

/// The decision of the milestone: W is what the guest finished in guest mode. An instruction
/// the host finishes for the guest is not in it, whether the monitor sees the exit or KVM
/// handles it without telling anybody.
#[test]
fn an_instruction_the_host_finishes_is_not_in_the_count() {
    if !counting("an_instruction_the_host_finishes_is_not_in_the_count") {
        return;
    }
    // nop ; cpuid ; nop ; out 0x80, al ; nop ; nop ; hlt
    //
    // `cpuid` leaves the guest and KVM answers it in the kernel: the monitor never hears of
    // it. `out` and `hlt` leave the guest and come to the monitor.
    let code = [NOP, 0x0F, 0xA2, NOP, 0xE6, 0x80, NOP, NOP, HLT];
    let record = run_on(cores()[0], &code, Mode::Real, counted_in(WorkUnit::Instructions));
    assert_eq!(record.stop, Stop::Halted);
    let kinds: Vec<&str> = record.trace.events().iter().map(|event| event.kind.name()).collect();
    assert_eq!(kinds, ["out", "hlt"]);
    // Two `nop`s before the `out`: the `cpuid` between them is not counted. Two more before
    // the `hlt`: the `out` is not counted either. Seven instructions were executed, and W is
    // four.
    assert_eq!(work_at_exits(&record), [2, 4]);
}

/// The `count` guest has a loop around a branch nobody can predict, two long string
/// instructions, and a row of first writes to pages the host has not handed out yet. Its
/// listing says what a round comes to, and the counter must agree in every round.
#[test]
fn the_count_guest_does_the_work_its_listing_says_in_both_units() {
    if !counting("the_count_guest_does_the_work_its_listing_says_in_both_units") {
        return;
    }
    let work = CountWork::DEFAULT;
    for (unit, per_round, first_round) in [
        (WorkUnit::Instructions, work.instructions_per_round(), work.instructions_per_round()),
        (WorkUnit::Branches, work.branches_per_round(), work.branches_per_round() - 1),
    ] {
        let record = run_on(cores()[0], &COUNT.image(), COUNT.mode, counted_in(unit));
        assert_eq!(record.stop, Stop::Halted);
        let events = record.trace.events();
        // One call to the monitor a round, then the halt.
        assert_eq!(events.len() as u64, work.rounds + 1);
        for (round, event) in events.iter().take(work.rounds as usize).enumerate() {
            assert!(
                matches!(&event.kind, ExitKind::PortOut { port: COUNT_PORT, .. }),
                "{unit:?}, round {round}: {event}"
            );
            assert_eq!(
                event.work,
                first_round + per_round * round as u64,
                "{unit:?}, round {round}"
            );
        }
        // After the last call: `inc r9`, `cmp`, `jne` (not taken), and the `hlt` that the
        // host finishes. Three instructions, one of them a conditional branch.
        let tail = if unit == WorkUnit::Instructions { 3 } else { 1 };
        assert_eq!(record.work, first_round + per_round * (work.rounds - 1) + tail, "{unit:?}");
    }
}

/// KVM watches for a guest that executes `pause` in a tight loop and takes it out of guest
/// mode when the loop has lasted long enough, by the host's clock. The `pause` it stops at
/// is then finished by the host and not counted, so a count of instructions comes out short
/// by however often that happened. detvm switches the watching off for every guest. With it
/// on, this loop counted between 5,999,962 and 5,999,981 on the reference machine, another
/// number on another run.
#[test]
fn a_loop_of_pause_is_counted_in_full() {
    if !counting("a_loop_of_pause_is_counted_in_full") {
        return;
    }
    const LOOPS: u32 = 2_000_000;
    // mov ecx, LOOPS ; pause ; dec ecx ; jnz ; hlt
    let code = repeat(LOOPS, &[0xF3, 0x90], &[HLT]);
    for cpu in cores().into_iter().take(4) {
        let record = run_on(cpu, &code, Mode::Real, counted_in(WorkUnit::Instructions));
        assert_eq!(record.stop, Stop::Halted);
        assert_eq!(record.work, 1 + 3 * u64::from(LOOPS), "on CPU {cpu}");
    }
}

/// Done-when 3, in the small: the guest's time comes from its work. A guest computes, then
/// reads its time-stamp counter, and reads the amount of its own work at the clock's pace.
#[test]
fn the_guests_counter_reads_the_work_the_guest_has_done() {
    if !counting("the_guests_counter_reads_the_work_the_guest_has_done") {
        return;
    }
    if Counter::best_here().expect("KVM answers") != Counter::Virtual {
        eprintln!("note: this host's KVM has no detvm patch, so the guest cannot be answered.");
        return;
    }
    const LOOPS: u32 = 1_000_000;
    // mov ecx, LOOPS ; nop ; nop ; dec ecx ; jnz ; rdtsc ; hlt
    let code = repeat(LOOPS, &[NOP, NOP], &[0x0F, 0x31, HLT]);
    // One `mov`, then four instructions a loop.
    let work = 1 + 4 * u64::from(LOOPS);

    let setup = counted_in(WorkUnit::Instructions);
    let read_on = |cpu: usize, mut clock: VirtualClock| {
        let code = code.clone();
        let record = on_cpu(cpu, move || {
            record_flat_on(&mut flat_machine(&code, Mode::Real, setup)?, HOW, &mut clock)
        })
        .expect("the guest ran under KVM");
        assert_eq!(record.stop, Stop::Halted);
        assert_eq!(work_at_exits(&record), [work, work]);
        match record.trace.events()[0].kind {
            ExitKind::Tsc { value, .. } => value,
            ref other => panic!("expected a read of the counter, got {other}"),
        }
    };

    // A nanosecond for every four instructions, and the read itself is one exit.
    let pace = Pace::new(1, 4);
    let read = read_on(cores()[0], VirtualClock::on_work(pace, NS_PER_EXIT));
    assert_eq!(read, pace.ns_for(work) + NS_PER_EXIT);
    assert_eq!(read, 1_000_000 + NS_PER_EXIT);

    // The same on every core, and another pace gives another time for the same work.
    for cpu in cores() {
        assert_eq!(read_on(cpu, VirtualClock::on_work(pace, NS_PER_EXIT)), read, "on CPU {cpu}");
    }
    assert_eq!(read_on(cores()[0], VirtualClock::on_work(Pace::new(1, 1), 0)), work);

    // On the clock of milestone M3 the same guest reads one step, however long it computed.
    assert_eq!(read_on(cores()[0], VirtualClock::on_exits(NS_PER_EXIT)), NS_PER_EXIT);
}

/// Done-when 2 and 3, in the small: twin runs on every core agree on W at every exit, on
/// the state hashes, which hold W and the clock, and on memory.
#[test]
fn twin_runs_agree_on_the_work_at_every_exit_on_every_core() {
    if !counting("twin_runs_agree_on_the_work_at_every_exit_on_every_core") {
        return;
    }
    for unit in WorkUnit::ALL {
        let first = run_on(cores()[0], &COUNT.image(), COUNT.mode, counted_in(unit));
        assert!(first.work > 0);
        for cpu in cores() {
            let again = run_on(cpu, &COUNT.image(), COUNT.mode, counted_in(unit));
            assert_eq!(first_difference(&first, &again), None, "{unit:?} on CPU {cpu}");
            assert_eq!(first.fingerprint(), again.fingerprint());
        }
    }
}

/// Done-when 6: the planted leak. A counter that also runs while the host works for the
/// guest counts the host's instructions too, and those are never the same twice.
#[test]
fn a_counter_that_runs_in_the_host_too_makes_twin_runs_differ() {
    if !counting("a_counter_that_runs_in_the_host_too_makes_twin_runs_differ") {
        return;
    }
    let leaky = Setup {
        work: Some(Work { unit: WorkUnit::Instructions, scope: Scope::GuestAndHost }),
        ..counted_in(WorkUnit::Instructions)
    };
    let cpu = cores()[0];
    let first = run_on(cpu, &HELLO.image(), HELLO.mode, leaky);
    // The guest still ran the same way. Only the count is off, by thousands.
    assert_eq!(first.console, HELLO_TEXT);
    assert!(first.work > 89 + 1_000, "the host's work is in the count: w={}", first.work);

    // Two runs counting the same host work to the instruction would be a coincidence. A few
    // more tries keep even that from failing the test.
    let difference = (0..8)
        .find_map(|_| first_difference(&first, &run_on(cpu, &HELLO.image(), HELLO.mode, leaky)))
        .expect("nine runs counted the same host work");
    assert!(
        matches!(difference, Difference::Trace { index: 0, .. }),
        "the first exit should already come after another amount of work, got: {difference}"
    );
}

/// Experiment E1 in the small: a few hundred rounds with every disturbance on must come to
/// the listing's count in every round, and the planted leak must not.
#[test]
fn e1_in_the_small_is_exact_and_its_planted_leak_is_not() {
    if !counting("e1_in_the_small_is_exact_and_its_planted_leak_is_not") {
        return;
    }
    let plan = CountPlan {
        work: CountWork { rounds: 0, spins: 20_000, length: 256 << 10, pages: 128 },
        rounds: 300,
        scope: Scope::Guest,
        counter: Counter::best_here().expect("KVM answers"),
        storm_cycles: 100_000,
        neighbour_hz: 2_000,
        forget_every: 5,
        keep: 5,
    };
    let report = on_cpu(cores()[0], || count(&plan)).expect("the experiment ran");
    for tally in &report.tallies {
        assert_eq!(tally.wrong, 0, "{}: {:?}", tally.counter, report.wrong);
        assert!(tally.total >= tally.per_round * (plan.rounds - 1));
    }
    // The disturbances were real: the host took the guest out far more often than the guest
    // asked to leave.
    assert!(
        report.host.all > 20 * plan.rounds,
        "the host hardly disturbed the guest: {:?}",
        report.host
    );
    assert!(report.host.page_faults > plan.rounds, "{:?}", report.host);

    let leaky = CountPlan { scope: Scope::GuestAndHost, rounds: 20, ..plan };
    let report = on_cpu(cores()[0], || count(&leaky)).expect("the experiment ran");
    for tally in &report.tallies {
        assert_eq!(tally.wrong, leaky.rounds, "{}", tally.counter);
    }
}

/// Why a virtual CPU must stay on one kind of core. The two kinds have separate counters.
/// A counter opened for the fast cores counts nothing while its thread is on a small one,
/// and the kernel reports no error. detvm notices, and stops the run.
#[test]
fn a_counter_of_one_kind_of_core_counts_nothing_on_the_other() {
    if !counting("a_counter_of_one_kind_of_core_counts_nothing_on_the_other") {
        return;
    }
    let fast = cores()[0];
    let Some(small) = (0..256).find(|cpu| is_small_core(*cpu) && pin_and_come_back(*cpu)) else {
        eprintln!("note: this machine has one kind of core. The test is left out.");
        return;
    };

    // The counter by itself: opened on a fast core, read after the thread has spent time on
    // a small one. Its count has a hole, and reading it says so.
    let strayed = on_cpu(fast, || {
        let mut counter = GuestCounter::open(WorkUnit::Instructions, Scope::Guest)?;
        counter.read()?;
        pin_to_cpu(small)?;
        Ok(counter.read())
    })
    .expect("a counter");
    assert!(
        matches!(strayed, Err(detvm_progress::Error::Lost { .. })),
        "expected the counter to say that it lost count, got {strayed:?}"
    );

    // And a whole machine: opened on a fast core, run on a small one. The run ends with
    // that error at the guest's first exit. No W of zero reaches a clock.
    let stray = on_cpu(fast, || {
        let setup = counted_in(WorkUnit::Instructions);
        let mut machine = flat_machine(&HELLO.image(), HELLO.mode, setup)?;
        pin_to_cpu(small)?;
        record_flat(&mut machine, HOW)
    });
    match stray {
        Err(detvm_kvm::Error::Counter(detvm_progress::Error::Lost { .. })) => {}
        other => panic!("expected the run to end because the count was lost, got {other:?}"),
    }

    // Opened on the small core it runs on, the small cores' own counter counts. In
    // conditional branches it counts what the listing says.
    let at_home = run_on(small, &HELLO.image(), HELLO.mode, counted_in(WorkUnit::Branches));
    assert_eq!(at_home.work, 22);

    // The two kinds are told apart by the CPU itself.
    let kind = |cpu: usize| {
        on_cpu(cpu, || Ok(HostCpu::here().expect("the kernel says where we are").core.name()))
            .expect("a thread")
    };
    assert_eq!((kind(fast), kind(small)), ("fast", "small"));
}

/// What experiment E1 found on the small cores of the reference CPU, kept as a test: their
/// count of instructions is over by one for every time the guest leaves guest mode and
/// comes back. The host decides how often that happens (a page it has to fetch, an
/// interrupt), so the count is not the guest's alone, and detvm refuses to run a guest's
/// clock on it. Their count of conditional branches is exact.
#[test]
fn a_small_core_counts_one_instruction_too_many_at_every_entry_and_is_refused() {
    if !counting("a_small_core_counts_one_instruction_too_many_at_every_entry_and_is_refused") {
        return;
    }
    let Some(small) = (0..256).find(|cpu| is_small_core(*cpu) && pin_and_come_back(*cpu)) else {
        eprintln!("note: this machine has one kind of core. The test is left out.");
        return;
    };
    let found = on_cpu(small, || {
        let cpu = HostCpu::here().expect("the kernel says where we are");
        Ok(detvm_progress::measured(&cpu, WorkUnit::Instructions))
    })
    .expect("a thread");
    if !matches!(found, detvm_progress::Measured::NotExact(_)) {
        eprintln!(
            "note: this is not the CPU on which E1 found the small cores' count of \
             instructions wrong. The test is left out."
        );
        return;
    }

    // The experiment itself opens the counters with no questions asked.
    let plan = CountPlan {
        work: CountWork { rounds: 0, spins: 2_000, length: 64 << 10, pages: 64 },
        rounds: 60,
        scope: Scope::Guest,
        counter: Counter::best_here().expect("KVM answers"),
        storm_cycles: 0,
        neighbour_hz: 0,
        // Every tenth round the host has to hand the guest its pages again.
        forget_every: 10,
        keep: 3,
    };
    let report = on_cpu(small, || count(&plan)).expect("the experiment ran");
    let [instructions, branches] = &report.tallies[..] else {
        panic!("two counters, got {:?}", report.tallies);
    };
    assert_eq!(instructions.wrong, plan.rounds, "{:?}", report.wrong);
    assert_eq!(instructions.over_by_exits, plan.rounds, "{:?}", report.wrong);
    assert_eq!(branches.wrong, 0, "{:?}", report.wrong);
    // The host made the rounds differ: some left guest mode once, some more often.
    assert!(instructions.offsets.len() > 1, "{:?}", instructions.offsets);

    // A machine whose clock would follow that count is not built.
    let refused = on_cpu(small, || {
        flat_machine(&HELLO.image(), HELLO.mode, counted_in(WorkUnit::Instructions)).map(|_| ())
    });
    match refused {
        Err(detvm_kvm::Error::Counter(detvm_progress::Error::NotExact { .. })) => {}
        other => panic!("expected the counter to be refused, got {other:?}"),
    }
    // And "the best this host can give" on a small core is no count at all.
    assert_eq!(on_cpu(small, || Ok(Work::best_here())).expect("a thread"), None);
}

/// Whether this process may run on `cpu`: tries it on a thread of its own.
fn pin_and_come_back(cpu: usize) -> bool {
    on_cpu(cpu, || Ok(())).is_ok()
}

/// What counting costs: one read of the counter at every exit. Prints the numbers; the
/// milestone's write-up quotes them.
#[test]
fn what_a_read_of_the_work_counter_costs() {
    if !counting("what_a_read_of_the_work_counter_costs") {
        return;
    }
    const EXITS: u32 = 200_000;
    // mov ecx, EXITS ; out 0x80, al ; dec ecx ; jnz ; hlt
    let code = repeat(EXITS, &[0xE6, 0x80], &[HLT]);
    let counter = Counter::best_here().expect("KVM answers");
    let how = Recording {
        max_exits: 1_000_000,
        burst: 1_000_000,
        trace: false,
        checkpoints: false,
        max_work: None,
        preempt: None,
    };

    let time = |work: Option<Work>| {
        let code = code.clone();
        on_cpu(cores()[0], move || {
            let mut machine =
                flat_machine(&code, Mode::Real, Setup { counter, work, ..Setup::default() })?;
            // A measurement for people. It reaches no guest.
            #[allow(clippy::disallowed_methods)]
            let started = std::time::Instant::now();
            let record = record_flat(&mut machine, how)?;
            Ok((started.elapsed(), record.exits, record.work))
        })
        .expect("the guest ran under KVM")
    };
    // The first run of each kind warms the caches and is thrown away.
    let _ = (time(None), time(Some(Work::CHOSEN)));
    let (plain, exits, no_work) = time(None);
    let (counted, counted_exits, work) = time(Some(Work::CHOSEN));
    assert_eq!((exits, counted_exits, no_work), (u64::from(EXITS) + 1, exits, 0));
    assert_eq!(work, 1 + 2 * u64::from(EXITS));

    let per_exit = |real: std::time::Duration| real.as_nanos() as f64 / f64::from(EXITS);
    println!(
        "E1 cost: an exit to the monitor and back takes {:.0} ns without a count of work and \
         {:.0} ns with one. Reading the counter costs {:.0} ns an exit.",
        per_exit(plain),
        per_exit(counted),
        per_exit(counted) - per_exit(plain)
    );

    // The read alone, with no guest around it.
    let reads = 200_000u32;
    let alone = on_cpu(cores()[0], move || {
        let mut counter = GuestCounter::open(WorkUnit::Instructions, Scope::Guest)?;
        #[allow(clippy::disallowed_methods)]
        let started = std::time::Instant::now();
        for _ in 0..reads {
            counter.read()?;
        }
        Ok(started.elapsed())
    })
    .expect("a counter");
    println!(
        "E1 cost: one read of the counter by itself takes {:.0} ns.",
        alone.as_nanos() as f64 / f64::from(reads)
    );
}
