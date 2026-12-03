//! Milestone M3 on a real CPU: time in the guest comes from the monitor.
//!
//! These tests need `/dev/kvm`. Most of them also need a host whose KVM has the detvm patch,
//! which hands the guest's time-stamp counter to the monitor. On a host with stock KVM those
//! print a note and check the other side instead: that the leak is there, and that detvm
//! refuses to pretend otherwise.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::time::{Duration, Instant};

use detvm_core::clock::NS_PER_EXIT;
use detvm_core::guest::Mode;
use detvm_core::{
    Clock, ExitKind, Recording, RunRecord, Stop, VirtualClock, first_difference, msr,
};
use detvm_kvm::{
    Counter, Error, LeakyClock, Setup, cores_for_guests, flat_machine, on_cpu, record_flat_on,
};

/// Whether this host's KVM hands the counter to the monitor. Says so when it does not.
fn virtual_counter(test: &str) -> bool {
    let here = Counter::best_here().expect("KVM answers") == Counter::Virtual;
    if !here {
        eprintln!(
            "note: this host's KVM has no detvm patch, so `{test}` cannot check the monitor's \
             clock in a guest. It checks what a host without the patch must do instead, or \
             nothing."
        );
    }
    here
}

/// Whether this "host" is QEMU's software emulator, as in the test rig.
///
/// The emulator has one quirk these tests can see. On a real AMD CPU an intercepted `rdtscp`
/// stops the guest with its own exit code. The emulator stops it with the code of `rdtsc`.
/// KVM then finishes the instruction as an `rdtsc`: the counter's value is right, and the
/// CPU's number is not written. The two assertions about that are left out there, and say
/// so. Everything else is checked in the rig as on real hardware.
fn emulated_host() -> bool {
    // A hypervisor names itself in CPUID leaf 0x40000000. The emulator's name is "TCG",
    // four times over.
    let leaf = core::arch::x86_64::__cpuid(0x4000_0000);
    let tcg = u32::from_le_bytes(*b"TCGT");
    let emulated = leaf.ebx == tcg;
    if emulated {
        eprintln!(
            "note: this host is QEMU's emulator, which reports an intercepted rdtscp as an \
             rdtsc. The checks that rdtscp is told apart, and returns the CPU's number, are \
             left out."
        );
    }
    emulated
}

fn cores() -> Vec<usize> {
    cores_for_guests().expect("the kernel says where this thread may run")
}

/// Runs 16-bit `code` on CPU `cpu` with the given counter and clock, keeping every exit.
fn run_on(cpu: usize, code: &[u8], counter: Counter, clock: &mut (impl Clock + Send)) -> RunRecord {
    let how = Recording {
        max_exits: 2_000_000,
        burst: 1_000,
        trace: true,
        checkpoints: true,
        max_work: None,
        preempt: None,
    };
    on_cpu(cpu, || {
        let mut machine = flat_machine(code, Mode::Real, Setup { counter, ..Setup::default() })?;
        record_flat_on(&mut machine, how, clock)
    })
    .expect("the guest ran under KVM")
}

fn kinds(record: &RunRecord) -> Vec<ExitKind> {
    record.trace.events().iter().map(|event| event.kind.clone()).collect()
}

/// `mov ecx, count`, then `body` and `dec ecx` until ecx is zero, then `hlt`. The body must
/// be two bytes long and leave ecx alone.
fn repeat(count: u32, body: [u8; 2]) -> Vec<u8> {
    let mut code = vec![0x66, 0xB9];
    code.extend(count.to_le_bytes());
    code.extend(body);
    // dec ecx; jnz back to the body; hlt
    code.extend([0x66, 0x49, 0x75, 0xFA, 0xF4]);
    code
}

const RDTSC: [u8; 2] = [0x0F, 0x31];
/// `out 0x80, al`: a write to the port a PC keeps for short delays. Nothing listens.
const OUT_80: [u8; 2] = [0xE6, 0x80];

#[test]
fn the_counter_is_the_monitors_clock_whichever_way_the_guest_reads_it() {
    if !virtual_counter("the_counter_is_the_monitors_clock_whichever_way_the_guest_reads_it") {
        return;
    }
    // rdtsc; rdtscp; mov ecx, 0x10; rdmsr; hlt
    let code = [0x0F, 0x31, 0x0F, 0x01, 0xF9, 0x66, 0xB9, 0x10, 0, 0, 0, 0x0F, 0x32, 0xF4];
    let record = run_on(cores()[0], &code, Counter::Virtual, &mut VirtualClock::new());

    assert_eq!(record.stop, Stop::Halted);
    assert_eq!(
        kinds(&record),
        [
            ExitKind::Tsc { rdtscp: false, value: NS_PER_EXIT },
            ExitKind::Tsc { rdtscp: !emulated_host(), value: 2 * NS_PER_EXIT },
            ExitKind::MsrRead { index: msr::TIME_STAMP_COUNTER, value: Some(3 * NS_PER_EXIT) },
            ExitKind::Hlt,
        ]
    );
    // The last read left its value in the guest's registers: the low half in eax, the high
    // half in edx.
    assert_eq!(record.regs.rax, 3 * NS_PER_EXIT);
    assert_eq!(record.regs.rdx, 0);
}

