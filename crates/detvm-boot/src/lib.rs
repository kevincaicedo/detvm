//! From empty guest memory to the first instruction of a kernel.
//!
//! A real PC gets there in stages: firmware starts the CPU in 16-bit mode, a boot loader
//! reads the kernel from disk, and the kernel's own start-up code climbs through 32-bit mode
//! into 64-bit mode. A monitor can skip all of it. It writes the kernel into guest memory,
//! writes the few tables a 64-bit CPU needs, and sets the registers as if the climb had
//! already happened.
//!
//! This crate is that shortcut, as plain functions over a slice of memory. It makes no system
//! call, so every byte it writes is checked by tests on any machine.

#![forbid(unsafe_code)]

pub mod cpuid;
pub mod elf;
pub mod layout;
pub mod linux;
pub mod long_mode;

use std::fmt;

/// Guest memory, as far as loading goes: bytes can be written at a guest physical address.
pub trait GuestMemory {
    /// The size of guest memory in bytes. Memory starts at address 0.
    fn size(&self) -> u64;

    /// Copies `bytes` to guest physical address `addr`.
    ///
    /// # Errors
    ///
    /// Fails when the bytes do not fit inside guest memory.
    fn write(&mut self, addr: u64, bytes: &[u8]) -> Result<(), OutOfRange>;
}

/// A write that does not fit inside guest memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutOfRange {
    /// Where the write starts.
    pub addr: u64,
    /// How many bytes it covers.
    pub len: u64,
}

impl fmt::Display for OutOfRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} bytes at {:#x} fall outside guest memory", self.len, self.addr)
    }
}

impl std::error::Error for OutOfRange {}

/// A vector stands in for guest memory in tests.
impl GuestMemory for Vec<u8> {
    fn size(&self) -> u64 {
        self.len() as u64
    }

    fn write(&mut self, addr: u64, bytes: &[u8]) -> Result<(), OutOfRange> {
        let out_of_range = OutOfRange { addr, len: bytes.len() as u64 };
        let start = usize::try_from(addr).map_err(|_| out_of_range)?;
        let end = start.checked_add(bytes.len()).ok_or(out_of_range)?;
        self.get_mut(start..end).ok_or(out_of_range)?.copy_from_slice(bytes);
        Ok(())
    }
}
