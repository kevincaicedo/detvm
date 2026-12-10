//! The serial port: a 16550, the console of the guest.
//!
//! The chip has eight registers at eight ports. A program sends a byte by writing it to the
//! first one. Everything else is for setting the line speed, for flow control, and for
//! interrupts, and a kernel touches most of it while deciding whether a real chip is there.
//!
//! This model sends every byte at once, so the transmitter is always free. It never receives
//! anything: a guest gets no input, because input would be something from outside the guest
//! that no seed controls.
//!
//! The one interrupt it raises is "transmitter empty". A kernel's console writes poll and do
//! not need it, but a program's writes to the terminal do: the driver sends a byte, then
//! waits for this interrupt before sending the next.

use detvm_core::StateBytes;

/// Register offsets from the port's base address.
mod reg {
    /// Write: the byte to send. Read: the byte received. With the divisor latch open: the low
    /// byte of the speed divisor.
    pub const DATA: u16 = 0;
    /// Which interrupts are enabled. With the divisor latch open: the divisor's high byte.
    pub const INTERRUPT_ENABLE: u16 = 1;
    /// Read: which interrupt is pending. Write: FIFO control.
    pub const INTERRUPT_ID: u16 = 2;
    /// Line format, and the bit that opens the divisor latch.
    pub const LINE_CONTROL: u16 = 3;
    /// Modem control lines, and the loopback switch.
    pub const MODEM_CONTROL: u16 = 4;
    /// Line status: is there data, is the transmitter free.
    pub const LINE_STATUS: u16 = 5;
    /// Modem status lines.
    pub const MODEM_STATUS: u16 = 6;
    /// A byte of storage with no function. Kernels write and read it to see if a chip answers.
    pub const SCRATCH: u16 = 7;
}

/// Interrupt enable: the "transmitter empty" interrupt.
const ENABLE_TRANSMIT: u8 = 0x02;
/// Line control: the divisor latch is open.
const DIVISOR_LATCH: u8 = 0x80;
/// Modem control: loop the chip's output back to its input, for self-tests.
const LOOPBACK: u8 = 0x10;
/// Line status: the transmit register is empty, and so is the shift register behind it.
const TRANSMITTER_FREE: u8 = 0x60;
/// Interrupt ID: nothing is pending.
const NOTHING_PENDING: u8 = 0x01;
/// Interrupt ID: the transmitter is empty.
const TRANSMIT_PENDING: u8 = 0x02;
/// Interrupt ID: the top two bits a 16550A shows once its FIFOs are on.
const FIFOS_ON: u8 = 0xc0;

/// A 16550 serial port that only sends.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Serial {
    interrupt_enable: u8,
    line_control: u8,
    modem_control: u8,
    scratch: u8,
    divisor: [u8; 2],
    fifos_on: bool,
    /// The transmitter became empty and the guest has not been told yet.
    transmit_pending: bool,
    output: Vec<u8>,
}

impl Serial {
    /// Everything the port remembers, with all it has sent, as bytes for the state hash.
    #[must_use]
    pub fn state(&self) -> StateBytes {
        StateBytes::new()
            .name("registers")
            .u8(self.interrupt_enable)
            .u8(self.line_control)
            .u8(self.modem_control)
            .u8(self.scratch)
            .u8(self.divisor[0])
            .u8(self.divisor[1])
            .bool(self.fifos_on)
            .name("an interrupt not yet taken")
            .bool(self.transmit_pending)
            .name("how many bytes were sent")
            .u64(self.output.len() as u64)
            .name("the bytes sent")
            .raw(&self.output)
    }

    /// A port in its reset state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Every byte the guest has sent, in order.
    #[must_use]
    pub fn output(&self) -> &[u8] {
        &self.output
    }

    /// The machine lost its power: the port is in its reset state again. What it sent is
    /// on the other end of the line, and stays.
    pub fn power_cut(&mut self) {
        let output = std::mem::take(&mut self.output);
        *self = Self { output, ..Self::default() };
    }

