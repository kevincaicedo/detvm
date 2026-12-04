//! The network between a guest's cards: a switch that lives inside the monitor.
//!
//! Every network card of a machine is plugged into one port of this switch. A frame that a
//! card sends comes in at its port, and the switch decides where it goes and **when it
//! arrives**. The when is a virtual time, drawn from the run's seed. The caller turns it
//! into an event of the board, so a frame reaches the guest at the same instruction in
//! every run with that seed.
//!
//! There is no socket and no thread here, and nothing of the host's network. The whole
//! network of a test is this one value, which is why a run of it can be repeated.
//!
//! **What the switch does** is what a small Ethernet switch does:
//!
//! - It learns which port each address sends from.
//! - A frame for an address it has learned goes to that port. A frame for everyone, or for
//!   an address it has not seen yet, goes to every other port.
//! - Frames from one port to another arrive in the order they were sent.
//!
//! It loses nothing, duplicates nothing and reorders nothing. Those are faults, and they
//! come with milestone M9.
//!
//! **The journal.** Every frame that comes in and every arrival is one line of the
//! switch's journal, with its time. Two runs with the same seed give the same journal,
//! and it is part of what a twin check compares.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use detvm_core::twin::Hash;
use detvm_core::{Log, Seed, StateBytes, Stream};

/// How long a frame is on its way, in nanoseconds: at least the first number, and less
/// than the two together. Which, the seed decides, frame by frame.
pub const DELAY_NS: (u64, u64) = (50_000, 150_000);
/// The smallest thing that is a frame: two addresses and a type.
pub const FRAME_MIN: usize = 14;
/// The largest frame the switch passes on: an Ethernet frame with a VLAN tag.
pub const FRAME_MAX: usize = 1518;
/// What the delays are derived for. Part of the derivation: changing it changes them all.
const PURPOSE: &str = "detvm 2026: how long each frame is on its way through the switch";

/// A frame on its way: where it goes, and when it gets there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Delivery {
    /// The frame's number. Hand it to [`Switch::arrive`] when its time has come.
    pub id: u64,
    /// The port it goes to.
    pub to: usize,
    /// The virtual time it arrives.
    pub at_ns: u64,
}

/// How many frames went through a switch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Traffic {
    /// Frames that came in.
    pub frames: u64,
    /// Bytes in those frames.
    pub bytes: u64,
    /// Copies sent on: more than `frames` when frames went to several ports.
    pub copies: u64,
    /// Copies that have arrived.
    pub arrived: u64,
    /// Frames that were no frame: too short or too long.
    pub refused: u64,
    /// Frames that had nowhere to go: the switch knows the address, and it is on the port
    /// the frame came in at.
    pub unwanted: u64,
}

/// A switch with a fixed number of ports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Switch {
    ports: usize,
    /// The port each address was last seen sending from.
    learned: BTreeMap<[u8; 6], usize>,
    delays: Stream,
    /// For each pair of ports, `from * ports + to`: when the last frame sent that way
    /// arrives. The next one that way arrives no earlier.
    last_arrival_ns: Vec<u64>,
    /// The frames on their way, by number.
    on_the_way: BTreeMap<u64, (usize, Vec<u8>)>,
    /// The number the next copy gets.
    next_id: u64,
    /// Every frame and every arrival, in words. It grows with the run, so it is a list
    /// whose copies share their lines: a snapshot of the switch copies none of them.
    journal: Log<String>,
    /// A hash over the journal so far.
    history: Hash,
    traffic: Traffic,
}

impl Switch {
    /// From here on the frames take as long as `seed` says, from its first draw. For a
    /// branch of a run.
    pub fn reseed(&mut self, seed: Seed) {
        self.delays = Stream::new(seed, PURPOSE);
    }

    /// A switch with `ports` ports. The delays of its frames are drawn from `seed`.
    #[must_use]
    pub fn new(ports: usize, seed: Seed) -> Self {
        Self {
            ports,
            learned: BTreeMap::new(),
            delays: Stream::new(seed, PURPOSE),
            last_arrival_ns: vec![0; ports * ports],
            on_the_way: BTreeMap::new(),
            next_id: 0,
            journal: Log::new(),
            history: [0; 32],
            traffic: Traffic::default(),
        }
    }

