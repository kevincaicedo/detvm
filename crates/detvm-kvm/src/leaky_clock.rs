//! A virtual clock with the host's time mixed in: the planted leak of milestone M3.
//!
//! A check that has never failed proves nothing. Milestone M3's claim is that no host time
//! reaches the guest. This clock breaks the claim on purpose, so that the twin check can be
//! seen to notice.
//!
//! **This file is the one place in detvm where a clock that reaches the guest reads the
//! host's time.** The workspace's lints refuse `Instant::now` everywhere else that could.

use std::time::Instant;

use detvm_core::{Clock, StatePart, VirtualClock};

/// The virtual clock, plus the real time that has passed since it was created.
///
/// It still moves with every exit and still jumps when the guest is idle, so a guest runs on
/// it as on the real thing. Only its readings differ from run to run, by however long the
/// host took.
#[derive(Debug)]
pub struct LeakyClock {
    inner: VirtualClock,
    started: Instant,
    /// The last reading. A clock must not go backwards, and the sum of two clocks could.
    last_ns: u64,
}

impl LeakyClock {
    /// A clock at time zero.
    #[must_use]
    pub fn new() -> Self {
        Self::around(VirtualClock::new())
    }

    /// The leak around a virtual clock of the caller's making.
    #[must_use]
    pub fn around(inner: VirtualClock) -> Self {
        // The leak, on purpose: see the file's comment.
        #[allow(clippy::disallowed_methods)]
        let started = Instant::now();
        Self { inner, started, last_ns: 0 }
    }
}

impl Default for LeakyClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for LeakyClock {
    fn now_ns(&mut self) -> u64 {
        let host_ns = u64::try_from(self.started.elapsed().as_nanos()).unwrap_or(u64::MAX);
        self.last_ns = self.last_ns.max(self.inner.now_ns().saturating_add(host_ns));
        self.last_ns
    }

    fn exit_taken(&mut self, work: u64) {
        self.inner.exit_taken(work);
    }

    fn work_reached(&mut self, work: u64) {
        self.inner.work_reached(work);
    }

    fn work_at(&self, deadline_ns: u64) -> Option<u64> {
        // The deadline is in this clock's time, which is ahead of the virtual part by the
        // host time at the last reading.
        let ahead_ns = self.last_ns.saturating_sub(self.inner.ns_at(self.inner.work()));
        self.inner.work_at(deadline_ns.saturating_sub(ahead_ns))
    }

    fn wait_until(&mut self, deadline_ns: u64) {
        // The deadline is in this clock's time. Jump the virtual part by what is missing.
        let now_ns = self.now_ns();
        if deadline_ns > now_ns {
            let inner_now = self.inner.now_ns();
            self.inner.wait_until(inner_now + (deadline_ns - now_ns));
        }
    }

    fn state(&self) -> StatePart {
        // The clean part only. The leak is what the guest reads, and it shows there.
        self.inner.state()
    }

    fn obey(&mut self, order: detvm_core::ClockOrder) {
        // A fault of the clock is done to the clean part.
        self.inner.obey(order);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_leaky_clocks_disagree_and_neither_goes_backwards() {
        let mut first = LeakyClock::new();
        let mut readings = Vec::new();
        for _ in 0..1_000 {
            first.exit_taken(0);
            readings.push(first.now_ns());
        }
        assert!(readings.windows(2).all(|pair| pair[0] <= pair[1]));

        // The same exits on a clean clock give exactly a thousand steps. The leaky one is
        // ahead of that by the real time the loop took, which is never nothing.
        let mut clean = VirtualClock::new();
        for _ in 0..1_000 {
            clean.exit_taken(0);
        }
        assert!(first.now_ns() > clean.now_ns());
    }

    #[test]
    fn an_idle_guest_still_jumps_to_its_deadline() {
        let mut clock = LeakyClock::new();
        let deadline = clock.now_ns() + 3_600_000_000_000;
        clock.wait_until(deadline);
        // An hour passed at once. The clock is at the deadline or just past it.
        let now = clock.now_ns();
        assert!(now >= deadline && now < deadline + 1_000_000_000);
    }
}
