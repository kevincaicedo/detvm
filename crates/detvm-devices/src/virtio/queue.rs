//! A virtqueue: how a guest hands buffers to a device and gets them back.
//!
//! A queue is three tables in guest memory, all set up by the guest's driver:
//!
//! - **The descriptor table.** Each entry names one buffer: an address, a length, whether
//!   the device may write to it, and optionally the number of the next entry. Entries
//!   linked that way are one *chain*, which is one request.
//! - **The available ring**, written by the driver: the numbers of the chains it offers,
//!   and a count of how many it has offered since the start.
//! - **The used ring**, written by the device: the numbers of the chains it is done with,
//!   each with how many bytes it wrote, and a count of how many it has returned.
//!
//! Each side reads the other's count to see what is new. No lock, no call: the driver
//! tells the device to look (a write to a register, which is an exit), and the device
//! tells the driver to look (an interrupt).
//!
//! This is the "split" queue of the virtio specification, section 2.7, without indirect
//! descriptors and without event indexes: the two features are not offered.

use detvm_core::StateBytes;
use detvm_core::memory::{Memory, read_u16, read_u32, read_u64};

/// The most entries a queue may have. The driver may choose fewer.
pub const QUEUE_MAX: u16 = 256;

/// The size of one entry of the descriptor table.
const DESCRIPTOR_LEN: u64 = 16;
/// Descriptor flag: another entry follows, named by `next`.
const NEXT: u16 = 1;
/// Descriptor flag: the device may write to this buffer. Without it the device only reads.
const WRITE: u16 = 2;
/// Descriptor flag: the buffer holds more descriptors. Not offered, so never legal here.
const INDIRECT: u16 = 4;
/// Available-ring flag: the driver is polling and wants no interrupt for now.
const NO_INTERRUPT: u16 = 1;
/// The most bytes of one chain that are copied out of or into the guest. A guest can name
/// any lengths it likes in a chain. No request of a real driver comes near this.
pub const CHAIN_MAX_BYTES: usize = 8 << 20;

/// What a guest did wrong with a queue. A device that meets one stops and asks for a reset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Broken {
    /// A table, or a buffer, is not inside guest memory.
    OutsideMemory,
    /// The available ring offers more chains than the queue has entries.
    TooManyOffered,
    /// A chain names an entry the table does not have.
    BadEntry,
    /// A chain is longer than the table, so it loops.
    Loop,
    /// A chain uses a feature that was not offered.
    NotOffered,
    /// A buffer the device may write to comes before one it may only read.
    OutOfOrder,
    /// The buffers of a chain do not fit what the device has to do with them.
    BadLayout,
}

/// One buffer of a chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Buffer {
    /// Its guest physical address.
    pub addr: u64,
    /// Its length in bytes.
    pub len: u32,
}

/// One request: the buffers the device reads, then the buffers it writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chain {
    /// The number of the chain's first descriptor. It is the chain's name on the used ring.
    pub head: u16,
    /// The buffers the device may only read, in order.
    pub readable: Vec<Buffer>,
    /// The buffers the device may write to, in order.
    pub writable: Vec<Buffer>,
}

impl Chain {
    /// How many bytes the device may write.
    #[must_use]
    pub fn writable_len(&self) -> usize {
        self.writable.iter().map(|buffer| buffer.len as usize).sum()
    }

    /// Everything the device may read, as one run of bytes.
    ///
    /// # Errors
    ///
    /// Fails when a buffer is not inside guest memory, or the chain is larger than any
    /// request should be.
    pub fn read(&self, memory: &dyn Memory) -> Result<Vec<u8>, Broken> {
        let total: usize = self.readable.iter().map(|buffer| buffer.len as usize).sum();
        if total > CHAIN_MAX_BYTES {
            return Err(Broken::BadLayout);
        }
        let mut bytes = vec![0; total];
        let mut done = 0;
        for buffer in &self.readable {
            let end = done + buffer.len as usize;
            if !memory.read(buffer.addr, &mut bytes[done..end]) {
                return Err(Broken::OutsideMemory);
            }
            done = end;
        }
        Ok(bytes)
    }

