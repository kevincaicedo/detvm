//! Milestone M2 on a real CPU: every guest gets the same, fixed CPU.
//!
//! Small guests ask the CPU what it is, reach for hardware randomness and for registers that
//! tell the truth about the host, and print what happened. The tests compare that with what
//! the monitor meant to show. Then each leak the fixed CPU closes is opened again on purpose,
//! and the twin-run check has to notice.
//!
//! These tests need `/dev/kvm`, and fail without it.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use detvm_boot::cpuid::{self, CpuidEntry, Leak};
use detvm_core::clock::NS_PER_EXIT;
use detvm_core::guest::{
    self, CPUID, FlatImage, MSR, MSR_RDPMC_FAULTS, MSR_READS, MSR_WRITES, Mode, RAND, RAND_FAULTS,
};
use detvm_core::{Difference, ExitKind, Recording, RunRecord, Stop, first_difference, msr};
use detvm_kvm::{
    Counter, HostReport, Kvm, Pmu, Setup, cores_for_guests, flat_machine, on_cpu, record_flat,
};

/// Far more exits than any of these guests causes.
const BUDGET: u64 = 100_000;

/// How many exits pass between two state hashes.
const BURST: u64 = 100;

/// Runs `image` on CPU `cpu`. Returns the record, what the monitor learned about the host,
/// and the `CPUID` table KVM offers there.
fn run_image(
    cpu: usize,
    image: Vec<u8>,
    mode: Mode,
    leak: Option<Leak>,
) -> (RunRecord, HostReport, Vec<CpuidEntry>) {
    on_cpu(cpu, || {
        let offered = Kvm::open()?.supported_cpuid()?;
        // These tests are about what the CPU is, not about how far the guest got: nothing
        // is counted, and the clock is the one that only exits move.
        let setup = Setup { leak, counter: Counter::best_here()?, ..Setup::default() };
        let mut machine = flat_machine(&image, mode, setup)?;
        let how = Recording {
            max_exits: BUDGET,
            burst: BURST,
            trace: true,
            checkpoints: true,
            max_work: None,
            preempt: None,
        };
        let record = record_flat(&mut machine, how)?;
        Ok((record, machine.host, offered))
    })
    .unwrap_or_else(|error| {
        panic!(
            "could not run a guest under KVM on CPU {cpu}: {error}\n\
             These tests need /dev/kvm, readable and writable by this user."
        )
    })
}

fn run_on(cpu: usize, guest: FlatImage, leak: Option<Leak>) -> (RunRecord, HostReport) {
    let (record, host, _) = run_image(cpu, guest.image(), guest.mode, leak);
    (record, host)
}

/// The cores to run on: one CPU per core, fast cores only where there are two kinds.
fn cores() -> Vec<usize> {
    cores_for_guests().expect("the kernel says where this thread may run")
}

fn text(record: &RunRecord) -> String {
    String::from_utf8(record.console.clone()).expect("the guests print plain text")
}

#[test]
fn the_guest_reads_the_table_the_monitor_chose() {
    let (record, host, offered) = run_image(cores()[0], CPUID.image(), CPUID.mode, None);
    assert_eq!(record.stop, Stop::Halted);

    // What the monitor handed to KVM: the fixed table, less what this host cannot run.
    let (table, shortfalls) = cpuid::for_guest(&offered, None, host.counter == Counter::Virtual);
    assert_eq!(shortfalls, host.shortfalls);

    // The guest executed CPUID for every leaf. It must have read that table, by the rules
    // of an Intel CPU, and nothing else: KVM changed no answer on the way.
    let expected = guest::cpuid_dump(|function, index| cpuid::answer(&table, function, index));
    assert_eq!(text(&record), expected);

    if host.shortfalls.is_empty() {
        assert_eq!(table, cpuid::fixed());
        eprintln!("this host runs the fixed CPU in full");
    } else {
        let names: Vec<&str> = host.shortfalls.iter().map(|s| s.feature.name).collect();
        eprintln!("this host is not the reference CPU: it lacks {}", names.join(", "));
    }
}

#[test]
fn the_reference_cpu_lacks_nothing() {
    let (_, host, offered) = run_image(cores()[0], CPUID.image(), CPUID.mode, None);
    let signature = cpuid::answer(&offered, 1, 0)[0];
    if host.intel && signature == cpuid::SIGNATURE {
        assert_eq!(host.shortfalls, Vec::new(), "the reference CPU must run the fixed CPU in full");
    } else {
        eprintln!("not the reference CPU (signature {signature:#x}): nothing to check here");
    }
}

