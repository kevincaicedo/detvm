//! Milestone M5 on a real CPU: the monitor stops a guest at an exact count of its work.
//!
//! These tests need `/dev/kvm`. The first group needs a KVM that can run a guest one
//! instruction at a time without the guest noticing: the second part of the patch in
//! `host/patches`, on an Intel CPU. The second group also needs hardware counters, so it
//! runs on a real machine only. Where the host lacks one or the other, a test says so and
//! leaves its checks out. A run on such a host does not count for the milestone:
//! `scripts/test-kvm.sh` says that at its end.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use detvm_core::guest::{HELLO, Mode, TICK, TICK_LOOP, TICK_TICKS, tick_line};
use detvm_core::spins::{self, SpinState};
use detvm_core::{
    Exit, ExitKind, Preempt, Recording, RunRecord, Seed, Stop, Vcpu, first_difference,
};
use detvm_devices::PcBoard;
use detvm_kvm::{
    Counter, Error, Gaps, Kvm, Machine, Setup, Stepped, StopPlan, Stops, Work, cores_for_guests,
    flat_machine, on_cpu, record_flat, stops, with_memory,
};
use detvm_progress::{MARGIN, Storm};

fn cores() -> Vec<usize> {
    cores_for_guests().expect("the kernel says where this thread may run")
}

/// Whether this host's KVM can step a guest. Prints a note when it cannot.
fn stepping(test: &str) -> bool {
    let can = Kvm::open().and_then(|kvm| kvm.has_step_exit()).expect("KVM answers");
    if !can {
        eprintln!(
            "note: {test}: this host's KVM cannot run a guest one instruction at a time (the \
             second part of the detvm patch is missing, or the CPU is not an Intel one). The \
             test is left out."
        );
    }
    can
}

/// Whether this host can stop a guest at an exact count of work: it steps, and it counts.
/// Prints a note when it cannot.
fn stopping(test: &str) -> bool {
    let setup = on_cpu(cores()[0], Setup::best_here).expect("KVM answers");
    if setup.stops != Stops::Exact {
        eprintln!(
            "note: {test}: this host cannot stop a guest at an exact count of work. That takes \
             hardware counters and a KVM that can step a guest. The test is left out."
        );
    }
    setup.stops == Stops::Exact
}

/// A machine for stepping: the best time-stamp counter this host gives, a count of work
/// where the host has one, and no stops.
fn machine_to_step(code: &[u8]) -> Result<Machine, Error> {
    let setup = Setup { stops: Stops::AtExits, ..Setup::best_here()? };
    flat_machine(code, Mode::Real, setup)
}

/// What one step came to, in a form a test can keep.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    Instruction,
    Out(u16, Vec<u8>),
    Hlt,
    Other,
}

/// Steps the machine once, and again whenever the host interrupted the thread first.
fn step(machine: &mut Machine) -> Result<(u64, Step), Error> {
    loop {
        return Ok(match machine.vcpu.step()? {
            (_, Stepped::Nothing) => continue,
            (work, Stepped::Instruction) => (work, Step::Instruction),
            (work, Stepped::Exit(Exit::PortOut { port, data, .. })) => {
                (work, Step::Out(port, data.to_vec()))
            }
            (work, Stepped::Exit(Exit::Hlt)) => (work, Step::Hlt),
            (work, Stepped::Exit(_)) => (work, Step::Other),
        });
    }
}

// ---- One instruction at a time ---------------------------------------------------------