    /// Writes `bytes` into the buffers the device may write to, from the start of the
    /// first one on, filling each before going to the next.
    ///
    /// # Errors
    ///
    /// Fails when the bytes do not fit, or a buffer is not inside guest memory.
    pub fn write(&self, memory: &dyn Memory, bytes: &[u8]) -> Result<(), Broken> {
        let mut rest = bytes;
        for buffer in &self.writable {
            if rest.is_empty() {
                break;
            }
            let (now, later) = rest.split_at(rest.len().min(buffer.len as usize));
            if !memory.write(buffer.addr, now) {
                return Err(Broken::OutsideMemory);
            }
            rest = later;
        }
        if rest.is_empty() { Ok(()) } else { Err(Broken::BadLayout) }
    }
}

/// One queue of a device: where the guest put its three tables, and how far each side has
/// got.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Queue {
    /// How many entries the driver chose. Zero until it does.
    pub size: u16,
    /// Whether the driver has finished setting the queue up.
    pub ready: bool,
    /// The address of the descriptor table.
    pub descriptors: u64,
    /// The address of the available ring: the driver's side.
    pub available: u64,
    /// The address of the used ring: the device's side.
    pub used: u64,
    /// How many chains the device has taken from the available ring.
    taken: u16,
    /// How many chains the device has put on the used ring.
    returned: u16,
}

impl Queue {
    /// Takes the next chain the driver offers, or `None` when it has offered nothing new or
    /// the queue is not set up.
    ///
    /// # Errors
    ///
    /// Fails when the guest's tables make no sense: see [`Broken`].
    pub fn take(&mut self, memory: &dyn Memory) -> Result<Option<Chain>, Broken> {
        if !self.ready || self.size == 0 {
            return Ok(None);
        }
        let offered = read_u16(memory, self.available + 2).ok_or(Broken::OutsideMemory)?;
        let waiting = offered.wrapping_sub(self.taken);
        if waiting == 0 {
            return Ok(None);
        }
        if waiting > self.size {
            return Err(Broken::TooManyOffered);
        }
        let slot = u64::from(self.taken % self.size);
        let head = read_u16(memory, self.available + 4 + 2 * slot).ok_or(Broken::OutsideMemory)?;

        let mut chain = Chain { head, readable: Vec::new(), writable: Vec::new() };
        let mut entry = head;
        // A chain can have at most as many entries as the table. More means a loop.
        for _ in 0..self.size {
            if entry >= self.size {
                return Err(Broken::BadEntry);
            }
            let at = self.descriptors + DESCRIPTOR_LEN * u64::from(entry);
            let addr = read_u64(memory, at).ok_or(Broken::OutsideMemory)?;
            let len = read_u32(memory, at + 8).ok_or(Broken::OutsideMemory)?;
            let flags = read_u16(memory, at + 12).ok_or(Broken::OutsideMemory)?;
            let next = read_u16(memory, at + 14).ok_or(Broken::OutsideMemory)?;
            if flags & INDIRECT != 0 {
                return Err(Broken::NotOffered);
            }
            let buffer = Buffer { addr, len };
            if flags & WRITE != 0 {
                chain.writable.push(buffer);
            } else if chain.writable.is_empty() {
                chain.readable.push(buffer);
            } else {
                return Err(Broken::OutOfOrder);
            }
            if flags & NEXT == 0 {
                self.taken = self.taken.wrapping_add(1);
                return Ok(Some(chain));
            }
            entry = next;
        }
        Err(Broken::Loop)
    }

    /// Whether the driver has offered a chain the device has not taken yet.
    #[must_use]
    pub fn has_work(&self, memory: &dyn Memory) -> bool {
        self.ready
            && self.size != 0
            && read_u16(memory, self.available + 2).is_some_and(|offered| offered != self.taken)
    }

