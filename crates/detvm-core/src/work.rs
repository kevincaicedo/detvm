//! W, the guest's work: what it is counted in, and how fast it moves the clock.
//!
//! W is a count of things the guest has finished, read from a hardware counter that runs
//! only while the CPU is in guest mode. It is the one measure of "how far has the guest got"
//! that the host cannot disturb: an interrupt on the host, a page fault the host takes for
//! the guest, the monitor's own work between two exits, none of it is counted.
//!
//! This module is the part of that idea that needs no hardware: the names of the two things
//! that can be counted, and the arithmetic from a count to nanoseconds. The counter itself
//! is in the `detvm-progress` crate.

/// What W counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkUnit {
    /// Instructions the guest finished ("retired").
    Instructions,
    /// Conditional branches the guest finished, taken or not.
    Branches,
}

impl WorkUnit {
    /// Both units.
    pub const ALL: [Self; 2] = [Self::Instructions, Self::Branches];

    /// The unit detvm counts in when nothing else is asked for.
    ///
    /// Experiment E1 chose it (2026-12-02, `docs/m4-guest-work-counter.md`). On the fast
    /// cores of the reference CPU both units were exact, so the choice went by what each is
    /// like to use. One number of instructions names one point of a run, which is what
    /// stopping at a chosen W needs; a number of branches names a stretch of code. And
    /// instructions follow time more closely: ordinary programs differ about five times in
    /// instructions per nanosecond, and sixty times in branches.
    ///
    /// Branches stay as the second choice: they were also exact on the small cores, where
    /// instructions were not.
    pub const CHOSEN: Self = Self::Instructions;

    /// The unit's name on the command line and in records.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Instructions => "instructions",
            Self::Branches => "branches",
        }
    }

    /// The unit called `name`.
    #[must_use]
    pub fn by_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|unit| unit.name() == name)
    }

    /// What the unit is, in words.
    #[must_use]
    pub fn about(self) -> &'static str {
        match self {
            Self::Instructions => "instructions retired",
            Self::Branches => "conditional branches retired",
        }
    }

    /// What one unit is worth in guest time when nothing else is asked for: a nanosecond
    /// for every eight instructions, or for every conditional branch.
    ///
    /// Chosen so that a guest that only computes sees about real speed on the reference
    /// CPU. No single number does that for every program. Ten ordinary programs on a fast
    /// core finished between 3.7 and 20 instructions a nanosecond (a hash, compressors, a
    /// sort, interpreters, a compiler), 8.7 in the geometric mean, and between 0.06 and 3.7
    /// conditional branches, 1.0 in the mean. The numbers are in
    /// `docs/m4-guest-work-counter.md`.
    #[must_use]
    pub const fn pace(self) -> Pace {
        match self {
            Self::Instructions => Pace::new(1, 8),
            Self::Branches => Pace::new(1, 1),
        }
    }
}

/// How fast work moves the clock: `ns` nanoseconds for every `units` of work.
///
/// It is a fraction because one unit is less than a nanosecond: a fast core finishes several
/// instructions in one. Whole numbers keep the arithmetic exact, and the same on every
/// machine. A floating-point number would be neither.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pace {
    /// Nanoseconds.
    ns: u64,
    /// The amount of work that takes them. Never zero.
    units: u64,
}

impl Pace {
    /// Work moves no time at all. A clock at this pace moves only by its exits, as the clock
    /// of milestone M3 did.
    pub const STILL: Self = Self { ns: 0, units: 1 };

    /// `ns` nanoseconds for every `units` of work.
    ///
    /// # Panics
    ///
    /// When `units` is zero: no amount of time is "per nothing".
    #[must_use]
    pub const fn new(ns: u64, units: u64) -> Self {
        assert!(units != 0, "a pace needs an amount of work to be per");
        Self { ns, units }
    }

    /// The nanoseconds of the fraction.
    #[must_use]
    pub const fn ns(self) -> u64 {
        self.ns
    }

    /// The units of the fraction.
    #[must_use]
    pub const fn units(self) -> u64 {
        self.units
    }

    /// How long `work` takes at this pace, in nanoseconds, rounded down.
    ///
    /// The whole amount is converted in one step, never piece by piece: the sum of two
    /// rounded pieces can be one less than the rounded sum, and time would then depend on
    /// where the pieces were cut.
    #[must_use]
    pub const fn ns_for(self, work: u64) -> u64 {
        let ns = work as u128 * self.ns as u128 / self.units as u128;
        if ns > u64::MAX as u128 { u64::MAX } else { ns as u64 }
    }
}

impl std::fmt::Display for Pace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.ns, self.units)
    }
}

impl std::str::FromStr for Pace {
    type Err = String;

    /// Reads `ns/units`, such as `1/4` for a nanosecond every four units. A bare number is
    /// nanoseconds per one unit.
    fn from_str(text: &str) -> Result<Self, String> {
        let bad = || format!("a pace is nanoseconds/units, such as 1/4, got `{text}`");
        let (ns, units) = text.split_once('/').unwrap_or((text, "1"));
        let ns: u64 = ns.trim().parse().map_err(|_| bad())?;
        let units: u64 = units.trim().parse().map_err(|_| bad())?;
        if units == 0 {
            return Err(bad());
        }
        Ok(Self { ns, units })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_have_names() {
        for unit in WorkUnit::ALL {
            assert_eq!(WorkUnit::by_name(unit.name()), Some(unit));
        }
        assert_eq!(WorkUnit::by_name("cycles"), None);
    }

    #[test]
    fn a_pace_turns_work_into_whole_nanoseconds_rounded_down() {
        let pace = Pace::new(1, 4);
        assert_eq!(pace.ns_for(0), 0);
        assert_eq!(pace.ns_for(3), 0);
        assert_eq!(pace.ns_for(4), 1);
        assert_eq!(pace.ns_for(1_000_000_007), 250_000_001);
        assert_eq!(Pace::new(3, 2).ns_for(5), 7);
        assert_eq!(Pace::STILL.ns_for(u64::MAX), 0);
    }

    #[test]
    fn time_does_not_depend_on_where_the_work_was_read() {
        // Three units of work at a quarter of a nanosecond each, read one at a time, must
        // not come to less than the same work read at once.
        let pace = Pace::new(1, 4);
        let whole = pace.ns_for(1_003);
        let in_pieces: u64 = (0..1_003).map(|_| pace.ns_for(1)).sum();
        assert_eq!(whole, 250);
        assert_eq!(in_pieces, 0, "this is why a clock converts its whole count each time");
    }

    #[test]
    fn a_pace_never_overflows() {
        // More nanoseconds than fit: the clock stops at the end of time. It does not wrap.
        assert_eq!(Pace::new(u64::MAX, 1).ns_for(u64::MAX), u64::MAX);
        assert_eq!(Pace::new(1_000, 1).ns_for(u64::MAX / 2), u64::MAX);
    }

    #[test]
    fn a_pace_is_written_and_read_as_a_fraction() {
        let pace: Pace = "1/4".parse().expect("a fraction");
        assert_eq!(pace, Pace::new(1, 4));
        assert_eq!(pace.to_string(), "1/4");
        assert_eq!("3".parse::<Pace>(), Ok(Pace::new(3, 1)));
        assert!("1/0".parse::<Pace>().is_err());
        assert!("fast".parse::<Pace>().is_err());
    }
}