/// Step 2 of the milestone's plan: a stepped guest moves one instruction at a time, and
/// where the host counts, each instruction adds exactly one to the count.
#[test]
fn a_stepped_guest_executes_one_instruction_at_a_time() {
    if !stepping("a_stepped_guest_executes_one_instruction_at_a_time") {
        return;
    }
    on_cpu(cores()[0], || {
        let mut machine = machine_to_step(&HELLO.image())?;
        let counted = machine.vcpu.counter().is_some();
        // mov si; mov dx; lodsb; test; jz (not taken): five instructions, by the listing.
        let mut seen = Vec::new();
        for _ in 0..5 {
            let (work, what) = step(&mut machine)?;
            assert_eq!(what, Step::Instruction);
            seen.push((work, machine.vcpu.regs()?.rip));
        }
        let rips: Vec<u64> = seen.iter().map(|(_, rip)| *rip).collect();
        assert_eq!(rips, [0x1003, 0x1006, 0x1007, 0x1009, 0x100b]);
        if counted {
            let works: Vec<u64> = seen.iter().map(|(work, _)| *work).collect();
            assert_eq!(works, [1, 2, 3, 4, 5], "one step, one instruction");
        }
        // The sixth instruction calls the monitor. It arrives as the exit it is, and it is
        // not in the count: the host finishes it.
        let (work, what) = step(&mut machine)?;
        assert_eq!(what, Step::Out(0x3f8, b"h".to_vec()));
        // The guest still stands on the port write: the host finishes it when the guest
        // runs again.
        assert_eq!(machine.vcpu.regs()?.rip, 0x100b);
        if counted {
            assert_eq!(work, 5);
        }
        // And the guest goes on from there: the write is finished, and then the jump back
        // to the top of its loop is the one instruction of this step.
        let (work, what) = step(&mut machine)?;
        assert_eq!(what, Step::Instruction);
        assert_eq!(machine.vcpu.regs()?.rip, 0x1006);
        if counted {
            assert_eq!(work, 6);
        }
        Ok(())
    })
    .expect("the guest ran under KVM");
}

/// A risk of the milestone: the guest must not see that it is stepped. KVM's own single
/// step sets the trap flag in the guest's flags, and a guest that pushes its flags reads
/// it. The step used here changes nothing the guest can read.
#[test]
fn a_stepped_guest_does_not_see_the_step_in_its_flags() {
    if !stepping("a_stepped_guest_does_not_see_the_step_in_its_flags") {
        return;
    }
    #[rustfmt::skip]
    let code = [
        0xBC, 0x00, 0x10, // 1000  mov  sp, 0x1000
        0x9C,             // 1003  pushf
        0x58,             // 1004  pop  ax
        0xE6, 0x80,       // 1005  out  0x80, al      the low byte of the flags
        0x88, 0xE0,       // 1007  mov  al, ah
        0xE6, 0x80,       // 1009  out  0x80, al      the high byte: the trap flag is its bit 0
        0xF4,             // 100b  hlt
    ];
    on_cpu(cores()[0], || {
        let mut machine = machine_to_step(&code)?;
        let mut written = Vec::new();
        loop {
            let (_, what) = step(&mut machine)?;
            // The monitor's own view of the flags never shows the step either.
            assert_eq!(machine.vcpu.regs()?.rflags & 0x100, 0, "the trap flag is set");
            match what {
                Step::Instruction => {}
                Step::Out(0x80, data) => written.extend(data),
                Step::Hlt => break,
                other => panic!("the guest left in a way it never should: {other:?}"),
            }
        }
        assert_eq!(written, [0x02, 0x00], "the guest read flags other than its own");
        Ok(())
    })
    .expect("the guest ran under KVM");
}