    /// How many ports the switch has.
    #[must_use]
    pub fn ports(&self) -> usize {
        self.ports
    }

    /// How many frames went through.
    #[must_use]
    pub fn traffic(&self) -> Traffic {
        self.traffic
    }

    /// Every frame that came in and every arrival, one line each, in order.
    #[must_use]
    pub fn journal(&self) -> &Log<String> {
        &self.journal
    }

    /// How many frames are on their way.
    #[must_use]
    pub fn on_the_way(&self) -> usize {
        self.on_the_way.len()
    }

    fn note(&mut self, line: String) {
        let mut hasher = blake3::Hasher::new();
        hasher.update(&self.history);
        hasher.update(line.as_bytes());
        self.history = *hasher.finalize().as_bytes();
        self.journal.push(line);
    }

    /// A card sends `frame` into port `from` at virtual time `now_ns`. Returns where its
    /// copies go and when each arrives: schedule [`Switch::arrive`] for each.
    pub fn send(&mut self, from: usize, frame: Vec<u8>, now_ns: u64) -> Vec<Delivery> {
        let len = frame.len();
        if from >= self.ports {
            return Vec::new();
        }
        if !(FRAME_MIN..=FRAME_MAX).contains(&len) {
            self.traffic.refused += 1;
            self.note(format!("t={now_ns} port {from} sends {len} bytes: no frame, dropped"));
            return Vec::new();
        }
        self.traffic.frames += 1;
        self.traffic.bytes += len as u64;

        let mut to_address = [0; 6];
        let mut from_address = [0; 6];
        to_address.copy_from_slice(&frame[..6]);
        from_address.copy_from_slice(&frame[6..12]);
        let kind = u16::from_be_bytes([frame[12], frame[13]]);
        let print: String =
            blake3::hash(&frame).as_bytes()[..8].iter().map(|byte| format!("{byte:02x}")).collect();
        let what = format!(
            "t={now_ns} port {from} sends {len} bytes {}>{} type {kind:04x} frame {print}",
            mac(from_address),
            mac(to_address)
        );

        // An address that one card sends from is learned. A group address is nobody's.
        if from_address[0] & 1 == 0 {
            self.learned.insert(from_address, from);
        }
        let group = to_address[0] & 1 == 1;
        let targets: Vec<usize> = match self.learned.get(&to_address) {
            Some(&port) if !group => {
                if port == from {
                    Vec::new()
                } else {
                    vec![port]
                }
            }
            _ => (0..self.ports).filter(|port| *port != from).collect(),
        };
        if targets.is_empty() {
            self.traffic.unwanted += 1;
            self.note(format!("{what} to nobody"));
            return Vec::new();
        }

        let mut deliveries = Vec::with_capacity(targets.len());
        for to in targets {
            let delay_ns = DELAY_NS.0 + self.delays.below(DELAY_NS.1);
            let path = from * self.ports + to;
            // No overtaking on one path: a frame arrives no earlier than the one before it.
            let at_ns = (now_ns + delay_ns).max(self.last_arrival_ns[path]);
            self.last_arrival_ns[path] = at_ns;
            let id = self.next_id;
            self.next_id += 1;
            self.on_the_way.insert(id, (to, frame.clone()));
            self.traffic.copies += 1;
            self.note(format!("{what} to port {to} as packet {id}, due t={at_ns}"));
            deliveries.push(Delivery { id, to, at_ns });
        }
        deliveries
    }

    /// Frame `id` has arrived, at virtual time `now_ns`. Returns the port it comes out of
    /// and the frame, for the card there. `None` when no such frame is on its way.
    pub fn arrive(&mut self, id: u64, now_ns: u64) -> Option<(usize, Vec<u8>)> {
        let (to, frame) = self.on_the_way.remove(&id)?;
        self.traffic.arrived += 1;
        self.note(format!("t={now_ns} packet {id} arrives at port {to}"));
        Some((to, frame))
    }

