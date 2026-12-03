//! Guest memory, as a device sees it.
//!
//! The devices of milestones M1 to M5 answer through registers: a port, a byte. A virtio
//! device does not. The guest hands it addresses in its own memory, where requests wait and
//! where answers go. So a device needs to read and write guest memory, and this trait is
//! how: the real memory on a machine with KVM, a plain vector in a test.
//!
//! Both methods copy. Nothing ever holds a reference into guest memory, because the guest
//! may change it at any moment it runs.

use std::cell::RefCell;

/// Guest physical memory.
pub trait Memory {
    /// Copies guest memory at guest physical address `addr` into `buf`. Returns `false`,
    /// and copies nothing, when the range does not lie inside memory.
    fn read(&self, addr: u64, buf: &mut [u8]) -> bool;

    /// Copies `bytes` into guest memory at guest physical address `addr`. Returns `false`,
    /// and copies nothing, when the bytes do not fit inside memory.
    ///
    /// It takes `&self`: guest memory is shared with the guest, and a write to it changes
    /// no value of ours.
    fn write(&self, addr: u64, bytes: &[u8]) -> bool;
}

/// Reads a 16-bit number, lowest byte first. `None` outside memory.
#[must_use]
pub fn read_u16(memory: &dyn Memory, addr: u64) -> Option<u16> {
    let mut bytes = [0; 2];
    memory.read(addr, &mut bytes).then(|| u16::from_le_bytes(bytes))
}

/// Reads a 32-bit number, lowest byte first. `None` outside memory.
#[must_use]
pub fn read_u32(memory: &dyn Memory, addr: u64) -> Option<u32> {
    let mut bytes = [0; 4];
    memory.read(addr, &mut bytes).then(|| u32::from_le_bytes(bytes))
}

/// Reads a 64-bit number, lowest byte first. `None` outside memory.
#[must_use]
pub fn read_u64(memory: &dyn Memory, addr: u64) -> Option<u64> {
    let mut bytes = [0; 8];
    memory.read(addr, &mut bytes).then(|| u64::from_le_bytes(bytes))
}

/// Memory that is a vector of bytes, starting at address 0. For tests, and for a machine
/// with no guest behind it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VecMemory {
    bytes: RefCell<Vec<u8>>,
}

impl VecMemory {
    /// `len` bytes of zeroes.
    #[must_use]
    pub fn new(len: usize) -> Self {
        Self { bytes: RefCell::new(vec![0; len]) }
    }

    /// A copy of everything.
    #[must_use]
    pub fn to_vec(&self) -> Vec<u8> {
        self.bytes.borrow().clone()
    }

    /// The range of the vector that `len` bytes at `addr` take, when they fit.
    fn range(&self, addr: u64, len: usize) -> Option<std::ops::Range<usize>> {
        let start = usize::try_from(addr).ok()?;
        let end = start.checked_add(len)?;
        (end <= self.bytes.borrow().len()).then_some(start..end)
    }
}

impl Memory for VecMemory {
    fn read(&self, addr: u64, buf: &mut [u8]) -> bool {
        let Some(range) = self.range(addr, buf.len()) else { return false };
        buf.copy_from_slice(&self.bytes.borrow()[range]);
        true
    }

    fn write(&self, addr: u64, bytes: &[u8]) -> bool {
        let Some(range) = self.range(addr, bytes.len()) else { return false };
        self.bytes.borrow_mut()[range].copy_from_slice(bytes);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_written_is_read_back_and_numbers_are_lowest_byte_first() {
        let memory = VecMemory::new(64);
        assert!(memory.write(8, &[0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88]));
        assert_eq!(read_u16(&memory, 8), Some(0x2211));
        assert_eq!(read_u32(&memory, 8), Some(0x4433_2211));
        assert_eq!(read_u64(&memory, 8), Some(0x8877_6655_4433_2211));
        let mut back = [0; 3];
        assert!(memory.read(9, &mut back));
        assert_eq!(back, [0x22, 0x33, 0x44]);
    }

    #[test]
    fn a_range_that_leaves_memory_is_refused_whole() {
        let memory = VecMemory::new(16);
        // The last byte fits, one more does not, and neither does an address that wraps.
        assert!(memory.write(15, &[1]));
        assert!(!memory.write(15, &[1, 2]));
        assert!(!memory.write(u64::MAX, &[1, 2]));
        let mut buf = [0xaa; 4];
        assert!(!memory.read(14, &mut buf));
        assert_eq!(buf, [0xaa; 4], "a refused read copies nothing");
        assert_eq!(read_u32(&memory, 13), None);
        // Nothing of the refused write arrived.
        assert_eq!(memory.to_vec()[15], 1);
    }
}
