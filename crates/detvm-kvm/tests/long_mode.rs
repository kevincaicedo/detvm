//! The CPU set-up of a Linux boot, with no kernel involved: a flat guest that starts in
//! 64-bit mode. These tests need `/dev/kvm`.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use detvm_core::devices::COM1;
use detvm_core::guest::{HELLO64, HELLO64_MARK, HELLO64_TEXT, LOAD_ADDR_64};
use detvm_core::{ExitKind, RunRecord, Stop, first_difference};
use detvm_kvm::{FLAT64_RAM_LEN, run_flat64};

const BUDGET: u64 = 10_000;

fn run_hello64() -> RunRecord {
    run_flat64(&HELLO64.image(), BUDGET).unwrap_or_else(|error| {
        panic!(
            "could not run the `hello64` guest under KVM: {error}\n\
             These tests need /dev/kvm, readable and writable by this user."
        )
    })
}

#[test]
fn hello64_prints_its_text_from_64_bit_code() {
    let record = run_hello64();

    assert_eq!(record.stop, Stop::Halted);
    assert_eq!(record.console, HELLO64_TEXT);

    // The same shape as the 16-bit guest: one exit per byte, then the halt.
    let events = record.trace.events();
    assert_eq!(events.len(), HELLO64_TEXT.len() + 1);
    for (event, &byte) in events.iter().zip(HELLO64_TEXT) {
        assert_eq!(event.rip, LOAD_ADDR_64 + 0x1a);
        assert_eq!(event.kind, ExitKind::PortOut { port: COM1, size: 1, data: vec![byte] });
    }
    let end_of_code = LOAD_ADDR_64 + HELLO64.code.len() as u64;
    assert_eq!(events.last().map(|event| event.rip), Some(end_of_code));
}

#[test]
fn the_cpu_really_was_in_long_mode() {
    let record = run_hello64();
    // A register that exists only in 64-bit mode holds a value that needs all 64 bits.
    assert_eq!(record.regs.r15, HELLO64_MARK);
    // `rsi` walked over the text, which the guest found relative to its own position.
    let end_of_code = LOAD_ADDR_64 + HELLO64.code.len() as u64;
    assert_eq!(record.regs.rsi, end_of_code + HELLO64.data.len() as u64);
    assert_eq!(record.memory.len(), FLAT64_RAM_LEN);
}

#[test]
fn twin_runs_of_hello64_are_identical() {
    let first = run_hello64();
    for _ in 0..4 {
        let again = run_hello64();
        assert_eq!(first_difference(&first, &again), None);
        assert_eq!(first.fingerprint(), again.fingerprint());
    }
}
