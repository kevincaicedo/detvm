//! The network card: a virtio network device.
//!
//! It has two queues. On the transmit queue a chain is one frame the guest sends: a small
//! header, then the frame. On the receive queue the guest keeps empty buffers ready, and
//! the device fills one per frame that arrives.
//!
//! The card knows nothing about where frames go. What the guest sends is handed to the
//! caller, which gives it to the switch. What the switch delivers is handed to
//! [`Card::receive`].
//!
//! No feature that saves work is offered: no checksums left to the device, no frames
//! larger than the wire allows. The guest's kernel computes every checksum itself and
//! sends frames as they would be on a wire, which is what a switch that will later drop
//! and reorder them needs.

use std::collections::VecDeque;

use detvm_core::StateBytes;
use detvm_core::memory::Memory;

use super::Transport;
use super::queue::Broken;

/// virtio's number for a network card.
const DEVICE_ID: u32 = 1;
/// Feature: the card's address is in its configuration.
const MAC: u64 = 1 << 5;
/// The queue the guest keeps empty buffers on.
pub const RECEIVE: usize = 0;
/// The queue the guest sends on.
pub const TRANSMIT: usize = 1;
/// The header in front of every frame, both ways. With no feature offered it is all zeroes
/// but for one field.
const HEADER_LEN: usize = 12;
/// Where in the header the count of buffers a received frame took is. Always one here.
const HEADER_BUFFERS: usize = 10;
/// The largest frame a card passes on: an Ethernet frame with a VLAN tag.
pub const FRAME_MAX: usize = 1518;
/// The smallest thing that is a frame at all: two addresses and a type.
pub const FRAME_MIN: usize = 14;
/// How many arrived frames a card keeps while the guest has no buffer free. A real card's
/// ring is about this long. A frame that arrives when it is full is lost, and counted.
const HELD_MAX: usize = 256;

/// The address of card number `index`. The first byte marks it as one that an
/// administrator chose, not a manufacturer, so it collides with no real card.
#[must_use]
pub fn address(index: usize) -> [u8; 6] {
    [0x02, b'D', b'T', b'V', b'M', index as u8]
}

/// How many frames went through a card.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Traffic {
    /// Frames the guest sent.
    pub sent: u64,
    /// Frames delivered to the guest.
    pub received: u64,
    /// Frames lost because the guest had no buffer free and the card was already holding
    /// all it can.
    pub lost: u64,
    /// The most frames the card ever held at once.
    pub most_held: usize,
}

/// One network card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    /// The device's registers and its two queues.
    pub transport: Transport,
    address: [u8; 6],
    /// Frames that arrived while the guest had no buffer free, oldest first.
    held: VecDeque<Vec<u8>>,
    traffic: Traffic,
}

impl Card {
    /// Card number `index` of a machine.
    #[must_use]
    pub fn new(index: usize) -> Self {
        Self {
            transport: Transport::new(DEVICE_ID, MAC, 2),
            address: address(index),
            held: VecDeque::new(),
            traffic: Traffic::default(),
        }
    }

    /// How many frames went through the card.
    #[must_use]
    pub fn traffic(&self) -> Traffic {
        self.traffic
    }

    /// The machine lost its power: the card is what it is at power-on, with no driver
    /// and no frame held. Its address and what it counted stay.
    pub fn power_cut(&mut self) {
        self.transport = Transport::new(DEVICE_ID, MAC, 2);
        self.held.clear();
    }

    /// The device's own configuration, read byte by byte from `offset`: the card's address.
    pub fn config(&self, offset: u64, data: &mut [u8]) {
        for (at, byte) in (offset..).zip(data.iter_mut()) {
            *byte =
                usize::try_from(at).ok().and_then(|at| self.address.get(at)).copied().unwrap_or(0);
        }
    }

    /// The driver announced something on `queue`. On the transmit queue: returns the
    /// frames the guest sent, in order. On the receive queue: the guest has new buffers,
    /// so frames the card was holding go to it.
    pub fn notify(&mut self, queue: usize, memory: &dyn Memory) -> Vec<Vec<u8>> {
        let result = match queue {
            TRANSMIT => self.transmit(memory),
            _ => self.deliver_held(memory).map(|()| Vec::new()),
        };
        result.unwrap_or_else(|_| {
            self.transport.fail();
            Vec::new()
        })
    }