#[test]
fn the_cpu_is_the_same_on_every_core() {
    let cores = cores();
    let (first, _) = run_on(cores[0], CPUID, None);
    assert!(!first.checkpoints.is_empty(), "the run is long enough for state hashes");

    // Up to four cores. On a machine with one, the same core again.
    let others: Vec<usize> = cores.iter().copied().cycle().skip(1).take(3).collect();
    for cpu in others {
        let (again, _) = run_on(cpu, CPUID, None);
        assert_eq!(first_difference(&first, &again), None, "CPU {} against CPU {cpu}", cores[0]);
        assert_eq!(first.fingerprint(), again.fingerprint());
    }
    if cores.len() == 1 {
        eprintln!("only one core on offer: the runs were all on CPU {}", cores[0]);
    }
}

#[test]
fn hardware_randomness_is_out_of_reach() {
    let cores = cores();
    let (record, host) = run_on(cores[0], RAND, None);
    assert_eq!(record.stop, Stop::Halted);

    if host.intel {
        // The fixed table has neither instruction, and an Intel host turns that into a fault.
        assert_eq!(record.console, RAND_FAULTS);
        eprintln!("RDRAND and RDSEED: both fault");

        // With nothing random left, a second run on another core is the same run.
        let (again, _) = run_on(cores[cores.len() - 1], RAND, None);
        assert_eq!(first_difference(&record, &again), None);
    } else {
        // AMD's virtualization cannot intercept the two instructions. Hiding them in CPUID
        // is all a monitor can do there, and a guest that executes them anyway succeeds.
        // That is why AMD hosts are outside what detvm promises.
        assert!(text(&record).starts_with("rdrand: "), "{}", text(&record));
        eprintln!(
            "RDRAND and RDSEED: this host is not an Intel one and cannot make them fault. The \
             guest printed:\n{}",
            text(&record)
        );
    }
}

/// The value a register the guest owns has after reset, on a CPU that has just been created.
fn after_reset(index: u32) -> u64 {
    match index {
        // IA32_PAT: the caching types every x86 CPU starts with.
        0x277 => 0x0007_0406_0007_0406,
        _ => 0,
    }
}

#[test]
fn every_register_gives_its_fixed_answer_or_a_fault() {
    let (record, host) = run_on(cores()[0], MSR, None);
    assert_eq!(record.stop, Stop::Halted);

    let owned = |index: u32| msr::IN_KERNEL.iter().any(|register| register.index == index);

    // One register's answer moves: the time-stamp counter reads the clock. This guest takes
    // no interrupt, so the trace holds its exits and nothing else, and the clock at an exit
    // is one step for every exit so far.
    let clock_at_read_of = |index: u32| {
        let exit = record
            .trace
            .events()
            .iter()
            .position(|event| matches!(event.kind, ExitKind::MsrRead { index: read, .. } if read == index))
            .expect("the read reached the monitor");
        (exit as u64 + 1) * NS_PER_EXIT
    };
    let read = |index: u32| {
        let tsc = if index == msr::TIME_STAMP_COUNTER { clock_at_read_of(index) } else { 0 };
        msr::read(index, tsc)
    };

    // What the guest should have printed, register by register.
    let mut expected = String::new();
    for &index in MSR_READS {
        let value = if owned(index) { Some(after_reset(index)) } else { read(index) };
        expected.push_str(&guest::msr_read_line(index, value));
    }
    for &index in MSR_WRITES {
        expected.push_str(&guest::msr_write_line(index, msr::write(index)));
    }
    expected.push_str(MSR_RDPMC_FAULTS);
    assert_eq!(text(&record), expected);

    // Which accesses reached the monitor: every one to a register the guest does not own,
    // in order, and none to a register it owns. Those never leave the host's CPU.
    let reached: Vec<ExitKind> = record
        .trace
        .events()
        .iter()
        .map(|event| event.kind.clone())
        .filter(|kind| matches!(kind, ExitKind::MsrRead { .. } | ExitKind::MsrWrite { .. }))
        .collect();
    let mut wanted: Vec<ExitKind> = MSR_READS
        .iter()
        .filter(|index| !owned(**index))
        .map(|&index| ExitKind::MsrRead { index, value: read(index) })
        .collect();
    wanted.extend(MSR_WRITES.iter().map(|&index| ExitKind::MsrWrite {
        index,
        value: 0,
        accepted: msr::write(index),
    }));
    assert_eq!(reached, wanted);

    // The test names which is which.
    for &index in MSR_READS {
        let outcome = match (owned(index), read(index)) {
            (true, _) => "the guest's own".to_owned(),
            (false, Some(_)) if index == msr::TIME_STAMP_COUNTER => {
                "reads the monitor's clock".to_owned()
            }
            (false, Some(value)) => format!("fixed at {value:#x}"),
            (false, None) => "faults".to_owned(),
        };
        eprintln!("register {index:#010x}: {outcome}");
    }
    match host.pmu {
        Pmu::AbsentOnHost => eprintln!("performance counters: this host offers guests none"),
        Pmu::SwitchedOff => eprintln!("performance counters: switched off for this VM"),
    }
}

