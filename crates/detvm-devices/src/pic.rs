//! The interrupt controller: a pair of 8259 chips.
//!
//! Devices do not interrupt the CPU directly. Each raises a numbered line, an IRQ, and the
//! controller decides which one the CPU hears about next. A PC has two of these chips. The
//! first, the master, takes IRQ 0 to 7. The second, the slave, takes IRQ 8 to 15 and reports
//! to the master through the master's line 2.
//!
//! Each chip keeps three bytes, one bit per line:
//!
//! - **requests**: lines that have asked and not been served yet;
//! - **in service**: lines the CPU is handling right now;
//! - **mask**: lines the guest has told the chip to ignore.
//!
//! A line with a lower number has a higher priority. A request is passed to the CPU only when
//! it is not masked and no line of the same or higher priority is in service. When the CPU
//! accepts, the chip answers with a vector number (a base the guest chose, plus the line),
//! and moves the line from "requests" to "in service". It stays there until the guest's
//! handler writes "end of interrupt".

use detvm_core::StateBytes;

/// The master's line that the slave is wired to.
const CASCADE_LINE: u8 = 2;

/// Where a chip is in the four-step set-up sequence the guest sends it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Setup {
    /// Set-up is over. A write to the data port sets the mask.
    #[default]
    Done,
    /// Waiting for the vector base.
    Vector,
    /// Waiting for the word that describes how the two chips are wired.
    Wiring,
    /// Waiting for the mode word.
    Mode,
}

/// One 8259.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Chip {
    requests: u8,
    in_service: u8,
    mask: u8,
    /// The level of each input line, kept to notice when one rises.
    lines: u8,
    vector_base: u8,
    setup: Setup,
    wants_mode_word: bool,
    /// Lines are never marked "in service", so the guest need not send an end of interrupt.
    auto_end: bool,
    /// What a read of the command port returns: "in service" if set, "requests" if not.
    read_in_service: bool,
}

impl Chip {
    /// A chip as we power it on: every line masked, so nothing reaches the CPU before the
    /// guest has set the chip up.
    fn new() -> Self {
        Self {
            requests: 0,
            in_service: 0,
            mask: 0xff,
            lines: 0,
            vector_base: 0,
            setup: Setup::Done,
            wants_mode_word: false,
            auto_end: false,
            read_in_service: false,
        }
    }

    /// A device changed the level of an input line. A request is recorded when the line
    /// rises, and stays recorded if the line falls again before the CPU gets to it.
    fn set_line(&mut self, line: u8, high: bool) {
        let bit = 1 << line;
        if high {
            if self.lines & bit == 0 {
                self.requests |= bit;
            }
            self.lines |= bit;
        } else {
            self.lines &= !bit;
        }
    }

    /// The line this chip wants served next, if any. `cascade` adds the request of a chip
    /// wired to one of this chip's lines.
    fn next_line(&self, cascade: u8) -> Option<u8> {
        let waiting = (self.requests | cascade) & !self.mask;
        if waiting == 0 {
            return None;
        }
        let line = waiting.trailing_zeros() as u8;
        // A line of the same or higher priority is being served: this one waits.
        if self.in_service != 0 && self.in_service.trailing_zeros() as u8 <= line {
            return None;
        }
        Some(line)
    }

    /// Whether a request on `line` would be passed on as things stand: the line is not
    /// masked, and no line of the same or a higher priority is being served.
    fn can_deliver(&self, line: u8) -> bool {
        let waits_behind_another =
            self.in_service != 0 && self.in_service.trailing_zeros() as u8 <= line;
        self.mask & (1 << line) == 0 && !waits_behind_another
    }

    /// The CPU accepted `line`.
    fn serve(&mut self, line: u8) {
        self.requests &= !(1 << line);
        if !self.auto_end {
            self.in_service |= 1 << line;
        }
    }

