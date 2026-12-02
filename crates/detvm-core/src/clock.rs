//! Where the run loop gets the time from.
//!
//! The run loop never reads a clock itself. It asks this trait, so the source of time is one
//! decision in one place. In M1 and M2 that source is the host's clock, which is the one
//! deliberate leak those milestones have. M3 replaces it with virtual time.

/// A source of time, in nanoseconds since the machine was created.
pub trait Clock {
    /// The time now.
    fn now_ns(&mut self) -> u64;

    /// Called when the guest is idle and nothing can happen before `deadline_ns`. A host
    /// clock sleeps. A virtual clock jumps. It may return early, and the run loop asks
    /// again.
    fn wait_until(&mut self, deadline_ns: u64);
}

/// A clock that moves only when told to wait: an idle guest jumps straight to its next event,
/// and a busy one sees no time pass at all.
///
/// It reads nothing from the host, so a run on it is repeatable. Flat guests and tests use
/// it. It is also the smallest form of the virtual clock that M3 builds.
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
