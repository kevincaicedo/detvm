//! The real-time clock: the chip a PC asks for the date.
//!
//! The guest writes a register number to port `0x70` and reads the register from port `0x71`.
//! A kernel reads the date once at boot and keeps time by itself afterwards.
//!
//! The date here is a constant plus the guest's own time. The host's date would be
//! something from outside the guest, different on every run.
//!
//! A machine's first boot reads the chip in its first second, and gets the constant. A
//! boot after a power cut (milestone M9) reads it later, and gets a later date: the chip
//! has a battery, and time did not go back while the power was off.

use detvm_core::StateBytes;

/// The date every guest's time begins at: Thursday, 1 January 2026, 00:00:00 UTC, as days
/// since 1 January 1970.
const FIRST_DAY: u64 = 20_454;
/// Which day of the week that is, counted the chip's way: Sunday is 1, so Thursday is 5.
const FIRST_WEEKDAY: u64 = 5;

/// A date and a time of day, as the chip's registers hold them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Date {
    seconds: u64,
    minutes: u64,
    hours: u64,
    weekday: u64,
    day: u64,
    month: u64,
    year: u64,
}

impl Date {
    /// The date `now_ns` nanoseconds after the guest's time began.
    fn at(now_ns: u64) -> Self {
        let seconds = now_ns / 1_000_000_000;
        let days = seconds / 86_400;
        // Days to a date in the calendar, by the usual arithmetic on eras of 400 years
        // that begin on 1 March, where a leap day is the last day of its year.
        let shifted = FIRST_DAY + days + 719_468;
        let era = shifted / 146_097;
        let day_of_era = shifted % 146_097;
        let year_of_era =
            (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let shifted_month = (5 * day_of_year + 2) / 153;
        let month = if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 };
        Self {
            seconds: seconds % 60,
            minutes: seconds / 60 % 60,
            hours: seconds / 3_600 % 24,
            weekday: (FIRST_WEEKDAY - 1 + days) % 7 + 1,
            day: day_of_year - (153 * shifted_month + 2) / 5 + 1,
            month,
            year: year_of_era + era * 400 + u64::from(month <= 2),
        }
    }
}

/// A number below a hundred as two decimal digits, one per half byte: the chip's default
/// format.
fn digits(number: u64) -> u8 {
    (((number / 10 % 10) << 4) | (number % 10)) as u8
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
    /// The date itself follows from the guest's time.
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

    /// The guest reads port `0x71` at virtual time `now_ns`: the chosen register.
    #[must_use]
    pub fn read(&self, now_ns: u64) -> u8 {
        let date = Date::at(now_ns);
        match self.selected {
            0x00 => digits(date.seconds),
            0x02 => digits(date.minutes),
            0x04 => digits(date.hours),
            0x06 => digits(date.weekday),
            0x07 => digits(date.day),
            0x08 => digits(date.month),
            0x09 => digits(date.year % 100),
            0x0a => STATUS_A,
            0x0b => STATUS_B,
            0x0d => STATUS_D,
            0x32 => digits(date.year / 100),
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
        rtc.read(0)
    }

    /// Century, year, month, day, weekday, hours, minutes and seconds at `now_ns`.
    fn date(now_ns: u64) -> [u8; 8] {
        let mut rtc = Rtc::new();
        [0x32, 0x09, 0x08, 0x07, 0x06, 0x04, 0x02, 0x00].map(|number| {
            rtc.select(number);
            rtc.read(now_ns)
        })
    }

    #[test]
    fn the_date_is_the_first_of_january_2026_in_every_guests_first_second() {
        let thursday = [0x20, 0x26, 0x01, 0x01, 0x05, 0x00, 0x00, 0x00];
        assert_eq!(date(0), thursday);
        assert_eq!(date(999_999_999), thursday);
    }

    #[test]
    fn the_date_goes_on_with_the_guests_time() {
        const SECOND: u64 = 1_000_000_000;
        const DAY: u64 = 86_400 * SECOND;
        assert_eq!(date(SECOND), [0x20, 0x26, 0x01, 0x01, 0x05, 0x00, 0x00, 0x01]);
        assert_eq!(date(3_661 * SECOND), [0x20, 0x26, 0x01, 0x01, 0x05, 0x01, 0x01, 0x01]);
        assert_eq!(date(DAY - 1), [0x20, 0x26, 0x01, 0x01, 0x05, 0x23, 0x59, 0x59]);
        // Friday the 2nd, Sunday the 4th (day 1 of the chip's week), the last of January.
        assert_eq!(date(DAY)[..5], [0x20, 0x26, 0x01, 0x02, 0x06]);
        assert_eq!(date(3 * DAY)[..5], [0x20, 0x26, 0x01, 0x04, 0x01]);
        assert_eq!(date(30 * DAY)[..5], [0x20, 0x26, 0x01, 0x31, 0x07]);
        // 2026 is no leap year: 28 February is followed by 1 March.
        assert_eq!(date(58 * DAY)[..4], [0x20, 0x26, 0x02, 0x28]);
        assert_eq!(date(59 * DAY)[..4], [0x20, 0x26, 0x03, 0x01]);
        assert_eq!(date(364 * DAY)[..4], [0x20, 0x26, 0x12, 0x31]);
        assert_eq!(date(365 * DAY)[..5], [0x20, 0x27, 0x01, 0x01, 0x06]);
        // 2028 is one: 29 February exists, 790 days in.
        assert_eq!(date(789 * DAY)[..4], [0x20, 0x28, 0x02, 0x29]);
        assert_eq!(date(790 * DAY)[..4], [0x20, 0x28, 0x03, 0x01]);
        // Every day of 500 years follows the day before it.
        let mut before = date(0);
        for day in 1..500 * 365 {
            let now = date(day * DAY);
            let next_day = now[3] == before[3] + 1
                || (before[3] & 0x0f == 9 && now[3] == (before[3] & 0xf0) + 0x10);
            let first = now[3] == 0x01 && before[3] >= 0x28;
            assert!(next_day || first, "day {day}: {before:02x?} then {now:02x?}");
            assert_eq!(u64::from(now[4]), u64::from(before[4]) % 7 + 1, "day {day}");
            before = now;
        }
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
