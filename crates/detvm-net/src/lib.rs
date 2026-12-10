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
//! Left alone it loses nothing, duplicates nothing and reorders nothing.
//!
//! **Faults** (milestone M9) are what it does when it is not left alone. While a fault is
//! on ([`Switch::set_fault`]), each copy of a frame meets its fate on the way in:
//!
//! - **Partition.** The ports are on two sides, and no copy crosses from one to the other.
//! - **Drop.** A share of the copies is lost.
//! - **Duplicate.** A share of the copies is sent on twice, and the second one takes its
//!   own time.
//! - **Delay.** Every copy takes a fixed time longer.
//! - **Reorder.** A share of the copies is held back, by up to [`HELD_BACK_NS`], and is
//!   left out of the rule that frames on one path arrive in order: what is sent after it
//!   may arrive before it.
//!
//! Which copies, the run's seed decides, from a row of numbers of its own. Nothing draws
//! from that row while no fault is on, so a run without faults is the run it always was.
//! A copy that is lost never gets a number and never arrives: the journal says where it
//! went.
//!
//! **The journal.** Every frame that comes in and every arrival is one line of the
//! switch's journal, with its time. Two runs with the same seed give the same journal,
//! and it is part of what a twin check compares.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use detvm_core::faults::NetFault;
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
/// What the fates are derived for: which copies a fault loses, doubles or holds back.
const FATES: &str = "detvm 2026: the fates of frames in the switch under a fault";
/// The longest a copy is held back by a fault that reorders, in nanoseconds: more than
/// the longest a frame is on its way, so that a copy held back can be passed by several
/// that were sent after it.
pub const HELD_BACK_NS: u64 = 1_000_000;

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
    /// Copies a fault lost: dropped, stopped at a partition, or on their way when the
    /// machine lost its power.
    pub lost: u64,
    /// Copies a fault sent on a second time. Each is one of `copies` too.
    pub doubled: u64,
    /// Copies a fault held back, so that later ones may pass them.
    pub held_back: u64,
}

/// The faults that are on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Faults {
    /// How many of a hundred copies are lost.
    drop: u8,
    /// How many of a hundred are sent on twice.
    duplicate: u8,
    /// How many of a hundred are held back.
    reorder: u8,
    /// How much longer every copy takes.
    delay_ns: u64,
    /// The ports on one side of a partition, one bit each. Zero is no partition.
    partition: u64,
}

impl Faults {
    /// Whether a partition keeps a copy from port `from` out of port `to`.
    fn parts(&self, from: usize, to: usize) -> bool {
        let side = |port: usize| port < 64 && self.partition >> port & 1 == 1;
        self.partition != 0 && side(from) != side(to)
    }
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
    /// The faults that are on.
    faults: Faults,
    /// Where the fates of copies come from while a fault is on.
    fates: Stream,
}

impl Switch {
    /// From here on the frames take as long as `seed` says, from its first draw, and
    /// faults fall as it says. For a branch of a run.
    pub fn reseed(&mut self, seed: Seed) {
        self.delays = Stream::new(seed, PURPOSE);
        self.fates = Stream::new(seed, FATES);
    }

    /// Turns a fault on, at virtual time `now_ns`. A second fault of the same kind takes
    /// the place of the first.
    pub fn set_fault(&mut self, fault: NetFault, now_ns: u64) {
        match fault {
            NetFault::Drop { percent } => self.faults.drop = percent.min(100),
            NetFault::Duplicate { percent } => self.faults.duplicate = percent.min(100),
            NetFault::Reorder { percent } => self.faults.reorder = percent.min(100),
            NetFault::Delay { ns } => self.faults.delay_ns = ns,
            NetFault::Partition { side } => self.faults.partition = side,
        }
        self.note(format!("t={now_ns} fault on: {fault}"));
    }