    fn transmit(&mut self, memory: &dyn Memory) -> Result<Vec<Vec<u8>>, Broken> {
        let mut frames = Vec::new();
        while let Some(chain) = self.transport.queues[TRANSMIT].take(memory)? {
            let mut bytes = chain.read(memory)?;
            self.transport.queues[TRANSMIT].give_back(memory, chain.head, 0)?;
            if bytes.len() < HEADER_LEN {
                return Err(Broken::BadLayout);
            }
            bytes.drain(..HEADER_LEN);
            self.traffic.sent += 1;
            frames.push(bytes);
        }
        if !frames.is_empty() && self.transport.queues[TRANSMIT].wants_interrupt(memory) {
            self.transport.interrupt();
        }
        Ok(frames)
    }

    /// A frame arrives for the guest. It goes into the guest's next free buffer, or waits
    /// in the card for one.
    pub fn receive(&mut self, frame: Vec<u8>, memory: &dyn Memory) {
        if self.held.len() >= HELD_MAX {
            self.traffic.lost += 1;
            return;
        }
        self.held.push_back(frame);
        self.traffic.most_held = self.traffic.most_held.max(self.held.len());
        if self.deliver_held(memory).is_err() {
            self.transport.fail();
        }
    }

    /// Moves held frames into the guest's buffers, oldest first, while there are both.
    fn deliver_held(&mut self, memory: &dyn Memory) -> Result<(), Broken> {
        if !self.transport.driver_ok() {
            return Ok(());
        }
        let mut delivered = false;
        while !self.held.is_empty() {
            let Some(chain) = self.transport.queues[RECEIVE].take(memory)? else { break };
            let Some(frame) = self.held.pop_front() else { break };
            let mut bytes = vec![0; HEADER_LEN];
            bytes[HEADER_BUFFERS..].copy_from_slice(&1u16.to_le_bytes());
            bytes.extend_from_slice(&frame);
            // A buffer too small for the frame: the driver set its buffers up wrongly.
            chain.write(memory, &bytes)?;
            self.transport.queues[RECEIVE].give_back(memory, chain.head, bytes.len() as u32)?;
            self.traffic.received += 1;
            delivered = true;
        }
        if delivered && self.transport.queues[RECEIVE].wants_interrupt(memory) {
            self.transport.interrupt();
        }
        Ok(())
    }

    /// The driver reset the device: frames the card was holding are gone, as when a real
    /// card is reset.
    pub fn reset(&mut self) {
        self.held.clear();
    }

    /// The device's state for the state hash.
    #[must_use]
    pub fn state(&self) -> StateBytes {
        let mut bytes = self
            .transport
            .state()
            .name("address")
            .raw(&self.address)
            .name("frames sent")
            .u64(self.traffic.sent)
            .name("frames received")
            .u64(self.traffic.received)
            .name("frames lost")
            .u64(self.traffic.lost)
            .name("frames held")
            .u64(self.held.len() as u64);
        for (index, frame) in self.held.iter().enumerate() {
            bytes = bytes.name(format!("held frame {index}")).bytes(frame);
        }
        bytes
    }
}

#[cfg(test)]
mod tests {
    use detvm_core::VecMemory;

    use super::super::queue::driver::Driver;
    use super::super::{NOTIFY, Wrote, bring_up};
    use super::*;

    struct Guest {
        card: Card,
        receive: Driver,
        transmit: Driver,
        memory: VecMemory,
    }

    fn started() -> Guest {
        let memory = VecMemory::new(0x100000);
        let receive = Driver::new(0x1000, 8);
        let transmit = Driver::new(0x40000, 8);
        let mut card = Card::new(3);
        bring_up(&mut card.transport, &[receive, transmit]);
        Guest { card, receive, transmit, memory }
    }

    fn frame(len: usize, mark: u8) -> Vec<u8> {
        (0..len).map(|at| mark.wrapping_add(at as u8)).collect()
    }

    #[test]
    fn what_the_guest_sends_comes_out_without_its_header_in_order() {
        let mut guest = started();
        let first = frame(60, 1);
        let second = frame(1514, 2);
        // The header and the frame in one buffer, and in two.
        let together = [vec![0; HEADER_LEN], first.clone()].concat();
        guest.transmit.offer(&guest.memory, &[&together], &[]);
        guest.transmit.offer(&guest.memory, &[&[0; HEADER_LEN], &second], &[]);
        assert_eq!(guest.card.transport.write(NOTIFY, 1), Wrote::Notify(1));
        let sent = guest.card.notify(TRANSMIT, &guest.memory);
        assert_eq!(sent, [first, second]);
        // Both chains are handed back at once: sending takes the card no time.
        assert_eq!(guest.transmit.handed_back(&guest.memory).len(), 2);
        assert!(guest.card.transport.interrupting());
        assert_eq!(guest.card.traffic().sent, 2);
    }

