//! Experiment E1: is the count of guest work exact on this CPU?
//!
//! The guest of `guests/count.s` does the same work round after round and calls the monitor
//! after each. The work of one round is known from the guest's listing, to the instruction.
//! This module runs the guest with a counter of each kind open, reads both after every
//! round, and notes every round whose count is not the known one.
//!
//! A hardware counter is exact for this purpose when the host cannot change what it reads.
//! So the experiment can also make the host busy on the guest's own CPU, in three ways:
//!
//! - **A storm** of counter interrupts on that CPU. Each one throws the guest out of guest
//!   mode at a moment the host chose, in the middle of whatever the guest was doing.
//! - **A neighbour**: a second thread on the same CPU that wakes up many times a second, so
//!   that the host's scheduler takes the CPU away from the guest and gives it back.
//! - **Forgotten pages**: every so many rounds the guest's memory is handed back to the
//!   host, so that the guest's next write to each page ends in the host and is done again.
//!
//! And it reads what KVM itself counted, so that a wrong round can be set against what the
//! host did during it.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use detvm_core::guest::{COUNT_BUFFER, COUNT_PORT, CountWork, Mode};
use detvm_core::{Exit, Vcpu, WorkUnit};
use detvm_progress::{GuestCounter, HostCpu, Meter, Scope, Storm};

use crate::linux::{Error, pin_to_cpu};
use crate::machines::{Counter, Setup, flat_machine_with_ram};
use crate::stats::HostExits;

/// What one run of the experiment does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CountPlan {
    /// The work of one round. Its `rounds` is ignored: the guest goes on for as long as the
    /// experiment runs it.
    pub work: CountWork,
    /// How many rounds to run.
    pub rounds: u64,
    /// Where the counters count: in the guest only, or with the planted leak.
    pub scope: Scope,
    /// Where the guest's time-stamp counter comes from. The guest never reads it, so this
    /// only decides whether a host without the patch can run the experiment.
    pub counter: Counter,
    /// A counter interrupt on the guest's CPU every this many CPU cycles. Zero: none.
    pub storm_cycles: u64,
    /// A second thread on the guest's CPU that wakes up this many times a second. Zero:
    /// none.
    pub neighbour_hz: u64,
    /// Hand the guest's buffers and pages back to the host every this many rounds. Zero:
    /// never.
    pub forget_every: u64,
    /// How many wrong rounds to keep in full.
    pub keep: usize,
}

/// What one counter came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tally {
    /// What was counted.
    pub unit: WorkUnit,
    /// The counter, in words.
    pub counter: String,
    /// What a round should come to, by the guest's listing.
    pub per_round: u64,
    /// Everything counted, over all rounds.
    pub total: u64,
    /// How many rounds came to something else.
    pub wrong: u64,
    /// By how much they were off, and how often each amount.
    pub offsets: BTreeMap<i64, u64>,
    /// How many of the wrong rounds were over by exactly the number of times the guest left
    /// guest mode in the round, its own call included. A counter that counts something at
    /// every entry into guest mode looks like this.
    pub over_by_exits: u64,
}

/// One round whose count was not what the listing says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WrongRound {
    /// Which round, counting from zero.
    pub round: u64,
    /// Which counter.
    pub unit: WorkUnit,
    /// What it should have counted.
    pub expected: u64,
    /// What it counted.
    pub counted: u64,
    /// What the host did to the guest during the round.
    pub host: HostExits,
}

/// What one run of the experiment found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CountReport {
    /// The CPU the guest ran on.
    pub cpu: HostCpu,
    /// How many rounds ran.
    pub rounds: u64,
    /// One tally per counter: instructions, then branches.
    pub tallies: Vec<Tally>,
    /// The first wrong rounds, in full.
    pub wrong: Vec<WrongRound>,
    /// What the host did to the guest over the whole run.
    pub host: HostExits,
    /// How many rounds the host took the guest out of guest mode at least once, beyond the
    /// one exit the guest asks for.
    pub disturbed_rounds: u64,
    /// The most often the host did that in one round.
    pub most_in_one_round: u64,
    /// How many system-management interrupts the CPU took during the run, or `None` when
    /// this host does not say.
    pub smis: Option<u64>,
    /// How long the CPU was in guest mode, in cycles of its steady clock, or `None` when
    /// this host does not say.
    pub guest_ref_cycles: Option<u64>,
}

