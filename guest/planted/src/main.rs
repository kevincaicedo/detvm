//! A program with a bug planted in it, for the inside of a guest: the thing a search has
//! to find (milestone M8).
//!
//! Two threads do rounds of work. Most of a round is private: a loop that touches nothing
//! shared. At the end of each round the thread passes through a **section** that only one
//! thread should be in at a time, and nothing guards it. A thread writes its name into a
//! shared word, does a few instructions of work, and looks whether the word still holds
//! its name. On one CPU the two threads can only be in the section at once if the kernel
//! takes the first one off the CPU inside those few instructions and the other one gets
//! as far as its own section before the first comes back. The thread that comes back
//! finds another name, or none, and that is the bug showing.
//!
//! How rare that is follows from two numbers: the length of the private loop (`--spin`)
//! and of the work inside the section (`--window`). With 2,000 and 2 the section is a
//! thousandth of a round.
//!
//! **One stage or two** (`--stages`). With one, the first clash is the failure. With two,
//! the first clash only changes how the program works: it writes a line to the run's
//! journal and from then on both threads use a second section of the same kind. A clash
//! in that one is the failure. So the failure lies behind a state that is itself rare,
//! and a search that goes on from the runs that reached the state has less far to go than
//! one that starts every run from the beginning.
//!
//! **With a guard** (`--guard 1`) every pass through a section is made under a lock. Then
//! no two threads are ever in a section at once, whatever the kernel does: this is the
//! same program without its bug, for showing that a search which finds nothing has
//! nothing to find.
//!
//! The program reports through `/dev/dst`: the line when it falls back, the assertion
//! [`PROPERTY`], held or not, and it ends with exit code 0 or 1. A real machine switches
//! threads wherever its timer happens to fire. A detvm guest is switched at the same
//! instructions in every run with the same seeds, and at other instructions with another
//! preemption seed.

#![forbid(unsafe_code)]

use std::hint::black_box;
use std::process::ExitCode;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use detvm_guest_dst::Dst;

/// The property the program checks, as the monitor's journal names it.
const PROPERTY: &str = "one thread at a time in the section";

/// The line the program writes when the first section has let two threads in, in a run of
/// two stages.
const FELL_BACK: &str = "two threads were in the first section at once: the second section guards the work from here on";

/// Who is in the first section: a thread's name, or 0 for nobody.
static FIRST: AtomicU64 = AtomicU64::new(0);
/// Who is in the second section.
static SECOND: AtomicU64 = AtomicU64::new(0);
/// Whether the program has fallen back to the second section.
static SECOND_IN_USE: AtomicBool = AtomicBool::new(false);
/// The channel to the monitor. Both threads report through it, rarely.
static CHANNEL: Mutex<Option<Dst>> = Mutex::new(None);
/// What a guarded program holds while it is in a section.
static GUARD: Mutex<()> = Mutex::new(());

/// What the program was asked to do.
#[derive(Clone, Copy, Debug)]
struct Asked {
    /// Rounds for each thread.
    rounds: u64,
    /// Turns of the private loop in a round.
    spin: u64,
    /// Turns of the same loop inside a section.
    window: u64,
    /// 1: the first clash is the failure. 2: the first clash leads to the second section.
    stages: u64,
    /// Whether a lock is held through every section.
    guard: bool,
}

impl Asked {
    fn from(arguments: impl Iterator<Item = String>) -> Result<Self, String> {
        let mut asked = Self { rounds: 20_000, spin: 2_000, window: 2, stages: 2, guard: false };
        let mut arguments = arguments.skip(1);
        while let Some(name) = arguments.next() {
            let value = arguments.next().ok_or(format!("{name} needs a number"))?;
            let value: u64 = value.parse().map_err(|_| format!("{name} {value}: not a number"))?;
            match name.as_str() {
                "--rounds" => asked.rounds = value,
                "--spin" => asked.spin = value,
                "--window" => asked.window = value,
                "--stages" if value == 1 || value == 2 => asked.stages = value,
                "--guard" if value <= 1 => asked.guard = value == 1,
                _ => return Err(format!("{name} {value}: not something this program knows")),
            }
        }
        Ok(asked)
    }
}

/// Work that touches nothing shared and that the compiler cannot take out: a few
/// instructions a turn.
fn spin(turns: u64) {
    let mut value = 0u64;
    for turn in 0..turns {
        value = black_box(value ^ turn);
    }
    black_box(value);
}

/// One pass through a section. Answers whether another thread was in it at the same time.
fn clashed(section: &AtomicU64, me: u64, asked: Asked) -> bool {
    // Held to the end of the pass by a guarded program, and by no other.
    let _held =
        asked.guard.then(|| GUARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
    let window = asked.window;
    section.store(me, Ordering::Relaxed);
    // The window: a thread that is taken off the CPU here leaves its name behind, and
    // the other thread writes over it when it comes to its own section.
    spin(window);
    let alone = section.load(Ordering::Relaxed) == me;
    section.store(0, Ordering::Relaxed);
    !alone
}

/// Says something to the monitor. A guest without the channel says it to nobody: the
/// program still runs, and its exit code still tells how it went.
fn report(say: impl FnOnce(&mut Dst) -> std::io::Result<()>) {
    let mut channel = CHANNEL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(dst) = channel.as_mut() {
        let _ = say(dst);
    }
}

/// The property did not hold: says so, and ends the program with exit code 1.
fn fail(me: u64, round: u64) -> ! {
    report(|dst| dst.assert(false, PROPERTY));
    println!("planted: FAILED. Thread {me} found another thread in its section, in round {round}.");
    std::process::exit(1);
}

/// One thread's rounds.
fn rounds(me: u64, asked: Asked) {
    for round in 0..asked.rounds {
        spin(asked.spin);
        if asked.stages == 2 && SECOND_IN_USE.load(Ordering::Relaxed) {
            if clashed(&SECOND, me, asked) {
                fail(me, round);
            }
        } else if clashed(&FIRST, me, asked) {
            if asked.stages == 1 {
                fail(me, round);
            }
            // Only the thread that sets the mark writes the line.
            if !SECOND_IN_USE.swap(true, Ordering::Relaxed) {
                report(|dst| dst.log(FELL_BACK));
                println!("planted: thread {me} fell back to the second section in round {round}.");
            }
        }
    }
}

fn main() -> ExitCode {
    let asked = match Asked::from(std::env::args()) {
        Ok(asked) => asked,
        Err(why) => {
            eprintln!("planted: {why}");
            return ExitCode::from(2);
        }
    };
    *CHANNEL.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Dst::open().ok();

    let other = std::thread::spawn(move || rounds(2, asked));
    rounds(1, asked);
    if other.join().is_err() {
        eprintln!("planted: the second thread failed");
        return ExitCode::from(2);
    }
    report(|dst| dst.assert(true, PROPERTY));
    let second = if SECOND_IN_USE.load(Ordering::Relaxed) {
        ", the last of them in the second section"
    } else {
        ""
    };
    println!(
        "planted: {} rounds by each of two threads{second}, and never two in a section.",
        asked.rounds
    );
    ExitCode::SUCCESS
}
