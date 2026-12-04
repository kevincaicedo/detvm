//! Milestone M6, experiment E5: which pages of a guest's memory were written to.
//!
//! These tests need `/dev/kvm`. They need neither the detvm patch nor a hardware counter:
//! the list of written pages is stock KVM's, and the guest here reads no clock.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use detvm_core::guest::{COUNT, COUNT_BUFFER, CountWork};
use detvm_core::{Recording, Stop};
use detvm_kvm::{Counter, Setup, flat_machine, record_flat};

const HOW: Recording = Recording {
    max_exits: 1_000,
    burst: 100,
    trace: false,
    checkpoints: false,
    max_work: None,
    preempt: None,
};

/// A machine for the `count` guest, which needs nothing of the host beyond KVM.
fn setup() -> Setup {
    Setup { counter: Counter::best_here().expect("KVM answers"), ..Setup::default() }
}

#[test]
fn the_pages_a_guest_writes_to_are_listed_and_the_list_starts_over() {
    let work = CountWork::DEFAULT;
    let mut machine = flat_machine(&COUNT.image(), COUNT.mode, setup()).expect("a machine");
    let log = machine.vcpu.vm().memory();
    // What loading the guest wrote is on the list too. It is counted here, and not below.
    let loaded = log.count().expect("the list");
    assert!(loaded.by_monitor > 0 && loaded.by_guest == 0, "{loaded:?}");

    let record = record_flat(&mut machine, HOW).expect("the guest ran under KVM");
    assert_eq!(record.stop, Stop::Halted);

    // What the guest's listing says it writes: a buffer, a copy of it, and one byte on
    // each of some pages. Beyond that the CPU itself writes to the guest's page tables,
    // to note which pages were used, and those few pages count as the guest's too.
    let listed = 2 * work.length / 4096 + work.pages;
    let pages = log.count().expect("the list");
    assert!(
        (listed..=listed + 16).contains(&pages.by_guest),
        "the guest wrote to {} pages, and its listing says {listed}",
        pages.by_guest
    );
    assert_eq!(pages.by_monitor, 0, "the monitor wrote nothing while the guest ran");
    assert_eq!(pages.either, pages.by_guest);

    // The list was taken, so it is empty until something writes again.
    let again = log.count().expect("the list");
    assert_eq!((again.by_guest, again.by_monitor, again.either), (0, 0, 0));
}

#[test]
fn what_the_monitor_writes_is_on_a_list_of_its_own() {
    let machine = flat_machine(&COUNT.image(), COUNT.mode, setup()).expect("a machine");
    let vm = machine.vcpu.vm();
    // The list is kept from the moment the VM is made, so loading the guest's image is on
    // it. Taken once, it starts over.
    let log = vm.memory();
    let loaded = log.count().expect("the list");
    assert!(loaded.by_monitor > 0);
    assert_eq!(loaded.by_guest, 0);
    let none = log.count().expect("the list");
    assert_eq!((none.by_guest, none.by_monitor), (0, 0));

    // A device's answer: bytes the monitor puts into the guest's memory. One write inside
    // a page, and one that crosses from a page into the next.
    vm.ram().write(COUNT_BUFFER + 100, &[1; 8]).expect("in memory");
    vm.ram().write(COUNT_BUFFER + 3 * 4096 - 4, &[2; 8]).expect("in memory");
    let pages = log.count().expect("the list");
    // KVM saw none of it: the guest did not run. The monitor's own list has all three.
    assert_eq!(pages.by_guest, 0);
    assert_eq!(pages.by_monitor, 3);
    assert_eq!(pages.either, 3);
    assert_eq!(log.count().expect("the list").by_monitor, 0);
}