/// A thread that shares a CPU with the guest and keeps waking up.
struct Neighbour {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Neighbour {
    fn start(cpu: usize, hz: u64) -> Result<Self, Error> {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let pause = Duration::from_nanos(1_000_000_000 / hz.max(1));
        let thread = std::thread::Builder::new()
            .name("detvm neighbour".to_owned())
            .spawn(move || {
                if pin_to_cpu(cpu).is_err() {
                    return;
                }
                let mut sum = 0u64;
                while !stopped.load(Ordering::Relaxed) {
                    // Each sleep ends with a timer interrupt on this CPU, and the scheduler
                    // then runs this thread in the guest's place.
                    std::thread::sleep(pause);
                    // A little work, so that the guest's thread really is put aside.
                    for step in 0..20_000u64 {
                        sum = std::hint::black_box(sum.wrapping_add(step));
                    }
                }
            })
            .map_err(|source| Error::Os { call: "start a thread", source })?;
        Ok(Self { stop, thread: Some(thread) })
    }
}

impl Drop for Neighbour {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Runs the experiment on the calling thread, which must be pinned to the CPU the guest
/// should run on.
///
/// # Errors
///
/// Fails when the host has no counters, or when KVM fails.
pub fn count(plan: &CountPlan) -> Result<CountReport, Error> {
    let cpu = HostCpu::here().map_err(|source| Error::Os { call: "sched_getcpu", source })?;
    let work = CountWork { rounds: 0, ..plan.work };
    let ram_len = usize::try_from(work.memory_end())
        .map_err(|_| Error::RamLen(usize::MAX))?
        .next_multiple_of(1 << 20);
    let setup = Setup { counter: plan.counter, ..Setup::default() };
    let mut machine = flat_machine_with_ram(&work.image(), Mode::Long, setup, ram_len)?;
    let stats = machine.vcpu.stats()?;

    let mut counters = Vec::new();
    for unit in WorkUnit::ALL {
        counters.push(GuestCounter::open(unit, plan.scope)?);
    }
    let mut tallies: Vec<Tally> = counters
        .iter()
        .map(|counter| Tally {
            unit: counter.unit(),
            counter: counter.describe(),
            per_round: match counter.unit() {
                WorkUnit::Instructions => work.instructions_per_round(),
                WorkUnit::Branches => work.branches_per_round(),
            },
            total: 0,
            wrong: 0,
            offsets: BTreeMap::new(),
            over_by_exits: 0,
        })
        .collect();
    // Both are extras: a host that does not offer them still runs the experiment.
    let mut guest_cycles = Meter::guest_ref_cycles().ok();
    let mut smis = Meter::smis_on(cpu.number).ok();

    let _storm =
        if plan.storm_cycles > 0 { Some(Storm::on(cpu.number, plan.storm_cycles)?) } else { None };
    let _neighbour = if plan.neighbour_hz > 0 {
        Some(Neighbour::start(cpu.number, plan.neighbour_hz)?)
    } else {
        None
    };

    let forget_len = usize::try_from(work.memory_end() - COUNT_BUFFER).unwrap_or(0);
    let mut last = [0u64; 2];
    let started = stats.read()?;
    let mut before = started;
    let mut wrong = Vec::new();
    let (mut disturbed_rounds, mut most_in_one_round) = (0u64, 0u64);
    for round in 0..plan.rounds {
        if plan.forget_every > 0 && round > 0 && round % plan.forget_every == 0 {
            machine.vcpu.vm().ram().forget(COUNT_BUFFER, forget_len)?;
        }
        loop {
            match machine.vcpu.run(None)? {
                (_, Exit::Interrupted) => {}
                (_, Exit::PortOut { port: COUNT_PORT, .. }) => break,
                (_, other) => {
                    return Err(Error::BadRunPage(match other {
                        Exit::Hlt => "the counting guest halted",
                        Exit::MmioRead { .. } | Exit::MmioWrite { .. } => {
                            "the counting guest reached outside its memory"
                        }
                        _ => "the counting guest left in a way it never should",
                    }));
                }
            }
        }
        let now = stats.read()?;
        let host = now.since(&before);
        before = now;
        // The guest asks for one exit a round: its call. Every other is the host's doing.
        let from_host = host.all.saturating_sub(1);
        disturbed_rounds += u64::from(from_host > 0);
        most_in_one_round = most_in_one_round.max(from_host);

        for ((counter, tally), last) in counters.iter_mut().zip(&mut tallies).zip(&mut last) {
            let total = counter.read()?;
            let counted = total - *last;
            *last = total;
            tally.total += counted;
            // Before its first call the guest has not yet taken the branch that closes a
            // round. See `CountWork::branches_per_round`.
            let first_round_short = u64::from(round == 0 && tally.unit == WorkUnit::Branches);
            let expected = tally.per_round - first_round_short;
            if counted != expected {
                tally.wrong += 1;
                let offset = i64::try_from(counted).unwrap_or(i64::MAX)
                    - i64::try_from(expected).unwrap_or(i64::MAX);
                *tally.offsets.entry(offset).or_default() += 1;
                tally.over_by_exits += u64::from(i64::try_from(host.all) == Ok(offset));
                if wrong.len() < plan.keep {
                    wrong.push(WrongRound { round, unit: tally.unit, expected, counted, host });
                }
            }
        }
    }

    Ok(CountReport {
        cpu,
        rounds: plan.rounds,
        tallies,
        wrong,
        host: before.since(&started),
        disturbed_rounds,
        most_in_one_round,
        smis: smis.as_mut().and_then(|meter| meter.take().ok()),
        guest_ref_cycles: guest_cycles.as_mut().and_then(|meter| meter.take().ok()),
    })
}