/// A risk of the milestone: a string instruction with a repeat prefix is one instruction
/// that takes many rounds. Stepped, it takes a step for each round, and it is counted
/// once, when it is done.
#[test]
fn a_stepped_string_instruction_takes_a_step_for_each_round() {
    if !stepping("a_stepped_string_instruction_takes_a_step_for_each_round") {
        return;
    }
    #[rustfmt::skip]
    let code = [
        0xBF, 0x00, 0x20, // 1000  mov  di, 0x2000
        0xB9, 0x05, 0x00, // 1003  mov  cx, 5
        0xF3, 0xAA,       // 1006  rep stosb
        0x90,             // 1008  nop
        0xF4,             // 1009  hlt
    ];
    on_cpu(cores()[0], || {
        let mut machine = machine_to_step(&code)?;
        let counted = machine.vcpu.counter().is_some();
        step(&mut machine)?;
        let (before, _) = step(&mut machine)?;
        let mut rounds = Vec::new();
        for _ in 0..5 {
            let (work, what) = step(&mut machine)?;
            assert_eq!(what, Step::Instruction);
            let regs = machine.vcpu.regs()?;
            rounds.push((regs.rip, regs.rcx, work - before));
        }
        let places: Vec<(u64, u64)> = rounds.iter().map(|(rip, rcx, _)| (*rip, *rcx)).collect();
        // Four rounds leave the guest on the instruction, the fifth moves it on.
        assert_eq!(places, [(0x1006, 4), (0x1006, 3), (0x1006, 2), (0x1006, 1), (0x1008, 0)]);
        if counted {
            let counts: Vec<u64> = rounds.iter().map(|(_, _, work)| *work).collect();
            assert_eq!(counts, [0, 0, 0, 0, 1], "counted once, when it is done");
        }
        Ok(())
    })
    .expect("the guest ran under KVM");
}

/// A risk of the milestone: the instruction after `sti` runs with interrupts still held
/// off. A stepped guest must keep that, or an interrupt goes in one instruction early.
/// (KVM's own single step drops it.)
#[test]
fn a_stepped_guest_keeps_the_instruction_after_sti_shadowed() {
    if !stepping("a_stepped_guest_keeps_the_instruction_after_sti_shadowed") {
        return;
    }
    #[rustfmt::skip]
    let code = [
        0x90, // 1000  nop
        0xFB, // 1001  sti
        0x90, // 1002  nop       interrupts are on, and held off for this one instruction
        0x90, // 1003  nop
        0xF4, // 1004  hlt
    ];
    on_cpu(cores()[0], || {
        let mut machine = machine_to_step(&code)?;
        let mut seen = Vec::new();
        for _ in 0..4 {
            step(&mut machine)?;
            let vcpu = &machine.vcpu;
            seen.push((vcpu.regs()?.rip, vcpu.interrupts_enabled(), vcpu.ready_for_interrupt()));
        }
        assert_eq!(
            seen,
            [
                (0x1001, false, false),
                // After `sti`: on, and not yet ready.
                (0x1002, true, false),
                (0x1003, true, true),
                (0x1004, true, true),
            ]
        );
        Ok(())
    })
    .expect("the guest ran under KVM");
}

/// The other half of the same risk: a load of the stack segment register holds interrupts
/// off for the next instruction too, so that a guest can load its stack pointer right
/// after it. The step must end after the load itself, add one to the count like any other
/// instruction, and leave the hold in place.
#[test]
fn a_stepped_guest_keeps_the_instruction_after_a_stack_segment_load_shadowed() {
    if !stepping("a_stepped_guest_keeps_the_instruction_after_a_stack_segment_load_shadowed") {
        return;
    }
    #[rustfmt::skip]
    let code = [
        0xFB,       // 1000  sti
        0x90,       // 1001  nop
        0x8E, 0xD0, // 1002  mov ss, ax
        0x90,       // 1004  nop       held off for this one instruction
        0x90,       // 1005  nop
        0xF4,       // 1006  hlt
    ];
    on_cpu(cores()[0], || {
        let mut machine = machine_to_step(&code)?;
        let counted = machine.vcpu.counter().is_some();
        let mut seen = Vec::new();
        let mut works = Vec::new();
        for _ in 0..5 {
            let (work, what) = step(&mut machine)?;
            assert_eq!(what, Step::Instruction);
            works.push(work);
            let vcpu = &machine.vcpu;
            seen.push((vcpu.regs()?.rip, vcpu.interrupts_enabled(), vcpu.ready_for_interrupt()));
        }
        assert_eq!(
            seen,
            [
                (0x1001, true, false),
                (0x1002, true, true),
                // After the load: on, and not yet ready.
                (0x1004, true, false),
                (0x1005, true, true),
                (0x1006, true, true),
            ]
        );
        if counted {
            assert_eq!(works, [1, 2, 3, 4, 5], "one step, one instruction");
        }
        Ok(())
    })
    .expect("the guest ran under KVM");
}

