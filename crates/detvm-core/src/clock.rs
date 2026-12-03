//! Where the run loop gets the time from.
//!
//! The run loop never reads a clock itself. It asks this trait, so the source of time is one
//! decision in one place. In M1 and M2 that source was the host's clock. Since M3 it is
//! [`VirtualClock`]: time that only the guest's own doing moves forward. In M3 that was its
//! exits. Since M4 it is, first of all, its work: W, the count of what it has executed.

use crate::exit::StatePart;
use crate::state::StateBytes;
use crate::work::Pace;

/// How fast the guest's time-stamp counter runs, in ticks per second. The fixed CPU states
/// this speed in `CPUID`, so the guest never has to measure it.
///
/// At one gigahertz a tick is a nanosecond: the counter reads the virtual time itself.
pub const TSC_HZ: u64 = 1_000_000_000;

/// How far one exit moves the virtual clock, in nanoseconds.
///
/// An exit is an instruction the guest could not finish alone: a port access, a read of the
/// time-stamp counter, a halt. The host finishes it, so the hardware counter behind W never
/// sees it. This is its price in guest time. On a PC of the kind the board imitates, a port
/// access takes about a microsecond, and that is the amount.
///
/// Any fixed amount makes a run repeatable, and the amount is a choice. On the reference
/// machine an exit to the monitor and back costs 2,000 ns of real time.
///
/// It must not be zero on a clock that W moves. The guest could then read its counter twice
/// with nothing but an exit in between and get the same value twice, and a guest that waits
/// in a loop of such reads for time to pass would wait a few hundred times longer in real
/// time than in its own.
///
/// On the clock of milestone M3, which only exits move, Linux boots with any value from 1 to
/// 100,000 (that milestone's write-up has the table). A very small step makes the kernel's
/// delay loops long. A step near a tick's length divided by the exits it takes to handle one
/// (about 400,000 for a 4 ms tick) leaves the guest no time for anything but ticks, and the
/// boot never ends.
pub const NS_PER_EXIT: u64 = 1_000;

/// A source of time, in nanoseconds since the machine was created.
pub trait Clock {
    /// The time now.
    fn now_ns(&mut self) -> u64;

    /// The guest caused one exit, and has done `work` in all since the machine was created.
    /// The run loop calls this once for every exit, before it handles the exit. A clock that
    /// the guest's doing moves forward does so here.
    ///
    /// `work` is zero on a CPU that does not count it.
    fn exit_taken(&mut self, work: u64);

    /// Called when the guest is idle and nothing can happen before `deadline_ns`. A virtual
    /// clock jumps there. It may return early, and the run loop asks again.
    fn wait_until(&mut self, deadline_ns: u64);

    /// What the clock stands at, as a piece of the machine's state: two machines in the same
    /// state have clocks in the same state.
    fn state(&self) -> StatePart;
}

/// A clock that moves only when told to wait: an idle guest jumps straight to its next event,
/// and a busy one sees no time pass at all.
///
/// It reads nothing from the host, so a run on it is repeatable. Tests of the run loop use
/// it where time passing by itself would be in the way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ManualClock {
    now_ns: u64,
}

impl ManualClock {
    /// A clock at time zero.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl Clock for ManualClock {
    fn now_ns(&mut self) -> u64 {
        self.now_ns
    }

    fn exit_taken(&mut self, _work: u64) {}

    fn wait_until(&mut self, deadline_ns: u64) {
        self.now_ns = self.now_ns.max(deadline_ns);
    }

    fn state(&self) -> StatePart {
        StateBytes::new().name("time").u64(self.now_ns).part("clock")
    }
}