#[test]
fn the_guest_gets_all_64_bits_and_rdtscp_gives_the_cpu_number_too() {
    if !virtual_counter("the_guest_gets_all_64_bits_and_rdtscp_gives_the_cpu_number_too") {
        return;
    }
    // A step far larger than any real one, so that the high half is not zero.
    const STEP: u64 = 0x1234_5678_9abc;

    // rdtsc; hlt
    let record = run_on(
        cores()[0],
        &[0x0F, 0x31, 0xF4],
        Counter::Virtual,
        &mut VirtualClock::on_exits(STEP),
    );
    assert_eq!(record.regs.rax, 0x5678_9abc);
    assert_eq!(record.regs.rdx, 0x1234);

    // The guest sets the number that RDTSCP returns with the counter, a register it owns,
    // and puts rubbish in the registers the instruction must overwrite:
    // mov ecx, 0xc0000103; mov eax, 0x77; xor edx, edx; wrmsr;
    // mov eax, -1; mov edx, -1; mov ecx, -1; rdtscp; hlt
    #[rustfmt::skip]
    let code = [
        0x66, 0xB9, 0x03, 0x01, 0x00, 0xC0,
        0x66, 0xB8, 0x77, 0x00, 0x00, 0x00,
        0x66, 0x31, 0xD2,
        0x0F, 0x30,
        0x66, 0xB8, 0xFF, 0xFF, 0xFF, 0xFF,
        0x66, 0xBA, 0xFF, 0xFF, 0xFF, 0xFF,
        0x66, 0xB9, 0xFF, 0xFF, 0xFF, 0xFF,
        0x0F, 0x01, 0xF9,
        0xF4,
    ];
    let record = run_on(cores()[0], &code, Counter::Virtual, &mut VirtualClock::on_exits(STEP));
    assert_eq!(record.stop, Stop::Halted);
    // The write to the guest's own register never came to the monitor: the read of the
    // counter is the first exit.
    let real = !emulated_host();
    assert_eq!(kinds(&record)[0], ExitKind::Tsc { rdtscp: real, value: STEP });
    assert_eq!(record.regs.rax, 0x5678_9abc);
    assert_eq!(record.regs.rdx, 0x1234);
    if real {
        assert_eq!(record.regs.rcx, 0x77, "RDTSCP returns the number the guest set");
    }
}

#[test]
fn a_guest_that_reads_the_clock_a_thousand_times_runs_the_same_on_every_core() {
    if !virtual_counter("a_guest_that_reads_the_clock_a_thousand_times_runs_the_same_on_every_core")
    {
        return;
    }
    let code = repeat(1_000, RDTSC);
    let cores = cores();
    let first = run_on(cores[0], &code, Counter::Virtual, &mut VirtualClock::new());
    assert_eq!(first.stop, Stop::Halted);
    assert_eq!(first.exits, 1_001);
    // Every read is one step after the one before.
    for (exit, kind) in kinds(&first).iter().take(1_000).enumerate() {
        assert_eq!(*kind, ExitKind::Tsc { rdtscp: false, value: (exit as u64 + 1) * NS_PER_EXIT });
    }
    for &cpu in cores.iter().skip(1).take(3) {
        let again = run_on(cpu, &code, Counter::Virtual, &mut VirtualClock::new());
        assert_eq!(first_difference(&first, &again), None, "on CPU {cpu}");
        assert_eq!(first.fingerprint(), again.fingerprint());
    }
}

/// The planted leak of milestone M3. With the host's time mixed into the clock, two runs of
/// a guest that reads the clock must differ. If they agree, the twin check has gone blind.
#[test]
fn host_time_in_the_clock_makes_twin_runs_differ() {
    if !virtual_counter("host_time_in_the_clock_makes_twin_runs_differ") {
        return;
    }
    let code = repeat(1_000, RDTSC);
    let cpu = cores()[0];
    let first = run_on(cpu, &code, Counter::Virtual, &mut LeakyClock::new());
    let second = run_on(cpu, &code, Counter::Virtual, &mut LeakyClock::new());
    assert_eq!(first.stop, Stop::Halted);
    let difference = first_difference(&first, &second)
        .expect("two runs read the same thousand values from a clock with host time in it");
    eprintln!("with host time in the clock: {difference}");
}

