//! The way to a stop at an exact count of work, as arithmetic.
//!
//! A hardware counter can raise an interrupt when it has counted a given amount. That
//! interrupt is the only way to get a guest back that does not exit by itself, and it is
//! not exact: between the moment the count is reached and the moment the CPU leaves the
//! guest, the guest goes on for a number of instructions that differs every time. That
//! number is the **skid**.
//!
//! So a stop at W is made in two parts. The counter's interrupt is set to arrive early, a
//! **margin** before W, where the margin is larger than any skid. The guest then stands
//! somewhere in the last stretch before W, and is taken the rest of the way one instruction
//! at a time, with the count read after each, until the count is W.
//!
//! This module holds the decision between the two parts, the margin, and the numbers a
//! machine keeps about its stops. It touches no hardware, so it builds and is tested on
//! every machine. The interrupt is in `alarm`, and the single step is in `detvm-kvm`.

/// How far before the target the counter's interrupt is asked for, in units of work.
///
/// It has to be larger than the largest skid, and it is what most of a stop costs: the
/// guest is stepped from wherever the interrupt left it to the target, so a stop takes up
/// to this many single steps. Experiment E2 measured the skid on the reference CPU
/// (`docs/m5-precise-stop.md`), and this is its answer.
///
/// A skid larger than the margin is not a silent error. The guest then stands past the
/// target when the monitor gets it back, the monitor sees that in the count, and the run
/// ends with an error that says so.
pub const MARGIN: u64 = 512;

/// What to do next to bring a guest to a stop at an exact count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Approach {
    /// The guest stands at the count.
    There,
    /// The guest is within the margin: one instruction, then look again.
    Step,
    /// The guest is further away than the margin: let it run, with the counter's interrupt
    /// set to arrive after this much more work. That is a margin before the count.
    Run {
        /// How much more work the guest does before the interrupt is raised.
        alarm_after: u64,
    },
    /// The guest is past the count. Nothing can bring it back.
    Passed {
        /// How far past.
        by: u64,
    },
}

/// The next move for a guest that has done `now` work and is to be stopped at `target`,
/// with the counter's interrupt set `margin` early.
#[must_use]
pub fn approach(now: u64, target: u64, margin: u64) -> Approach {
    match target.checked_sub(now) {
        None => Approach::Passed { by: now - target },
        Some(0) => Approach::There,
        Some(left) if left <= margin => Approach::Step,
        Some(left) => Approach::Run { alarm_after: left - margin },
    }
}

/// How many values a [`Spread`] keeps apart. Anything larger is counted together.
const SPREAD_LEN: usize = 4096;

/// How often each value of a small number occurred: the skid of a stop, or its steps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spread {
    /// `counts[n]` is how often the value was `n`. The last entry counts everything at or
    /// above its index.
    counts: Vec<u64>,
    total: u64,
    sum: u64,
    largest: u64,
}

impl Default for Spread {
    fn default() -> Self {
        Self { counts: vec![0; SPREAD_LEN], total: 0, sum: 0, largest: 0 }
    }
}

impl Spread {
    /// Notes one occurrence of `value`.
    pub fn note(&mut self, value: u64) {
        let slot = usize::try_from(value).map_or(SPREAD_LEN - 1, |value| value.min(SPREAD_LEN - 1));
        self.counts[slot] += 1;
        self.total += 1;
        self.sum = self.sum.saturating_add(value);
        self.largest = self.largest.max(value);
    }

    /// Adds everything `other` has noted.
    pub fn add(&mut self, other: &Self) {
        for (mine, theirs) in self.counts.iter_mut().zip(&other.counts) {
            *mine += theirs;
        }
        self.total += other.total;
        self.sum = self.sum.saturating_add(other.sum);
        self.largest = self.largest.max(other.largest);
    }

    /// How many values were noted.
    #[must_use]
    pub fn total(&self) -> u64 {
        self.total
    }

    /// The largest value noted. Zero when there was none.
    #[must_use]
    pub fn largest(&self) -> u64 {
        self.largest
    }

    /// All the values noted, added up.
    #[must_use]
    pub fn sum(&self) -> u64 {
        self.sum
    }

    /// The smallest value noted, or `None` when there was none.
    #[must_use]
    pub fn smallest(&self) -> Option<u64> {
        self.counts.iter().position(|count| *count > 0).map(|value| value as u64)
    }

    /// The mean of the values noted, rounded down. Zero when there was none.
    #[must_use]
    pub fn mean(&self) -> u64 {
        self.sum.checked_div(self.total).unwrap_or(0)
    }

    /// The smallest value that `per_mille` thousandths of the noted values do not exceed:
    /// 500 gives the median. A value in the last, open-ended slot is reported as the
    /// largest one noted.
    #[must_use]
    pub fn at_most(&self, per_mille: u64) -> u64 {
        let wanted = (u128::from(self.total) * u128::from(per_mille.min(1000))).div_ceil(1000);
        let mut seen = 0u128;
        for (value, count) in self.counts.iter().enumerate() {
            seen += u128::from(*count);
            if seen >= wanted && *count > 0 {
                return if value == SPREAD_LEN - 1 { self.largest } else { value as u64 };
            }
        }
        self.largest
    }

