//! Device models: the parts of a PC that a Linux kernel needs before it can print and tick.
//!
//! | Device | Ports | What the guest uses it for |
//! |---|---|---|
//! | [`serial::Serial`] | `0x3f8`-`0x3ff` | The console |
//! | [`pic::Pic`] | `0x20`, `0x21`, `0xa0`, `0xa1` | Deciding which interrupt the CPU gets next |
//! | [`pit::Pit`] | `0x40`-`0x43`, `0x61` | The timer tick |
//! | [`rtc::Rtc`] | `0x70`, `0x71` | The date at boot |
//!
//! [`board::PcBoard`] wires them together and is what the run loop sees.
//!
//! Every device here is a plain state machine. None reads a clock: the time is an argument,
//! handed in by whoever drives the board. None touches the host. Given the same port accesses
//! at the same times, a device does the same thing, which is the property the whole project
//! is built on, and which lets every device be tested on any machine.

#![forbid(unsafe_code)]

pub mod board;
pub mod pic;
pub mod pit;
pub mod rtc;
pub mod serial;

pub use board::{MsrAccess, PcBoard};