#[test]
fn a_host_that_cannot_step_a_guest_says_so() {
    if Kvm::open().and_then(|kvm| kvm.has_step_exit()).expect("KVM answers") {
        eprintln!("note: a_host_that_cannot_step_a_guest_says_so: this host can. Left out.");
        return;
    }
    let error = on_cpu(cores()[0], || {
        let mut machine = machine_to_step(&HELLO.image())?;
        machine.vcpu.step().map(|_| ())
    })
    .expect_err("this KVM cannot step a guest");
    assert!(matches!(error, Error::NoStepExit), "got: {error}");
    assert!(error.to_string().contains("one instruction at a time"), "got: {error}");
    // A machine that is asked to stop at exact counts is refused in the same words, where
    // the host counts at all.
    if on_cpu(cores()[0], || Ok(Work::best_here().is_some())).expect("a thread") {
        let setup = Setup {
            counter: Counter::best_here().expect("KVM answers"),
            work: Some(Work::CHOSEN),
            stops: Stops::Exact,
            ..Setup::default()
        };
        let error =
            on_cpu(cores()[0], || flat_machine(&HELLO.image(), Mode::Real, setup).map(|_| ()))
                .expect_err("this KVM cannot step a guest");
        assert!(matches!(error, Error::NoStepExit), "got: {error}");
    }
}

// ---- Stops at an exact count -----------------------------------------------------------

fn plan(spin: spins::Spin, stops: u64, gaps: Gaps) -> StopPlan {
    StopPlan {
        spin,
        stops,
        gaps,
        margin: MARGIN,
        how: Stops::Exact,
        counter: Counter::best_here().expect("KVM answers"),
        keep: 5,
    }
}

/// Done-when 2, in small: stops at counts a seed draws land on those counts, in every loop.
/// The guest's own registers say so. `scripts/e2.sh` makes the million.
#[test]
fn a_stop_lands_on_the_count_it_was_asked_for() {
    if !stopping("a_stop_lands_on_the_count_it_was_asked_for") {
        return;
    }
    for spin in spins::ALL {
        let gaps = Gaps::Seeded { seed: Seed(5), mean: 20_000 };
        let report =
            on_cpu(cores()[0], || stops(&plan(*spin, 2_000, gaps))).expect("the experiment ran");
        assert_eq!(report.missed, None, "{}", spin.name);
        assert_eq!(report.stops, 2_000, "{}", spin.name);
        assert_eq!(report.wrong, 0, "{}: {:?}", spin.name, report.first_wrong);
        assert_eq!(report.stats.stops, 2_000);
        assert_eq!(report.stats.largest_step, 1, "{}: one step, one instruction", spin.name);
        // The counter that interrupts counted what the counter of W counted.
        assert_eq!(report.alarm_counted, report.work, "{}", spin.name);
        assert!(report.stats.skid.largest() < MARGIN, "{}", spin.name);
    }
}

/// Stops one instruction apart walk a loop instruction by instruction: every count is a
/// place of its own. The string instruction among them takes its rounds in between.
#[test]
fn stops_one_instruction_apart_walk_the_loop() {
    if !stopping("stops_one_instruction_apart_walk_the_loop") {
        return;
    }
    for spin in spins::ALL {
        let report =
            on_cpu(cores()[0], || stops(&plan(*spin, 300, Gaps::Each(1)))).expect("it ran");
        assert_eq!((report.stops, report.wrong, report.missed), (300, 0, None), "{}", spin.name);
        assert_eq!(report.work, 300);
    }
}

/// The same stops on another core give the same registers: the model is the witness, and
/// it does not know which core it is asked about.
#[test]
fn stops_are_exact_on_every_core_for_guests() {
    if !stopping("stops_are_exact_on_every_core_for_guests") {
        return;
    }
    for cpu in cores() {
        let gaps = Gaps::Seeded { seed: Seed(cpu as u64), mean: 50_000 };
        let report = on_cpu(cpu, || stops(&plan(spins::NOPS, 500, gaps))).expect("it ran");
        assert_eq!((report.stops, report.wrong, report.missed), (500, 0, None), "CPU {cpu}");
    }
}