/// Virtual time: the clock every guest runs on.
///
/// ```text
/// time = (W × pace + exits × step) × rate + warp
/// ```
///
/// Three things move it, and all three are the guest's own doing:
///
/// - **Work.** W is how many instructions (or branches) the guest has finished. Each is worth
///   a fixed fraction of a nanosecond, the clock's [`Pace`]. A guest that computes sees time
///   pass as it computes, at the same point of its computation in every run.
/// - **An exit.** Each one adds a fixed step: see [`NS_PER_EXIT`] for why an exit has a
///   price of its own.
/// - **Being idle.** A guest that halts with nothing to do until its timer fires is not made
///   to wait. The clock jumps to the timer's deadline, and an idle guest costs no real time.
///   The jumps add up in the warp.
///
/// The rate is 1 unless something changes it, and is there for a fault that milestone M9
/// injects: a clock that runs fast or slow.
///
/// With the pace [`Pace::STILL`] work moves nothing, and this is the clock of milestone M3:
/// time stands still between two exits, however long the guest computes. A host that cannot
/// count guest work can still run that clock.
///
/// The clock reads W only when the run loop hands it over, at an exit. So an event that is
/// due between two exits is still delivered at the later one. Stopping the guest at the
/// exact W an event is due at is milestone M5.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VirtualClock {
    pace: Pace,
    ns_per_exit: u64,
    /// W at the last exit.
    work: u64,
    exits: u64,
    /// The clock's speed, as a fraction: this many nanoseconds of the clock...
    rate_ns: u64,
    /// ...for this many nanoseconds of the guest's work and exits. Never zero.
    rate_per: u64,
    /// Where the clock stood, in the guest's work and exits and in its own time without the
    /// warp, when the rate was last changed. Time before that point was counted at the rate
    /// it passed at, and a change of rate must not rewrite it.
    rated_from_busy_ns: u64,
    rated_from_ns: u64,
    warp_ns: u64,
}

impl Default for VirtualClock {
    fn default() -> Self {
        Self::new()
    }
}

impl VirtualClock {
    /// A clock at time zero that only exits move, [`NS_PER_EXIT`] each: the clock of
    /// milestone M3, which needs no count of guest work.
    #[must_use]
    pub fn new() -> Self {
        Self::on_exits(NS_PER_EXIT)
    }

    /// A clock at time zero that only exits move, `ns_per_exit` nanoseconds each.
    #[must_use]
    pub fn on_exits(ns_per_exit: u64) -> Self {
        Self::on_work(Pace::STILL, ns_per_exit)
    }

    /// A clock at time zero that the guest's work moves at `pace`, and every exit by
    /// `ns_per_exit` nanoseconds more.
    #[must_use]
    pub fn on_work(pace: Pace, ns_per_exit: u64) -> Self {
        Self {
            pace,
            ns_per_exit,
            work: 0,
            exits: 0,
            rate_ns: 1,
            rate_per: 1,
            rated_from_busy_ns: 0,
            rated_from_ns: 0,
            warp_ns: 0,
        }
    }

    /// Whether the guest's work moves this clock. False for the clock of milestone M3.
    #[must_use]
    pub fn follows_work(&self) -> bool {
        self.pace.ns() != 0
    }

    /// What a unit of work is worth on this clock.
    #[must_use]
    pub fn pace(&self) -> Pace {
        self.pace
    }

    /// What an exit is worth on this clock, in nanoseconds.
    #[must_use]
    pub fn ns_per_exit(&self) -> u64 {
        self.ns_per_exit
    }

    /// W at the last exit.
    #[must_use]
    pub fn work(&self) -> u64 {
        self.work
    }

    /// How many exits have moved this clock.
    #[must_use]
    pub fn exits(&self) -> u64 {
        self.exits
    }

    /// The warp: how much time the clock skipped, in nanoseconds, while the guest was idle
    /// or because it was told to jump.
    #[must_use]
    pub fn warp_ns(&self) -> u64 {
        self.warp_ns
    }

    /// How long the guest has been busy, in nanoseconds: its work at the clock's pace, and
    /// its exits at the clock's step. The clock's rate is not in this number.
    #[must_use]
    pub fn busy_ns(&self) -> u64 {
        self.pace.ns_for(self.work).saturating_add(self.exits.saturating_mul(self.ns_per_exit))
    }

    /// Makes the clock run at `ns` nanoseconds for every `per` nanoseconds the guest is
    /// busy, from now on: 2 for 1 is a clock twice as fast, 1 for 2 one half as fast. Time
    /// that has passed stays as it is, so the clock does not jump.
    ///
    /// # Panics
    ///
    /// When `per` is zero.
    pub fn set_rate(&mut self, ns: u64, per: u64) {
        assert!(per != 0, "a rate needs an amount of time to be per");
        self.rated_from_ns = self.rated_ns();
        self.rated_from_busy_ns = self.busy_ns();
        (self.rate_ns, self.rate_per) = (ns, per);
    }

    /// Moves the clock forward by `ns` nanoseconds at once, as if the guest had been idle
    /// that long.
    pub fn jump(&mut self, ns: u64) {
        self.warp_ns = self.warp_ns.saturating_add(ns);
    }

