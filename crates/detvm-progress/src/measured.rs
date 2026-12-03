//! What experiment E1 found, CPU by CPU.
//!
//! Whether a hardware counter gives the same count for the same guest work every time cannot
//! be read off a data sheet. It is measured: a guest whose work is known to the instruction
//! runs for a long time while the host is disturbed in every way detvm can arrange, and
//! every count is compared (`detvm count`, and `docs/m4-guest-work-counter.md` for the
//! numbers). This table holds the results, so that the monitor can refuse a counter that
//! was measured and found wrong, and say so when it runs on a CPU nobody has measured.
//!
//! A result belongs to one model, one stepping, one microcode and one kind of core. The
//! same model with another microcode is not measured.

use detvm_core::WorkUnit;

use crate::host::{CoreKind, HostCpu};

/// What is known about one counter on one CPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Measured {
    /// E1 found no round with a wrong count.
    Exact,
    /// E1 found wrong counts. The text says what makes them wrong.
    NotExact(&'static str),
    /// Nobody has run E1 on this CPU with this microcode.
    NotMeasured,
}

/// One line of the table: a CPU, and what each counter did on each kind of its cores.
struct Row {
    vendor: &'static str,
    family: u32,
    model: u32,
    stepping: u32,
    microcode: u64,
    core: CoreKind,
    instructions: Measured,
    branches: Measured,
}

/// Why the small cores of the 13th generation cannot count instructions for detvm.
const ONE_PER_ENTRY: &str = "it counts one instruction too many every time the guest leaves \
     guest mode and comes back, and the host decides how often that happens";

/// The CPUs E1 has been run on.
///
/// 2026-12-02, Core i7-13700KF, microcode 0x133, Linux 7.0.0-44 with stock perf. On the
/// fast cores both counters were exact. On the small cores the count of conditional
/// branches was exact, and the count of instructions was over by exactly the number of
/// entries into guest mode in every round.
const TABLE: &[Row] = &[
    Row {
        vendor: "GenuineIntel",
        family: 6,
        model: 0xB7,
        stepping: 1,
        microcode: 0x133,
        core: CoreKind::Fast,
        instructions: Measured::Exact,
        branches: Measured::Exact,
    },
    Row {
        vendor: "GenuineIntel",
        family: 6,
        model: 0xB7,
        stepping: 1,
        microcode: 0x133,
        core: CoreKind::Small,
        instructions: Measured::NotExact(ONE_PER_ENTRY),
        branches: Measured::Exact,
    },
];

/// What E1 found about counting `unit` on `cpu`.
#[must_use]
pub fn measured(cpu: &HostCpu, unit: WorkUnit) -> Measured {
    TABLE
        .iter()
        .find(|row| {
            row.vendor == cpu.vendor
                && row.family == cpu.family
                && row.model == cpu.model
                && row.stepping == cpu.stepping
                && Some(row.microcode) == cpu.microcode
                && row.core == cpu.core
        })
        .map_or(Measured::NotMeasured, |row| match unit {
            WorkUnit::Instructions => row.instructions,
            WorkUnit::Branches => row.branches,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(core: CoreKind) -> HostCpu {
        HostCpu {
            vendor: "GenuineIntel".to_owned(),
            family: 6,
            model: 0xB7,
            stepping: 1,
            brand: "13th Gen Intel(R) Core(TM) i7-13700KF".to_owned(),
            microcode: Some(0x133),
            core,
            number: 0,
        }
    }

    #[test]
    fn the_reference_cpus_fast_cores_count_both_units_exactly() {
        let cpu = reference(CoreKind::Fast);
        assert_eq!(measured(&cpu, WorkUnit::Instructions), Measured::Exact);
        assert_eq!(measured(&cpu, WorkUnit::Branches), Measured::Exact);
    }

    #[test]
    fn its_small_cores_count_branches_exactly_and_instructions_not() {
        let cpu = reference(CoreKind::Small);
        assert!(matches!(measured(&cpu, WorkUnit::Instructions), Measured::NotExact(_)));
        assert_eq!(measured(&cpu, WorkUnit::Branches), Measured::Exact);
    }

    #[test]
    fn another_microcode_model_or_maker_is_not_measured() {
        for unit in WorkUnit::ALL {
            let other = HostCpu { microcode: Some(0x134), ..reference(CoreKind::Fast) };
            assert_eq!(measured(&other, unit), Measured::NotMeasured);
            let unknown = HostCpu { microcode: None, ..reference(CoreKind::Fast) };
            assert_eq!(measured(&unknown, unit), Measured::NotMeasured);
            let other = HostCpu { model: 0x97, ..reference(CoreKind::Fast) };
            assert_eq!(measured(&other, unit), Measured::NotMeasured);
            let other = HostCpu { stepping: 2, ..reference(CoreKind::Small) };
            assert_eq!(measured(&other, unit), Measured::NotMeasured);
            let other = HostCpu { vendor: "AuthenticAMD".to_owned(), ..reference(CoreKind::Fast) };
            assert_eq!(measured(&other, unit), Measured::NotMeasured);
            // A CPU with one kind of core is not this CPU's fast core.
            let other = HostCpu { core: CoreKind::Only, ..reference(CoreKind::Fast) };
            assert_eq!(measured(&other, unit), Measured::NotMeasured);
        }
    }
}