/// Done-when 7 at its smallest: the planted leak. A stop that is made where the counter's
/// interrupt leaves the guest is short of its count by an amount that differs every time,
/// and the guest's registers show it.
#[test]
fn a_stop_without_the_steps_lands_short_of_its_count() {
    if !stopping("a_stop_without_the_steps_lands_short_of_its_count") {
        return;
    }
    let leaky = StopPlan {
        how: Stops::AtAlarm,
        ..plan(spins::INCS, 200, Gaps::Seeded { seed: Seed(1), mean: 100_000 })
    };
    let report = on_cpu(cores()[0], || stops(&leaky)).expect("the experiment ran");
    assert!(report.wrong > 150, "only {} of 200 stops were wrong", report.wrong);
    assert_eq!(report.stats.steps.largest(), 0, "the leak takes no step");
}

/// A margin smaller than the skid cannot work. The monitor must find that out and say it:
/// a guest that came back past its count is a missed stop, and never a quiet one.
#[test]
fn a_margin_smaller_than_the_skid_is_a_miss_and_never_a_quiet_one() {
    if !stopping("a_margin_smaller_than_the_skid_is_a_miss_and_never_a_quiet_one") {
        return;
    }
    let tight = StopPlan {
        margin: 2,
        ..plan(spins::NOPS, 200, Gaps::Seeded { seed: Seed(1), mean: 100_000 })
    };
    let report = on_cpu(cores()[0], || stops(&tight)).expect("the experiment ran");
    let (target, at) = report.missed.expect("an interrupt that skids past a margin of two");
    assert!(at >= target);
    assert!(report.stops < 200);
    // Every stop that was reported before the miss was a real one.
    assert_eq!(report.wrong, 0);
}

/// The same when the guest gets to an exit of its own before the late interrupt lands. The
/// exit comes at a count past the one asked for, and the monitor must not hand it on as if
/// nothing had happened: what was due at the count would go in after it.
#[test]
fn a_guest_that_exits_past_its_stop_is_a_miss_too() {
    if !stopping("a_guest_that_exits_past_its_stop_is_a_miss_too") {
        return;
    }
    // Twenty instructions that do nothing, a call to the monitor, and round again: the
    // guest exits every 21 instructions, far more often than an interrupt takes to land.
    let mut code = vec![0x90; 20];
    code.extend([0xE6, 0x80, 0xEB, 0xE8]); // out 0x80, al; jmp to the start
    let outcome = on_cpu(cores()[0], || {
        let mut machine = flat_machine(&code, Mode::Real, Setup::best_here()?)?;
        machine.vcpu.set_stop_margin(2);
        let (mut target, mut reached) = (0u64, 0u64);
        for _ in 0..200 {
            target += 5_003;
            loop {
                match machine.vcpu.run(Some(target)) {
                    Ok((work, Exit::WorkReached)) => {
                        assert_eq!(work, target);
                        reached += 1;
                        break;
                    }
                    // The guest's own exits on the way are at counts short of the stop.
                    Ok((work, Exit::PortOut { .. })) => assert!(work < target, "w={work}"),
                    Ok((_, other)) => panic!("the guest left in a way it never should: {other:?}"),
                    Err(Error::Missed { target, at }) => return Ok((reached, Some((target, at)))),
                    Err(error) => return Err(error),
                }
            }
        }
        Ok((reached, None))
    })
    .expect("the guest ran under KVM");
    let (reached, missed) = outcome;
    let (target, at) = missed.expect("with a margin of two, a stop is missed");
    assert!(at >= target, "missed at w={at}, asked for w={target}");
    assert!(reached < 200);
}

// ---- A guest that a timer interrupts ---------------------------------------------------

const HOW: Recording = Recording::every(1_000_000, 100);