    /// The level of the port's interrupt line (IRQ 4 on a PC).
    #[must_use]
    pub fn interrupt(&self) -> bool {
        self.interrupt_enable & ENABLE_TRANSMIT != 0 && self.transmit_pending
    }

    fn divisor_latch_open(&self) -> bool {
        self.line_control & DIVISOR_LATCH != 0
    }

    /// The guest reads the register at `offset` (0 to 7).
    pub fn read(&mut self, offset: u16) -> u8 {
        match offset {
            reg::DATA if self.divisor_latch_open() => self.divisor[0],
            // Nothing is ever received.
            reg::DATA => 0,
            reg::INTERRUPT_ENABLE if self.divisor_latch_open() => self.divisor[1],
            reg::INTERRUPT_ENABLE => self.interrupt_enable,
            reg::INTERRUPT_ID => {
                let fifos = if self.fifos_on { FIFOS_ON } else { 0 };
                if self.interrupt() {
                    // Reading the cause is what acknowledges this interrupt.
                    self.transmit_pending = false;
                    TRANSMIT_PENDING | fifos
                } else {
                    NOTHING_PENDING | fifos
                }
            }
            reg::LINE_CONTROL => self.line_control,
            reg::MODEM_CONTROL => self.modem_control,
            reg::LINE_STATUS => TRANSMITTER_FREE,
            reg::MODEM_STATUS if self.modem_control & LOOPBACK != 0 => {
                // In loopback the four control outputs appear on the four status inputs.
                // Kernels check this to tell a real chip from an empty port.
                let control = self.modem_control;
                (control & 0x0c) << 4 | (control & 0x01) << 5 | (control & 0x02) << 3
            }
            // Carrier, data-set-ready and clear-to-send: a terminal is listening.
            reg::MODEM_STATUS => 0xb0,
            reg::SCRATCH => self.scratch,
            _ => 0xff,
        }
    }

