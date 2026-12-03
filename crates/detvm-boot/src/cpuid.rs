//! What the guest's CPU says about itself.
//!
//! `CPUID` is the instruction a program uses to ask the CPU what it is and what it can do. The
//! question is a number in `eax` (the *leaf*) and sometimes a second one in `ecx` (the
//! *sub-leaf*), and the answer comes back in four registers. In a virtual machine the monitor
//! chooses every answer.
//!
//! If the monitor passes the host's answers through, the guest learns which host it is on.
//! Two cores of one CPU already answer differently: each reports its own number, and on a
//! CPU with two kinds of core the caches differ too. A kernel that reads this takes different
//! paths, and a run stops being repeatable.
//!
//! So detvm describes **one fixed CPU**, written out in [`fixed`]. It is a fast core of the
//! reference machine (an Intel Core i7-13700KF) with everything removed that would tell the
//! guest about the host, about time, or about randomness:
//!
//! | Removed | Why |
//! |---|---|
//! | Every sign of a hypervisor, and its leaves | The kernel must not ask the host for the time. |
//! | The local interrupt controller (APIC, x2APIC, its timer) | The board's controller is the old 8259 pair, in the monitor. |
//! | `RDRAND`, `RDSEED` | Hardware randomness. With the bits gone, an Intel host makes the instructions fault. |
//! | Transactional memory (TSX) | Whether a transaction aborts depends on the cache. The reference CPU has none. |
//! | Performance counters (leaf `0xA`), thermal and power (leaf 6), `MONITOR`/`MWAIT` (leaf 5) | Host noise, temperature, speed. |
//! | Topology (leaves `0xB`, `0x1F`), the "two kinds of core" leaf `0x1A`, hyper-threading | One thread, one core. The host's answers name the core the thread happens to be on. |
//! | `TSC_ADJUST`, the wait instructions (`TPAUSE`, `UMWAIT`) | Time. |
//! | Machine-check, memory-type-range registers | Their registers are not on the allow list. The guest kernel is built without both. |
//! | Speculation controls, `ARCH_CAPABILITIES`, CET, protection keys, `XSAVES` | Each brings registers the monitor would have to answer. Nothing the guest needs. |
//! | Virtualization (VMX) | Guests do not run guests. |
//!
//! Two leaves say how fast the clock runs. They give **1 GHz**, the speed virtual time will
//! have from milestone M3 on. A kernel that reads them does not measure the speed itself.
//!
//! A few answers change while the guest runs, because they mirror the guest's own registers
//! (for example "the operating system has switched on `XSAVE`"). The table holds their value
//! after reset. They depend on nothing but what the guest did.

/// One answer of the `CPUID` instruction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuidEntry {
    /// The question: the value in `eax` when `CPUID` is executed. Also called the leaf.
    pub function: u32,
    /// A second part of the question, in `ecx`, for the leaves that have sub-leaves.
    pub index: u32,
    /// Notes on the entry. Bit 0 ([`INDEXED`]) says that the sub-leaf matters.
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

impl CpuidEntry {
    /// The four answer registers, in the order `eax`, `ebx`, `ecx`, `edx`.
    #[must_use]
    pub fn registers(&self) -> [u32; 4] {
        [self.eax, self.ebx, self.ecx, self.edx]
    }

    fn register_mut(&mut self, register: Register) -> &mut u32 {
        match register {
            Register::Eax => &mut self.eax,
            Register::Ebx => &mut self.ebx,
            Register::Ecx => &mut self.ecx,
            Register::Edx => &mut self.edx,
        }
    }

    fn register(&self, register: Register) -> u32 {
        self.registers()[register as usize]
    }
}

/// In [`CpuidEntry::flags`]: the entry answers one sub-leaf only. Without it the entry
/// answers the leaf whatever the sub-leaf is. This is KVM's own flag, with KVM's value.
pub const INDEXED: u32 = 1;

/// One of the four registers an answer comes back in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Register {
    /// `eax`
    Eax = 0,
    /// `ebx`
    Ebx = 1,
    /// `ecx`
    Ecx = 2,
    /// `edx`
    Edx = 3,
}

impl Register {
    /// The register's name.
    #[must_use]
    pub fn name(self) -> &'static str {
        ["eax", "ebx", "ecx", "edx"][self as usize]
    }
}

/// One thing the CPU can do, and the bit of `CPUID` that says so.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Feature {
    /// The leaf the bit is in.
    pub function: u32,
    /// The sub-leaf.
    pub index: u32,
    /// The register.
    pub register: Register,
    /// The bit, 0 to 31.
    pub bit: u8,
    /// The name Linux shows in `/proc/cpuinfo`, where it has one.
    pub name: &'static str,
}

const fn feature(
    function: u32,
    index: u32,
    register: Register,
    bit: u8,
    name: &'static str,
) -> Feature {
    Feature { function, index, register, bit, name }
}

use Register::{Eax, Ebx, Ecx, Edx};

