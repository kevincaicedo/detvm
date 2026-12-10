//! Device models. Milestone M0 has one: the transmit half of a serial port.
//!
//! The real devices (interrupt controller, timer, clock, virtio) arrive from M1 and move to
//! their own crate, `detvm-devices`.

use crate::exit::StatePart;
use crate::msr;

/// The I/O port of the first serial port (COM1) on a PC. Writing a byte here sends it.
pub const COM1: u16 = 0x3F8;

/// Everything reachable through I/O ports.
///
/// The run loop calls this once per item, so `data` is 1, 2 or 4 bytes long.
pub trait PortIo {
    /// The guest wrote `data` to `port`.
    fn port_out(&mut self, port: u16, data: &[u8]);

    /// The guest reads from `port`. Fill `data` with the answer.
    fn port_in(&mut self, port: u16, data: &mut [u8]);
}

/// Everything outside the CPU: the devices, and with them the two things only devices can do
/// to a CPU, which are interrupting it and telling it what time it is.
///
/// The defaults describe a board with no interrupt source and no clock, such as M0's.
pub trait Board: PortIo {
    /// Moves the board's sense of time forward to `now_ns`. Timers that came due raise their
    /// interrupt lines here.
    fn advance(&mut self, now_ns: u64) {
        let _ = now_ns;
    }

    /// The next moment at which an interrupt can become pending without the guest doing
    /// anything, or `None` when no such moment is coming. A halted guest sleeps until then.
    fn next_deadline_ns(&self) -> Option<u64> {
        None
    }

    /// Whether the interrupt controller is asking for the CPU's attention.
    fn interrupt_pending(&self) -> bool {
        false
    }

    /// The CPU accepts the interrupt: the controller answers with the vector to deliver, and
    /// marks that interrupt as being served.
    fn acknowledge_interrupt(&mut self) -> Option<u8> {
        None
    }

    /// Whether the guest asked for the machine to be reset.
    fn reset_requested(&self) -> bool {
        false
    }

    /// Whether the machine has lost its power: a fault that was planted for this moment
    /// (milestone M9). The run ends there with [`crate::Stop::PowerCut`], before the guest
    /// runs another instruction. What comes after is up to whoever runs the machine.
    fn power_lost(&self) -> bool {
        false
    }

    /// Something to do to the clock, when a fault that was planted for this moment asks
    /// for it: each order is handed over once. The run loop asks whenever the board has
    /// caught up with the clock.
    fn clock_order(&mut self) -> Option<crate::clock::ClockOrder> {
        None
    }

    /// The guest reads from an address that no guest memory backs. A board with an answer
    /// fills `data` and returns `true`. A board with none returns `false`, and the run ends
    /// there.
    ///
    /// The default has no answer: on M0's board, memory is all there is.
    fn memory_read(&mut self, addr: u64, data: &mut [u8]) -> bool {
        let _ = (addr, data);
        false
    }

    /// The guest wrote `data` to an address that no guest memory backs. Returns `false` when
    /// the board has nothing there, and the run ends.
    fn memory_write(&mut self, addr: u64, data: &[u8]) -> bool {
        let _ = (addr, data);
        false
    }

    /// The guest reads model-specific register `index`, one the host leaves to the monitor.
    /// `None` means the register does not exist, and the guest gets a fault. `tsc` is what
    /// the time-stamp counter shows now, because that counter is also a register.
    ///
    /// The answers are the same on every board: they come from the table in [`msr`]. A board
    /// overrides this only to take note of what the guest asked for.
    fn msr_read(&mut self, index: u32, tsc: u64) -> Option<u64> {
        msr::read(index, tsc)
    }

    /// The guest writes `value` to model-specific register `index`. `false` means a fault.
    fn msr_write(&mut self, index: u32, value: u64) -> bool {
        let _ = value;
        msr::write(index)
    }

    /// The exit code the guest ended the run with, once it has: a guest says so through
    /// the board's channel to the monitor (the DST port), and the run ends at that exit.
    fn exit_code(&self) -> Option<u8> {
        None
    }

    /// What the guest has sent to the console so far.
    fn console(&self) -> &[u8] {
        &[]
    }

    /// The lists a board keeps of what went through it, each under a name: every packet
    /// through its switch, every message the guest sent the monitor. They are part of a
    /// run's record, and two runs of a deterministic machine give the same lists.
    fn journals(&self) -> Vec<Journal> {
        Vec::new()
    }

    /// The state of every device, in named pieces, for the state hash.
    ///
    /// Only what the guest can observe belongs here. Notes the monitor keeps for people, such
    /// as the list of ports nothing answered, do not.
    fn state(&self) -> Vec<StatePart> {
        Vec::new()
    }
}

/// One list a board keeps of what went through it: see [`Board::journals`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Journal {
    /// What the list is of, in words a person can read.
    pub name: &'static str,
    /// Its lines, in the order things happened.
    pub lines: Vec<String>,
}

/// The whole "computer" of milestone M0: a CPU, some memory and one output port.
///
/// A copy of it is a snapshot of it: the console is all the state it has.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FirstBoard {
    console: Vec<u8>,
}

impl FirstBoard {
    /// A board whose console is empty.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes the console bytes out of the board.
    #[must_use]
    pub fn into_console(self) -> Vec<u8> {
        self.console
    }
}

impl Board for FirstBoard {
    fn console(&self) -> &[u8] {
        &self.console
    }

    fn state(&self) -> Vec<StatePart> {
        vec![crate::StateBytes::new().name("the bytes sent").raw(&self.console).part("serial port")]
    }
}

impl PortIo for FirstBoard {
    fn port_out(&mut self, port: u16, data: &[u8]) {
        // The data register is one byte wide. A wider write keeps its lowest byte.
        if port == COM1
            && let Some(&byte) = data.first()
        {
            self.console.push(byte);
        }
        // A write to a port that nothing listens on is dropped, as on a real PC.
    }

    fn port_in(&mut self, _port: u16, data: &mut [u8]) {
        // Nothing drives the bus, so every line reads as one. This is the PC convention, and
        // it is a fixed answer, which is what matters here.
        data.fill(0xFF);
    }
}