/// The other way to let host time in: leave the counter to the host's CPU, as stock KVM
/// does. On a host with the patch this is a planted leak. On a host without it, it is the
/// only way a guest runs at all, and asking for the monitor's clock is refused.
#[test]
fn the_hosts_counter_makes_twin_runs_differ_and_cannot_be_had_by_accident() {
    let code = repeat(1_000, RDTSC);
    let cpu = cores()[0];
    let first = run_on(cpu, &code, Counter::Host, &mut VirtualClock::new());
    let second = run_on(cpu, &code, Counter::Host, &mut VirtualClock::new());
    assert_eq!(first.stop, Stop::Halted);
    // The reads never reach the monitor: the only exit is the halt. So the traces agree,
    // and the difference is in what the guest was left holding.
    assert_eq!(first.exits, 1);
    assert_ne!(
        (first.regs.rax, first.regs.rdx),
        (second.regs.rax, second.regs.rdx),
        "two runs read the same value from the host's counter"
    );
    assert!(first_difference(&first, &second).is_some());

    if virtual_counter("the_hosts_counter_makes_twin_runs_differ_and_cannot_be_had_by_accident") {
        return;
    }
    let refused = on_cpu(cpu, || {
        flat_machine(&code, Mode::Real, Setup { counter: Counter::Virtual, ..Setup::default() })
            .map(|_| ())
    });
    let error = refused.expect_err("stock KVM cannot give the monitor the counter");
    assert!(matches!(error, Error::NoCounterExit), "got: {error}");
    assert!(error.to_string().contains("the patch is missing"), "got: {error}");
}

#[test]
fn a_guest_that_never_exits_is_given_up_on() {
    // jmp to itself
    let code = [0xEB, 0xFE];
    #[allow(clippy::disallowed_methods)] // Measured to check the guard, and for nothing else.
    let started = Instant::now();
    let result = on_cpu(cores()[0], || {
        let mut machine = flat_machine(&code, Mode::Real, Setup::best_here()?)?;
        let _guard = machine.vcpu.guard_against_stall(Duration::from_secs(1))?;
        let how = Recording {
            max_exits: 10,
            burst: 10,
            trace: false,
            checkpoints: false,
            max_work: None,
            preempt: None,
        };
        record_flat_on(&mut machine, how, &mut VirtualClock::new())
    });
    let waited = started.elapsed();
    match result {
        Err(Error::Stalled { seconds: 1, rip: 0x1000 }) => {}
        other => panic!("expected the guard to stop the guest at its loop, got {other:?}"),
    }
    assert!(waited >= Duration::from_secs(1), "the guard gave up after {waited:?}");
    assert!(waited < Duration::from_secs(20), "the guard took {waited:?}");
}

#[test]
fn the_guard_leaves_a_guest_that_exits_alone() {
    // A guest that takes a while and exits all the time: the guard must not touch it, and
    // the run must be the run it is without a guard.
    let code = repeat(200_000, OUT_80);
    let cpu = cores()[0];
    let how = Recording {
        max_exits: 1_000_000,
        burst: 50_000,
        trace: false,
        checkpoints: true,
        max_work: None,
        preempt: None,
    };
    let run = |guarded: bool| {
        on_cpu(cpu, || {
            let mut machine = flat_machine(&code, Mode::Real, Setup::best_here()?)?;
            let _guard = guarded
                .then(|| machine.vcpu.guard_against_stall(Duration::from_secs(1)))
                .transpose()?;
            record_flat_on(&mut machine, how, &mut VirtualClock::new())
        })
        .expect("the guest ran under KVM")
    };
    let (with, without) = (run(true), run(false));
    assert_eq!(with.stop, Stop::Halted);
    assert_eq!(with.exits, 200_001);
    assert_eq!(first_difference(&with, &without), None);
}

/// Experiment E4: what does it cost to answer a read of the counter in the monitor?
///
/// Nothing is asserted about the numbers. They are printed, and the write-up records what
/// the reference machine gave. Run with `--nocapture` to see them.
#[test]
fn e4_what_a_read_of_the_counter_costs() {
    const READS: u32 = 200_000;
    let cpu = cores()[0];
    let how = Recording {
        max_exits: u64::MAX,
        burst: u64::MAX,
        trace: false,
        checkpoints: false,
        max_work: None,
        preempt: None,
    };
    let time = |code: &[u8], counter: Counter| {
        on_cpu(cpu, || {
            let mut machine =
                flat_machine(code, Mode::Real, Setup { counter, ..Setup::default() })?;
            #[allow(clippy::disallowed_methods)] // A measurement, printed and never used.
            let started = Instant::now();
            let record = record_flat_on(&mut machine, how, &mut VirtualClock::new())?;
            Ok((started.elapsed(), record.exits))
        })
        .expect("the guest ran under KVM")
    };
    let per = |(took, _): (Duration, u64)| took.as_nanos() as f64 / f64::from(READS);

    let port = time(&repeat(READS, OUT_80), Counter::Host);
    assert_eq!(port.1, u64::from(READS) + 1);
    eprintln!("E4: a port write that exits to the monitor: {:.0} ns each", per(port));

    let host = time(&repeat(READS, RDTSC), Counter::Host);
    assert_eq!(host.1, 1, "on the host's counter the reads do not exit");
    eprintln!("E4: a read of the host's counter, no exit:   {:.1} ns each", per(host));

    if virtual_counter("e4_what_a_read_of_the_counter_costs") {
        let ours = time(&repeat(READS, RDTSC), Counter::Virtual);
        assert_eq!(ours.1, u64::from(READS) + 1);
        eprintln!("E4: a read of the monitor's clock, one exit: {:.0} ns each", per(ours));
    }
}