/// Everything the fixed CPU can do. The feature registers of [`fixed`] are built from this
/// list, so a feature is in the table exactly when it is here.
///
/// All of these are offered by KVM on a fast core of the reference CPU. None reads the time,
/// the host or a source of randomness, except the time-stamp counter itself (`tsc`,
/// `rdtscp`), which milestone M3 puts under the monitor's control.
pub const FEATURES: &[Feature] = &[
    // Leaf 1, edx: what every 64-bit CPU has had since the first one.
    feature(1, 0, Edx, 0, "fpu"),
    feature(1, 0, Edx, 1, "vme"),
    feature(1, 0, Edx, 2, "de"),
    feature(1, 0, Edx, 3, "pse"),
    feature(1, 0, Edx, 4, "tsc"),
    feature(1, 0, Edx, 5, "msr"),
    feature(1, 0, Edx, 6, "pae"),
    feature(1, 0, Edx, 8, "cx8"),
    feature(1, 0, Edx, 11, "sep"),
    feature(1, 0, Edx, 13, "pge"),
    feature(1, 0, Edx, 15, "cmov"),
    feature(1, 0, Edx, 16, "pat"),
    feature(1, 0, Edx, 17, "pse36"),
    feature(1, 0, Edx, 19, "clflush"),
    feature(1, 0, Edx, 23, "mmx"),
    feature(1, 0, Edx, 24, "fxsr"),
    feature(1, 0, Edx, 25, "sse"),
    feature(1, 0, Edx, 26, "sse2"),
    feature(1, 0, Edx, 27, "ss"),
    // Leaf 1, ecx.
    feature(1, 0, Ecx, 0, "pni"),
    feature(1, 0, Ecx, 1, "pclmulqdq"),
    feature(1, 0, Ecx, 9, "ssse3"),
    feature(1, 0, Ecx, 12, "fma"),
    feature(1, 0, Ecx, 13, "cx16"),
    feature(1, 0, Ecx, 17, "pcid"),
    feature(1, 0, Ecx, 19, "sse4_1"),
    feature(1, 0, Ecx, 20, "sse4_2"),
    feature(1, 0, Ecx, 22, "movbe"),
    feature(1, 0, Ecx, 23, "popcnt"),
    feature(1, 0, Ecx, 25, "aes"),
    feature(1, 0, Ecx, 26, "xsave"),
    feature(1, 0, Ecx, 28, "avx"),
    feature(1, 0, Ecx, 29, "f16c"),
    // Leaf 7, sub-leaf 0.
    feature(7, 0, Ebx, 0, "fsgsbase"),
    feature(7, 0, Ebx, 3, "bmi1"),
    feature(7, 0, Ebx, 5, "avx2"),
    feature(7, 0, Ebx, 6, "fdp_excptn_only"),
    feature(7, 0, Ebx, 7, "smep"),
    feature(7, 0, Ebx, 8, "bmi2"),
    feature(7, 0, Ebx, 9, "erms"),
    feature(7, 0, Ebx, 10, "invpcid"),
    feature(7, 0, Ebx, 13, "zero_fcs_fds"),
    feature(7, 0, Ebx, 19, "adx"),
    feature(7, 0, Ebx, 20, "smap"),
    feature(7, 0, Ebx, 23, "clflushopt"),
    feature(7, 0, Ebx, 24, "clwb"),
    feature(7, 0, Ebx, 29, "sha_ni"),
    feature(7, 0, Ecx, 2, "umip"),
    feature(7, 0, Ecx, 8, "gfni"),
    feature(7, 0, Ecx, 9, "vaes"),
    feature(7, 0, Ecx, 10, "vpclmulqdq"),
    feature(7, 0, Ecx, 22, "rdpid"),
    feature(7, 0, Ecx, 27, "movdiri"),
    feature(7, 0, Ecx, 28, "movdir64b"),
    feature(7, 0, Edx, 4, "fsrm"),
    feature(7, 0, Edx, 14, "serialize"),
    // Leaf 7, sub-leaf 1.
    feature(7, 1, Eax, 4, "avx_vnni"),
    feature(7, 1, Eax, 11, "fsrs"),
    // Leaf 0xD, sub-leaf 0: which register sets XSAVE stores. This is also the most the
    // guest may switch on in its extended control register.
    feature(0xd, 0, Eax, 0, "xsave: x87 registers"),
    feature(0xd, 0, Eax, 1, "xsave: sse registers"),
    feature(0xd, 0, Eax, 2, "xsave: avx registers"),
    // Leaf 0xD, sub-leaf 1: the variants of XSAVE.
    feature(0xd, 1, Eax, 0, "xsaveopt"),
    feature(0xd, 1, Eax, 1, "xsavec"),
    feature(0xd, 1, Eax, 2, "xgetbv1"),
    // The extended leaves.
    feature(0x8000_0001, 0, Ecx, 0, "lahf_lm"),
    feature(0x8000_0001, 0, Ecx, 5, "abm"),
    feature(0x8000_0001, 0, Ecx, 8, "3dnowprefetch"),
    feature(0x8000_0001, 0, Edx, 11, "syscall"),
    feature(0x8000_0001, 0, Edx, 20, "nx"),
    feature(0x8000_0001, 0, Edx, 26, "pdpe1gb"),
    feature(0x8000_0001, 0, Edx, 27, "rdtscp"),
    feature(0x8000_0001, 0, Edx, 29, "lm"),
    // "The time-stamp counter runs at one speed whatever the CPU does."
    feature(0x8000_0007, 0, Edx, 8, "invariant tsc"),
];

