//! The real-time clock: the chip a PC asks for the date.
//!
//! The guest writes a register number to port `0x70` and reads the register from port `0x71`.
//! A kernel reads the date once at boot and keeps time by itself afterwards.
//!
//! The date here is a constant. The host's date would be something from outside the guest,
//! different on every run. From M3 the clock is this constant plus virtual time.

use detvm_core::StateBytes;

/// The date every guest boots at: Thursday, 1 January 2026, 00:00:00 UTC.
///
/// Each register holds two decimal digits, one per half byte, which is the chip's default
/// format.
mod boot_date {
    pub const SECONDS: u8 = 0x00;
    pub const MINUTES: u8 = 0x00;
    pub const HOURS: u8 = 0x00;
    /// Sunday is 1, so Thursday is 5.
    pub const WEEKDAY: u8 = 0x05;
    pub const DAY: u8 = 0x01;
    pub const MONTH: u8 = 0x01;
    pub const YEAR: u8 = 0x26;
    pub const CENTURY: u8 = 0x20;
}

/// Status A: no update in progress, the standard clock divider.
const STATUS_A: u8 = 0x26;
/// Status B: 24-hour format, decimal digits, no interrupts.
const STATUS_B: u8 = 0x02;
/// Status D: the battery is good and the date is valid.
const STATUS_D: u8 = 0x80;

/// The real-time clock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rtc {
    selected: u8,
}

impl Rtc {
    /// Everything the clock remembers, as bytes for the state hash: the selected register.
    /// The date itself is a constant.
    #[must_use]
    pub fn state(&self) -> StateBytes {
        StateBytes::new().name("the selected register").u8(self.selected)
    }

    /// A clock with register 0 selected.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The guest writes port `0x70`: choose a register. The top bit is not part of the
    /// number: on a PC it switches a kind of interrupt off.
    pub fn select(&mut self, value: u8) {
        self.selected = value & 0x7f;
    }

    /// The guest reads port `0x70`.
    #[must_use]
    pub fn selected(&self) -> u8 {
        self.selected
    }

    /// The guest reads port `0x71`: the chosen register.
    #[must_use]
    pub fn read(&self) -> u8 {
        match self.selected {
            0x00 => boot_date::SECONDS,
            0x02 => boot_date::MINUTES,
            0x04 => boot_date::HOURS,
            0x06 => boot_date::WEEKDAY,
            0x07 => boot_date::DAY,
            0x08 => boot_date::MONTH,
            0x09 => boot_date::YEAR,
            0x0a => STATUS_A,
            0x0b => STATUS_B,
            0x0d => STATUS_D,
            0x32 => boot_date::CENTURY,
            // Alarm registers, status C, and the chip's spare storage: all empty.
            _ => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn register(rtc: &mut Rtc, number: u8) -> u8 {
        rtc.select(number);
        rtc.read()
    }

    #[test]
    fn the_date_is_the_first_of_january_2026_on_every_boot() {
        let mut rtc = Rtc::new();
        let date: Vec<u8> = [0x32, 0x09, 0x08, 0x07, 0x04, 0x02, 0x00]
            .map(|number| register(&mut rtc, number))
            .into();
        assert_eq!(date, [0x20, 0x26, 0x01, 0x01, 0x00, 0x00, 0x00]);
    }

    #[test]
    fn the_status_registers_say_the_date_is_ready_to_read() {
        let mut rtc = Rtc::new();
        // A kernel waits while the top bit of status A is set.
        assert_eq!(register(&mut rtc, 0x0a) & 0x80, 0);
        // Decimal digits and a 24-hour clock.
        assert_eq!(register(&mut rtc, 0x0b) & 0x06, 0x02);
        assert_eq!(register(&mut rtc, 0x0d) & 0x80, 0x80);
    }

    #[test]
    fn the_top_bit_of_the_register_number_is_ignored() {
        let mut rtc = Rtc::new();
        assert_eq!(register(&mut rtc, 0x80 | 0x09), 0x26);
        assert_eq!(rtc.selected(), 0x09);
    }
}