    /// Hands a chain back to the driver: `written` is how many bytes the device wrote into
    /// it.
    ///
    /// # Errors
    ///
    /// Fails when the used ring is not inside guest memory.
    pub fn give_back(
        &mut self,
        memory: &dyn Memory,
        head: u16,
        written: u32,
    ) -> Result<(), Broken> {
        if self.size == 0 {
            return Err(Broken::BadEntry);
        }
        let slot = u64::from(self.returned % self.size);
        let at = self.used + 4 + 8 * slot;
        let mut element = [0; 8];
        element[..4].copy_from_slice(&u32::from(head).to_le_bytes());
        element[4..].copy_from_slice(&written.to_le_bytes());
        self.returned = self.returned.wrapping_add(1);
        // The element first, then the count that makes it visible.
        if memory.write(at, &element) && memory.write(self.used + 2, &self.returned.to_le_bytes()) {
            Ok(())
        } else {
            Err(Broken::OutsideMemory)
        }
    }

    /// Whether the driver wants an interrupt for what was handed back. A driver that is
    /// already looking at the queue says no, to save itself the interrupt.
    #[must_use]
    pub fn wants_interrupt(&self, memory: &dyn Memory) -> bool {
        read_u16(memory, self.available).is_none_or(|flags| flags & NO_INTERRUPT == 0)
    }

    /// How many chains the device has taken, and how many it has handed back.
    #[must_use]
    pub fn progress(&self) -> (u16, u16) {
        (self.taken, self.returned)
    }

    /// The queue's state for the state hash, with `name` in front of every field's name.
    pub fn state(&self, bytes: StateBytes, name: &str) -> StateBytes {
        bytes
            .name(format!("{name}: size"))
            .u64(u64::from(self.size))
            .name(format!("{name}: ready"))
            .bool(self.ready)
            .name(format!("{name}: descriptor table"))
            .u64(self.descriptors)
            .name(format!("{name}: available ring"))
            .u64(self.available)
            .name(format!("{name}: used ring"))
            .u64(self.used)
            .name(format!("{name}: chains taken"))
            .u64(u64::from(self.taken))
            .name(format!("{name}: chains handed back"))
            .u64(u64::from(self.returned))
    }
}

/// A driver's side of a queue, for tests: it lays the three tables out in memory and offers
/// chains, the way a guest's driver does.
#[cfg(test)]
pub(crate) mod driver {
    use super::*;

    /// Where the test driver keeps a queue's tables and its buffers.
    #[derive(Clone, Copy, Debug)]
    pub(crate) struct Driver {
        pub(crate) descriptors: u64,
        pub(crate) available: u64,
        pub(crate) used: u64,
        pub(crate) size: u16,
        next_descriptor: u16,
        offered: u16,
        seen: u16,
        next_buffer: u64,
    }

    impl Driver {
        /// A queue of `size` entries with its tables at `base`, and buffers after them.
        pub(crate) fn new(base: u64, size: u16) -> Self {
            Self {
                descriptors: base,
                available: base + 0x1000,
                used: base + 0x2000,
                size,
                next_descriptor: 0,
                offered: 0,
                seen: 0,
                next_buffer: base + 0x3000,
            }
        }

        /// Sets `queue` up the way the driver's writes to the device's registers would.
        pub(crate) fn set_up(&self, queue: &mut Queue) {
            queue.size = self.size;
            queue.descriptors = self.descriptors;
            queue.available = self.available;
            queue.used = self.used;
            queue.ready = true;
        }

