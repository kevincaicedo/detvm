//! Device models. Milestone M0 has one: the transmit half of a serial port.
//!
//! The real devices (interrupt controller, timer, clock, virtio) arrive from M1 and move to
//! their own crate, `detvm-devices`.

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
}

/// The whole "computer" of milestone M0: a CPU, some memory and one output port.
#[derive(Debug, Default)]
pub struct FirstBoard {
    console: Vec<u8>,
}

impl FirstBoard {
    /// A board whose console is empty.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Every byte the guest has sent to the serial port, in order.
    #[must_use]
    pub fn console(&self) -> &[u8] {
        &self.console
    }

    /// Takes the console bytes out of the board.
    #[must_use]
    pub fn into_console(self) -> Vec<u8> {
        self.console
    }
}

impl Board for FirstBoard {}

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