    /// The guest writes the register at `offset` (0 to 7).
    pub fn write(&mut self, offset: u16, value: u8) {
        match offset {
            reg::DATA if self.divisor_latch_open() => self.divisor[0] = value,
            reg::DATA => {
                if self.modem_control & LOOPBACK == 0 {
                    self.output.push(value);
                }
                // The byte is gone at once, so the transmitter is empty again.
                self.transmit_pending = true;
            }
            reg::INTERRUPT_ENABLE if self.divisor_latch_open() => self.divisor[1] = value,
            reg::INTERRUPT_ENABLE => {
                let was_enabled = self.interrupt_enable & ENABLE_TRANSMIT != 0;
                self.interrupt_enable = value & 0x0f;
                // Enabling the interrupt while the transmitter is empty raises it at once.
                // Drivers rely on this to start sending.
                if !was_enabled && value & ENABLE_TRANSMIT != 0 {
                    self.transmit_pending = true;
                }
            }
            reg::INTERRUPT_ID => self.fifos_on = value & 0x01 != 0,
            reg::LINE_CONTROL => self.line_control = value,
            reg::MODEM_CONTROL => self.modem_control = value & 0x1f,
            reg::SCRATCH => self.scratch = value,
            // Line status and modem status are read-only.
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_written_to_the_data_register_are_the_output() {
        let mut serial = Serial::new();
        for &byte in b"ok\n" {
            assert_eq!(serial.read(reg::LINE_STATUS) & 0x20, 0x20, "transmitter must be free");
            serial.write(reg::DATA, byte);
        }
        assert_eq!(serial.output(), b"ok\n");
    }

    #[test]
    fn the_speed_divisor_hides_behind_the_latch_and_is_not_output() {
        let mut serial = Serial::new();
        serial.write(reg::LINE_CONTROL, 0x80);
        serial.write(reg::DATA, 0x01);
        serial.write(reg::INTERRUPT_ENABLE, 0x00);
        assert_eq!(serial.read(reg::DATA), 0x01);
        serial.write(reg::LINE_CONTROL, 0x03);
        assert!(serial.output().is_empty());
        assert_eq!(serial.read(reg::LINE_CONTROL), 0x03);
    }

    #[test]
    fn it_passes_the_checks_linux_makes_before_trusting_a_port() {
        let mut serial = Serial::new();

        // The interrupt-enable register keeps its low four bits.
        serial.write(reg::INTERRUPT_ENABLE, 0x00);
        assert_eq!(serial.read(reg::INTERRUPT_ENABLE), 0x00);
        serial.write(reg::INTERRUPT_ENABLE, 0x0f);
        assert_eq!(serial.read(reg::INTERRUPT_ENABLE), 0x0f);
        serial.write(reg::INTERRUPT_ENABLE, 0x00);

        // The loopback test: with OUT2 and RTS set, status must show carrier and CTS.
        serial.write(reg::MODEM_CONTROL, 0x10 | 0x0a);
        assert_eq!(serial.read(reg::MODEM_STATUS) & 0xf0, 0x90);
        serial.write(reg::MODEM_CONTROL, 0x00);

        // The scratch register holds a byte.
        serial.write(reg::SCRATCH, 0xa5);
        assert_eq!(serial.read(reg::SCRATCH), 0xa5);

        // Turning the FIFOs on shows in the top bits of the interrupt ID: a 16550A.
        serial.write(reg::INTERRUPT_ID, 0x01);
        assert_eq!(serial.read(reg::INTERRUPT_ID) & 0xc0, 0xc0);
    }

    #[test]
    fn the_transmit_interrupt_follows_the_driver_s_handshake() {
        let mut serial = Serial::new();
        assert!(!serial.interrupt());

        // The driver enables the interrupt to start sending. It fires at once.
        serial.write(reg::INTERRUPT_ENABLE, 0x02);
        assert!(serial.interrupt());

        // The handler reads the cause, which acknowledges it, then sends a byte.
        assert_eq!(serial.read(reg::INTERRUPT_ID) & 0x0f, 0x02);
        assert!(!serial.interrupt());
        assert_eq!(serial.read(reg::INTERRUPT_ID) & 0x0f, 0x01);
        serial.write(reg::DATA, b'x');
        // The byte left, so the transmitter is empty again and says so.
        assert!(serial.interrupt());

        // Nothing more to send: the driver turns the interrupt off.
        serial.write(reg::INTERRUPT_ENABLE, 0x00);
        assert!(!serial.interrupt());
        assert_eq!(serial.output(), b"x");
    }

    #[test]
    fn it_does_not_look_like_a_chip_that_loses_its_transmit_interrupt() {
        // Linux tests for a known hardware bug: enable the interrupt, read the cause, disable,
        // enable again, read the cause again. A good chip reports the interrupt both times.
        let mut serial = Serial::new();
        serial.write(reg::INTERRUPT_ENABLE, 0x02);
        let first = serial.read(reg::INTERRUPT_ID);
        serial.write(reg::INTERRUPT_ENABLE, 0x00);
        serial.write(reg::INTERRUPT_ENABLE, 0x02);
        let second = serial.read(reg::INTERRUPT_ID);
        assert_eq!(first & 0x01, 0, "an interrupt must be pending the first time");
        assert_eq!(second & 0x01, 0, "and the second time");
    }

    #[test]
    fn nothing_is_ever_received() {
        let mut serial = Serial::new();
        assert_eq!(serial.read(reg::LINE_STATUS) & 0x01, 0);
        assert_eq!(serial.read(reg::DATA), 0);
    }

    #[test]
    fn a_byte_sent_in_loopback_does_not_reach_the_console() {
        let mut serial = Serial::new();
        serial.write(reg::MODEM_CONTROL, 0x10);
        serial.write(reg::DATA, b'!');
        assert!(serial.output().is_empty());
    }
}