/// The planted leak for `RDRAND`: with the instruction back in the table, the guest gets
/// hardware randomness, and two runs must differ.
#[test]
fn putting_rdrand_back_makes_twin_runs_differ() {
    let cores = cores();
    let (first, _, offered) = run_image(cores[0], RAND.image(), RAND.mode, Some(Leak::Rdrand));
    if cpuid::answer(&offered, 1, 0)[2] >> 30 & 1 == 0 {
        eprintln!("this host's CPU has no RDRAND: the leak cannot be planted here");
        return;
    }
    let (second, _) = run_on(cores[cores.len() - 1], RAND, Some(Leak::Rdrand));

    for record in [&first, &second] {
        assert_eq!(record.stop, Stop::Halted);
        let line = text(record);
        assert!(line.starts_with("rdrand: ") && !line.starts_with("rdrand: fault"), "{line}");
    }
    let difference = first_difference(&first, &second).expect("random numbers differ");
    assert!(matches!(difference, Difference::Trace { .. }), "{difference}");
    assert_ne!(first.fingerprint(), second.fingerprint());
}

/// The planted leak for `CPUID`: with the host's table passed through, the guest can tell
/// which core it is on, and runs on two cores must differ.
#[test]
fn passing_the_hosts_cpuid_through_shows_the_core() {
    let cores = cores();
    let (fixed, _) = run_on(cores[0], CPUID, None);
    let (first, _) = run_on(cores[0], CPUID, Some(Leak::HostCpuid));
    assert_ne!(first.console, fixed.console, "the leak must change what the guest reads");

    let Some(&other) = cores.get(1) else {
        eprintln!("only one core on offer: the leak cannot be shown between two cores here");
        return;
    };
    let (second, _) = run_on(other, CPUID, Some(Leak::HostCpuid));
    let difference = first_difference(&first, &second).expect("each core names itself");
    eprintln!("CPU {} against CPU {other}: {difference}", cores[0]);

    // The same two cores, with the fixed table: the same run.
    let (fixed_again, _) = run_on(other, CPUID, None);
    assert_eq!(first_difference(&fixed, &fixed_again), None);
}

/// Runs two tiny 16-bit programs that differ in one instruction, and returns the names of
/// the pieces of state that differ at the end.
fn pieces_changed_by(without: &[u8], with: &[u8]) -> Vec<&'static str> {
    assert_eq!(without.len(), with.len(), "the two programs must end at the same address");
    let cpu = cores()[0];
    let (a, ..) = run_image(cpu, without.to_vec(), Mode::Real, None);
    let (b, ..) = run_image(cpu, with.to_vec(), Mode::Real, None);
    assert_eq!((&a.stop, &b.stop), (&Stop::Halted, &Stop::Halted));
    a.end.differing_parts(&b.end)
}

/// The state hash has to see every kind of register. For each kind, one instruction changes
/// a register of that kind and nothing else, and the hash of exactly that piece must change.
/// Memory always differs too, because the two programs are different bytes.
#[test]
fn the_state_hash_sees_every_kind_of_register() {
    const NOP: u8 = 0x90;
    const HLT: u8 = 0xF4;
    // mov eax, 0x1234
    const LOAD_EAX: [u8; 6] = [0x66, 0xB8, 0x34, 0x12, 0x00, 0x00];

    // fld1: push 1.0 on the x87 stack.
    assert_eq!(
        pieces_changed_by(&[NOP, NOP, HLT], &[0xD9, 0xE8, HLT]),
        ["floating-point and vector registers", "memory"]
    );

    // mov dr0, eax: a breakpoint address.
    let with = [&LOAD_EAX[..], &[0x0F, 0x23, 0xC0, HLT]].concat();
    let without = [&LOAD_EAX[..], &[NOP, NOP, NOP, HLT]].concat();
    assert_eq!(pieces_changed_by(&without, &with), ["debug registers", "memory"]);

    // mov cr2, eax: the register that holds the address of the last page fault.
    let with = [&LOAD_EAX[..], &[0x0F, 0x22, 0xD0, HLT]].concat();
    assert_eq!(pieces_changed_by(&without, &with), ["segment and control registers", "memory"]);

    // mov ecx, 0xc0000103; xor edx, edx; wrmsr: the register RDTSCP returns, set to 0x1234.
    let set_up = [&LOAD_EAX[..], &[0x66, 0xB9, 0x03, 0x01, 0x00, 0xC0, 0x66, 0x31, 0xD2]].concat();
    let with = [&set_up[..], &[0x0F, 0x30, HLT]].concat();
    let without = [&set_up[..], &[NOP, NOP, HLT]].concat();
    assert_eq!(pieces_changed_by(&without, &with), ["model-specific registers", "memory"]);

    // inc ebx: a general register.
    assert_eq!(
        pieces_changed_by(&[NOP, NOP, HLT], &[0x66, 0x43, HLT]),
        ["general registers", "memory"]
    );
}

