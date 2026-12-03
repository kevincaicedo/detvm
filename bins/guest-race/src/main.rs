//! A program for the inside of a guest: two threads add to one number, and nothing keeps
//! one from undoing the other's work.
//!
//! Each thread reads the number, adds one, and writes it back, a given number of times.
//! Done one after the other, the two would leave twice that count. But a thread can be
//! taken off the CPU between its read and its write. The other thread then adds for a
//! while, and when the first one comes back it writes its old number plus one over all of
//! that. The total says how the two threads were interleaved, which is why this program
//! exists: it prints one number that is different whenever the kernel switched threads at
//! other places.
//!
//! On a real machine that number is different in every run. In a detvm guest it is the
//! same in every run with the same seed, and seeded preemption (`--preempt`) makes it
//! another number for another seed.
//!
//! `guest/initramfs/build.sh` builds it for the guest and puts it in the initramfs as
//! `/race`. The guest's init runs it when the kernel command line has `detvm.race=N`.

#![forbid(unsafe_code)]

use std::hint::black_box;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};

/// The number both threads add to.
static SHARED: AtomicU64 = AtomicU64::new(0);

/// How many rounds each thread makes when the command line names no number.
const DEFAULT_ROUNDS: u64 = 1_000_000;

/// Adds one to the shared number `rounds` times, in three steps each time.
fn add(rounds: u64) {
    for _ in 0..rounds {
        let seen = SHARED.load(Ordering::Relaxed);
        // A little work between the read and the write, so that most of a round lies
        // between the two. Wherever the thread is taken off the CPU, it is likely to be
        // holding a number that is about to go stale.
        let mut next = seen;
        for _ in 0..8 {
            next = black_box(next);
        }
        SHARED.store(next + 1, Ordering::Relaxed);
    }
}

fn main() {
    let rounds =
        std::env::args().nth(1).and_then(|number| number.parse().ok()).unwrap_or(DEFAULT_ROUNDS);
    let other = std::thread::spawn(move || add(rounds));
    add(rounds);
    let joined = other.join().is_ok();
    let total = SHARED.load(Ordering::Relaxed);
    let line = if joined {
        format!("{total} of {}\n", 2 * rounds)
    } else {
        "the second thread failed\n".to_owned()
    };
    // A console that is gone is no reason to panic on the way out.
    let _ = std::io::stdout().write_all(line.as_bytes());
}