    fn write_command(&mut self, value: u8) {
        if value & 0x10 != 0 {
            // Start of the set-up sequence. Everything is forgotten except the wires.
            *self = Self {
                lines: self.lines,
                mask: 0,
                setup: Setup::Vector,
                wants_mode_word: value & 0x01 != 0,
                ..Self::new()
            };
        } else if value & 0x08 != 0 {
            // Choose what a read of this port returns.
            if value & 0x02 != 0 {
                self.read_in_service = value & 0x01 != 0;
            }
        } else {
            match value >> 5 {
                // End of interrupt for whichever line is in service with the highest priority.
                0b001 | 0b101 => {
                    self.in_service &= self.in_service.wrapping_sub(1);
                }
                // End of interrupt for the line named in the low three bits.
                0b011 | 0b111 => self.in_service &= !(1 << (value & 0x07)),
                // The other commands rotate priorities. Linux never does, and priorities
                // here are fixed.
                _ => {}
            }
        }
    }

    fn write_data(&mut self, value: u8) {
        match self.setup {
            Setup::Done => self.mask = value,
            Setup::Vector => {
                self.vector_base = value & 0xf8;
                self.setup = Setup::Wiring;
            }
            Setup::Wiring => {
                self.setup = if self.wants_mode_word { Setup::Mode } else { Setup::Done };
            }
            Setup::Mode => {
                self.auto_end = value & 0x02 != 0;
                self.setup = Setup::Done;
            }
        }
    }

    fn read_command(&self) -> u8 {
        if self.read_in_service { self.in_service } else { self.requests }
    }
}

/// The pair of interrupt controllers of a PC.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pic {
    master: Chip,
    slave: Chip,
}

impl Default for Pic {
    fn default() -> Self {
        Self::new()
    }
}

impl Pic {
    /// Everything the pair remembers, as bytes for the state hash.
    #[must_use]
    pub fn state(&self) -> StateBytes {
        let mut bytes = StateBytes::new();
        for (which, chip) in [("first chip", &self.master), ("second chip", &self.slave)] {
            bytes = bytes
                .name(format!("{which}: requests"))
                .u8(chip.requests)
                .name(format!("{which}: lines being served"))
                .u8(chip.in_service)
                .name(format!("{which}: mask"))
                .u8(chip.mask)
                .name(format!("{which}: line levels"))
                .u8(chip.lines)
                .name(format!("{which}: set-up"))
                .u8(chip.vector_base)
                .u8(chip.setup as u8)
                .bool(chip.wants_mode_word)
                .bool(chip.auto_end)
                .bool(chip.read_in_service);
        }
        bytes
    }

    /// Both chips with every line masked.
    #[must_use]
    pub fn new() -> Self {
        Self { master: Chip::new(), slave: Chip::new() }
    }

    /// A device sets the level of interrupt line `irq` (0 to 15).
    pub fn set_irq(&mut self, irq: u8, high: bool) {
        match irq {
            0..8 => self.master.set_line(irq, high),
            8..16 => self.slave.set_line(irq - 8, high),
            _ => {}
        }
    }

    /// A device asks once: the line falls and rises again.
    pub fn pulse(&mut self, irq: u8) {
        self.set_irq(irq, false);
        self.set_irq(irq, true);
    }

    /// What the slave contributes to the master's inputs.
    fn cascade(&self) -> u8 {
        if self.slave.next_line(0).is_some() { 1 << CASCADE_LINE } else { 0 }
    }

    /// Whether the controller is asking for the CPU.
    #[must_use]
    pub fn interrupt_pending(&self) -> bool {
        self.master.next_line(self.cascade()).is_some()
    }

    /// The CPU accepts an interrupt. Returns its vector, or `None` when nothing is pending.
    pub fn acknowledge(&mut self) -> Option<u8> {
        let line = self.master.next_line(self.cascade())?;
        if line == CASCADE_LINE
            && let Some(slave_line) = self.slave.next_line(0)
        {
            self.slave.serve(slave_line);
            self.master.serve(CASCADE_LINE);
            return Some(self.slave.vector_base + slave_line);
        }
        self.master.serve(line);
        Some(self.master.vector_base + line)
    }