    /// The switch's state for the state hash.
    #[must_use]
    pub fn state(&self) -> StateBytes {
        let mut bytes = StateBytes::new()
            .name("ports")
            .u64(self.ports as u64)
            .name("copies sent on")
            .u64(self.next_id)
            .name("journal lines")
            .u64(self.journal.len() as u64)
            .name("hash over the journal")
            .raw(&self.history);
        for (index, word) in self.delays.state().into_iter().enumerate() {
            bytes = bytes.name(format!("delay generator word {index}")).u64(word);
        }
        for (address, port) in &self.learned {
            bytes = bytes.name(format!("port of {}", mac(*address))).raw(address).u64(*port as u64);
        }
        for (path, at_ns) in self.last_arrival_ns.iter().enumerate() {
            bytes = bytes.name(format!("last arrival on path {path}")).u64(*at_ns);
        }
        for (id, (to, frame)) in &self.on_the_way {
            bytes = bytes
                .name(format!("packet {id} on its way"))
                .u64(*id)
                .u64(*to as u64)
                .raw(blake3::hash(frame).as_bytes());
        }
        bytes
    }
}

/// An Ethernet address the way people write it.
fn mac(address: [u8; 6]) -> String {
    let parts: Vec<String> = address.iter().map(|byte| format!("{byte:02x}")).collect();
    parts.join(":")
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: [u8; 6] = [0x02, 0, 0, 0, 0, 0xa];
    const B: [u8; 6] = [0x02, 0, 0, 0, 0, 0xb];
    const C: [u8; 6] = [0x02, 0, 0, 0, 0, 0xc];
    const EVERYONE: [u8; 6] = [0xff; 6];

    fn frame(to: [u8; 6], from: [u8; 6], len: usize) -> Vec<u8> {
        let mut frame = vec![0; len];
        frame[..6].copy_from_slice(&to);
        frame[6..12].copy_from_slice(&from);
        frame[12..14].copy_from_slice(&[0x08, 0x00]);
        frame
    }

    fn ports(deliveries: &[Delivery]) -> Vec<usize> {
        deliveries.iter().map(|delivery| delivery.to).collect()
    }

    #[test]
    fn a_frame_for_an_unknown_address_goes_everywhere_else_and_a_known_one_to_its_port() {
        let mut switch = Switch::new(3, Seed(1));
        // Nobody has heard of B yet: the frame goes to both other ports.
        let flood = switch.send(0, frame(B, A, 64), 0);
        assert_eq!(ports(&flood), [1, 2]);
        // B answers from port 1. The switch knows A is on port 0 by now.
        let answer = switch.send(1, frame(A, B, 64), 0);
        assert_eq!(ports(&answer), [0]);
        // And B on port 1.
        assert_eq!(ports(&switch.send(0, frame(B, A, 64), 0)), [1]);
        // A frame for everyone always goes everywhere else.
        assert_eq!(ports(&switch.send(2, frame(EVERYONE, C, 64), 0)), [0, 1]);
        assert_eq!(switch.traffic().frames, 4);
        assert_eq!(switch.traffic().copies, 6);
    }

    #[test]
    fn a_frame_for_an_address_on_its_own_port_goes_nowhere() {
        let mut switch = Switch::new(2, Seed(1));
        switch.send(0, frame(EVERYONE, A, 64), 0);
        switch.send(0, frame(EVERYONE, B, 64), 0);
        // Both A and B were seen on port 0, so a frame between them never leaves it.
        assert!(switch.send(0, frame(B, A, 64), 0).is_empty());
        assert_eq!(switch.traffic().unwanted, 1);
        assert!(switch.journal().last().expect("a line").ends_with("to nobody"));
    }

    #[test]
    fn a_frame_arrives_after_its_delay_with_its_bytes() {
        let mut switch = Switch::new(2, Seed(1));
        let sent = frame(B, A, 100);
        let delivery = switch.send(0, sent.clone(), 1_000_000)[0];
        let delay = delivery.at_ns - 1_000_000;
        assert!((DELAY_NS.0..DELAY_NS.0 + DELAY_NS.1).contains(&delay), "{delay}");
        assert_eq!(switch.on_the_way(), 1);

        assert_eq!(switch.arrive(delivery.id, delivery.at_ns), Some((1, sent)));
        assert_eq!(switch.on_the_way(), 0);
        // A frame arrives once.
        assert_eq!(switch.arrive(delivery.id, delivery.at_ns), None);
        assert_eq!(switch.traffic().arrived, 1);
    }

    #[test]
    fn frames_on_one_path_never_overtake_each_other() {
        let mut switch = Switch::new(2, Seed(3));
        // Many frames sent at the same moment: every delay is drawn anew, and still each
        // arrives no earlier than the one before.
        let arrivals: Vec<u64> =
            (0..200).map(|_| switch.send(0, frame(B, A, 64), 5_000)[0].at_ns).collect();
        assert!(arrivals.windows(2).all(|pair| pair[0] <= pair[1]));
        // The other direction is another path, with its own order.
        let back = switch.send(1, frame(A, B, 64), 5_000)[0].at_ns;
        assert!(back < *arrivals.last().expect("200 frames"));
    }

    #[test]
    fn the_same_seed_gives_the_same_delays_and_journal_and_another_seed_others() {
        let run = |seed: u64| {
            let mut switch = Switch::new(2, Seed(seed));
            let mut arrivals = Vec::new();
            for round in 0..20u64 {
                let now_ns = round * 1_000_000;
                let delivery = switch.send(0, frame(B, A, 64), now_ns)[0];
                arrivals.push(delivery.at_ns - now_ns);
                switch.arrive(delivery.id, delivery.at_ns);
            }
            (arrivals, switch.journal().to_vec(), switch.state().finish())
        };
        assert_eq!(run(7), run(7));
        let (delays, journal, state) = run(7);
        let (other_delays, other_journal, other_state) = run(8);
        assert_ne!(delays, other_delays);
        assert_ne!(journal, other_journal);
        assert_ne!(state, other_state);
        assert!(delays.iter().any(|delay| *delay != delays[0]), "each delay is drawn");
    }

    #[test]
    fn what_is_no_frame_is_dropped_and_said() {
        let mut switch = Switch::new(2, Seed(1));
        assert!(switch.send(0, vec![0; 13], 0).is_empty());
        assert!(switch.send(0, vec![0; FRAME_MAX + 1], 0).is_empty());
        assert!(switch.send(5, frame(B, A, 64), 0).is_empty(), "no such port");
        assert_eq!(switch.traffic().refused, 2);
        assert_eq!(switch.journal().len(), 2);
        assert!(switch.journal()[0].contains("no frame"));
        // The largest and the smallest frame do go through.
        assert_eq!(switch.send(0, frame(B, A, FRAME_MAX), 0).len(), 1);
        assert_eq!(switch.send(0, frame(B, A, FRAME_MIN), 0).len(), 1);
    }

    #[test]
    fn the_journal_names_every_frame_and_every_arrival() {
        let mut switch = Switch::new(2, Seed(1));
        let delivery = switch.send(0, frame(B, A, 64), 10)[0];
        switch.arrive(delivery.id, delivery.at_ns);
        let journal = switch.journal();
        assert_eq!(journal.len(), 2);
        assert!(
            journal[0].starts_with(
                "t=10 port 0 sends 64 bytes 02:00:00:00:00:0a>02:00:00:00:00:0b type 0800 frame "
            ),
            "{}",
            journal[0]
        );
        assert!(
            journal[0].ends_with(&format!("to port 1 as packet 0, due t={}", delivery.at_ns)),
            "{}",
            journal[0]
        );
        assert_eq!(journal[1], format!("t={} packet 0 arrives at port 1", delivery.at_ns));
    }

    #[test]
    fn a_group_address_is_never_learned() {
        let mut switch = Switch::new(3, Seed(1));
        // A frame that claims to come from a group address teaches the switch nothing.
        switch.send(0, frame(B, EVERYONE, 64), 0);
        assert_eq!(ports(&switch.send(1, frame(EVERYONE, B, 64), 0)), [0, 2]);
    }
}