        /// Offers one chain: buffers holding `readable`, then buffers of the lengths in
        /// `writable`. Returns the chain's head and the addresses of the writable buffers.
        pub(crate) fn offer(
            &mut self,
            memory: &dyn Memory,
            readable: &[&[u8]],
            writable: &[u32],
        ) -> (u16, Vec<u64>) {
            let head = self.next_descriptor;
            let total = readable.len() + writable.len();
            let mut addresses = Vec::new();
            for index in 0..total {
                let entry = self.next_descriptor;
                self.next_descriptor = (self.next_descriptor + 1) % self.size;
                let (len, flags) = if let Some(bytes) = readable.get(index) {
                    assert!(memory.write(self.next_buffer, bytes));
                    (bytes.len() as u32, 0)
                } else {
                    addresses.push(self.next_buffer);
                    (writable[index - readable.len()], WRITE)
                };
                let last = index + 1 == total;
                let flags = if last { flags } else { flags | NEXT };
                let mut descriptor = [0; 16];
                descriptor[..8].copy_from_slice(&self.next_buffer.to_le_bytes());
                descriptor[8..12].copy_from_slice(&len.to_le_bytes());
                descriptor[12..14].copy_from_slice(&flags.to_le_bytes());
                descriptor[14..].copy_from_slice(&self.next_descriptor.to_le_bytes());
                assert!(memory.write(self.descriptors + 16 * u64::from(entry), &descriptor));
                self.next_buffer += u64::from(len.max(1)).next_multiple_of(16);
            }
            let slot = u64::from(self.offered % self.size);
            assert!(memory.write(self.available + 4 + 2 * slot, &head.to_le_bytes()));
            self.offered = self.offered.wrapping_add(1);
            assert!(memory.write(self.available + 2, &self.offered.to_le_bytes()));
            (head, addresses)
        }

        /// The chains the device has handed back since the last look: head and bytes
        /// written.
        pub(crate) fn handed_back(&mut self, memory: &dyn Memory) -> Vec<(u16, u32)> {
            let returned = read_u16(memory, self.used + 2).expect("the used ring is in memory");
            let mut chains = Vec::new();
            while self.seen != returned {
                let at = self.used + 4 + 8 * u64::from(self.seen % self.size);
                let head = read_u32(memory, at).expect("in memory") as u16;
                let written = read_u32(memory, at + 4).expect("in memory");
                chains.push((head, written));
                self.seen = self.seen.wrapping_add(1);
            }
            chains
        }

        /// Says whether the driver wants interrupts.
        pub(crate) fn want_interrupts(&self, memory: &dyn Memory, wanted: bool) {
            let flags: u16 = if wanted { 0 } else { NO_INTERRUPT };
            assert!(memory.write(self.available, &flags.to_le_bytes()));
        }
    }
}

#[cfg(test)]
mod tests {
    use detvm_core::VecMemory;

    use super::driver::Driver;
    use super::*;

    fn queue_with_driver(memory: &VecMemory) -> (Queue, Driver) {
        let _ = memory;
        let driver = Driver::new(0x1000, 8);
        let mut queue = Queue::default();
        driver.set_up(&mut queue);
        (queue, driver)
    }

    #[test]
    fn a_chain_comes_out_with_its_readable_buffers_before_its_writable_ones() {
        let memory = VecMemory::new(0x10000);
        let (mut queue, mut driver) = queue_with_driver(&memory);
        assert_eq!(queue.take(&memory), Ok(None), "nothing offered yet");
        assert!(!queue.has_work(&memory));

        let (head, writable) = driver.offer(&memory, &[b"head", b"er"], &[4, 2]);
        assert!(queue.has_work(&memory));
        let chain = queue.take(&memory).expect("a sound queue").expect("one chain");
        assert_eq!(chain.head, head);
        assert_eq!(chain.read(&memory), Ok(b"header".to_vec()));
        assert_eq!(chain.writable_len(), 6);
        assert_eq!(queue.take(&memory), Ok(None), "it is taken once");

        // What the device writes fills the first buffer, then the second.
        chain.write(&memory, b"answer").expect("it fits");
        let mut first = [0; 4];
        let mut second = [0; 2];
        assert!(memory.read(writable[0], &mut first) && memory.read(writable[1], &mut second));
        assert_eq!((&first, &second), (b"answ", b"er"));
        assert_eq!(chain.write(&memory, b"too long"), Err(Broken::BadLayout));

        queue.give_back(&memory, chain.head, 6).expect("the used ring is in memory");
        assert_eq!(driver.handed_back(&memory), [(head, 6)]);
        assert_eq!(queue.progress(), (1, 1));
    }

