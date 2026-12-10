//! Device models: the parts of a PC that a Linux kernel needs before it can print and tick.
//!
//! | Device | Ports | What the guest uses it for |
//! |---|---|---|
//! | [`serial::Serial`] | `0x3f8`-`0x3ff` | The console |
//! | [`pic::Pic`] | `0x20`, `0x21`, `0xa0`, `0xa1` | Deciding which interrupt the CPU gets next |
//! | [`pit::Pit`] | `0x40`-`0x43`, `0x61` | The timer tick |
//! | [`rtc::Rtc`] | `0x70`, `0x71` | The date at boot |
//!
//!
//! Since milestone M6 a board can also have the devices of a machine that runs a database.
//! They are virtio devices, found at fixed addresses in memory and not through ports:
//!
//! | Device | What the guest uses it for |
//! |---|---|
//! | [`virtio::block::Block`] | A disk, on an image that a run never changes ([`disk::Disk`]) |
//! | [`virtio::net::Card`] | A network card, plugged into the monitor's switch (`detvm-net`) |
//! | [`virtio::entropy::Entropy`] | Random bytes, from the run's seed |
//!
//! And [`dst::Dst`], at ports `0xd50`-`0xd52`, is the guest's channel to the monitor: the
//! DST port.
//!
//! [`board::PcBoard`] wires them together and is what the run loop sees.
//!
//! Every device here is a plain state machine. None reads a clock: the time is an argument,
//! handed in by whoever drives the board. None touches the host. Given the same port accesses
//! at the same times, a device does the same thing, which is the property the whole project
//! is built on, and which lets every device be tested on any machine.

#![forbid(unsafe_code)]

pub mod board;
pub mod disk;
pub mod dst;
pub mod pic;
pub mod pit;
pub mod rtc;
pub mod serial;
pub mod virtio;

pub use board::{BROKE, BoardState, Devices, MsrAccess, PacketRelay, PcBoard};
pub use disk::Disk;
