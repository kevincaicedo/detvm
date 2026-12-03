//! Experiment E2: how late does the counter's interrupt arrive, and does a stop land at
//! the count it was asked for?
//!
//! A guest of `detvm_core::spins` goes round a loop that never calls the monitor. The
//! experiment asks for one stop after another, each at a count of work a seed chose, and
//! at every stop it reads the guest's registers and compares them with the ones the loop's
//! listing gives for that count. One instruction early or late shows in them.
//!
//! On the way it collects what the stops came to: how far past its mark the counter's
//! interrupt left the guest each time (the **skid**), and how many single steps each stop
//! took. The margin the monitor allows for must be larger than the largest skid, and the
//! experiment is how that number is found.
//!
//! The counter cannot be the witness of its own exactness, which is why the registers are.
//! They are not read from the counter: the guest's own instructions made them.

use detvm_core::guest::Mode;
use detvm_core::spins::{Spin, SpinState};
use detvm_core::{Exit, Seed, Stream, Vcpu};
use detvm_progress::{HostCpu, Meter, StopStats};

use crate::linux::{Error, Stops};
use crate::machines::{Counter, Setup, Work, flat_machine};
use crate::stats::HostExits;

/// What the seed's row of numbers for the experiment is named.
const PURPOSE: &str = "detvm experiment E2: the gaps between two stops";

/// How far apart the stops of a run are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gaps {
    /// Drawn from a seed: anything from one unit of work to twice the mean less one.
    Seeded {
        /// The seed.
        seed: Seed,
        /// The mean gap, in units of work.
        mean: u64,
    },
    /// Every gap the same.
    Each(u64),
}

/// What one run of the experiment does.
#[derive(Clone, Copy, Debug)]
pub struct StopPlan {
    /// The loop the guest goes round.
    pub spin: Spin,
    /// How many stops to make.
    pub stops: u64,
    /// How far apart they are.
    pub gaps: Gaps,
    /// How far before a count the counter's interrupt is asked for.
    pub margin: u64,
    /// How the guest is brought to a count: exactly, or with the planted leak.
    pub how: Stops,
    /// Where the guest's time-stamp counter comes from. The guest never reads it, so this
    /// only decides whether a host without the first part of the patch can run this.
    pub counter: Counter,
    /// How many wrong stops to keep in full.
    pub keep: usize,
}

/// The trap flag and the resume flag of `rflags`. Neither may be set at a stop. The trap
/// flag is how KVM's own single step works, and a guest can read it. The resume flag is
/// what the CPU sets in the flags it saves when it leaves an instruction half done: a stop
/// that showed it would be a stop in the middle of an instruction, and an interrupt
/// delivered there would hand the flag to the guest in its interrupt frame.
const STEP_TRACES: u64 = (1 << 8) | (1 << 16);

/// A stop at which the guest's registers were not the ones its listing gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WrongStop {
    /// Which stop, counting from zero.
    pub number: u64,
    /// The count it was asked for.
    pub target: u64,
    /// What was found and what should have been, part by part.
    pub differences: Vec<String>,
}

/// What one run of the experiment found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StopReport {
    /// The CPU the guest ran on.
    pub cpu: HostCpu,
    /// How many stops were made. Fewer than asked for when one was missed.
    pub stops: u64,
    /// At how many of them the guest's registers were not the listing's.
    pub wrong: u64,
    /// The first wrong stops, in full.
    pub first_wrong: Vec<WrongStop>,
    /// A stop the monitor itself found it had missed: the count asked for, and the count
    /// the guest had when it came back. The run ends there.
    pub missed: Option<(u64, u64)>,
    /// The skid of every counter interrupt, and the single steps of every stop.
    pub stats: StopStats,
    /// The guest's work when the run ended.
    pub work: u64,
    /// What the alarm's own counter counted over the run. It counts what W counts, so the
    /// two are the same when a counter that interrupts still counts exactly.
    pub alarm_counted: u64,
    /// How many reads of the counter of W had to be made twice, because the kernel's two
    /// times for the counter disagreed the first time.
    pub rereads: u64,
    /// What the host did to the guest over the run.
    pub host: HostExits,
    /// How many system-management interrupts the CPU took during the run, or `None` when
    /// this host does not say.
    pub smis: Option<u64>,
}

/// Runs the experiment on the calling thread, which must be pinned to the CPU the guest
/// should run on.
///
/// # Errors
///
/// Fails when the host cannot count a guest's work or cannot step a guest, or when KVM
/// fails. A missed stop is not an error here: it is the experiment's finding, and it is in
/// the report.
pub fn stops(plan: &StopPlan) -> Result<StopReport, Error> {
    let cpu = HostCpu::here().map_err(|source| Error::Os { call: "sched_getcpu", source })?;
    let setup = Setup {
        counter: plan.counter,
        work: Some(Work::CHOSEN),
        stops: plan.how,
        ..Setup::default()
    };
    let mut machine = flat_machine(&plan.spin.flat().image(), Mode::Long, setup)?;
    machine.vcpu.set_stop_margin(plan.margin);
    let stats = machine.vcpu.stats()?;
    let started = stats.read()?;
    // An extra: a host that does not offer it still runs the experiment.
    let mut smis = Meter::smis_on(cpu.number).ok();

    let start = SpinState::of(&machine.vcpu.regs()?);
    let mut stream = match plan.gaps {
        Gaps::Seeded { seed, .. } => Some(Stream::new(seed, PURPOSE)),
        Gaps::Each(_) => None,
    };
    let (mut target, mut made, mut wrong, mut missed) = (0u64, 0u64, 0u64, None);
    let mut first_wrong = Vec::new();
    for number in 0..plan.stops {
        target += match (plan.gaps, &mut stream) {
            (Gaps::Seeded { mean, .. }, Some(stream)) => {
                1 + stream.below(mean.max(1).saturating_mul(2) - 1)
            }
            (Gaps::Each(gap), _) | (Gaps::Seeded { mean: gap, .. }, None) => gap.max(1),
        };
        match machine.vcpu.run(Some(target)) {
            Ok((_, Exit::WorkReached)) => {}
            Ok(_) => return Err(Error::BadRunPage("the guest of experiment E2 left its loop")),
            Err(Error::Missed { target, at }) => {
                missed = Some((target, at));
                break;
            }
            Err(error) => return Err(error),
        }
        made += 1;
        let regs = machine.vcpu.regs()?;
        let mut differences = SpinState::of(&regs).differences(&plan.spin.state_at(target, &start));
        if regs.rflags & STEP_TRACES != 0 {
            differences.push(format!(
                "rflags {:#x}: the trap flag or the resume flag is set, and neither may be",
                regs.rflags
            ));
        }
        if !differences.is_empty() {
            wrong += 1;
            if first_wrong.len() < plan.keep {
                first_wrong.push(WrongStop { number, target, differences });
            }
        }
    }

    Ok(StopReport {
        cpu,
        stops: made,
        wrong,
        first_wrong,
        missed,
        stats: machine.vcpu.stop_stats().cloned().unwrap_or_default(),
        work: machine.vcpu.work(),
        alarm_counted: machine.vcpu.alarm_counted()?.unwrap_or(0),
        rereads: machine.vcpu.counter_rereads(),
        host: stats.read()?.since(&started),
        smis: smis.as_mut().and_then(|meter| meter.take().ok()),
    })
}