    #[test]
    fn an_arriving_frame_fills_the_guests_next_buffer_behind_a_header() {
        let mut guest = started();
        let (head, buffers) = guest.receive.offer(&guest.memory, &[], &[1536]);
        let arriving = frame(98, 7);
        guest.card.receive(arriving.clone(), &guest.memory);

        assert_eq!(guest.receive.handed_back(&guest.memory), [(head, (HEADER_LEN + 98) as u32)]);
        let mut got = vec![0; HEADER_LEN + 98];
        assert!(guest.memory.read(buffers[0], &mut got));
        assert_eq!(got[..HEADER_BUFFERS], [0; HEADER_BUFFERS]);
        assert_eq!(got[HEADER_BUFFERS..HEADER_LEN], [1, 0], "one buffer was used");
        assert_eq!(got[HEADER_LEN..], arriving);
        assert!(guest.card.transport.interrupting());
        assert_eq!(guest.card.traffic().received, 1);
    }

    #[test]
    fn frames_wait_in_the_card_for_a_buffer_and_keep_their_order() {
        let mut guest = started();
        // Three frames arrive, and the guest has no buffer.
        for mark in 1..=3 {
            guest.card.receive(frame(64, mark), &guest.memory);
        }
        assert!(guest.receive.handed_back(&guest.memory).is_empty());
        assert!(!guest.card.transport.interrupting());
        assert_eq!(guest.card.traffic().most_held, 3);

        // The guest offers two buffers and says so: the two oldest frames go out.
        let (_, first) = guest.receive.offer(&guest.memory, &[], &[1536]);
        let (_, second) = guest.receive.offer(&guest.memory, &[], &[1536]);
        guest.card.transport.write(NOTIFY, 0);
        assert!(guest.card.notify(RECEIVE, &guest.memory).is_empty());
        assert_eq!(guest.receive.handed_back(&guest.memory).len(), 2);
        let mark_at = |addr: u64| {
            let mut byte = [0];
            assert!(guest.memory.read(addr + HEADER_LEN as u64, &mut byte));
            byte[0]
        };
        assert_eq!((mark_at(first[0]), mark_at(second[0])), (1, 2));
        // The third goes with the next frame's arrival, once there is a buffer, before it.
        let (_, third) = guest.receive.offer(&guest.memory, &[], &[1536]);
        guest.card.receive(frame(64, 4), &guest.memory);
        assert_eq!(mark_at(third[0]), 3);
        assert_eq!(guest.card.traffic().received, 3);
    }

    #[test]
    fn a_card_that_is_full_loses_the_frame_and_counts_it() {
        let mut guest = started();
        for _ in 0..HELD_MAX {
            guest.card.receive(frame(64, 0), &guest.memory);
        }
        assert_eq!(guest.card.traffic().lost, 0);
        guest.card.receive(frame(64, 0), &guest.memory);
        assert_eq!(guest.card.traffic().lost, 1);
        assert_eq!(guest.card.traffic().most_held, HELD_MAX);
    }

    #[test]
    fn a_card_whose_driver_is_not_ready_holds_what_arrives() {
        let mut card = Card::new(0);
        let memory = VecMemory::new(0x1000);
        card.receive(frame(64, 1), &memory);
        assert_eq!(card.traffic().received, 0);
        assert!(!card.transport.failed());
        card.reset();
        assert_eq!(card.state().finish(), Card::new(0).state().finish());
    }

    #[test]
    fn a_buffer_too_small_for_the_frame_stops_the_device() {
        let mut guest = started();
        guest.receive.offer(&guest.memory, &[], &[64]);
        guest.card.receive(frame(200, 1), &guest.memory);
        assert!(guest.card.transport.failed());
    }

    #[test]
    fn a_sent_chain_too_short_for_a_header_stops_the_device() {
        let mut guest = started();
        guest.transmit.offer(&guest.memory, &[&[0; 4]], &[]);
        guest.card.transport.write(NOTIFY, 1);
        assert!(guest.card.notify(TRANSMIT, &guest.memory).is_empty());
        assert!(guest.card.transport.failed());
    }

    #[test]
    fn each_card_has_its_own_address_in_its_configuration() {
        let card = Card::new(3);
        let mut config = [0xff; 8];
        card.config(0, &mut config);
        assert_eq!(config, [0x02, b'D', b'T', b'V', b'M', 3, 0, 0]);
        assert_ne!(address(0), address(1));
        // The bit that would make it a group address is clear.
        assert_eq!(address(0)[0] & 1, 0);
    }
}