/// The bits of [`FEATURES`] that live in one register.
const fn feature_bits(function: u32, index: u32, register: Register) -> u32 {
    let mut bits = 0;
    let mut i = 0;
    while i < FEATURES.len() {
        let feature = &FEATURES[i];
        if feature.function == function
            && feature.index == index
            && feature.register as u8 == register as u8
        {
            bits |= 1 << feature.bit;
        }
        i += 1;
    }
    bits
}

/// The CPU's name. `CPUID` returns it as 48 bytes over three leaves.
pub const BRAND: &str = "13th Gen Intel(R) Core(TM) i7-13700KF";

/// Family 6, model `0xB7`, stepping 1: Raptor Lake, as leaf 1 encodes it.
pub const SIGNATURE: u32 = 0x000b_0671;

/// The highest basic leaf: `0x20`, as on the real CPU.
///
/// The last leaf with content is `0x16`, the speed. The leaves after it describe things the
/// fixed CPU does not have, the two kinds of core among them (leaf `0x1A`), and all read
/// zero. They are in the table all the same, for what an Intel CPU does with a leaf beyond
/// its last one: it answers as that last leaf (see [`answer`]). With a last leaf of zeroes,
/// every such question gets zeroes back, a question for a hypervisor's leaves included.
pub const MAX_BASIC_LEAF: u32 = 0x20;

/// The last basic leaf that says something: the CPU's speed.
const LAST_LEAF_WITH_CONTENT: u32 = 0x16;

/// The highest extended leaf.
pub const MAX_EXTENDED_LEAF: u32 = 0x8000_0008;

/// How fast the guest's clock runs, in hertz: the 1 GHz of virtual time.
pub const CLOCK_HZ: u32 = 1_000_000_000;

// The run loop answers a read of the counter with the virtual time in nanoseconds. That is
// only right while the speed stated here is the one the core crate counts at.
const _: () = assert!(CLOCK_HZ as u64 == detvm_core::clock::TSC_HZ);

/// The size of the area `XSAVE` writes for the x87 and SSE registers alone: the old 512-byte
/// layout and a 64-byte header.
const XSAVE_LEGACY_LEN: u32 = 512 + 64;
/// The size of the AVX registers' part of that area: the upper halves of sixteen registers.
const XSAVE_AVX_LEN: u32 = 256;

fn leaf(function: u32, registers: [u32; 4]) -> CpuidEntry {
    let [eax, ebx, ecx, edx] = registers;
    CpuidEntry { function, index: 0, flags: 0, eax, ebx, ecx, edx }
}

fn sub_leaf(function: u32, index: u32, registers: [u32; 4]) -> CpuidEntry {
    CpuidEntry { index, flags: INDEXED, ..leaf(function, registers) }
}