    /// Every value that occurred, with how often, smallest first. The last slot stands for
    /// "this much or more".
    pub fn occurred(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.counts
            .iter()
            .enumerate()
            .filter(|(_, count)| **count > 0)
            .map(|(value, count)| (value as u64, *count))
    }
}

/// What a machine's stops at exact counts came to. The numbers are for people and for
/// experiment E2. Nothing a guest sees depends on them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StopStats {
    /// How many stops reached their count.
    pub stops: u64,
    /// The skid of every interrupt of the counter that ended a free run: how much work the
    /// guest had done past the point the interrupt was asked for when the monitor got it
    /// back.
    pub skid: Spread,
    /// How many single steps each stop took.
    pub steps: Spread,
    /// How often the guest came back from a free run for a reason that was neither its own
    /// exit nor the counter's interrupt: some other signal. The run goes on with the
    /// interrupt set again.
    pub early: u64,
    /// The largest amount one single step added to the count. One is right. More means the
    /// guest got further in one step than one instruction of its own.
    pub largest_step: u64,
}

impl StopStats {
    /// Adds what `other` counted.
    pub fn add(&mut self, other: &Self) {
        self.stops += other.stops;
        self.skid.add(&other.skid);
        self.steps.add(&other.steps);
        self.early += other.early;
        self.largest_step = self.largest_step.max(other.largest_step);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_way_to_a_count_is_run_then_step_then_there() {
        // Far away: run, with the interrupt a margin before the count.
        assert_eq!(approach(0, 10_000, 512), Approach::Run { alarm_after: 9_488 });
        assert_eq!(approach(9_487, 10_000, 512), Approach::Run { alarm_after: 1 });
        // Within the margin, the edge included: step.
        assert_eq!(approach(9_488, 10_000, 512), Approach::Step);
        assert_eq!(approach(9_999, 10_000, 512), Approach::Step);
        assert_eq!(approach(10_000, 10_000, 512), Approach::There);
        // Too late is said, and by how much.
        assert_eq!(approach(10_003, 10_000, 512), Approach::Passed { by: 3 });
    }

    #[test]
    fn an_interrupt_that_arrives_with_any_skid_below_the_margin_leaves_steps_to_take() {
        // The interrupt is asked for at target - margin. With a skid of s the guest stands
        // at target - margin + s, and every s below the margin is still short of the count.
        let (target, margin) = (1_000_000, 512);
        let Approach::Run { alarm_after } = approach(0, target, margin) else {
            panic!("far away means run");
        };
        for skid in 0..margin {
            assert_eq!(approach(alarm_after + skid, target, margin), Approach::Step);
        }
        assert_eq!(approach(alarm_after + margin, target, margin), Approach::There);
        assert_eq!(approach(alarm_after + margin + 1, target, margin), Approach::Passed { by: 1 });
    }

    #[test]
    fn with_no_margin_there_is_nothing_to_step() {
        assert_eq!(approach(5, 6, 0), Approach::Run { alarm_after: 1 });
        assert_eq!(approach(6, 6, 0), Approach::There);
    }

    #[test]
    fn a_spread_knows_its_ends_its_mean_and_its_middle() {
        let mut spread = Spread::default();
        assert_eq!(
            (spread.total(), spread.smallest(), spread.largest(), spread.mean()),
            (0, None, 0, 0)
        );
        for value in [3, 5, 5, 5, 9, 100] {
            spread.note(value);
        }
        assert_eq!(spread.total(), 6);
        assert_eq!(spread.sum(), 127);
        assert_eq!(spread.smallest(), Some(3));
        assert_eq!(spread.largest(), 100);
        assert_eq!(spread.mean(), 21);
        assert_eq!(spread.at_most(500), 5);
        assert_eq!(spread.at_most(1000), 100);
        assert_eq!(spread.at_most(0), 3);
        let occurred: Vec<(u64, u64)> = spread.occurred().collect();
        assert_eq!(occurred, [(3, 1), (5, 3), (9, 1), (100, 1)]);
    }

    #[test]
    fn a_value_too_large_for_a_slot_of_its_own_is_still_counted() {
        let mut spread = Spread::default();
        spread.note(7);
        spread.note(1_000_000);
        assert_eq!(spread.total(), 2);
        assert_eq!(spread.largest(), 1_000_000);
        assert_eq!(spread.at_most(1000), 1_000_000);

        let mut sum = Spread::default();
        sum.add(&spread);
        sum.add(&spread);
        assert_eq!((sum.total(), sum.largest(), sum.smallest()), (4, 1_000_000, Some(7)));
    }
}
