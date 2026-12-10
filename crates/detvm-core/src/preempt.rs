//! Seeded preemption: points of the guest's work, chosen by the run's seed, at which the
//! guest's timer fires early.
//!
//! A guest with one CPU runs its threads in turns, and its timer decides when a turn ends.
//! On a deterministic machine the timer fires at the same instruction in every run, so the
//! threads always take turns at the same places, and a bug that needs two threads to meet
//! at one particular place never shows. Preemption moves the places. The seed draws points
//! of the guest's work, the monitor stops the guest at each, and there it lets the time up
//! to the guest's next timer deadline pass at once. The timer fires, the guest's scheduler
//! runs, and another thread gets its turn, at an instruction that no run without this seed
//! would have chosen. The same seed chooses the same instructions again.
//!
//! To the guest this looks like a machine that stood still for a moment, which real
//! machines do: a hypervisor takes the CPU away, or the firmware does. Its clock and its
//! timer agree with each other afterwards, as they would then.
//!
//! The points are drawn in units of work and not in nanoseconds. A nanosecond is several
//! instructions long, and a point should be able to fall between any two of them.

use crate::exit::StatePart;
use crate::seed::{Seed, Stream};
use crate::state::StateBytes;

/// What the seed's row of numbers for preemption is named. Changing it changes every run.
const PURPOSE: &str = "detvm seeded preemption, the gaps between two points";

/// The points of one run, drawn one at a time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preemption {
    stream: Stream,
    mean_gap: u64,
    /// W of the next point.
    next_at: u64,
    /// How many points the guest has reached.
    reached: u64,
}

impl Preemption {
    /// Points for `seed`, `mean_gap` units of work apart on average. A gap is anything from
    /// one unit to twice the mean less one, each length as likely as any other, so a point
    /// can fall after any instruction. A mean of zero is read as one.
    #[must_use]
    pub fn new(seed: Seed, mean_gap: u64) -> Self {
        let mut preemption = Self {
            stream: Stream::new(seed, PURPOSE),
            mean_gap: mean_gap.max(1),
            next_at: 0,
            reached: 0,
        };
        preemption.next_at = preemption.gap();
        preemption
    }

    /// Points for `seed` that begin at `work`, where a guest already stands: the first one
    /// is one gap after it. For a branch of a run, which goes on from a snapshot with a
    /// seed of its own.
    #[must_use]
    pub fn starting_at(seed: Seed, mean_gap: u64, work: u64) -> Self {
        let mut preemption = Self::new(seed, mean_gap);
        preemption.next_at = work.saturating_add(preemption.next_at);
        preemption
    }

    fn gap(&mut self) -> u64 {
        1 + self.stream.below(self.mean_gap.saturating_mul(2) - 1)
    }

    /// W of the next point: where the guest has to be stopped.
    #[must_use]
    pub fn next_at(&self) -> u64 {
        self.next_at
    }

    /// The mean gap the points were asked for with.
    #[must_use]
    pub fn mean_gap(&self) -> u64 {
        self.mean_gap
    }

    /// How many points the guest has reached so far.
    #[must_use]
    pub fn reached(&self) -> u64 {
        self.reached
    }

    /// The guest stands at `work`. When that is the next point, or past it, the point is
    /// taken, the one after it is drawn from where the guest stands, and the answer is
    /// `true`.
    pub fn reached_at(&mut self, work: u64) -> bool {
        if work < self.next_at {
            return false;
        }
        self.reached += 1;
        self.next_at = work.saturating_add(self.gap());
        true
    }

    /// The guest's count of work begins again at `work`: its machine lost its power and
    /// boots again. The next point is one gap after that, drawn from where the row has
    /// got to, so the points of the second boot are not those of the first.
    pub fn begin_again_at(&mut self, work: u64) {
        self.next_at = work.saturating_add(self.gap());
    }

    /// The state that decides every point still to come, for the state hash.
    #[must_use]
    pub fn state(&self) -> StatePart {
        let mut bytes = StateBytes::new()
            .name("mean gap")
            .u64(self.mean_gap)
            .name("next point (W)")
            .u64(self.next_at)
            .name("points reached")
            .u64(self.reached)
            .name("generator");
        for word in self.stream.state() {
            bytes = bytes.u64(word);
        }
        bytes.part("preemption")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn points(seed: u64, mean_gap: u64, count: usize) -> Vec<u64> {
        let mut preemption = Preemption::new(Seed(seed), mean_gap);
        (0..count)
            .map(|_| {
                let at = preemption.next_at();
                assert!(preemption.reached_at(at));
                at
            })
            .collect()
    }

    #[test]
    fn the_same_seed_draws_the_same_points_and_another_seed_others() {
        assert_eq!(points(1, 1_000, 50), points(1, 1_000, 50));
        assert_ne!(points(1, 1_000, 50), points(2, 1_000, 50));
    }

    #[test]
    fn points_only_move_forward_and_keep_their_mean() {
        let row = points(3, 1_000, 10_000);
        assert!(row.windows(2).all(|pair| pair[0] < pair[1]));
        let gaps: Vec<u64> = row.windows(2).map(|pair| pair[1] - pair[0]).collect();
        assert!(gaps.iter().all(|gap| (1..2_000).contains(gap)));
        let mean = gaps.iter().sum::<u64>() / gaps.len() as u64;
        assert!((950..1_050).contains(&mean), "mean gap {mean}");
    }

    #[test]
    fn a_point_can_fall_after_any_instruction() {
        // With a mean of four the gaps are 1 to 7, and every remainder of eight is hit: a
        // point is not tied to the eight instructions of a nanosecond.
        let row = points(5, 4, 2_000);
        let mut hit = [false; 8];
        for at in row {
            hit[(at % 8) as usize] = true;
        }
        assert_eq!(hit, [true; 8]);
        assert_eq!(points(5, 0, 3), [1, 2, 3], "a mean of zero is a mean of one");
    }

    #[test]
    fn a_point_is_taken_only_once_the_guest_is_there() {
        let mut preemption = Preemption::new(Seed(9), 100);
        let first = preemption.next_at();
        assert!(!preemption.reached_at(first - 1));
        assert_eq!(preemption.reached(), 0);
        let before = preemption.state();
        assert!(preemption.reached_at(first));
        assert_eq!(preemption.reached(), 1);
        assert!(preemption.next_at() > first);
        // The state says so: two runs that drew differently are told apart.
        assert_eq!(
            before.differing_fields(&preemption.state()),
            ["next point (W)", "points reached", "generator"]
        );
    }
}
