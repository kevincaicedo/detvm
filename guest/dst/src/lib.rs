//! A program's side of the channel to the monitor.
//!
//! A program inside a detvm guest has a few things to say to whoever runs the guest: that
//! the system under test is set up, that a property held or did not, that the test is
//! over. It says them by writing to `/dev/dst`, the device of the guest module `dst.ko`,
//! which passes each message on to the monitor through the DST port.
//!
//! This is everything a program needs for that, with nothing but the standard library
//! behind it. It works for any program that may open `/dev/dst`, privileged or not.
//!
//! What the monitor does with each command is written down on its side, in detvm's
//! `crates/detvm-devices/src/dst.rs`. The numbers below are the same numbers, and a test
//! over there checks that they stay the same.

#![forbid(unsafe_code)]

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};

/// Where the channel is.
pub const DEVICE: &str = "/dev/dst";
/// The longest message the channel carries.
pub const MESSAGE_MAX: usize = 4096;

/// The commands. The first byte of every write is one of them.
pub mod command {
    /// The system under test is up.
    pub const SETUP_COMPLETE: u8 = 2;
    /// A line for the run's log.
    pub const LOG: u8 = 3;
    /// A property that must hold did, this time.
    pub const ASSERT_PASSED: u8 = 4;
    /// A property that must hold did not.
    pub const ASSERT_FAILED: u8 = 5;
    /// The run is over. One byte of message: the exit code.
    pub const EXIT: u8 = 6;
    /// Eight random bytes from the run's seed.
    pub const RANDOM: u8 = 7;
}

/// The channel, open.
#[derive(Debug)]
pub struct Dst {
    device: File,
}

impl Dst {
    /// Opens the channel.
    ///
    /// # Errors
    ///
    /// Fails when there is no `/dev/dst`: the module is not loaded, or the guest runs on a
    /// monitor that has no DST port.
    pub fn open() -> io::Result<Self> {
        Ok(Self { device: OpenOptions::new().read(true).write(true).open(DEVICE)? })
    }

    /// Sends one command with its message, and returns the monitor's reply. A message
    /// longer than [`MESSAGE_MAX`] is cut.
    fn say(&mut self, command: u8, message: &[u8]) -> io::Result<Vec<u8>> {
        let message = &message[..message.len().min(MESSAGE_MAX)];
        let mut bytes = Vec::with_capacity(1 + message.len());
        bytes.push(command);
        bytes.extend_from_slice(message);
        // One write is one message: the module takes it whole or not at all.
        self.device.write_all(&bytes)?;
        let mut reply = [0; 64];
        let len = self.device.read(&mut reply)?;
        Ok(reply[..len].to_vec())
    }

    /// Tells the monitor that the system under test is set up. From here on the run is the
    /// test.
    ///
    /// # Errors
    ///
    /// Fails when the device does.
    pub fn setup_complete(&mut self) -> io::Result<()> {
        self.say(command::SETUP_COMPLETE, &[]).map(|_| ())
    }

    /// Adds a line to the run's log, which the monitor keeps.
    ///
    /// # Errors
    ///
    /// Fails when the device does.
    pub fn log(&mut self, line: &str) -> io::Result<()> {
        self.say(command::LOG, line.as_bytes()).map(|_| ())
    }

    /// Reports whether the property called `name` held this time. The monitor counts both
    /// answers under that name.
    ///
    /// # Errors
    ///
    /// Fails when the device does.
    pub fn assert(&mut self, held: bool, name: &str) -> io::Result<()> {
        let command = if held { command::ASSERT_PASSED } else { command::ASSERT_FAILED };
        self.say(command, name.as_bytes()).map(|_| ())
    }

    /// A random number from the run's seed: the same in every run with that seed, at the
    /// same place in the row of numbers asked for.
    ///
    /// # Errors
    ///
    /// Fails when the device does, or when the monitor's reply is not eight bytes.
    pub fn random(&mut self) -> io::Result<u64> {
        let reply = self.say(command::RANDOM, &[])?;
        let bytes: [u8; 8] = reply.as_slice().try_into().map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "the monitor's random number is not 8 bytes")
        })?;
        Ok(u64::from_le_bytes(bytes))
    }

    /// Ends the run with `code`. The monitor stops the guest at this write, so on a detvm
    /// machine this never returns.
    ///
    /// # Errors
    ///
    /// Fails when the device does. Returns `Ok` only on a monitor that ignores the command.
    pub fn exit(&mut self, code: u8) -> io::Result<()> {
        self.say(command::EXIT, &[code]).map(|_| ())
    }
}