/// Runs a flat guest on the devices of a PC, on CPU `cpu`, with `stops` and whatever else
/// this host gives.
fn run_on_pc(cpu: usize, image: &[u8], stops: Stops, how: Recording) -> Result<RunRecord, Error> {
    on_cpu(cpu, || {
        let setup = Setup { stops, ..Setup::best_here()? };
        let mut machine = flat_machine(image, Mode::Real, setup)?;
        let mut clock = machine.clock();
        let mut board = PcBoard::new();
        let record = detvm_core::record(&mut machine.vcpu, &mut board, &mut clock, how, |_| {})?;
        Ok(with_memory(record, &machine.vcpu))
    })
}

/// The lines the tick guest printed: where each tick found the loop, and its count.
fn ticks(record: &RunRecord) -> Vec<(u64, u32)> {
    let text = String::from_utf8(record.console.clone()).expect("the guest prints text");
    text.lines()
        .map(|line| {
            let (rip, count) = line.split_once(' ').expect("two numbers a line");
            (
                u64::from_str_radix(rip, 16).expect("hex"),
                u32::from_str_radix(count, 16).expect("hex"),
            )
        })
        .collect()
}

/// Done-when 1: a guest that spins for ever with interrupts on is interrupted by its
/// timer, at the same count of work in every run and on every core.
#[test]
fn a_spinning_guest_is_interrupted_at_the_same_work_in_every_run() {
    if !stopping("a_spinning_guest_is_interrupted_at_the_same_work_in_every_run") {
        return;
    }
    let cores = cores();
    let first = run_on_pc(cores[0], &TICK.image(), Stops::Exact, HOW).expect("it ran");
    assert_eq!(first.stop, Stop::Halted);

    // Eight ticks, each in the loop, each further along than the one before.
    let seen = ticks(&first);
    assert_eq!(seen.len(), TICK_TICKS);
    assert!(seen.iter().all(|(rip, _)| [TICK_LOOP, TICK_LOOP + 2].contains(rip)), "{seen:?}");
    assert!(seen.windows(2).all(|pair| pair[0].1 < pair[1].1), "{seen:?}");
    let text: String = seen.iter().map(|(rip, count)| tick_line(*rip, *count)).collect();
    assert_eq!(text.as_bytes(), first.console);

    // Each tick went in where the monitor stopped the guest: a stop, then the injection,
    // at one count of work.
    let events = first.trace.events();
    let stops: Vec<usize> =
        (0..events.len()).filter(|&at| events[at].kind == ExitKind::Stopped).collect();
    assert_eq!(stops.len(), TICK_TICKS);
    for &at in &stops {
        assert!(matches!(events[at + 1].kind, ExitKind::Injected { vector: 8 }));
        assert_eq!(events[at + 1].work, events[at].work);
    }
    // The loop is two instructions, so the count of work at a tick says which one the
    // tick found: the trace and the guest's own printout agree.
    for (&at, (rip, _)) in stops.iter().zip(&seen) {
        assert_eq!(events[at].rip, *rip);
    }

    // The same on every other core, to the last bit of memory.
    for &cpu in cores.iter().skip(1).take(3) {
        let again = run_on_pc(cpu, &TICK.image(), Stops::Exact, HOW).expect("it ran");
        assert_eq!(first_difference(&first, &again), None, "CPU {cpu}");
    }
}

/// The same guest with the host making trouble on its core: a counter interrupt every
/// 20,000 cycles throws the guest out of guest mode at moments the host chose, thousands
/// of times. The ticks land where they landed in the quiet run.
#[test]
fn a_busy_host_does_not_move_a_tick() {
    if !stopping("a_busy_host_does_not_move_a_tick") {
        return;
    }
    let cpu = cores()[0];
    let quiet = run_on_pc(cpu, &TICK.image(), Stops::Exact, HOW).expect("it ran");
    let Ok(storm) = Storm::on(cpu, 20_000) else {
        eprintln!(
            "note: a_busy_host_does_not_move_a_tick: this user may not interrupt a whole CPU \
             (kernel.perf_event_paranoid above 0). The test is left out."
        );
        return;
    };
    let stormy = run_on_pc(cpu, &TICK.image(), Stops::Exact, HOW).expect("it ran");
    drop(storm);
    assert_eq!(first_difference(&quiet, &stormy), None);
}