    #[test]
    fn chains_come_out_in_the_order_they_were_offered_and_the_counts_wrap() {
        let memory = VecMemory::new(0x80000);
        let (mut queue, mut driver) = queue_with_driver(&memory);
        // Far more chains than the queue has entries, a few at a time: the rings are used
        // round and round, and the 16-bit counts go past the queue's size many times.
        let mut expected = Vec::new();
        let mut got = Vec::new();
        for round in 0u32..100 {
            for item in 0..3u32 {
                let text = format!("{round}-{item}");
                let (head, _) = driver.offer(&memory, &[text.as_bytes()], &[]);
                expected.push((head, text));
            }
            while let Some(chain) = queue.take(&memory).expect("a sound queue") {
                let text =
                    String::from_utf8(chain.read(&memory).expect("in memory")).expect("text");
                got.push((chain.head, text));
                queue.give_back(&memory, chain.head, 0).expect("in memory");
            }
            assert_eq!(driver.handed_back(&memory).len(), 3);
        }
        assert_eq!(got, expected);
        assert_eq!(queue.progress(), (300, 300));
    }

    #[test]
    fn a_queue_that_is_not_ready_gives_nothing() {
        let memory = VecMemory::new(0x10000);
        let (mut queue, mut driver) = queue_with_driver(&memory);
        driver.offer(&memory, &[b"x"], &[]);
        queue.ready = false;
        assert_eq!(queue.take(&memory), Ok(None));
        assert!(!queue.has_work(&memory));
        queue.ready = true;
        assert!(queue.take(&memory).expect("sound").is_some());
    }

    #[test]
    fn the_driver_can_decline_interrupts() {
        let memory = VecMemory::new(0x10000);
        let (queue, driver) = queue_with_driver(&memory);
        assert!(queue.wants_interrupt(&memory));
        driver.want_interrupts(&memory, false);
        assert!(!queue.wants_interrupt(&memory));
        driver.want_interrupts(&memory, true);
        assert!(queue.wants_interrupt(&memory));
    }

    /// Writes one descriptor by hand.
    fn descriptor(
        memory: &VecMemory,
        base: u64,
        entry: u16,
        addr: u64,
        len: u32,
        flags: u16,
        next: u16,
    ) {
        let mut bytes = [0; 16];
        bytes[..8].copy_from_slice(&addr.to_le_bytes());
        bytes[8..12].copy_from_slice(&len.to_le_bytes());
        bytes[12..14].copy_from_slice(&flags.to_le_bytes());
        bytes[14..].copy_from_slice(&next.to_le_bytes());
        assert!(memory.write(base + 16 * u64::from(entry), &bytes));
    }

    /// Offers the chain that starts at entry 0, without writing any descriptor.
    fn offer_entry_zero(memory: &VecMemory, driver: &Driver) {
        assert!(memory.write(driver.available + 4, &0u16.to_le_bytes()));
        assert!(memory.write(driver.available + 2, &1u16.to_le_bytes()));
    }

