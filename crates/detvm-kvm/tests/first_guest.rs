//! Milestone M0 on a real CPU: the built-in guests run under KVM.
//!
//! These tests need `/dev/kvm`. They fail, loudly, on a Linux machine without it: a test of a
//! hypervisor that passes without running a guest would be worse than a red one.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use detvm_core::clock::NS_PER_EXIT;
use detvm_core::devices::COM1;
use detvm_core::guest::{FlatImage, HELLO, HELLO_TEXT, LOAD_ADDR, MMIO, MMIO_ADDR, MMIO_BYTE, TSC};
use detvm_core::{Difference, ExitKind, RunRecord, Stop, TraceEvent, first_difference};
use detvm_kvm::{Counter, FLAT_RAM_LEN, Work, cores_for_guests, on_cpu, run_flat};

/// Far more exits than any M0 guest causes.
const BUDGET: u64 = 10_000;

fn run(guest: FlatImage) -> RunRecord {
    run_flat(&guest.image(), BUDGET).unwrap_or_else(|error| {
        panic!(
            "could not run the `{}` guest under KVM: {error}\n\
             These tests need /dev/kvm, readable and writable by this user.",
            guest.name
        )
    })
}

#[test]
fn hello_prints_its_text_and_halts() {
    let record = run(HELLO);

    assert_eq!(record.stop, Stop::Halted);
    assert_eq!(record.console, HELLO_TEXT);

    // On a host that counts the guest's work, every exit comes with W, in instructions. The
    // listing says what it must be: five instructions up to the first `out`, and four from
    // one `out` to the next exit. The `out` itself is never in it, because the host finishes
    // that instruction. On a host that cannot count, W reads zero.
    // The question is asked on the core the guest ran on. On a CPU with two kinds of core
    // the answer depends on the core: a small one does not count instructions exactly, and
    // this thread can be on one when the machine is busy.
    let guest_core = cores_for_guests().expect("the cores of this host")[0];
    let counting = on_cpu(guest_core, || Ok(Work::best_here().is_some())).expect("a thread");
    if !counting {
        eprintln!("note: this host cannot count a guest's work. W is checked to read zero.");
    }
    let work_at = |exit: usize| if counting { 5 + 4 * exit as u64 } else { 0 };

    // One exit for every byte, and one for the halt.
    let events = record.trace.events();
    assert_eq!(events.len(), HELLO_TEXT.len() + 1);
    for (exit, (event, &byte)) in events.iter().zip(HELLO_TEXT).enumerate() {
        // The instruction pointer still names the `out` instruction: KVM finishes it on the
        // next run.
        let expected = TraceEvent {
            work: work_at(exit),
            rip: LOAD_ADDR + 0xb,
            kind: ExitKind::PortOut { port: COM1, size: 1, data: vec![byte] },
        };
        assert_eq!(*event, expected);
    }
    // After a halt it names the instruction that follows.
    let after_hlt = LOAD_ADDR + HELLO.code.len() as u64;
    let last = TraceEvent { work: work_at(HELLO_TEXT.len()), rip: after_hlt, kind: ExitKind::Hlt };
    assert_eq!(events.last(), Some(&last));
    assert_eq!(record.work, work_at(HELLO_TEXT.len()));

    assert_eq!(record.regs.rip, after_hlt);
    assert_eq!(record.regs.rdx, u64::from(COM1));
    // `si` walked over the text and the zero byte that ends it.
    assert_eq!(record.regs.rsi, after_hlt + HELLO.data.len() as u64);
    assert_eq!(record.regs.rax & 0xFF, 0);
}

#[test]
fn guest_memory_is_the_image_and_zeroes() {
    let record = run(HELLO);
    let image = HELLO.image();
    let start = usize::try_from(LOAD_ADDR).expect("fits");

    assert_eq!(record.memory.len(), FLAT_RAM_LEN);
    assert_eq!(&record.memory[start..start + image.len()], image.as_slice());
    assert!(record.memory[..start].iter().all(|&byte| byte == 0));
    assert!(record.memory[start + image.len()..].iter().all(|&byte| byte == 0));
}

#[test]
fn twin_runs_of_hello_are_identical() {
    let first = run(HELLO);
    for _ in 0..4 {
        let again = run(HELLO);
        assert_eq!(first_difference(&first, &again), None);
        assert_eq!(first.fingerprint(), again.fingerprint());
    }
}

/// Milestone M0's planted leak, closed by M3. The guest reads its time-stamp counter and
/// prints it. On a host whose KVM has the detvm patch the counter is the monitor's clock, and
/// every run prints the same bytes. On a host with stock KVM the counter is the host's: the
/// leak is still there, and this test shows that the twin check still sees it.
#[test]
fn the_time_stamp_counter_is_the_monitors_clock() {
    let first = run(TSC);
    assert_eq!(first.stop, Stop::Halted);
    assert_eq!(first.console.len(), 4);

    if Counter::best_here().expect("KVM answers") == Counter::Virtual {
        // The read is the guest's first exit, so the clock stands at one step.
        let expected = u32::try_from(NS_PER_EXIT).expect("a small number").to_le_bytes();
        assert_eq!(first.console, expected);
        for _ in 0..8 {
            let again = run(TSC);
            assert_eq!(first_difference(&first, &again), None);
            assert_eq!(first.fingerprint(), again.fingerprint());
        }
        // The read reached the monitor, which is why it could be answered.
        assert_eq!(
            first.trace.events()[0].kind,
            ExitKind::Tsc { rdtscp: false, value: NS_PER_EXIT }
        );
        return;
    }

    eprintln!(
        "note: this host's KVM has no detvm patch. The guest reads the host's counter, and \
         the check that every run prints the same bytes is left out."
    );
    // Two runs print the same four bytes about once in four billion tries. Eight more runs
    // keep even that from failing the test.
    let difference = (0..8)
        .find_map(|_| first_difference(&first, &run(TSC)))
        .expect("nine runs read the same time-stamp counter value");
    assert!(
        matches!(difference, Difference::Trace { index: 0..=3, .. }),
        "the first difference should be one of the four bytes sent, got: {difference}"
    );
}

#[test]
fn a_write_above_memory_comes_to_the_monitor() {
    let record = run(MMIO);

    assert_eq!(record.stop, Stop::UnmappedMmio { addr: MMIO_ADDR, write: true });
    assert_eq!(record.trace.len(), 1);
    assert_eq!(
        record.trace.events()[0].kind,
        ExitKind::MmioWrite { addr: MMIO_ADDR, data: vec![MMIO_BYTE] }
    );
    assert!(record.console.is_empty());
}

#[test]
fn a_guest_that_never_halts_stops_at_its_exit_budget() {
    // out dx, al ; jmp back to it. One exit per trip round the loop, for ever.
    let image = [0xBA, 0xF8, 0x03, 0xB0, b'.', 0xEE, 0xEB, 0xFD];
    let record = run_flat(&image, 50).expect("KVM is needed");

    assert_eq!(record.stop, Stop::ExitLimit);
    assert_eq!(record.console, vec![b'.'; 50]);
    assert_eq!(record.trace.len(), 50);
}

#[test]
fn an_image_too_large_for_real_mode_is_refused() {
    let image = vec![0xF4; 0x1_0000];
    let error = run_flat(&image, BUDGET).expect_err("64 KiB cannot fit above the load address");
    assert!(error.to_string().contains("does not fit"), "{error}");
}