#[test]
fn a_checkpoint_holds_every_piece_of_the_machine() {
    let (record, _) = run_on(cores()[0], MSR, None);
    // The guest causes a little over 500 exits: one hash every 100, and one at the end.
    assert_eq!(record.checkpoints.len() as u64, (record.exits - 1) / BURST);
    let names = |parts: &[detvm_core::twin::PartHash]| -> Vec<&'static str> {
        parts.iter().map(|part| part.name).collect()
    };
    let along_the_way = [
        "general registers",
        "segment and control registers",
        "debug registers",
        "floating-point and vector registers",
        "model-specific registers",
        "pending events",
        // Since milestone M7 memory is in every state hash, and not only in the last: its
        // hash is kept up to date page by page.
        "memory",
        "virtual clock",
        "serial port",
    ];
    for checkpoint in &record.checkpoints {
        assert_eq!(names(&checkpoint.parts), along_the_way);
    }
    assert_eq!(names(&record.end.parts), along_the_way);

    // The CPU moved on between two checkpoints, and no interrupt was pending at either.
    // Memory moved too: the guest calls its routines, and a call writes to the stack.
    let (first, second) = (&record.checkpoints[0], &record.checkpoints[1]);
    assert_eq!(
        first.differing_parts(second),
        ["general registers", "memory", "virtual clock", "serial port"]
    );
}

/// Runs a few bytes of 16-bit code up to their first exit, which must be a read of a
/// model-specific register, answers it with a fault or with a value, and says whether the
/// CPU then counts as ready for an interrupt.
fn ready_after_a_register_read(code: &[u8], fault: bool) -> bool {
    use detvm_core::{Exit, Vcpu};

    let code = code.to_vec();
    on_cpu(cores()[0], move || {
        let mut machine = flat_machine(&code, Mode::Real, Setup::best_here()?)?;
        match machine.vcpu.run(None)? {
            (_, Exit::MsrRead { mut reply, .. }) if fault => reply.fault(),
            (_, Exit::MsrRead { mut reply, .. }) => reply.value(0),
            other => panic!("expected a read of a register, got {other:?}"),
        }
        assert!(machine.vcpu.interrupts_enabled(), "the guest turned interrupts on");
        Ok(machine.vcpu.ready_for_interrupt())
    })
    .expect("the guest ran under KVM")
}

/// An interrupt must not be handed to the CPU in the same step as a fault.
///
/// When the monitor answers a register access with a fault, the next `KVM_RUN` turns the
/// answer into an exception. KVM injects the exception, and an interrupt queued at the same
/// time is dropped at the next exit, with no error anywhere. The guest never runs the
/// handler, never tells the interrupt controller it is done, and gets no tick again. This
/// was found in M2 as a Linux guest that hung at the start of its first program, once in
/// some hundreds of boots on the box and at the second twin run in the QEMU rig.
///
/// KVM's own "ready" flag cannot know about the fault: it is from the exit, and the fault
/// is our answer. So the CPU object has to say "not ready".
#[test]
fn a_cpu_with_a_fault_to_deliver_is_not_ready_for_an_interrupt() {
    // sti; nop; mov ecx, <register>; rdmsr; hlt. The nop lets the one instruction pass for
    // which `sti` still holds interrupts off.
    let read = |register: u32| -> Vec<u8> {
        let mut code = vec![0xFB, 0x90, 0x66, 0xB9];
        code.extend(register.to_le_bytes());
        code.extend([0x0F, 0x32, 0xF4]);
        code
    };

    // A register the monitor answers, here a counter of real CPU cycles, which has no rule.
    // Answered with a fault: not ready.
    assert!(!ready_after_a_register_read(&read(0xe7), true));
    // The same exit, answered with a value: ready. So it is the fault that makes the
    // difference, and not the kind of exit.
    assert!(ready_after_a_register_read(&read(0xe7), false));
}
