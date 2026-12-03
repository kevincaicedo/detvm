//! Which CPU this is: the model, its microcode, and the kind of core.
//!
//! A count of guest work is exact on one CPU model with one microcode, as far as an
//! experiment on that CPU can show, and says nothing about another. So every record of a run
//! names the CPU it was made on, and a replay on another one is refused.

use std::arch::x86_64::__cpuid;
use std::fmt;
use std::io;

/// The kind of core a thread is on, for CPUs that have two.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoreKind {
    /// The CPU has one kind of core.
    Only,
    /// A fast core of a CPU with two kinds (Intel calls it a P-core).
    Fast,
    /// A small core of a CPU with two kinds (an E-core).
    Small,
}

impl CoreKind {
    /// The kind as one word, for records.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Only => "only",
            Self::Fast => "fast",
            Self::Small => "small",
        }
    }
}

/// The CPU a thread is running on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostCpu {
    /// The maker's twelve letters, such as `GenuineIntel`.
    pub vendor: String,
    /// The family, with the extended family added in.
    pub family: u32,
    /// The model, with the extended model added in.
    pub model: u32,
    /// The stepping.
    pub stepping: u32,
    /// The name the CPU gives itself.
    pub brand: String,
    /// The microcode revision the kernel reports, or `None` when it reports none (inside
    /// some virtual machines).
    pub microcode: Option<u64>,
    /// The kind of core.
    pub core: CoreKind,
    /// The CPU's number on this machine. Where the thread ran, not part of what the CPU is.
    pub number: usize,
}

impl HostCpu {
    /// Describes the CPU the calling thread is on. Pin the thread first: on a CPU with two
    /// kinds of core the answer depends on where the thread happens to be.
    ///
    /// # Errors
    ///
    /// Fails when the kernel will not say which CPU the thread is on.
    pub fn here() -> io::Result<Self> {
        // SAFETY: sched_getcpu takes no argument and touches no memory of ours.
        let number = unsafe { libc::sched_getcpu() };
        let number = usize::try_from(number).map_err(|_| io::Error::last_os_error())?;

        let leaf0 = __cpuid(0);
        let vendor: Vec<u8> =
            [leaf0.ebx, leaf0.edx, leaf0.ecx].into_iter().flat_map(u32::to_le_bytes).collect();

        // Leaf 1: the stepping in bits 0 to 3, the model in 4 to 7, the family in 8 to 11,
        // and the extensions of model and family above them.
        let signature = __cpuid(1).eax;
        let base_family = (signature >> 8) & 0xF;
        let base_model = (signature >> 4) & 0xF;
        let family =
            if base_family == 0xF { base_family + ((signature >> 20) & 0xFF) } else { base_family };
        let model = if base_family == 0x6 || base_family == 0xF {
            base_model | ((signature >> 12) & 0xF0)
        } else {
            base_model
        };

        let brand: Vec<u8> = if __cpuid(0x8000_0000).eax >= 0x8000_0004 {
            (0x8000_0002..=0x8000_0004u32)
                .flat_map(|leaf| {
                    let answer = __cpuid(leaf);
                    [answer.eax, answer.ebx, answer.ecx, answer.edx]
                })
                .flat_map(u32::to_le_bytes)
                .take_while(|byte| *byte != 0)
                .collect()
        } else {
            Vec::new()
        };

        // Leaf 7 says whether the CPU has two kinds of core (bit 15 of edx), and leaf 0x1A
        // which kind this one is: 0x40 in the top byte of eax is a fast core, 0x20 a small one.
        let hybrid = leaf0.eax >= 0x1A && __cpuid(7).edx & (1 << 15) != 0;
        let core = match (hybrid, __cpuid(0x1A).eax >> 24) {
            (true, 0x40) => CoreKind::Fast,
            (true, 0x20) => CoreKind::Small,
            _ => CoreKind::Only,
        };

        let microcode = std::fs::read_to_string(format!(
            "/sys/devices/system/cpu/cpu{number}/microcode/version"
        ))
        .ok()
        .and_then(|text| {
            let text = text.trim();
            u64::from_str_radix(text.strip_prefix("0x").unwrap_or(text), 16).ok()
        });

        Ok(Self {
            vendor: String::from_utf8_lossy(&vendor).into_owned(),
            family,
            model,
            stepping: signature & 0xF,
            brand: String::from_utf8_lossy(&brand).trim().to_owned(),
            microcode,
            core,
            number,
        })
    }

    /// The CPU's model in one line: maker, family, model, stepping and name. Two CPUs with
    /// the same line are the same model.
    #[must_use]
    pub fn model_line(&self) -> String {
        format!(
            "{} family {} model {} stepping {} ({})",
            self.vendor, self.family, self.model, self.stepping, self.brand
        )
    }

    /// The microcode revision in one word: hex, or `unknown`.
    #[must_use]
    pub fn microcode_word(&self) -> String {
        self.microcode.map_or_else(|| "unknown".to_owned(), |revision| format!("{revision:#x}"))
    }
}

impl fmt::Display for HostCpu {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}, microcode {}, CPU {} ({} kind of core)",
            self.model_line(),
            self.microcode_word(),
            self.number,
            self.core.name()
        )
    }
}