/// The fixed CPU: the same table on every host and on every core.
///
/// Leaves the table does not list, up to the highest it names, read as zero.
#[must_use]
pub fn fixed() -> Vec<CpuidEntry> {
    let bits = feature_bits;
    let brand = brand_registers(BRAND);
    let mut table = vec![
        // The highest basic leaf, and the vendor: "Genu", "ntel", "ineI".
        leaf(0, [MAX_BASIC_LEAF, 0x756e_6547, 0x6c65_746e, 0x4965_6e69]),
        // What the CPU is. ebx: this CPU's number (0) in the top byte, one logical CPU in the
        // next, cache lines of 8 * 8 bytes in the third.
        leaf(1, [SIGNATURE, 0x0001_0800, bits(1, 0, Ecx), bits(1, 0, Edx)]),
        // Caches, the old way: "see leaf 4", and a 64-byte prefetch.
        leaf(2, [0x00fe_ff01, 0x0000_00f0, 0, 0]),
        leaf(3, [0; 4]),
        // Caches of a fast core, with nothing shared: 48 KiB data, 32 KiB code, 2 MiB second
        // level, 30 MiB third level. On the real CPU the top bits of eax count the threads
        // and cores that share each cache. Here that is one.
        sub_leaf(4, 0, [0x0000_0121, 0x02c0_003f, 0x0000_003f, 0]),
        sub_leaf(4, 1, [0x0000_0122, 0x01c0_003f, 0x0000_003f, 0]),
        sub_leaf(4, 2, [0x0000_0143, 0x03c0_003f, 0x0000_07ff, 0]),
        sub_leaf(4, 3, [0x0000_0163, 0x02c0_003f, 0x0000_9fff, 0x0000_0004]),
        sub_leaf(4, 4, [0; 4]),
        // MONITOR/MWAIT, thermal and power: none.
        leaf(5, [0; 4]),
        leaf(6, [0; 4]),
        // More features. eax of sub-leaf 0 is the highest sub-leaf.
        sub_leaf(7, 0, [1, bits(7, 0, Ebx), bits(7, 0, Ecx), bits(7, 0, Edx)]),
        sub_leaf(7, 1, [bits(7, 1, Eax), 0, 0, 0]),
        leaf(8, [0; 4]),
        leaf(9, [0; 4]),
        // Performance counters: none.
        leaf(0xa, [0; 4]),
        // Topology: nothing to describe. One thread.
        leaf(0xb, [0; 4]),
        leaf(0xc, [0; 4]),
        // XSAVE. Sub-leaf 0: the register sets, the size of the area for the sets switched
        // on now (after reset: x87 only), the size with all of them on. Sub-leaf 1: the
        // variants, and the size of the compact layout for the sets switched on now.
        // Sub-leaf 2: where the AVX part sits in the area.
        sub_leaf(
            0xd,
            0,
            [bits(0xd, 0, Eax), XSAVE_LEGACY_LEN, XSAVE_LEGACY_LEN + XSAVE_AVX_LEN, 0],
        ),
        sub_leaf(0xd, 1, [bits(0xd, 1, Eax), XSAVE_LEGACY_LEN, 0, 0]),
        sub_leaf(0xd, 2, [XSAVE_AVX_LEN, XSAVE_LEGACY_LEN, 0, 0]),
        leaf(0xe, [0; 4]),
        leaf(0xf, [0; 4]),
        leaf(0x10, [0; 4]),
        leaf(0x11, [0; 4]),
        leaf(0x12, [0; 4]),
        leaf(0x13, [0; 4]),
        leaf(0x14, [0; 4]),
        // The time-stamp counter's speed: ebx / eax times a crystal of ecx hertz. 1 GHz.
        leaf(0x15, [1, 1, CLOCK_HZ, 0]),
        // The CPU's speed in MHz: base, highest, bus.
        leaf(LAST_LEAF_WITH_CONTENT, [CLOCK_HZ / 1_000_000, CLOCK_HZ / 1_000_000, 100, 0]),
    ];
    // Everything from here to the last basic leaf: not there. Among these are the leaf for
    // the two kinds of core (0x1A) and the newer one for topology (0x1F).
    table.extend(
        (LAST_LEAF_WITH_CONTENT + 1..=MAX_BASIC_LEAF).map(|function| leaf(function, [0; 4])),
    );
    table.extend([
        leaf(0x8000_0000, [MAX_EXTENDED_LEAF, 0, 0, 0]),
        leaf(0x8000_0001, [0, 0, bits(0x8000_0001, 0, Ecx), bits(0x8000_0001, 0, Edx)]),
        leaf(0x8000_0002, brand[0]),
        leaf(0x8000_0003, brand[1]),
        leaf(0x8000_0004, brand[2]),
        leaf(0x8000_0005, [0; 4]),
        // The second-level cache again, AMD's way: 2 MiB, lines of 64 bytes.
        leaf(0x8000_0006, [0, 0, 0x0800_7040, 0]),
        leaf(0x8000_0007, [0, 0, 0, bits(0x8000_0007, 0, Edx)]),
        // Address sizes: 39 bits physical, 48 bits virtual.
        leaf(0x8000_0008, [0x0000_3027, 0, 0, 0]),
    ]);
    table
}

/// The 48 bytes of a CPU name, as the registers of leaves `0x8000_0002` to `0x8000_0004`.
/// A shorter name is filled up with zero bytes, a longer one is cut.
fn brand_registers(name: &str) -> [[u32; 4]; 3] {
    let mut bytes = [0u8; 48];
    for (slot, byte) in bytes.iter_mut().zip(name.bytes()) {
        *slot = byte;
    }
    let mut registers = [[0u32; 4]; 3];
    for (index, word) in bytes.chunks_exact(4).enumerate() {
        registers[index / 4][index % 4] = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
    }
    registers
}

/// What the guest reads when it executes `CPUID` with `function` in `eax` and `index` in
/// `ecx`, for a CPU described by `table`, right after reset.
///
/// These are the rules of an Intel CPU, which KVM follows for a table that names Intel as
/// the vendor:
///
/// - an entry answers its leaf, and its sub-leaf if it is marked [`INDEXED`];
/// - a leaf inside the range the table announces, with no entry, reads as zero;
/// - a leaf beyond that range reads as the *highest basic leaf*, for the same sub-leaf.
///
/// The last rule is why a program that asks an Intel CPU for a hypervisor's leaf can get
/// numbers back when there is no hypervisor. The fixed table ends in a leaf of zeroes, so
/// there the answer is zeroes.
#[must_use]
pub fn answer(table: &[CpuidEntry], function: u32, index: u32) -> [u32; 4] {
    let find = |function: u32, index: u32| {
        table.iter().find(|entry| {
            entry.function == function && (entry.flags & INDEXED == 0 || entry.index == index)
        })
    };
    if let Some(entry) = find(function, index) {
        return entry.registers();
    }
    let Some(basic) = find(0, 0) else { return [0; 4] };
    // Leaves come in classes, each announced by its first leaf: basic, hypervisor, extended.
    let class = match function {
        0x4000_0000..=0x4fff_ffff => find(function & 0xffff_ff00, 0),
        0xc000_0000.. => find(0xc000_0000, 0),
        _ => find(function & 0x8000_0000, 0),
    };
    if class.is_some_and(|class| function <= class.eax) {
        return [0; 4];
    }
    find(basic.eax, index).map_or([0; 4], CpuidEntry::registers)
}