    /// Whether a request on `irq` would reach the CPU as things stand.
    ///
    /// It would not while the line is masked, and not while the handler of that line, or of
    /// a more urgent one, has not told the controller it is done. Only the guest changes
    /// either, so for a guest that has halted the answer is final.
    #[must_use]
    pub fn can_deliver(&self, irq: u8) -> bool {
        match irq {
            0..8 => self.master.can_deliver(irq),
            8..16 => self.slave.can_deliver(irq - 8) && self.master.can_deliver(CASCADE_LINE),
            _ => false,
        }
    }

    /// Whether the guest has told the controller to ignore `irq`.
    #[must_use]
    pub fn is_masked(&self, irq: u8) -> bool {
        match irq {
            0..8 => self.master.mask & (1 << irq) != 0,
            8..16 => {
                self.slave.mask & (1 << (irq - 8)) != 0
                    || self.master.mask & (1 << CASCADE_LINE) != 0
            }
            _ => true,
        }
    }

    /// The guest reads one of the four ports.
    #[must_use]
    pub fn read(&self, port: u16) -> u8 {
        match port {
            0x20 => self.master.read_command(),
            0x21 => self.master.mask,
            0xa0 => self.slave.read_command(),
            0xa1 => self.slave.mask,
            _ => 0xff,
        }
    }