/// The tick guest with forty instructions that do nothing added to its loop. In the
/// two-instruction loop of the guest itself a counter's interrupt arrives the same number
/// of instructions late nearly every time. In a longer loop it does not.
fn tick_with_a_long_loop() -> Vec<u8> {
    let spin = (TICK_LOOP - 0x1000) as usize;
    let mut code = TICK.code[..spin].to_vec();
    // inc ebx; forty nops; jmp back to the inc
    code.extend([0x66, 0x43]);
    code.extend([0x90; 40]);
    code.extend([0xEB, 44u8.wrapping_neg()]);
    // The handler and what it calls follow the loop, as in the guest itself. They find each
    // other by distance, so they can move as one piece. The interrupt has to be pointed at
    // the handler's new place.
    let handler = 0x1000 + code.len() as u16;
    code.extend(&TICK.code[spin + 4..]);
    code[8..10].copy_from_slice(&handler.to_le_bytes());
    code
}

/// The planted leak of done-when 7 on a whole run: with the steps left out, a tick goes in
/// wherever the counter's interrupt left the loop, and runs print different places.
#[test]
fn ticks_without_the_steps_land_somewhere_else_in_every_run() {
    if !stopping("ticks_without_the_steps_land_somewhere_else_in_every_run") {
        return;
    }
    let cores = cores();
    let code = tick_with_a_long_loop();
    // With the steps, the longer loop is as exact as the short one.
    let exact = run_on_pc(cores[0], &code, Stops::Exact, HOW).expect("it ran");
    assert_eq!(exact.stop, Stop::Halted);
    assert_eq!(ticks(&exact).len(), TICK_TICKS);
    let again = run_on_pc(cores[cores.len() - 1], &code, Stops::Exact, HOW).expect("it ran");
    assert_eq!(first_difference(&exact, &again), None);

    let runs: Vec<RunRecord> = (0..6)
        .map(|run| run_on_pc(cores[run % cores.len()], &code, Stops::AtAlarm, HOW).expect("it ran"))
        .collect();
    for run in &runs {
        assert_eq!(run.stop, Stop::Halted);
        assert_eq!(ticks(run).len(), TICK_TICKS);
        assert_ne!(run.console, exact.console, "the leak changed nothing");
    }
    assert!(
        runs.iter().skip(1).any(|run| first_difference(&runs[0], run).is_some()),
        "six leaking runs were the same run"
    );
}

/// A tick that comes due while the guest has its interrupts off waits for the guest to
/// switch them on, and then one instruction more: the one after `sti` is shadowed.
#[test]
fn a_tick_due_with_interrupts_off_goes_in_after_the_instruction_after_sti() {
    if !stopping("a_tick_due_with_interrupts_off_goes_in_after_the_instruction_after_sti") {
        return;
    }
    // The tick guest's set-up, with its interrupt pointed at another handler.
    let mut code = TICK.code[..0x30].to_vec();
    code[8..10].copy_from_slice(&0x103fu16.to_le_bytes());
    #[rustfmt::skip]
    code.extend([
        0x66, 0xB9, 0x80, 0x8D, 0x5B, 0x00, // 1030  mov  ecx, 6000000   longer than a tick
        0x66, 0x49,                         // 1036  dec  ecx
        0x75, 0xFC,                         // 1038  jnz  0x1036
        0xFB,                               // 103a  sti
        0x90,                               // 103b  nop                 shadowed
        0x90,                               // 103c  nop                 the tick goes in before this
        0x90,                               // 103d  nop
        0xF4,                               // 103e  hlt
        // handler:
        0x58,                               // 103f  pop  ax             where the tick found the guest
        0xE6, 0x80,                         // 1040  out  0x80, al
        0xF4,                               // 1042  hlt
    ]);
    let record = run_on_pc(cores()[0], &code, Stops::Exact, HOW).expect("it ran");
    assert_eq!(record.stop, Stop::Halted);

    let events = record.trace.events();
    let at = |kind: &dyn Fn(&ExitKind) -> bool| {
        events.iter().position(|event| kind(&event.kind)).expect("the event is in the trace")
    };
    // The tick came due in the middle of the loop, where the guest could not take it.
    let stop = at(&|kind| *kind == ExitKind::Stopped);
    assert!([0x1036, 0x1038].contains(&events[stop].rip), "{}", events[stop]);
    // The window opens at a count the listing gives. The set-up is 12 instructions of the
    // guest's own (its eight port writes are the host's work), then come the load of the
    // loop's counter, 2 * 6,000,000 instructions of loop, `sti`, and the shadowed `nop`.
    let window = at(&|kind| *kind == ExitKind::InterruptWindow);
    assert_eq!(events[window].rip, 0x103c);
    assert_eq!(events[window].work, 12 + 1 + 2 * 6_000_000 + 2);
    assert!(matches!(events[window + 1].kind, ExitKind::Injected { vector: 8 }));
    // The guest's own word for where it was interrupted.
    let told = at(&|kind| matches!(kind, ExitKind::PortOut { port: 0x80, .. }));
    assert!(
        matches!(&events[told].kind, ExitKind::PortOut { data, .. } if data == &[0x3c]),
        "{}",
        events[told]
    );
}