/// Whether a table names Intel as the maker of the CPU.
#[must_use]
pub fn is_intel(table: &[CpuidEntry]) -> bool {
    // "Genu", "ineI", "ntel" in ebx, edx, ecx of leaf 0.
    table.iter().find(|entry| entry.function == 0).is_some_and(|entry| {
        (entry.ebx, entry.edx, entry.ecx) == (0x756e_6547, 0x4965_6e69, 0x6c65_746e)
    })
}

/// A feature of the fixed CPU that a host cannot run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shortfall {
    /// The feature the host lacks.
    pub feature: Feature,
}

/// Takes out of `table` every feature that `host` does not offer, and returns what was taken.
///
/// `host` is what KVM reports it can give a guest on this machine. On the reference CPU
/// nothing is taken out. On any other CPU the guest still starts, on a CPU that is the fixed
/// one minus the returned features. Such a run cannot be compared with one on the reference
/// CPU, and whoever starts it should be told.
///
/// Only [`FEATURES`] are looked at. A table with other bits set keeps them.
pub fn fit_to_host(table: &mut Vec<CpuidEntry>, host: &[CpuidEntry]) -> Vec<Shortfall> {
    let mut shortfalls = Vec::new();
    for feature in FEATURES {
        let offered = host
            .iter()
            .find(|entry| entry.function == feature.function && entry.index == feature.index)
            .is_some_and(|entry| entry.register(feature.register) >> feature.bit & 1 == 1);
        if offered {
            continue;
        }
        let entry = table.iter_mut().find(|entry| {
            entry.function == feature.function
                && (entry.flags & INDEXED == 0 || entry.index == feature.index)
        });
        if let Some(entry) = entry {
            let register = entry.register_mut(feature.register);
            if *register >> feature.bit & 1 == 1 {
                *register &= !(1 << feature.bit);
                shortfalls.push(Shortfall { feature: *feature });
            }
        }
    }

    // Two places in the table depend on which features are left.
    let has = |table: &[CpuidEntry], function, index, register: Register| {
        table
            .iter()
            .find(|entry| entry.function == function && entry.index == index)
            .map_or(0, |entry| entry.register(register))
    };
    // Without the AVX registers, XSAVE's area ends after the header, and nothing describes
    // an AVX part.
    if has(table, 0xd, 0, Eax) & (1 << 2) == 0 {
        table.retain(|entry| !(entry.function == 0xd && entry.index == 2));
        if let Some(entry) = table.iter_mut().find(|e| e.function == 0xd && e.index == 0) {
            entry.ecx = XSAVE_LEGACY_LEN;
        }
    }
    // Without any feature in leaf 7's second sub-leaf, the first says there is no second.
    if has(table, 7, 1, Eax) == 0 {
        table.retain(|entry| !(entry.function == 7 && entry.index == 1));
        if let Some(entry) = table.iter_mut().find(|e| e.function == 7 && e.index == 0) {
            entry.eax = 0;
        }
    }
    shortfalls
}

/// A way to break the fixed CPU on purpose.
///
/// A check that has never failed proves nothing. Each of these puts back one thing the fixed
/// table removes, so that the twin-run check can be seen to catch it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Leak {
    /// The fixed table, with the `RDRAND` bit put back. The host then lets the instruction
    /// run, and the guest gets hardware randomness.
    Rdrand,
    /// The host's own table in place of the fixed one, as milestone M1 had it. The guest
    /// then learns which core it is on.
    HostCpuid,
}

impl Leak {
    /// The leak's name on the command line.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Rdrand => "rdrand",
            Self::HostCpuid => "host-cpuid",
        }
    }

    /// The leak with this name.
    #[must_use]
    pub fn by_name(name: &str) -> Option<Self> {
        [Self::Rdrand, Self::HostCpuid].into_iter().find(|leak| leak.name() == name)
    }
}

/// Leaf 1, `ecx`: the `RDRAND` instruction.
const LEAF1_ECX_RDRAND: u32 = 1 << 30;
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

/// The feature that says the time-stamp counter runs at one speed and never stops.
const INVARIANT_TSC: &str = "invariant tsc";

/// The table the guest gets: the fixed one fitted to `host`, or a leaking one.
///
/// `virtual_counter` says that the monitor supplies the guest's time-stamp counter. Whether
/// that counter is steady is then the monitor's doing and not the host CPU's, so a host
/// without a steady counter of its own is no reason to take the feature away.
///
/// Returns the table and the features of the fixed CPU that this host lacks.
#[must_use]
pub fn for_guest(
    host: &[CpuidEntry],
    leak: Option<Leak>,
    virtual_counter: bool,
) -> (Vec<CpuidEntry>, Vec<Shortfall>) {
    if leak == Some(Leak::HostCpuid) {
        let mut table = host.to_vec();
        host_passed_through(&mut table);
        return (table, Vec::new());
    }
    let mut table = fixed();
    let mut shortfalls = fit_to_host(&mut table, host);
    if virtual_counter
        && let Some(at) = shortfalls.iter().position(|s| s.feature.name == INVARIANT_TSC)
    {
        let feature = shortfalls.remove(at).feature;
        if let Some(entry) = table.iter_mut().find(|entry| entry.function == feature.function) {
            *entry.register_mut(feature.register) |= 1 << feature.bit;
        }
    }
    if leak == Some(Leak::Rdrand)
        && let Some(entry) = table.iter_mut().find(|entry| entry.function == 1)
    {
        entry.ecx |= LEAF1_ECX_RDRAND;
    }
    (table, shortfalls)
}

