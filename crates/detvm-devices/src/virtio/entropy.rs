//! The entropy device: the guest asks for random bytes, and gets the seed's.
//!
//! It is the smallest virtio device there is: one queue, and a request is a buffer to
//! fill. A kernel feeds what it gets into its own random-number generator.
//!
//! The bytes come from the run's seed and from nothing else, so the same seed gives the
//! same bytes in the same order. A request is answered at once, while the guest is still
//! in the exit that announced it: nothing here takes time.

use detvm_core::memory::Memory;
use detvm_core::{Seed, StateBytes, Stream};

use super::Transport;
use super::queue::Broken;

/// virtio's number for an entropy device.
const DEVICE_ID: u32 = 4;
/// What the bytes are derived for. Part of the derivation: changing it changes every byte.
const PURPOSE: &str = "detvm 2026: the bytes of the virtio entropy device";
/// The most bytes one request gets. A kernel asks for 64 at a time.
const REQUEST_MAX: usize = 4096;

/// A source of seeded random bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entropy {
    /// The device's registers and its one queue.
    pub transport: Transport,
    stream: Stream,
    /// How many bytes the guest has been given.
    given: u64,
}

impl Entropy {
    /// From here on the bytes are those of `seed`, from its first. For a branch of a run.
    pub fn reseed(&mut self, seed: Seed) {
        self.stream = Stream::new(seed, PURPOSE);
    }

    /// A device whose bytes come from `seed`.
    #[must_use]
    pub fn new(seed: Seed) -> Self {
        Self {
            transport: Transport::new(DEVICE_ID, 0, 1),
            stream: Stream::new(seed, PURPOSE),
            given: 0,
        }
    }

    /// How many bytes the guest has been given so far.
    #[must_use]
    pub fn given(&self) -> u64 {
        self.given
    }

    /// The machine lost its power: the device is what it is at power-on, with no driver.
    /// The row of bytes goes on from where it was, so the next boot gets other bytes
    /// than the first.
    pub fn power_cut(&mut self) {
        self.transport = Transport::new(DEVICE_ID, 0, 1);
    }

    /// The driver put requests on the queue: fill every one.
    pub fn notify(&mut self, memory: &dyn Memory) {
        if self.fill(memory).is_err() {
            self.transport.fail();
        }
    }

    fn fill(&mut self, memory: &dyn Memory) -> Result<(), Broken> {
        let mut answered = false;
        while let Some(chain) = self.transport.queues[0].take(memory)? {
            let len = chain.writable_len().min(REQUEST_MAX);
            let mut bytes = Vec::with_capacity(len + 8);
            while bytes.len() < len {
                bytes.extend_from_slice(&self.stream.next_u64().to_le_bytes());
            }
            bytes.truncate(len);
            chain.write(memory, &bytes)?;
            self.transport.queues[0].give_back(memory, chain.head, len as u32)?;
            self.given += len as u64;
            answered = true;
        }
        if answered && self.transport.queues[0].wants_interrupt(memory) {
            self.transport.interrupt();
        }
        Ok(())
    }

    /// The driver reset the device. The row of bytes goes on from where it was: a reset
    /// must not hand the guest the same "random" bytes twice.
    pub fn reset(&mut self) {}

