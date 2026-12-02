//! What the guest's CPU says about itself.
//!
//! `CPUID` is the instruction a program uses to ask the CPU what it is and what it can do. In
//! a virtual machine the monitor chooses every answer. A kernel will not start in 64-bit mode
//! without a table, so M1 needs one.
//!
//! M1's table is the host's own, with two things taken out. M2 replaces it with a table that
//! is the same on every host.

/// One answer of the `CPUID` instruction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuidEntry {
    /// The question: the value in `eax` when `CPUID` is executed. Also called the leaf.
    pub function: u32,
    /// A second part of the question, in `ecx`, for the leaves that have sub-leaves.
    pub index: u32,
    /// The host's notes on the entry, such as "the index matters". Passed back unchanged.
    pub flags: u32,
    /// The answer.
    pub eax: u32,
    /// The answer.
    pub ebx: u32,
    /// The answer.
    pub ecx: u32,
    /// The answer.
    pub edx: u32,
}

/// Leaf 1, `edx`: the CPU has a local interrupt controller (APIC).
const LEAF1_EDX_APIC: u32 = 1 << 9;
/// Leaf 1, `ecx`: the newer form of that controller.
const LEAF1_ECX_X2APIC: u32 = 1 << 21;
/// Leaf 1, `ecx`: a timer inside that controller.
const LEAF1_ECX_TSC_DEADLINE: u32 = 1 << 24;
/// Leaf 1, `ecx`: "this is a virtual machine".
const LEAF1_ECX_HYPERVISOR: u32 = 1 << 31;
/// AMD's copy of leaf 1, where `edx` repeats the APIC bit.
const AMD_LEAF1: u32 = 0x8000_0001;
/// The range of leaves a hypervisor uses to introduce itself and offer shortcuts.
const HYPERVISOR_LEAVES: std::ops::RangeInclusive<u32> = 0x4000_0000..=0x4fff_ffff;

/// Turns the host's table into the one M1's guest sees.
///
/// - **No local APIC.** The board's interrupt controller is the old 8259 pair, modelled in
///   the monitor. With the APIC bits gone, the kernel uses that pair and never looks for a
///   controller inside the CPU.
/// - **No hypervisor.** The kernel must not learn that it is a guest, or it would ask the
///   host for the time.
pub fn for_first_boot(entries: &mut Vec<CpuidEntry>) {
    entries.retain(|entry| !HYPERVISOR_LEAVES.contains(&entry.function));
    for entry in entries {
        match entry.function {
            1 => {
                entry.edx &= !LEAF1_EDX_APIC;
                entry.ecx &= !(LEAF1_ECX_X2APIC | LEAF1_ECX_TSC_DEADLINE | LEAF1_ECX_HYPERVISOR);
            }
            AMD_LEAF1 => entry.edx &= !LEAF1_EDX_APIC,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(function: u32, ecx: u32, edx: u32) -> CpuidEntry {
        CpuidEntry { function, ecx, edx, ..CpuidEntry::default() }
    }

    #[test]
    fn the_apic_and_the_hypervisor_are_hidden_and_the_rest_is_kept() {
        let mut table = vec![
            entry(0, 0x1111, 0x2222),
            entry(1, u32::MAX, u32::MAX),
            entry(7, 0x3333, 0x4444),
            entry(0x4000_0000, 0x5555, 0x6666),
            entry(0x4000_0001, 0x7777, 0x8888),
            entry(0x8000_0001, u32::MAX, u32::MAX),
        ];

        for_first_boot(&mut table);

        let functions: Vec<u32> = table.iter().map(|entry| entry.function).collect();
        assert_eq!(functions, [0, 1, 7, 0x8000_0001]);

        // Leaf 1 lost exactly four bits.
        assert_eq!(table[1].edx, !(1 << 9));
        assert_eq!(table[1].ecx, !(1 << 21 | 1 << 24 | 1 << 31));
        // AMD's copy lost the APIC bit only.
        assert_eq!(table[3].edx, !(1 << 9));
        assert_eq!(table[3].ecx, u32::MAX);
        // Other leaves are untouched.
        assert_eq!(table[0], entry(0, 0x1111, 0x2222));
        assert_eq!(table[2], entry(7, 0x3333, 0x4444));
    }
}