    /// The clock's time without the warp: busy time, at the rates it passed at.
    fn rated_ns(&self) -> u64 {
        let since = self.busy_ns() - self.rated_from_busy_ns;
        self.rated_from_ns.saturating_add(Pace::new(self.rate_ns, self.rate_per).ns_for(since))
    }
}

impl Clock for VirtualClock {
    fn now_ns(&mut self) -> u64 {
        self.rated_ns().saturating_add(self.warp_ns)
    }

    fn exit_taken(&mut self, work: u64) {
        self.exits += 1;
        // A count never goes down. If a counter ever said so, time would run backwards:
        // better to stand still, where the twin check shows the damage.
        self.work = self.work.max(work);
    }

    fn wait_until(&mut self, deadline_ns: u64) {
        let now_ns = self.now_ns();
        if deadline_ns > now_ns {
            self.warp_ns += deadline_ns - now_ns;
        }
    }

    fn state(&self) -> StatePart {
        StateBytes::new()
            .name("guest work (W)")
            .u64(self.work)
            .name("exits")
            .u64(self.exits)
            .name("time skipped (warp)")
            .u64(self.warp_ns)
            .name("time")
            .u64(self.rated_ns().saturating_add(self.warp_ns))
            .name("pace")
            .u64(self.pace.ns())
            .u64(self.pace.units())
            .name("step of an exit")
            .u64(self.ns_per_exit)
            .name("rate")
            .u64(self.rate_ns)
            .u64(self.rate_per)
            .u64(self.rated_from_busy_ns)
            .u64(self.rated_from_ns)
            .part("virtual clock")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_exit_moves_the_exit_clock_by_the_same_amount() {
        let mut clock = VirtualClock::new();
        assert_eq!(clock.now_ns(), 0);
        for exit in 1..=5 {
            // However much work the guest did: this clock does not follow it.
            clock.exit_taken(exit * 1_000_000);
            assert_eq!(clock.now_ns(), exit * NS_PER_EXIT);
        }
        assert_eq!(clock.exits(), 5);
        assert_eq!(clock.warp_ns(), 0);
        assert!(!clock.follows_work());
    }

    #[test]
    fn reading_the_clock_does_not_move_it() {
        let mut clock = VirtualClock::on_work(Pace::new(1, 4), 10);
        clock.exit_taken(400);
        let first = clock.now_ns();
        assert_eq!(first, 110);
        assert_eq!(clock.now_ns(), first);
        assert_eq!(clock.now_ns(), first);
    }

    #[test]
    fn an_idle_guest_jumps_to_its_deadline_and_never_backwards() {
        let mut clock = VirtualClock::on_exits(10);
        clock.exit_taken(0);
        clock.wait_until(4_000_000);
        assert_eq!(clock.now_ns(), 4_000_000);
        assert_eq!(clock.warp_ns(), 3_999_990);

        // A deadline that has passed moves nothing.
        clock.wait_until(1_000);
        assert_eq!(clock.now_ns(), 4_000_000);
        assert_eq!(clock.warp_ns(), 3_999_990);

        // Exits count from where the jump landed.
        clock.exit_taken(0);
        assert_eq!(clock.now_ns(), 4_000_010);
        assert_eq!(clock.exits(), 2);
    }

    #[test]
    fn the_time_is_the_exits_plus_what_was_skipped() {
        let mut clock = VirtualClock::on_exits(7);
        for round in 0..100u64 {
            clock.exit_taken(0);
            if round % 10 == 0 {
                let now = clock.now_ns();
                clock.wait_until(now + 1_000);
            }
        }
        assert_eq!(clock.now_ns(), clock.exits() * 7 + clock.warp_ns());
    }

    #[test]
    fn the_manual_clock_ignores_exits() {
        let mut clock = ManualClock::new();
        clock.exit_taken(1_000_000);
        assert_eq!(clock.now_ns(), 0);
        clock.wait_until(5);
        assert_eq!(clock.now_ns(), 5);
    }

    // ---- Time from W ------------------------------------------------------------------------

    #[test]
    fn work_moves_the_clock_at_its_pace_and_an_exit_by_its_step() {
        // A nanosecond for every four instructions, and 1,000 for an exit.
        let mut clock = VirtualClock::on_work(Pace::new(1, 4), 1_000);
        assert!(clock.follows_work());
        clock.exit_taken(4_000);
        assert_eq!(clock.now_ns(), 1_000 + 1_000);
        clock.exit_taken(4_000);
        // No work between two exits: only the step.
        assert_eq!(clock.now_ns(), 1_000 + 2_000);
        clock.exit_taken(4_000_000);
        assert_eq!(clock.now_ns(), 1_000_000 + 3_000);
        assert_eq!(clock.busy_ns(), 1_003_000);
        assert_eq!((clock.work(), clock.exits()), (4_000_000, 3));
    }

    #[test]
    fn the_time_at_an_exit_does_not_depend_on_the_exits_before_it() {
        // The same work, cut by exits in two different places, comes to the same time: W is
        // converted as a whole, so nothing is lost to rounding at an exit.
        let pace = Pace::new(1, 3);
        let mut one = VirtualClock::on_work(pace, 0);
        let mut other = VirtualClock::on_work(pace, 0);
        for work in [1, 2, 3, 4, 5, 6, 7, 8, 9, 10] {
            one.exit_taken(work);
        }
        other.exit_taken(10);
        assert_eq!(one.now_ns(), 3);
        assert_eq!(other.now_ns(), 3);
    }

    #[test]
    fn an_exit_with_no_work_before_it_still_moves_the_clock() {
        // Two reads of the guest's counter with nothing between them must not show the same
        // time. The step of an exit is what tells them apart.
        let mut clock = VirtualClock::on_work(Pace::new(1, 4), 1);
        let mut last = clock.now_ns();
        for _ in 0..10 {
            clock.exit_taken(2);
            let now = clock.now_ns();
            assert!(now > last);
            last = now;
        }
    }

    #[test]
    fn idle_time_and_work_add_up() {
        let mut clock = VirtualClock::on_work(Pace::new(1, 2), 100);
        clock.exit_taken(2_000);
        assert_eq!(clock.now_ns(), 1_100);
        clock.wait_until(4_000_000);
        clock.exit_taken(4_000);
        // The jump landed on the deadline. From there: 1,000 ns of work and one more exit.
        assert_eq!(clock.now_ns(), 4_000_000 + 1_000 + 100);
        assert_eq!(clock.now_ns(), clock.busy_ns() + clock.warp_ns());
    }

    #[test]
    fn a_count_that_went_down_does_not_take_time_back() {
        let mut clock = VirtualClock::on_work(Pace::new(1, 1), 0);
        clock.exit_taken(500);
        clock.exit_taken(300);
        assert_eq!(clock.now_ns(), 500);
        assert_eq!(clock.work(), 500);
    }

    #[test]
    fn a_change_of_rate_bends_the_clock_and_does_not_break_it() {
        let mut clock = VirtualClock::on_work(Pace::new(1, 1), 0);
        clock.exit_taken(1_000);
        assert_eq!(clock.now_ns(), 1_000);

        // Twice as fast from here on. What has passed stays.
        clock.set_rate(2, 1);
        assert_eq!(clock.now_ns(), 1_000);
        clock.exit_taken(1_500);
        assert_eq!(clock.now_ns(), 2_000);

        // Then half speed.
        clock.set_rate(1, 2);
        assert_eq!(clock.now_ns(), 2_000);
        clock.exit_taken(2_500);
        assert_eq!(clock.now_ns(), 2_500);

        // And a jump, which is warp like idle time.
        clock.jump(10_000);
        assert_eq!(clock.now_ns(), 12_500);
        assert_eq!(clock.warp_ns(), 10_000);
        assert_eq!(clock.busy_ns(), 2_500);
    }

    #[test]
    fn the_state_names_what_differs_between_two_clocks() {
        let pace = Pace::new(1, 4);
        let mut one = VirtualClock::on_work(pace, 1_000);
        let mut other = VirtualClock::on_work(pace, 1_000);
        one.exit_taken(4_000);
        other.exit_taken(4_000);
        assert_eq!(one.state(), other.state());

        // One instruction more: W differs, and here too little to move the time.
        other.exit_taken(4_001);
        one.exit_taken(4_000);
        assert_eq!(one.state().differing_fields(&other.state()), ["guest work (W)"]);

        // Four more: W and time.
        other.exit_taken(4_004);
        one.exit_taken(4_000);
        assert_eq!(one.state().differing_fields(&other.state()), ["guest work (W)", "time"]);
        assert_eq!(one.state().name, "virtual clock");
    }
}