    /// The device's state for the state hash.
    #[must_use]
    pub fn state(&self) -> StateBytes {
        let mut bytes = self.transport.state().name("bytes given").u64(self.given);
        for (index, word) in self.stream.state().into_iter().enumerate() {
            bytes = bytes.name(format!("generator word {index}")).u64(word);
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

    fn ask(device: &mut Entropy, driver: &mut Driver, memory: &VecMemory, len: u32) -> Vec<u8> {
        let (_, writable) = driver.offer(memory, &[], &[len]);
        assert_eq!(device.transport.write(NOTIFY, 0), Wrote::Notify(0));
        device.notify(memory);
        let mut bytes = vec![0; len as usize];
        assert!(memory.read(writable[0], &mut bytes));
        bytes
    }

    fn started(seed: u64) -> (Entropy, Driver, VecMemory) {
        let memory = VecMemory::new(0x20000);
        let driver = Driver::new(0x1000, 8);
        let mut device = Entropy::new(Seed(seed));
        bring_up(&mut device.transport, &[driver]);
        (device, driver, memory)
    }

    #[test]
    fn the_same_seed_gives_the_same_bytes_and_another_seed_others() {
        let (mut first, mut first_driver, first_memory) = started(7);
        let (mut again, mut again_driver, again_memory) = started(7);
        let (mut other, mut other_driver, other_memory) = started(8);
        let a = ask(&mut first, &mut first_driver, &first_memory, 64);
        let b = ask(&mut again, &mut again_driver, &again_memory, 64);
        let c = ask(&mut other, &mut other_driver, &other_memory, 64);
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_ne!(a, [0; 64], "the buffer was filled");
        // The next request goes on in the row: it does not start over.
        let more = ask(&mut first, &mut first_driver, &first_memory, 64);
        assert_ne!(more, a);
        assert_eq!(first.given(), 128);
    }

    #[test]
    fn a_request_is_answered_at_once_with_its_length_and_an_interrupt() {
        let (mut device, mut driver, memory) = started(1);
        // A length that is no multiple of the generator's eight bytes.
        let bytes = ask(&mut device, &mut driver, &memory, 13);
        assert_eq!(bytes.len(), 13);
        assert_eq!(
            driver.handed_back(&memory).iter().map(|(_, len)| *len).collect::<Vec<_>>(),
            [13]
        );
        assert!(device.transport.interrupting());
    }

    #[test]
    fn the_bytes_do_not_depend_on_how_the_guest_cuts_its_requests_into_buffers() {
        // One request of 16 bytes in two buffers gets the bytes one buffer of 16 would.
        let (mut one, mut one_driver, one_memory) = started(3);
        let whole = ask(&mut one, &mut one_driver, &one_memory, 16);

        let (mut two, mut two_driver, two_memory) = started(3);
        let (_, writable) = two_driver.offer(&two_memory, &[], &[10, 6]);
        two.notify(&two_memory);
        let mut first = [0; 10];
        let mut second = [0; 6];
        assert!(
            two_memory.read(writable[0], &mut first) && two_memory.read(writable[1], &mut second)
        );
        assert_eq!([&first[..], &second[..]].concat(), whole);
    }

    #[test]
    fn a_driver_that_polls_gets_no_interrupt() {
        let (mut device, mut driver, memory) = started(1);
        driver.want_interrupts(&memory, false);
        ask(&mut device, &mut driver, &memory, 8);
        assert!(!device.transport.interrupting());
    }

    #[test]
    fn a_buffer_outside_memory_stops_the_device() {
        let memory = VecMemory::new(0x4000);
        let driver = Driver::new(0x1000, 8);
        let mut device = Entropy::new(Seed(0));
        bring_up(&mut device.transport, &[driver]);
        // The tables are in memory, and the one buffer of the chain is not.
        let mut descriptor = [0u8; 16];
        descriptor[..8].copy_from_slice(&0xdead_0000u64.to_le_bytes());
        descriptor[8..12].copy_from_slice(&8u32.to_le_bytes());
        descriptor[12..14].copy_from_slice(&2u16.to_le_bytes());
        assert!(memory.write(0x1000, &descriptor));
        assert!(memory.write(0x2004, &0u16.to_le_bytes()));
        assert!(memory.write(0x2002, &1u16.to_le_bytes()));
        device.notify(&memory);
        assert!(device.transport.failed());
        assert_eq!(device.given(), 0);
    }

    #[test]
    fn the_state_moves_with_the_row_of_bytes() {
        let (mut device, mut driver, memory) = started(5);
        let before = device.state().finish();
        ask(&mut device, &mut driver, &memory, 8);
        assert_ne!(device.state().finish(), before);
    }
}