    #[test]
    fn tables_that_make_no_sense_are_refused_and_named() {
        /// What the case is, how the queue must name it, and what puts it in the tables.
        type Case = (&'static str, Broken, Box<dyn Fn(&VecMemory, &Driver)>);
        let cases: [Case; 5] = [
            (
                "a chain that links back to itself",
                Broken::Loop,
                Box::new(|memory, driver| {
                    descriptor(memory, driver.descriptors, 0, 0x5000, 4, NEXT, 1);
                    descriptor(memory, driver.descriptors, 1, 0x5000, 4, NEXT, 0);
                }),
            ),
            (
                "an entry beyond the table",
                Broken::BadEntry,
                Box::new(|memory, driver| {
                    descriptor(memory, driver.descriptors, 0, 0x5000, 4, NEXT, 200);
                }),
            ),
            (
                "an indirect buffer, which was not offered",
                Broken::NotOffered,
                Box::new(|memory, driver| {
                    descriptor(memory, driver.descriptors, 0, 0x5000, 16, INDIRECT, 0);
                }),
            ),
            (
                "a readable buffer after a writable one",
                Broken::OutOfOrder,
                Box::new(|memory, driver| {
                    descriptor(memory, driver.descriptors, 0, 0x5000, 4, WRITE | NEXT, 1);
                    descriptor(memory, driver.descriptors, 1, 0x5000, 4, 0, 0);
                }),
            ),
            (
                "more chains offered than the queue has entries",
                Broken::TooManyOffered,
                Box::new(|memory, driver| {
                    assert!(memory.write(driver.available + 2, &100u16.to_le_bytes()));
                }),
            ),
        ];
        for (what, expected, prepare) in cases {
            let memory = VecMemory::new(0x10000);
            let (mut queue, driver) = queue_with_driver(&memory);
            offer_entry_zero(&memory, &driver);
            prepare(&memory, &driver);
            assert_eq!(queue.take(&memory), Err(expected), "{what}");
        }
    }

    #[test]
    fn tables_and_buffers_outside_memory_are_refused() {
        // The available ring itself is outside.
        let memory = VecMemory::new(0x10000);
        let mut queue = Queue {
            size: 8,
            ready: true,
            descriptors: 0x1000,
            available: 0x100_0000,
            used: 0x3000,
            ..Queue::default()
        };
        assert_eq!(queue.take(&memory), Err(Broken::OutsideMemory));
        assert_eq!(
            Queue { used: 0x100_0000, ..queue.clone() }.give_back(&memory, 0, 0),
            Err(Broken::OutsideMemory)
        );

        // A buffer is outside: the chain is taken, and reading or writing it fails.
        let (mut queue, driver) = queue_with_driver(&memory);
        offer_entry_zero(&memory, &driver);
        descriptor(&memory, driver.descriptors, 0, 0xffff_0000, 4, NEXT, 1);
        descriptor(&memory, driver.descriptors, 1, 0xffff_0000, 4, WRITE, 0);
        let chain = queue.take(&memory).expect("the tables are sound").expect("one chain");
        assert_eq!(chain.read(&memory), Err(Broken::OutsideMemory));
        assert_eq!(chain.write(&memory, b"x"), Err(Broken::OutsideMemory));
    }

    #[test]
    fn a_chain_of_absurd_size_is_not_copied() {
        let memory = VecMemory::new(0x10000);
        let (mut queue, driver) = queue_with_driver(&memory);
        offer_entry_zero(&memory, &driver);
        descriptor(&memory, driver.descriptors, 0, 0x5000, u32::MAX, 0, 0);
        let chain = queue.take(&memory).expect("sound").expect("one chain");
        assert_eq!(chain.read(&memory), Err(Broken::BadLayout));
    }

    #[test]
    fn the_state_follows_the_queue() {
        let memory = VecMemory::new(0x10000);
        let (mut queue, mut driver) = queue_with_driver(&memory);
        let state = |queue: &Queue| queue.state(StateBytes::new(), "queue 0").finish();
        let before = state(&queue);
        driver.offer(&memory, &[b"x"], &[]);
        assert_eq!(state(&queue), before, "an offer the device has not looked at is not its state");
        let chain = queue.take(&memory).expect("sound").expect("one chain");
        let taken = state(&queue);
        assert_ne!(taken, before);
        queue.give_back(&memory, chain.head, 0).expect("in memory");
        assert_ne!(state(&queue), taken);
    }
}