/// Done-when 1's other half: a guest that spins for ever is ended by a budget of work, at
/// exactly that count, with the registers its listing gives.
#[test]
fn a_budget_of_work_ends_a_spinning_guest_at_the_exact_count() {
    if !stopping("a_budget_of_work_ends_a_spinning_guest_at_the_exact_count") {
        return;
    }
    let how = Recording { max_work: Some(1_000_003), ..HOW };
    let run = |cpu: usize| {
        on_cpu(cpu, || {
            let mut machine =
                flat_machine(&spins::INCS.flat().image(), Mode::Long, Setup::best_here()?)?;
            let start = SpinState::of(&machine.vcpu.regs()?);
            Ok((record_flat(&mut machine, how)?, start))
        })
        .expect("the guest ran under KVM")
    };
    let cores = cores();
    let (first, start) = run(cores[0]);
    assert_eq!(first.stop, Stop::WorkLimit);
    assert_eq!((first.work, first.exits), (1_000_003, 0));
    assert_eq!(SpinState::of(&first.regs), spins::INCS.state_at(1_000_003, &start));
    let (again, _) = run(cores[cores.len() - 1]);
    assert_eq!(first_difference(&first, &again), None);
}

/// Seeded preemption on the tick guest: the seed's points make the timer fire early, so
/// the ticks find the loop at other counts. The same seed gives the same run on another
/// core, and another seed gives another run.
#[test]
fn the_seed_decides_where_a_spinning_guest_is_preempted() {
    if !stopping("the_seed_decides_where_a_spinning_guest_is_preempted") {
        return;
    }
    let cores = cores();
    let with = |seed: u64, cpu: usize| {
        let preempt = Some(Preempt { seed: Seed(seed), mean_gap: 2_000_000 });
        run_on_pc(cpu, &TICK.image(), Stops::Exact, Recording { preempt, ..HOW }).expect("it ran")
    };
    let plain = run_on_pc(cores[0], &TICK.image(), Stops::Exact, HOW).expect("it ran");
    let first = with(1, cores[0]);
    assert_eq!(first.stop, Stop::Halted);
    assert_eq!(ticks(&first).len(), TICK_TICKS);
    assert!(first.trace.counts().get("preempt").is_some_and(|count| *count >= 4));
    // Every tick still finds the loop, sooner than its turn.
    assert_ne!(first.console, plain.console);
    assert!(first.work < plain.work, "preempted: w={}, plain: w={}", first.work, plain.work);

    assert_eq!(first_difference(&first, &with(1, cores[cores.len() - 1])), None);
    let other = with(2, cores[0]);
    assert_ne!(other.console, first.console);
}