    /// The guest writes one of the four ports.
    pub fn write(&mut self, port: u16, value: u8) {
        match port {
            0x20 => self.master.write_command(value),
            0x21 => self.master.write_data(value),
            0xa0 => self.slave.write_command(value),
            0xa1 => self.slave.write_data(value),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sets the pair up the way Linux does: vectors 0x30 and 0x38, slave on line 2.
    fn linux_setup() -> Pic {
        let mut pic = Pic::new();
        pic.write(0x21, 0xff);
        pic.write(0x20, 0x11);
        pic.write(0x21, 0x30);
        pic.write(0x21, 0x04);
        pic.write(0x21, 0x01);
        pic.write(0xa0, 0x11);
        pic.write(0xa1, 0x38);
        pic.write(0xa1, 0x02);
        pic.write(0xa1, 0x01);
        // Unmask everything.
        pic.write(0x21, 0x00);
        pic.write(0xa1, 0x00);
        pic
    }

    #[test]
    fn nothing_is_delivered_before_the_guest_sets_the_chips_up() {
        let mut pic = Pic::new();
        pic.pulse(0);
        assert!(!pic.interrupt_pending());
        assert_eq!(pic.acknowledge(), None);
    }

    #[test]
    fn a_request_becomes_a_vector_and_stays_in_service_until_the_guest_ends_it() {
        let mut pic = linux_setup();
        pic.pulse(0);
        assert!(pic.interrupt_pending());
        assert_eq!(pic.acknowledge(), Some(0x30));

        // The same line asks again while its handler runs: it must wait.
        pic.pulse(0);
        assert!(!pic.interrupt_pending());

        // End of interrupt for line 0, the way Linux sends it.
        pic.write(0x20, 0x60);
        assert!(pic.interrupt_pending());
        assert_eq!(pic.acknowledge(), Some(0x30));
    }

    #[test]
    fn a_line_cannot_deliver_while_masked_or_while_a_handler_is_not_done() {
        let mut pic = linux_setup();
        assert!(pic.can_deliver(0) && pic.can_deliver(4) && pic.can_deliver(8));

        // Line 4 is being served: line 0 is more urgent and still gets through. Line 4
        // itself and the lines after it do not.
        pic.pulse(4);
        assert_eq!(pic.acknowledge(), Some(0x34));
        assert!(pic.can_deliver(0));
        assert!(!pic.can_deliver(4));
        assert!(!pic.can_deliver(5));
        // The second chip reports through line 2, which is more urgent than line 4.
        assert!(pic.can_deliver(8));
        pic.write(0x20, 0x64);
        assert!(pic.can_deliver(4));

        // Line 0 is being served: nothing on the first chip gets through, line 0 included.
        pic.pulse(0);
        assert_eq!(pic.acknowledge(), Some(0x30));
        assert!(!pic.can_deliver(0));
        assert!(!pic.can_deliver(8));
        pic.write(0x20, 0x60);
        assert!(pic.can_deliver(0));

        // A mask.
        pic.write(0x21, 0x01);
        assert!(!pic.can_deliver(0));
        assert!(pic.can_deliver(4));
        // Line 2 masked: the whole second chip is cut off.
        pic.write(0x21, 0x04);
        assert!(!pic.can_deliver(8));
        assert!(!pic.can_deliver(16));
    }

    #[test]
    fn a_lower_line_number_wins_and_a_higher_one_waits_its_turn() {
        let mut pic = linux_setup();
        pic.pulse(4);
        pic.pulse(0);
        assert_eq!(pic.acknowledge(), Some(0x30));
        // Line 4 has a lower priority than line 0, which is in service.
        assert!(!pic.interrupt_pending());
        pic.write(0x20, 0x20);
        assert_eq!(pic.acknowledge(), Some(0x34));

        // The other way round: line 0 interrupts the handler of line 4.
        pic.pulse(0);
        assert!(pic.interrupt_pending());
        assert_eq!(pic.acknowledge(), Some(0x30));
        // The plain end-of-interrupt command ends the highest priority in service: line 0.
        pic.write(0x20, 0x20);
        pic.write(0x20, 0x0b);
        assert_eq!(pic.read(0x20), 1 << 4);
    }

    #[test]
    fn a_masked_line_is_remembered_and_delivered_when_unmasked() {
        let mut pic = linux_setup();
        pic.write(0x21, 0x01);
        assert!(pic.is_masked(0));
        pic.pulse(0);
        assert!(!pic.interrupt_pending());
        pic.write(0x21, 0x00);
        assert!(pic.interrupt_pending());
        assert_eq!(pic.acknowledge(), Some(0x30));
    }

    #[test]
    fn the_second_chip_reports_through_line_two_of_the_first() {
        let mut pic = linux_setup();
        pic.pulse(12);
        assert!(pic.interrupt_pending());
        assert_eq!(pic.acknowledge(), Some(0x38 + 4));

        // Both chips hold the interrupt in service.
        pic.write(0x20, 0x0b);
        pic.write(0xa0, 0x0b);
        assert_eq!(pic.read(0x20), 1 << 2);
        assert_eq!(pic.read(0xa0), 1 << 4);

        // Lines 3 to 7 of the first chip have a lower priority than the cascade.
        pic.pulse(5);
        assert!(!pic.interrupt_pending());
        // Linux ends both: the slave's line, then the cascade line.
        pic.write(0xa0, 0x64);
        pic.write(0x20, 0x62);
        assert_eq!(pic.acknowledge(), Some(0x35));

        // Masking the cascade line hides the whole second chip.
        pic.write(0x20, 0x65);
        pic.write(0x21, 0x04);
        assert!(pic.is_masked(12));
        pic.pulse(12);
        assert!(!pic.interrupt_pending());
    }

    #[test]
    fn the_mask_reads_back_which_is_how_linux_checks_the_chip_is_there() {
        let mut pic = linux_setup();
        pic.write(0x21, 0xfb);
        assert_eq!(pic.read(0x21), 0xfb);
        pic.write(0xa1, 0x5a);
        assert_eq!(pic.read(0xa1), 0x5a);
    }

    #[test]
    fn a_line_that_stays_high_asks_only_once() {
        let mut pic = linux_setup();
        pic.set_irq(4, true);
        assert_eq!(pic.acknowledge(), Some(0x34));
        pic.write(0x20, 0x64);
        // Still high, no new rise: no new request.
        pic.set_irq(4, true);
        assert!(!pic.interrupt_pending());
        pic.set_irq(4, false);
        pic.set_irq(4, true);
        assert!(pic.interrupt_pending());
    }

    #[test]
    fn automatic_end_of_interrupt_needs_no_command_from_the_guest() {
        let mut pic = Pic::new();
        pic.write(0x20, 0x11);
        pic.write(0x21, 0x30);
        pic.write(0x21, 0x04);
        pic.write(0x21, 0x03);
        pic.pulse(0);
        assert_eq!(pic.acknowledge(), Some(0x30));
        pic.pulse(0);
        assert_eq!(pic.acknowledge(), Some(0x30));
    }
}
