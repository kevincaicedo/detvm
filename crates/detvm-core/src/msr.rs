//! Model-specific registers: which ones the guest may reach, and what the others answer.
//!
//! A model-specific register (MSR) is a numbered register that `RDMSR` reads and `WRMSR`
//! writes. There are thousands, and what each one means depends on the CPU model. Many of
//! them tell the truth about the host: its clock, its temperature, its speed, the version of
//! its microcode. A guest that can read those is not deterministic.
//!
//! So the rule is **deny first**. The host is told to hand every access to the monitor,
//! except for the registers in [`IN_KERNEL`]. Those stay with the host because their value
//! is whatever the guest last wrote and nothing else. For the rest, the monitor looks the
//! register up in [`RULES`]. A register with no rule does not exist: the access faults, as it
//! does on a CPU that lacks the register.
//!
//! Every entry of both tables carries one line of why. A register is added only when a guest
//! needs it and the reason can be written down.

/// A register that stays inside the host's virtual CPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KernelMsr {
    /// The register's number.
    pub index: u32,
    /// The name the processor manuals use.
    pub name: &'static str,
    /// Why the guest may reach it directly.
    pub why: &'static str,
}

/// The registers the guest reaches without the monitor: pure functions of the guest's own
/// writes. They are part of the state hash.
pub const IN_KERNEL: &[KernelMsr] = &[
    KernelMsr {
        index: 0x174,
        name: "IA32_SYSENTER_CS",
        why: "the code segment for the SYSENTER instruction; the guest writes it, the CPU uses it",
    },
    KernelMsr {
        index: 0x175,
        name: "IA32_SYSENTER_ESP",
        why: "the stack SYSENTER switches to; the guest's own value",
    },
    KernelMsr {
        index: 0x176,
        name: "IA32_SYSENTER_EIP",
        why: "the address SYSENTER jumps to; the guest's own value",
    },
    KernelMsr {
        index: 0x277,
        name: "IA32_PAT",
        why: "how page-table bits choose a caching type; the guest's own value, with a fixed \
              value after reset",
    },
    KernelMsr {
        index: 0xc000_0080,
        name: "IA32_EFER",
        why: "long mode and no-execute switches; a kernel cannot enter 64-bit mode without it",
    },
    KernelMsr {
        index: 0xc000_0081,
        name: "IA32_STAR",
        why: "the segments for the SYSCALL instruction; the guest's own value",
    },
    KernelMsr {
        index: 0xc000_0082,
        name: "IA32_LSTAR",
        why: "the address SYSCALL jumps to in 64-bit mode; the guest's own value",
    },
    KernelMsr {
        index: 0xc000_0083,
        name: "IA32_CSTAR",
        why: "the address SYSCALL jumps to from 32-bit programs; the guest's own value",
    },
    KernelMsr {
        index: 0xc000_0084,
        name: "IA32_FMASK",
        why: "the flags SYSCALL clears; the guest's own value",
    },
    KernelMsr {
        index: 0xc000_0100,
        name: "IA32_FS_BASE",
        why: "where the FS segment starts; every program's thread pointer lives here",
    },
    KernelMsr {
        index: 0xc000_0101,
        name: "IA32_GS_BASE",
        why: "where the GS segment starts; the kernel's per-CPU data lives here",
    },
    KernelMsr {
        index: 0xc000_0102,
        name: "IA32_KERNEL_GS_BASE",
        why: "the value SWAPGS exchanges with GS_BASE on every system call",
    },
    KernelMsr {
        index: 0xc000_0103,
        name: "IA32_TSC_AUX",
        why: "a number the kernel stores for RDTSCP and RDPID to return; the guest's own value",
    },
];

/// What a read of a register gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnRead {
    /// Always this value.
    Value(u64),
    /// The monitor's clock, as the time-stamp counter shows it.
    Clock,
    /// A general-protection fault.
    Fault,
}

/// What a write to a register does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnWrite {
    /// Nothing. The write is accepted and dropped, and a later read gives the fixed value.
    Ignore,
    /// A general-protection fault.
    Fault,
}

/// What the monitor does with one register.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rule {
    /// The register's number.
    pub index: u32,
    /// The name the processor manuals use.
    pub name: &'static str,
    /// What a read gives.
    pub read: OnRead,
    /// What a write does.
    pub write: OnWrite,
    /// Why.
    pub why: &'static str,
}

/// The microcode version of the reference CPU, as its register reports it: the number is in
/// the high half.
pub const MICROCODE_REVISION: u64 = 0x133 << 32;

/// The reference CPU's platform number, 1, in bits 50 to 52. Microcode files name the
/// platforms they fit, so a loader reads this.
pub const PLATFORM_ID: u64 = 1 << 50;

/// `IA32_MISC_ENABLE`: fast string instructions on (bit 0), and the two "this debug feature is
/// not available" bits (11 and 12) set, since the guest has no performance counters.
pub const MISC_ENABLE: u64 = (1 << 0) | (1 << 11) | (1 << 12);

