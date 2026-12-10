//! The queue of things that will happen at a known virtual time.
//!
//! Everything timed goes through one queue: today the timer's ticks, later the completions
//! of disk and network requests, and faults injected from outside. One queue means one
//! order, and the order is what has to be the same in every run.
//!
//! Events are ordered by their time, and events for the same time by the order in which they
//! were scheduled. So a tie never depends on anything but the run's own past.

use std::collections::BTreeMap;

use crate::state::StateBytes;

/// The handle of one scheduled event. It is what [`EventQueue::cancel`] takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EventId {
    at_ns: u64,
    sequence: u64,
}

impl EventId {
    /// The virtual time the event is scheduled for, in nanoseconds.
    #[must_use]
    pub fn at_ns(self) -> u64 {
        self.at_ns
    }
}

/// Events waiting for their virtual time, earliest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventQueue<E> {
    /// Keyed by (time, sequence number): the map's own order is the order of delivery.
    events: BTreeMap<EventId, E>,
    /// The sequence number the next event gets. It only ever grows, so two events never
    /// share a key, and an event scheduled later sorts later among those for the same time.
    next_sequence: u64,
}

impl<E> Default for EventQueue<E> {
    fn default() -> Self {
        Self::new()
    }
}

impl<E> EventQueue<E> {
    /// An empty queue.
    #[must_use]
    pub fn new() -> Self {
        Self { events: BTreeMap::new(), next_sequence: 0 }
    }

    /// Schedules `event` for virtual time `at_ns`. A time in the past is allowed: the event
    /// is due at once.
    pub fn schedule(&mut self, at_ns: u64, event: E) -> EventId {
        let id = EventId { at_ns, sequence: self.next_sequence };
        self.next_sequence += 1;
        self.events.insert(id, event);
        id
    }

    /// Takes a scheduled event out before its time. Returns it, or `None` when it has
    /// already been delivered or cancelled.
    pub fn cancel(&mut self, id: EventId) -> Option<E> {
        self.events.remove(&id)
    }

    /// The time of the earliest event, or `None` when the queue is empty.
    #[must_use]
    pub fn next_ns(&self) -> Option<u64> {
        self.events.keys().next().map(|id| id.at_ns)
    }

    /// The time of the earliest event that `wanted` accepts, or `None` when there is none.
    /// For a caller that must leave some kinds of event out of the question "what is the
    /// next thing to wait for?".
    #[must_use]
    pub fn next_ns_where(&self, mut wanted: impl FnMut(&E) -> bool) -> Option<u64> {
        self.events.iter().find(|(_, event)| wanted(event)).map(|(id, _)| id.at_ns)
    }

    /// Takes out the earliest event if its time has come, with the time it was scheduled
    /// for. Call it until it returns `None` to deliver everything that is due at `now_ns`.
    pub fn pop_due(&mut self, now_ns: u64) -> Option<(u64, E)> {
        let id = *self.events.keys().next().filter(|id| id.at_ns <= now_ns)?;
        self.events.remove(&id).map(|event| (id.at_ns, event))
    }

    /// Drops every waiting event that `keep` does not accept. Those that stay keep their
    /// times and their order.
    pub fn retain(&mut self, mut keep: impl FnMut(&E) -> bool) {
        self.events.retain(|_, event| keep(event));
    }