    /// Turns a kind of fault off, at virtual time `now_ns`: the kind `fault` is of.
    pub fn clear_fault(&mut self, fault: NetFault, now_ns: u64) {
        let kind = match fault {
            NetFault::Drop { .. } => {
                self.faults.drop = 0;
                "drop"
            }
            NetFault::Duplicate { .. } => {
                self.faults.duplicate = 0;
                "duplicate"
            }
            NetFault::Reorder { .. } => {
                self.faults.reorder = 0;
                "reorder"
            }
            NetFault::Delay { .. } => {
                self.faults.delay_ns = 0;
                "delay"
            }
            NetFault::Partition { .. } => {
                self.faults.partition = 0;
                "partition"
            }
        };
        self.note(format!("t={now_ns} fault off: {kind}"));
    }

    /// The machine the cards are in lost its power, at virtual time `now_ns`: the frames
    /// on their way arrive nowhere. What the switch has learned stays, as do the faults
    /// that are on and the rows it draws from. Returns how many frames were lost.
    pub fn power_cut(&mut self, now_ns: u64) -> usize {
        let lost = std::mem::take(&mut self.on_the_way).len();
        self.traffic.lost += lost as u64;
        self.note(format!(
            "t={now_ns} the machine lost its power: {lost} packets on their way are lost"
        ));
        lost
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
            faults: Faults::default(),
            fates: Stream::new(seed, FATES),
        }
    }

    /// Whether a copy meets a fate that so many of a hundred meet. Nothing is drawn for a
    /// fate that none meets.
    fn fated(&mut self, percent: u8) -> bool {
        percent > 0 && self.fates.below(100) < u64::from(percent)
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
            // The faults, each in its turn. A copy that is lost gets no number.
            if self.faults.parts(from, to) {
                self.traffic.lost += 1;
                self.note(format!("{what} to port {to}: lost, a partition is between them"));
                continue;
            }
            if self.fated(self.faults.drop) {
                self.traffic.lost += 1;
                self.note(format!("{what} to port {to}: lost"));
                continue;
            }
            let times = if self.fated(self.faults.duplicate) { 2 } else { 1 };
            for time in 0..times {
                let delay_ns = DELAY_NS.0 + self.delays.below(DELAY_NS.1) + self.faults.delay_ns;
                let path = from * self.ports + to;
                let held_back = self.fated(self.faults.reorder);
                let at_ns = if held_back {
                    // Later, and outside the order of its path: what is sent after it
                    // may arrive first.
                    now_ns + delay_ns + 1 + self.fates.below(HELD_BACK_NS)
                } else {
                    // No overtaking on one path: a frame arrives no earlier than the one
                    // before it.
                    let at_ns = (now_ns + delay_ns).max(self.last_arrival_ns[path]);
                    self.last_arrival_ns[path] = at_ns;
                    at_ns
                };
                let id = self.next_id;
                self.next_id += 1;
                self.on_the_way.insert(id, (to, frame.clone()));
                self.traffic.copies += 1;
                self.traffic.doubled += u64::from(time > 0);
                self.traffic.held_back += u64::from(held_back);
                let fate = match (time > 0, held_back) {
                    (false, false) => "",
                    (true, false) => ", a second time",
                    (false, true) => ", held back",
                    (true, true) => ", a second time, held back",
                };
                self.note(format!("{what} to port {to} as packet {id}, due t={at_ns}{fate}"));
                deliveries.push(Delivery { id, to, at_ns });
            }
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
        bytes = bytes
            .name("faults: drop, duplicate, reorder, delay, partition")
            .u64(u64::from(self.faults.drop))
            .u64(u64::from(self.faults.duplicate))
            .u64(u64::from(self.faults.reorder))
            .u64(self.faults.delay_ns)
            .u64(self.faults.partition);
        for (index, word) in self.fates.state().into_iter().enumerate() {
            bytes = bytes.name(format!("fate generator word {index}")).u64(word);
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

    /// A switch of three ports that has learned where A, B and C are.
    fn learned(seed: u64) -> Switch {
        let mut switch = Switch::new(3, Seed(seed));
        for (port, address) in [A, B, C].into_iter().enumerate() {
            for delivery in switch.send(port, frame(EVERYONE, address, 64), 0) {
                switch.arrive(delivery.id, delivery.at_ns);
            }
        }
        switch
    }

    /// Done-when 1 of milestone M9, at the switch: a dropped frame never reaches the
    /// other port. It gets no number, nothing is on its way, and the journal says so.
    #[test]
    fn a_dropped_frame_goes_nowhere_and_the_journal_says_so() {
        let mut switch = learned(1);
        let before = switch.traffic();
        switch.set_fault(NetFault::Drop { percent: 100 }, 1_000);
        assert!(switch.send(0, frame(B, A, 64), 2_000).is_empty());
        assert_eq!(switch.on_the_way(), 0);
        let traffic = switch.traffic();
        assert_eq!((traffic.lost, traffic.copies), (1, before.copies));
        let journal = switch.journal();
        assert_eq!(journal[journal.len() - 2], "t=1000 fault on: drop 100%");
        assert!(journal[journal.len() - 1].ends_with(" to port 1: lost"), "{:?}", journal.last());

        // With the fault off the next frame arrives.
        switch.clear_fault(NetFault::Drop { percent: 0 }, 3_000);
        let delivery = switch.send(0, frame(B, A, 64), 4_000)[0];
        assert!(switch.arrive(delivery.id, delivery.at_ns).is_some());
        assert_eq!(switch.journal()[switch.journal().len() - 3], "t=3000 fault off: drop");
    }

    #[test]
    fn a_share_of_the_frames_is_dropped_and_the_seed_says_which() {
        let fates = |seed: u64| -> Vec<bool> {
            let mut switch = learned(seed);
            switch.set_fault(NetFault::Drop { percent: 30 }, 0);
            (0..400)
                .map(|round| switch.send(0, frame(B, A, 64), round * 1_000).is_empty())
                .collect()
        };
        let one = fates(2);
        let dropped = one.iter().filter(|dropped| **dropped).count();
        assert!((80..=160).contains(&dropped), "{dropped} of 400 were dropped at 30%");
        assert_eq!(fates(2), one);
        assert_ne!(fates(3), one);
    }

    #[test]
    fn nothing_crosses_a_partition_and_everything_else_goes_through() {
        let mut switch = learned(4);
        // Port 0 on one side, ports 1 and 2 on the other.
        switch.set_fault(NetFault::Partition { side: 0b001 }, 0);
        assert!(switch.send(0, frame(B, A, 64), 10).is_empty());
        assert!(switch.send(2, frame(A, C, 64), 10).is_empty());
        assert_eq!(ports(&switch.send(1, frame(C, B, 64), 10)), [2]);
        // A frame for everyone reaches whoever is on the sender's side.
        assert_eq!(ports(&switch.send(1, frame(EVERYONE, B, 64), 10)), [2]);
        assert!(switch.send(0, frame(EVERYONE, A, 64), 10).is_empty());
        assert_eq!(switch.traffic().lost, 5);
        let said = &switch.journal()[switch.journal().len() - 1];
        assert!(said.ends_with(": lost, a partition is between them"), "{said}");

        switch.clear_fault(NetFault::Partition { side: 0 }, 20);
        assert_eq!(ports(&switch.send(0, frame(B, A, 64), 30)), [1]);
    }

    #[test]
    fn a_duplicated_frame_arrives_twice_with_the_same_bytes() {
        let mut switch = learned(5);
        switch.set_fault(NetFault::Duplicate { percent: 100 }, 0);
        let sent = frame(B, A, 200);
        let deliveries = switch.send(0, sent.clone(), 1_000);
        assert_eq!(ports(&deliveries), [1, 1]);
        assert_ne!(deliveries[0].id, deliveries[1].id);
        // In order, like any two frames on one path.
        assert!(deliveries[0].at_ns <= deliveries[1].at_ns);
        for delivery in deliveries {
            assert_eq!(switch.arrive(delivery.id, delivery.at_ns), Some((1, sent.clone())));
        }
        assert_eq!(switch.traffic().doubled, 1);
        let lines = switch.journal();
        assert!(lines[lines.len() - 3].ends_with(", a second time"), "{}", lines[lines.len() - 3]);
    }

    #[test]
    fn a_delayed_frame_takes_that_much_longer_and_no_more() {
        let extra = 5_000_000;
        let mut plain = learned(6);
        let mut slow = learned(6);
        slow.set_fault(NetFault::Delay { ns: extra }, 0);
        for round in 0..20u64 {
            // Far enough apart, and far enough from the frames the switch learned by,
            // that no frame waits for the one before it.
            let now_ns = (round + 1) * 1_000_000_000;
            let on_time = plain.send(0, frame(B, A, 64), now_ns)[0];
            let late = slow.send(0, frame(B, A, 64), now_ns)[0];
            assert_eq!(late.at_ns, on_time.at_ns + extra, "round {round}");
        }
    }

    /// When each of `count` frames from A to B arrives, sent 10 microseconds apart.
    fn arrivals(switch: &mut Switch, count: u64) -> Vec<u64> {
        (0..count).map(|round| switch.send(0, frame(B, A, 64), round * 10_000)[0].at_ns).collect()
    }

    #[test]
    fn only_under_the_fault_does_a_frame_arrive_before_one_that_was_sent_earlier() {
        let in_order = |arrivals: &[u64]| arrivals.windows(2).all(|pair| pair[0] <= pair[1]);
        assert!(in_order(&arrivals(&mut learned(7), 300)));

        let mut switch = learned(7);
        switch.set_fault(NetFault::Reorder { percent: 20 }, 0);
        let reordered = arrivals(&mut switch, 300);
        assert!(!in_order(&reordered), "300 frames with one in five held back arrived in order");
        let held_back = switch.traffic().held_back;
        assert!((30..=100).contains(&held_back), "{held_back} of 300 were held back at 20%");
        // Held back, and not for ever.
        for (round, at_ns) in reordered.iter().enumerate() {
            let sent = round as u64 * 10_000;
            assert!(*at_ns <= sent + DELAY_NS.0 + DELAY_NS.1 + HELD_BACK_NS + 300 * DELAY_NS.1);
        }
        // The frames that were not held back are still in order among themselves. The
        // journal's last 300 lines of frames sent on are theirs, one each.
        let sent: Vec<&String> =
            switch.journal().iter().filter(|line| line.contains(" due t=")).collect();
        let kept: Vec<u64> = sent[sent.len() - 300..]
            .iter()
            .zip(&reordered)
            .filter(|(line, _)| !line.ends_with(", held back"))
            .map(|(_, at_ns)| *at_ns)
            .collect();
        assert_eq!(kept.len() as u64, 300 - held_back);
        assert!(in_order(&kept));
    }

    #[test]
    fn a_power_cut_loses_the_frames_that_are_on_their_way() {
        let mut switch = learned(8);
        let first = switch.send(0, frame(B, A, 64), 100)[0];
        let second = switch.send(1, frame(C, B, 64), 100)[0];
        assert_eq!(switch.power_cut(150), 2);
        assert_eq!(switch.on_the_way(), 0);
        assert_eq!(switch.arrive(first.id, first.at_ns), None);
        assert_eq!(switch.arrive(second.id, second.at_ns), None);
        assert_eq!(switch.traffic().lost, 2);
        let said = &switch.journal()[switch.journal().len() - 1];
        assert_eq!(said, "t=150 the machine lost its power: 2 packets on their way are lost");
        // What the switch had learned, it still knows.
        assert_eq!(ports(&switch.send(0, frame(B, A, 64), 200)), [1]);
    }

    /// A run without faults draws nothing from the row of fates: a fault that came and
    /// went with no frame under it leaves the generators where they were.
    #[test]
    fn nothing_is_drawn_for_a_fault_that_no_frame_met() {
        let words = |fault: bool| {
            let mut switch = learned(9);
            if fault {
                switch.set_fault(NetFault::Drop { percent: 50 }, 5);
                switch.clear_fault(NetFault::Drop { percent: 50 }, 6);
            }
            let deliveries: Vec<Delivery> =
                (0..20).flat_map(|round| switch.send(0, frame(B, A, 64), round * 1_000)).collect();
            (deliveries, switch.fates, switch.delays)
        };
        assert_eq!(words(true), words(false));
        // And a fault that is on shows in the state, with nothing sent under it.
        let mut on = learned(9);
        on.set_fault(NetFault::Delay { ns: 1 }, 0);
        on.journal = learned(9).journal;
        on.history = learned(9).history;
        assert_ne!(on.state().finish(), learned(9).state().finish());
    }
}