/// `IA32_FEATURE_CONTROL`: locked (bit 0), with nothing switched on. Firmware leaves the
/// register like this on a machine where virtualization is off.
pub const FEATURE_CONTROL: u64 = 1 << 0;

/// The number of the time-stamp counter's register.
pub const TIME_STAMP_COUNTER: u32 = 0x10;

/// The registers the monitor answers, lowest number first. Any register that is neither here
/// nor in [`IN_KERNEL`] faults.
pub const RULES: &[Rule] = &[
    Rule {
        index: TIME_STAMP_COUNTER,
        name: "IA32_TIME_STAMP_COUNTER",
        read: OnRead::Clock,
        write: OnWrite::Fault,
        why: "the counter that the RDTSC instruction reads; read as a register it must show \
              the same clock, and the host would answer with its own; a guest has no business \
              setting the time, so a write faults",
    },
    Rule {
        index: 0x17,
        name: "IA32_PLATFORM_ID",
        read: OnRead::Value(PLATFORM_ID),
        write: OnWrite::Fault,
        why: "a kernel that finds no hypervisor reads it before looking for a microcode \
              update; the host's value would name the host's board",
    },
    Rule {
        index: 0x3a,
        name: "IA32_FEATURE_CONTROL",
        read: OnRead::Value(FEATURE_CONTROL),
        write: OnWrite::Fault,
        why: "Linux reads it on every Intel CPU; locked and empty tells it there is nothing \
              to set up, and a locked register faults on a write on real hardware too",
    },
    Rule {
        index: 0x8b,
        name: "IA32_BIOS_SIGN_ID",
        read: OnRead::Value(MICROCODE_REVISION),
        write: OnWrite::Ignore,
        why: "the microcode version: host truth, shown in /proc/cpuinfo and used to decide \
              which CPU bugs apply; the guest writes zero to it before reading, by the manual",
    },
    Rule {
        index: 0x1a0,
        name: "IA32_MISC_ENABLE",
        read: OnRead::Value(MISC_ENABLE),
        write: OnWrite::Fault,
        why: "Linux reads it on every Intel CPU; the host's value says how its firmware set \
              the machine up",
    },
];

/// The rule for register `index`, if the monitor answers it.
#[must_use]
pub fn rule(index: u32) -> Option<&'static Rule> {
    RULES.iter().find(|rule| rule.index == index)
}

/// What the guest reads from register `index`: its value, or `None` for a fault. `tsc` is
/// what the time-stamp counter shows at this moment, for the one register that is a clock.
#[must_use]
pub fn read(index: u32, tsc: u64) -> Option<u64> {
    match rule(index)?.read {
        OnRead::Value(value) => Some(value),
        OnRead::Clock => Some(tsc),
        OnRead::Fault => None,
    }
}

/// Whether a write to register `index` is accepted. An accepted write changes nothing.
#[must_use]
pub fn write(index: u32) -> bool {
    rule(index).is_some_and(|rule| rule.write == OnWrite::Ignore)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_tables_are_sorted_and_share_no_register() {
        assert!(IN_KERNEL.windows(2).all(|pair| pair[0].index < pair[1].index));
        assert!(RULES.windows(2).all(|pair| pair[0].index < pair[1].index));
        for kernel in IN_KERNEL {
            assert!(rule(kernel.index).is_none(), "{} is in both tables", kernel.name);
        }
    }

    #[test]
    fn every_entry_says_why() {
        assert!(IN_KERNEL.iter().all(|msr| !msr.why.is_empty() && !msr.name.is_empty()));
        assert!(RULES.iter().all(|rule| !rule.why.is_empty() && !rule.name.is_empty()));
    }

    #[test]
    fn a_register_with_no_rule_faults_both_ways() {
        // The temperature, the two speed counters, the counter's adjustment.
        for index in [0x19c, 0xe7, 0xe8, 0x3b] {
            assert_eq!(read(index, 77), None);
            assert!(!write(index));
        }
    }

    #[test]
    fn the_time_stamp_counter_reads_the_clock_and_cannot_be_set() {
        assert_eq!(read(TIME_STAMP_COUNTER, 0), Some(0));
        assert_eq!(read(TIME_STAMP_COUNTER, 123_456), Some(123_456));
        assert!(!write(TIME_STAMP_COUNTER));
        // It is the only register whose answer moves.
        for rule in RULES.iter().filter(|rule| rule.index != TIME_STAMP_COUNTER) {
            assert_eq!(read(rule.index, 1), read(rule.index, 2), "{}", rule.name);
        }
    }

    #[test]
    fn the_microcode_version_reads_fixed_and_swallows_the_write_before_it() {
        assert!(write(0x8b));
        assert_eq!(read(0x8b, 0), Some(0x133 << 32));
    }

    #[test]
    fn a_locked_register_reads_and_refuses_writes() {
        assert_eq!(read(0x3a, 0), Some(1));
        assert!(!write(0x3a));
    }
}
