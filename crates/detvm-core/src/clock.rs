//! Where the run loop gets the time from.
//!
//! The run loop never reads a clock itself. It asks this trait, so the source of time is one
//! decision in one place. In M1 and M2 that source was the host's clock. Since M3 it is
//! [`VirtualClock`]: time that the guest's own exits move forward, and nothing else.

/// How fast the guest's time-stamp counter runs, in ticks per second. The fixed CPU states
/// this speed in `CPUID`, so the guest never has to measure it.
///
/// At one gigahertz a tick is a nanosecond: the counter reads the virtual time itself.
pub const TSC_HZ: u64 = 1_000_000_000;

/// How far one exit moves the virtual clock, in nanoseconds.
///
/// Any fixed amount makes a run repeatable, and the amount is a choice. On the reference
/// machine an exit to the monitor and back costs 2,000 ns of real time, and a booting kernel
/// computes for about as long again between two exits. So at 1,000 the guest's clock runs
/// at a quarter of real speed while the guest is busy: slow, and of the right order.
///
/// Linux boots with any value from 1 to 100,000 (milestone M3's write-up has the table). A
/// very small step makes the kernel's delay loops long, since they read the counter until
/// enough time has passed. A step near a tick's length divided by the exits it takes to
/// handle one (about 400,000 for a 4 ms tick) leaves the guest no time for anything but
/// ticks, and the boot never ends.
pub const NS_PER_EXIT: u64 = 1_000;

/// A source of time, in nanoseconds since the machine was created.
pub trait Clock {
    /// The time now.
    fn now_ns(&mut self) -> u64;

    /// The guest caused one exit. The run loop calls this once for every exit, before it
    /// handles the exit. A clock that the guest's work moves forward does so here.
    fn exit_taken(&mut self) {}

    /// Called when the guest is idle and nothing can happen before `deadline_ns`. A virtual
    /// clock jumps there. It may return early, and the run loop asks again.
    fn wait_until(&mut self, deadline_ns: u64);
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

    fn wait_until(&mut self, deadline_ns: u64) {
        self.now_ns = self.now_ns.max(deadline_ns);
    }
}

/// Virtual time, first cut (milestone M3): the clock every guest runs on.
///
/// Two things move it, and both are the guest's own doing:
///
/// - **An exit.** Each one adds a fixed amount. How many exits a guest causes, and in which
///   order, follows from its own instructions, so the time at every exit is the same in every
///   run.
/// - **Being idle.** A guest that halts with nothing to do until its timer fires is not made
///   to wait. The clock jumps to the timer's deadline, and an idle guest costs no real time.
///
/// Between two exits this clock stands still, however long the guest computes. That is the
/// limit of this first cut: time is repeatable and not yet precise. Milestone M4 replaces
/// the count of exits with a count of the instructions the guest has executed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VirtualClock {
    now_ns: u64,
    ns_per_exit: u64,
    exits: u64,
    skipped_ns: u64,
}

impl Default for VirtualClock {
    fn default() -> Self {
        Self::new()
    }
}

impl VirtualClock {
    /// A clock at time zero that moves [`NS_PER_EXIT`] at every exit.
    #[must_use]
    pub fn new() -> Self {
        Self::with_step(NS_PER_EXIT)
    }

    /// A clock at time zero that moves `ns_per_exit` nanoseconds at every exit.
    #[must_use]
    pub fn with_step(ns_per_exit: u64) -> Self {
        Self { now_ns: 0, ns_per_exit, exits: 0, skipped_ns: 0 }
    }

    /// How many exits have moved this clock.
    #[must_use]
    pub fn exits(&self) -> u64 {
        self.exits
    }

    /// How much time the clock skipped while the guest was idle, in nanoseconds.
    #[must_use]
    pub fn skipped_ns(&self) -> u64 {
        self.skipped_ns
    }
}

impl Clock for VirtualClock {
    fn now_ns(&mut self) -> u64 {
        self.now_ns
    }

    fn exit_taken(&mut self) {
        self.exits += 1;
        self.now_ns += self.ns_per_exit;
    }

    fn wait_until(&mut self, deadline_ns: u64) {
        if deadline_ns > self.now_ns {
            self.skipped_ns += deadline_ns - self.now_ns;
            self.now_ns = deadline_ns;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_exit_moves_the_virtual_clock_by_the_same_amount() {
        let mut clock = VirtualClock::new();
        assert_eq!(clock.now_ns(), 0);
        for exit in 1..=5 {
            clock.exit_taken();
            assert_eq!(clock.now_ns(), exit * NS_PER_EXIT);
        }
        assert_eq!(clock.exits(), 5);
        assert_eq!(clock.skipped_ns(), 0);
    }

    #[test]
    fn reading_the_clock_does_not_move_it() {
        let mut clock = VirtualClock::new();
        clock.exit_taken();
        let first = clock.now_ns();
        assert_eq!(clock.now_ns(), first);
        assert_eq!(clock.now_ns(), first);
    }

    #[test]
    fn an_idle_guest_jumps_to_its_deadline_and_never_backwards() {
        let mut clock = VirtualClock::with_step(10);
        clock.exit_taken();
        clock.wait_until(4_000_000);
        assert_eq!(clock.now_ns(), 4_000_000);
        assert_eq!(clock.skipped_ns(), 3_999_990);

        // A deadline that has passed moves nothing.
        clock.wait_until(1_000);
        assert_eq!(clock.now_ns(), 4_000_000);
        assert_eq!(clock.skipped_ns(), 3_999_990);

        // Exits count from where the jump landed.
        clock.exit_taken();
        assert_eq!(clock.now_ns(), 4_000_010);
        assert_eq!(clock.exits(), 2);
    }

    #[test]
    fn the_time_is_the_exits_plus_what_was_skipped() {
        let mut clock = VirtualClock::with_step(7);
        for round in 0..100u64 {
            clock.exit_taken();
            if round % 10 == 0 {
                let now = clock.now_ns();
                clock.wait_until(now + 1_000);
            }
        }
        assert_eq!(clock.now_ns(), clock.exits() * 7 + clock.skipped_ns());
    }

    #[test]
    fn the_manual_clock_ignores_exits() {
        let mut clock = ManualClock::new();
        clock.exit_taken();
        assert_eq!(clock.now_ns(), 0);
        clock.wait_until(5);
        assert_eq!(clock.now_ns(), 5);
    }
}