    /// How many events are waiting.
    #[must_use]
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// Whether no event is waiting.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// The queue's state for the state hash: every waiting event in delivery order, written
    /// by `describe`, and the next sequence number. The number is part of the state because
    /// it decides how a later tie breaks.
    #[must_use]
    pub fn state(&self, mut describe: impl FnMut(&E) -> (&'static str, u64)) -> StateBytes {
        let mut bytes = StateBytes::new().name("events scheduled so far").u64(self.next_sequence);
        for (number, (id, event)) in self.events.iter().enumerate() {
            let (name, detail) = describe(event);
            bytes = bytes
                .name(format!("waiting event {number} ({name})"))
                .u64(id.at_ns)
                .u64(id.sequence)
                .bytes(name.as_bytes())
                .u64(detail);
        }
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drain(queue: &mut EventQueue<&'static str>, now_ns: u64) -> Vec<(u64, &'static str)> {
        std::iter::from_fn(|| queue.pop_due(now_ns)).collect()
    }

    #[test]
    fn events_come_out_in_order_of_time() {
        let mut queue = EventQueue::new();
        queue.schedule(300, "third");
        queue.schedule(100, "first");
        queue.schedule(200, "second");
        assert_eq!(queue.next_ns(), Some(100));
        assert_eq!(drain(&mut queue, 1_000), [(100, "first"), (200, "second"), (300, "third")]);
        assert!(queue.is_empty());
        assert_eq!(queue.next_ns(), None);
    }

    #[test]
    fn events_for_the_same_time_come_out_in_the_order_they_went_in() {
        let mut queue = EventQueue::new();
        for name in ["a", "b", "c", "d"] {
            queue.schedule(50, name);
        }
        // One scheduled later for an earlier time still comes first: time decides, and the
        // sequence number only breaks ties.
        queue.schedule(40, "early");
        let order: Vec<_> = drain(&mut queue, 50).into_iter().map(|(_, name)| name).collect();
        assert_eq!(order, ["early", "a", "b", "c", "d"]);
    }

    #[test]
    fn an_event_is_not_delivered_before_its_time() {
        let mut queue = EventQueue::new();
        queue.schedule(100, "tick");
        assert_eq!(queue.pop_due(99), None);
        assert_eq!(queue.len(), 1);
        assert_eq!(queue.pop_due(100), Some((100, "tick")));
        assert_eq!(queue.pop_due(100), None);
    }

    #[test]
    fn the_next_event_of_a_kind_skips_the_others() {
        let mut queue = EventQueue::new();
        queue.schedule(10, "tick");
        queue.schedule(30, "disk");
        queue.schedule(20, "packet");
        assert_eq!(queue.next_ns_where(|_| true), Some(10));
        assert_eq!(queue.next_ns_where(|name| *name != "tick"), Some(20));
        assert_eq!(queue.next_ns_where(|name| *name == "disk"), Some(30));
        assert_eq!(queue.next_ns_where(|name| *name == "fault"), None);
    }

    #[test]
    fn a_cancelled_event_never_comes_out_and_cancelling_twice_is_harmless() {
        let mut queue = EventQueue::new();
        let keep = queue.schedule(10, "keep");
        let drop = queue.schedule(10, "drop");
        assert_eq!(drop.at_ns(), 10);
        assert_eq!(queue.cancel(drop), Some("drop"));
        assert_eq!(queue.cancel(drop), None);
        assert_eq!(drain(&mut queue, 10), [(10, "keep")]);
        // Delivered already, so there is nothing left to cancel.
        assert_eq!(queue.cancel(keep), None);
    }

    #[test]
    fn an_event_scheduled_while_delivering_takes_its_place_in_the_order() {
        // A periodic timer schedules its next tick while its current one is delivered. If
        // the next tick is also due, it is delivered in the same sweep, after anything that
        // was already waiting for that time.
        let mut queue = EventQueue::new();
        queue.schedule(10, "tick 1");
        queue.schedule(20, "other");
        let mut order = Vec::new();
        while let Some((at_ns, name)) = queue.pop_due(25) {
            order.push(name);
            if name == "tick 1" {
                queue.schedule(at_ns + 10, "tick 2");
            }
        }
        assert_eq!(order, ["tick 1", "other", "tick 2"]);
    }

    #[test]
    fn the_state_names_every_waiting_event_and_changes_with_the_order_of_a_tie() {
        let state = |queue: &EventQueue<&'static str>| queue.state(|name| (*name, 0)).finish();

        let mut first = EventQueue::new();
        first.schedule(5, "a");
        first.schedule(5, "b");
        let mut second = EventQueue::new();
        second.schedule(5, "b");
        second.schedule(5, "a");
        // Same events, same times, another order of delivery: another state.
        assert_ne!(state(&first), state(&second));

        // The same history gives the same state.
        let mut again = EventQueue::new();
        again.schedule(5, "a");
        again.schedule(5, "b");
        assert_eq!(state(&first), state(&again));

        // An empty queue still remembers how many events it has seen.
        let fresh: EventQueue<&'static str> = EventQueue::new();
        while first.pop_due(5).is_some() {}
        assert_ne!(state(&first), state(&fresh));
    }
}