/// Turns the host's table into the one milestone M1's guest saw: the host's, minus the local
/// interrupt controller and every sign of a hypervisor. Kept as the planted leak
/// [`Leak::HostCpuid`].
pub fn host_passed_through(entries: &mut Vec<CpuidEntry>) {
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

/// Writes a table as text, one entry per line: leaf, sub-leaf, flags, the four registers.
#[must_use]
pub fn to_text(table: &[CpuidEntry]) -> String {
    let mut text = String::new();
    for entry in table {
        text.push_str(&format!(
            "{:#010x} {:#04x} flags={} eax={:#010x} ebx={:#010x} ecx={:#010x} edx={:#010x}\n",
            entry.function, entry.index, entry.flags, entry.eax, entry.ebx, entry.ecx, entry.edx
        ));
    }
    text
}

/// Reads a table back from the text [`to_text`] writes. Lines that start with `#` and empty
/// lines are skipped. Returns `None` when a line is not an entry.
#[must_use]
pub fn from_text(text: &str) -> Option<Vec<CpuidEntry>> {
    let number = |word: &str| {
        let digits = word.rsplit('=').next()?;
        match digits.strip_prefix("0x") {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => digits.parse().ok(),
        }
    };
    let mut table = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let words: Vec<&str> = line.split_whitespace().collect();
        let [function, index, flags, eax, ebx, ecx, edx] = words.as_slice() else { return None };
        table.push(CpuidEntry {
            function: number(function)?,
            index: number(index)?,
            flags: number(flags)?,
            eax: number(eax)?,
            ebx: number(ebx)?,
            ecx: number(ecx)?,
            edx: number(edx)?,
        });
    }
    Some(table)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What KVM offers a guest on a fast core of the reference box, and on a small core.
    const FAST_CORE: &str = include_str!("../testdata/kvm-cpuid-13700kf-fast-core.txt");
    const SMALL_CORE: &str = include_str!("../testdata/kvm-cpuid-13700kf-small-core.txt");

    fn host(text: &str) -> Vec<CpuidEntry> {
        from_text(text).expect("the dump parses")
    }

    fn entry(function: u32, ecx: u32, edx: u32) -> CpuidEntry {
        CpuidEntry { function, ecx, edx, ..CpuidEntry::default() }
    }

    #[test]
    fn the_fixed_cpu_and_the_reference_host_are_intel_and_an_empty_table_is_not() {
        assert!(is_intel(&fixed()));
        assert!(is_intel(&host(FAST_CORE)));
        assert!(!is_intel(&[]));
        assert!(!is_intel(&[entry(0, 0x444d_4163, 0x6974_6e65)]));
    }

    #[test]
    fn the_table_survives_a_trip_through_text() {
        assert_eq!(from_text(&to_text(&fixed())), Some(fixed()));
        assert_eq!(from_text("not an entry"), None);
    }

    #[test]
    fn the_reference_cpu_offers_everything_the_fixed_cpu_claims() {
        for dump in [FAST_CORE, SMALL_CORE] {
            let mut table = fixed();
            assert_eq!(fit_to_host(&mut table, &host(dump)), Vec::new());
            assert_eq!(table, fixed());
        }
    }

    /// The feature registers, written out. A change to the feature list shows up here.
    #[test]
    fn the_feature_registers_have_the_expected_values() {
        let table = fixed();
        assert_eq!(answer(&table, 1, 0), [0x000b_0671, 0x0001_0800, 0x36da_3203, 0x0f8b_a97f]);
        assert_eq!(answer(&table, 7, 0), [1, 0x2198_27e9, 0x1840_0704, 0x0000_4010]);
        assert_eq!(answer(&table, 7, 1), [0x0000_0810, 0, 0, 0]);
        assert_eq!(answer(&table, 0xd, 0), [0x7, 0x240, 0x340, 0]);
        assert_eq!(answer(&table, 0xd, 1), [0x7, 0x240, 0, 0]);
        assert_eq!(answer(&table, 0x8000_0001, 0), [0, 0, 0x0000_0121, 0x2c10_0800]);
        assert_eq!(answer(&table, 0x8000_0007, 0), [0, 0, 0, 0x100]);
    }

    /// The fixed CPU differs from the reference fast core only where it was decided to.
    #[test]
    fn against_the_fast_core_only_the_planned_things_differ() {
        let fast = host(FAST_CORE);
        let table = fixed();
        // The identity and the caches are the real fast core's, apart from the fields that
        // count sharing threads (the top bits of leaf 4's eax).
        assert_eq!(answer(&table, 1, 0)[0], answer(&fast, 1, 0)[0]);
        assert_eq!(answer(&table, 2, 0), answer(&fast, 2, 0));
        for index in 0..4 {
            let (ours, theirs) = (answer(&table, 4, index), answer(&fast, 4, index));
            assert_eq!(ours[0], theirs[0] & 0x3fff, "leaf 4 sub-leaf {index}");
            assert_eq!(ours[1..], theirs[1..], "leaf 4 sub-leaf {index}");
        }
        assert_eq!(answer(&table, 0x8000_0006, 0), answer(&fast, 0x8000_0006, 0));
        // Physical and virtual address sizes. The host adds a third field for guests.
        assert_eq!(answer(&table, 0x8000_0008, 0)[0], answer(&fast, 0x8000_0008, 0)[0] & 0xffff);

        // Every feature bit we show is one the host offers, and the ones we hide are these.
        let hidden = |function, index, register: Register| {
            answer(&fast, function, index)[register as usize]
                & !answer(&table, function, index)[register as usize]
        };
        // apic, mce, mtrr, mca
        assert_eq!(hidden(1, 0, Edx), 1 << 9 | 1 << 7 | 1 << 12 | 1 << 14);
        // vmx, x2apic, tsc-deadline, rdrand, hypervisor
        assert_eq!(hidden(1, 0, Ecx), 1 << 5 | 1 << 21 | 1 << 24 | 1 << 30 | 1 << 31);
        // tsc_adjust, rdseed
        assert_eq!(hidden(7, 0, Ebx), 1 << 1 | 1 << 18);
        // pku, waitpkg, shadow stack
        assert_eq!(hidden(7, 0, Ecx), 1 << 3 | 1 << 5 | 1 << 7);
        // md_clear, ibt, the speculation controls, arch_capabilities
        assert_eq!(hidden(7, 0, Edx), 1 << 10 | 1 << 20 | 0b1011_1100 << 24);
        // xsaves
        assert_eq!(hidden(0xd, 1, Eax), 1 << 3);
        // the protection-key register set
        assert_eq!(hidden(0xd, 0, Eax), 1 << 9);
    }

    /// What a small core would have told the guest differently, had the host's table been
    /// passed through: its own number, and its caches.
    #[test]
    fn the_two_kinds_of_core_differ_in_number_and_caches() {
        let (fast, small) = (host(FAST_CORE), host(SMALL_CORE));
        let differing: Vec<(u32, u32)> = fast
            .iter()
            .zip(&small)
            .filter(|(a, b)| a != b)
            .map(|(a, _)| (a.function, a.index))
            .collect();
        assert_eq!(
            differing,
            [(1, 0), (4, 0), (4, 1), (4, 2), (0xb, 0), (0x1f, 0), (0x8000_0006, 0)]
        );
    }

    #[test]
    fn a_leaf_with_no_entry_reads_zero_inside_the_range_and_the_last_leaf_outside() {
        // The fixed table, cut off after the leaf that holds the speed, so that the last
        // basic leaf has something in it.
        let mut table = fixed();
        table.retain(|entry| entry.function >= 0x8000_0000 || entry.function <= 0x16);
        table[0].eax = 0x16;
        let last = answer(&table, 0x16, 0);
        assert_eq!(last, [1000, 1000, 100, 0]);

        // Inside the announced ranges.
        assert_eq!(answer(&table, 0xa, 0), [0; 4]);
        assert_eq!(answer(&table, 4, 5), [0; 4]);
        assert_eq!(answer(&table, 0xd, 3), [0; 4]);
        // Beyond them: the highest basic leaf answers.
        assert_eq!(answer(&table, 0x17, 0), last);
        assert_eq!(answer(&table, 0x1a, 0), last);
        assert_eq!(answer(&table, 0x4000_0000, 0), last);
        assert_eq!(answer(&table, 0x8000_0009, 0), last);
    }

    #[test]
    fn the_fixed_cpu_answers_zero_for_every_leaf_it_does_not_have() {
        let table = fixed();
        assert_eq!(answer(&table, 0, 0)[0], MAX_BASIC_LEAF);
        // The leaf for the two kinds of core, the newer topology leaf, the last leaf.
        for function in [0x17, 0x1a, 0x1f, MAX_BASIC_LEAF] {
            for index in 0..3 {
                assert_eq!(answer(&table, function, index), [0; 4], "leaf {function:#x}");
            }
        }
        // Beyond the last leaf, the last leaf answers, and it is zeroes: no hypervisor's
        // leaves, no leaf of a later CPU, nothing past the last extended leaf.
        for function in [MAX_BASIC_LEAF + 1, 0x4000_0000, 0x4000_0001, 0x8000_0009, u32::MAX] {
            assert_eq!(answer(&table, function, 0), [0; 4], "leaf {function:#x}");
        }
        // Performance counters, power and temperature are in range, and say "none".
        assert_eq!(answer(&table, 0xa, 0), [0; 4]);
        assert_eq!(answer(&table, 6, 0), [0; 4]);
    }

    #[test]
    fn the_clock_leaves_say_one_gigahertz() {
        let table = fixed();
        let [denominator, numerator, crystal_hz, _] = answer(&table, 0x15, 0);
        assert_eq!(
            u64::from(crystal_hz) * u64::from(numerator) / u64::from(denominator),
            1_000_000_000
        );
        assert_eq!(answer(&table, 0x16, 0)[0], 1000);
    }

    #[test]
    fn the_name_reads_back_from_its_three_leaves() {
        let table = fixed();
        let bytes: Vec<u8> = (0x8000_0002..=0x8000_0004)
            .flat_map(|function| answer(&table, function, 0))
            .flat_map(u32::to_le_bytes)
            .collect();
        assert_eq!(bytes.len(), 48);
        let name: Vec<u8> = bytes.into_iter().take_while(|byte| *byte != 0).collect();
        assert_eq!(name, BRAND.as_bytes());
    }

    #[test]
    fn a_host_without_a_feature_loses_it_and_is_told() {
        // A host like the reference one, but with no AVX at all and no second sub-leaf of 7.
        let mut poor = host(FAST_CORE);
        poor.retain(|entry| !(entry.function == 7 && entry.index == 1));
        for entry in &mut poor {
            match (entry.function, entry.index) {
                (1, _) => entry.ecx &= !(1 << 28 | 1 << 12),
                (7, 0) => entry.ebx &= !(1 << 5),
                (0xd, 0) => entry.eax &= !(1 << 2),
                _ => {}
            }
        }

        let mut table = fixed();
        let names: Vec<&str> =
            fit_to_host(&mut table, &poor).iter().map(|shortfall| shortfall.feature.name).collect();
        assert_eq!(names, ["fma", "avx", "avx2", "avx_vnni", "fsrs", "xsave: avx registers"]);

        assert_eq!(answer(&table, 1, 0)[2] & (1 << 28 | 1 << 12), 0);
        // XSAVE now describes the x87 and SSE registers only.
        assert_eq!(answer(&table, 0xd, 0), [0x3, 0x240, 0x240, 0]);
        assert_eq!(answer(&table, 0xd, 2), [0; 4]);
        // Leaf 7 has one sub-leaf.
        assert_eq!(answer(&table, 7, 0)[0], 0);
        assert_eq!(answer(&table, 7, 1), [0; 4]);
    }

    #[test]
    fn the_rdrand_leak_changes_one_bit() {
        let fast = host(FAST_CORE);
        let (clean, shortfalls) = for_guest(&fast, None, true);
        assert_eq!(clean, fixed());
        assert!(shortfalls.is_empty());

        let (leaking, _) = for_guest(&fast, Some(Leak::Rdrand), true);
        let changed: Vec<_> = clean.iter().zip(&leaking).filter(|(a, b)| a != b).collect();
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].1.ecx ^ changed[0].0.ecx, 1 << 30);
    }

    #[test]
    fn the_host_cpuid_leak_shows_which_core_the_guest_is_on() {
        let (fast, _) = for_guest(&host(FAST_CORE), Some(Leak::HostCpuid), true);
        let (small, _) = for_guest(&host(SMALL_CORE), Some(Leak::HostCpuid), true);
        assert_ne!(answer(&fast, 1, 0)[1], answer(&small, 1, 0)[1]);
        // The fixed table gives the same answer on both.
        let (a, _) = for_guest(&host(FAST_CORE), None, true);
        let (b, _) = for_guest(&host(SMALL_CORE), None, true);
        assert_eq!(a, b);
    }

    #[test]
    fn a_steady_counter_is_the_monitors_to_give_when_the_monitor_supplies_the_counter() {
        // A host whose own counter is not steady, such as an emulated one.
        let mut poor = host(FAST_CORE);
        for entry in poor.iter_mut().filter(|entry| entry.function == 0x8000_0007) {
            entry.edx &= !(1 << 8);
        }
        let steady = |table: &[CpuidEntry]| answer(table, 0x8000_0007, 0)[3] >> 8 & 1 == 1;

        // With the host's counter, the guest is told the truth about it.
        let (table, shortfalls) = for_guest(&poor, None, false);
        assert!(!steady(&table));
        let names: Vec<&str> = shortfalls.iter().map(|shortfall| shortfall.feature.name).collect();
        assert_eq!(names, [INVARIANT_TSC]);

        // With the monitor's counter, the guest gets the fixed CPU, and nothing is missing.
        let (table, shortfalls) = for_guest(&poor, None, true);
        assert!(steady(&table));
        assert!(shortfalls.is_empty());
        assert_eq!(table, fixed());
    }

    #[test]
    fn leak_names_round_trip() {
        for leak in [Leak::Rdrand, Leak::HostCpuid] {
            assert_eq!(Leak::by_name(leak.name()), Some(leak));
        }
        assert_eq!(Leak::by_name("none"), None);
    }

    #[test]
    fn passing_the_host_through_hides_the_apic_and_the_hypervisor_and_keeps_the_rest() {
        let mut table = vec![
            entry(0, 0x1111, 0x2222),
            entry(1, u32::MAX, u32::MAX),
            entry(7, 0x3333, 0x4444),
            entry(0x4000_0000, 0x5555, 0x6666),
            entry(0x4000_0001, 0x7777, 0x8888),
            entry(0x8000_0001, u32::MAX, u32::MAX),
        ];

        host_passed_through(&mut table);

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
