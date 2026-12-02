//! Starting a Linux kernel the way its 64-bit boot protocol describes.
//!
//! The protocol is a contract between a boot loader and the kernel. For a 64-bit start it
//! asks for this:
//!
//! - the CPU is in long mode, with the kernel, the boot parameters and the command line all
//!   reachable through page tables that map addresses to themselves;
//! - interrupts are off;
//! - `rsi` holds the address of the boot parameters, a 4 KiB structure known as the "zero
//!   page";
//! - execution starts at the entry point of the kernel's ELF file.
//!
//! The zero page is how the kernel learns what machine it is on: how much memory there is
//! and where, where its command line is, and where the initramfs is. A PC's firmware and
//! boot loader fill it in. Here we do.
//!
//! The zero page can also point to a list of extra entries, the "setup data". One kind of
//! entry is a seed for the kernel's random-number generator. A kernel has no good source of
//! randomness early in boot, so a boot loader may hand it some. detvm hands it bytes derived
//! from the run's seed: the kernel's generator is ready at once, and nothing the host could
//! not repeat went into it.

use std::fmt;

use detvm_core::Regs;

use crate::elf::{self, ElfError};
use crate::long_mode::{self, LongMode};
use crate::{GuestMemory, OutOfRange, layout};

/// The size of the zero page.
pub const ZERO_PAGE_LEN: usize = 4096;

/// Offsets into the zero page, from the kernel's `Documentation/arch/x86/zero-page.rst` and
/// `boot.rst`. Only the fields a 64-bit start reads are filled in.
mod field {
    /// How many entries the memory map has (one byte).
    pub const E820_ENTRIES: usize = 0x1e8;
    /// The boot loader's identity. `0xff` means "none of the known ones".
    pub const TYPE_OF_LOADER: usize = 0x210;
    /// Must be `0xaa55`.
    pub const BOOT_FLAG: usize = 0x1fe;
    /// Must be the letters `HdrS`.
    pub const HEADER: usize = 0x202;
    /// The address of the initramfs (32 bits).
    pub const RAMDISK_IMAGE: usize = 0x218;
    /// The size of the initramfs (32 bits).
    pub const RAMDISK_SIZE: usize = 0x21c;
    /// The address of the command line (32 bits).
    pub const CMD_LINE_PTR: usize = 0x228;
    /// The alignment the kernel wants for its load address.
    pub const KERNEL_ALIGNMENT: usize = 0x230;
    /// The size of the command line.
    pub const CMDLINE_SIZE: usize = 0x238;
    /// The address of the first entry of the setup data (64 bits). Zero when there is none.
    pub const SETUP_DATA: usize = 0x250;
    /// The memory map: entries of 20 bytes each.
    pub const E820_TABLE: usize = 0x2d0;
}

/// The memory map's type for ordinary, usable memory.
const E820_RAM: u32 = 1;
/// The setup-data type for a random seed (`SETUP_RNG_SEED` in the kernel's `setup_data.h`).
const SETUP_RNG_SEED: u32 = 9;
/// How many bytes of seed the kernel is given: 256 bits, all its generator needs to be ready.
pub const RNG_SEED_LEN: usize = 32;
/// The header of a setup-data entry: the address of the next entry (64 bits), the type and
/// the length of the data (32 bits each).
const SETUP_DATA_HEADER_LEN: usize = 16;
/// The alignment the kernel is built for: 16 MiB.
const KERNEL_ALIGNMENT: u32 = 0x100_0000;

/// A kernel ready to start: where things were put, and the registers to start it with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Loaded {
    /// The general registers at the first instruction.
    pub regs: Regs,
    /// The rest of the CPU state.
    pub long_mode: LongMode,
    /// The memory the kernel's file occupies: first address, and first address after it.
    pub kernel: (u64, u64),
    /// Where the initramfs was put, and its size, when there is one.
    pub initrd: Option<(u64, u64)>,
}

/// Why a kernel could not be made ready.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootError {
    /// The kernel file could not be loaded.
    Kernel(ElfError),
    /// A table or the initramfs does not fit inside guest memory.
    OutOfRange(OutOfRange),
    /// Guest memory reaches into the range kept for device registers.
    TooMuchMemory(u64),
    /// The kernel was loaded somewhere the boot page tables do not map.
    KernelOutOfReach(u64),
    /// The command line is longer than the kernel accepts, or contains a zero byte.
    BadCommandLine,
    /// There is no room for the initramfs between the kernel and the end of memory.
    NoRoomForInitrd,
}

impl fmt::Display for BootError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Kernel(error) => write!(f, "the kernel file: {error}"),
            Self::OutOfRange(error) => write!(f, "guest memory is too small: {error}"),
            Self::TooMuchMemory(size) => write!(
                f,
                "{size:#x} bytes of guest memory reach into the device range at {:#x}",
                layout::DEVICE_HOLE_START
            ),
            Self::KernelOutOfReach(end) => write!(
                f,
                "the kernel ends at {end:#x}, beyond the {:#x} bytes the boot page tables map",
                layout::IDENTITY_MAPPED
            ),
            Self::BadCommandLine => write!(
                f,
                "the command line must be shorter than {} bytes and hold no zero byte",
                layout::CMDLINE_MAX
            ),
            Self::NoRoomForInitrd => {
                f.write_str("no room for the initramfs between the kernel and the end of memory")
            }
        }
    }
}

impl std::error::Error for BootError {}

impl From<ElfError> for BootError {
    fn from(error: ElfError) -> Self {
        Self::Kernel(error)
    }
}

impl From<OutOfRange> for BootError {
    fn from(error: OutOfRange) -> Self {
        Self::OutOfRange(error)
    }
}

/// Writes a kernel, its command line, an optional initramfs and everything the boot protocol
/// asks for into guest memory.
///
/// `rng_seed` is handed to the kernel as the seed of its random-number generator. With
/// `None` the kernel gets no seed and has to wait until it has gathered randomness from the
/// timing of events, which is exactly the kind of input a deterministic machine must not
/// have.
///
/// # Errors
///
/// Fails when the kernel is not a loadable `vmlinux`, when something does not fit, or when
/// the command line is not acceptable.
pub fn load(
    memory: &mut impl GuestMemory,
    kernel: &[u8],
    initrd: Option<&[u8]>,
    cmdline: &str,
    rng_seed: Option<&[u8; RNG_SEED_LEN]>,
) -> Result<Loaded, BootError> {
    let size = memory.size();
    if size > layout::DEVICE_HOLE_START {
        return Err(BootError::TooMuchMemory(size));
    }
    if cmdline.len() >= layout::CMDLINE_MAX || cmdline.bytes().any(|byte| byte == 0) {
        return Err(BootError::BadCommandLine);
    }

    let image = elf::load(memory, kernel)?;
    if image.end > layout::IDENTITY_MAPPED {
        return Err(BootError::KernelOutOfReach(image.end));
    }

    let initrd = match initrd {
        Some(bytes) => Some(place_initrd(memory, bytes, image.end)?),
        None => None,
    };

    let mut text = cmdline.as_bytes().to_vec();
    text.push(0);
    memory.write(layout::CMDLINE, &text)?;

    let setup_data = match rng_seed {
        Some(seed) => {
            memory.write(layout::SETUP_DATA, &rng_seed_entry(seed))?;
            Some(layout::SETUP_DATA)
        }
        None => None,
    };

    memory.write(layout::ZERO_PAGE, &zero_page(size, text.len(), initrd, setup_data))?;
    let long_mode = long_mode::set_up(memory)?;

    let regs = Regs {
        rip: image.entry,
        rsi: layout::ZERO_PAGE,
        rsp: layout::BOOT_STACK,
        rbp: layout::BOOT_STACK,
        // Bit 1 is always set. Every other flag is clear, so interrupts are off.
        rflags: 0x2,
        ..Regs::default()
    };
    Ok(Loaded { regs, long_mode, kernel: (image.start, image.end), initrd })
}

/// Puts the initramfs at the top of memory, on a page boundary, and returns where.
fn place_initrd(
    memory: &mut impl GuestMemory,
    bytes: &[u8],
    kernel_end: u64,
) -> Result<(u64, u64), BootError> {
    let len = bytes.len() as u64;
    let addr = memory.size().checked_sub(len).ok_or(BootError::NoRoomForInitrd)? & !0xfff;
    // The zero page holds the address and the size in 32 bits each.
    if addr < kernel_end || addr.checked_add(len).is_none_or(|end| end > u64::from(u32::MAX)) {
        return Err(BootError::NoRoomForInitrd);
    }
    memory.write(addr, bytes)?;
    Ok((addr, len))
}

/// The setup-data entry that carries a random seed: a header, then the seed. It is the only
/// entry, so its "next" field is zero.
#[must_use]
pub fn rng_seed_entry(seed: &[u8; RNG_SEED_LEN]) -> [u8; SETUP_DATA_HEADER_LEN + RNG_SEED_LEN] {
    let mut entry = [0u8; SETUP_DATA_HEADER_LEN + RNG_SEED_LEN];
    entry[8..12].copy_from_slice(&SETUP_RNG_SEED.to_le_bytes());
    entry[12..16].copy_from_slice(&(RNG_SEED_LEN as u32).to_le_bytes());
    entry[SETUP_DATA_HEADER_LEN..].copy_from_slice(seed);
    entry
}

/// Builds the zero page for a machine with `memory_size` bytes of memory.
///
/// The memory map has two entries, as on a PC: low memory up to the address where firmware
/// data would start, and everything from 1 MiB up. `setup_data` is the address of the first
/// extra entry, when there is one.
#[must_use]
pub fn zero_page(
    memory_size: u64,
    cmdline_len: usize,
    initrd: Option<(u64, u64)>,
    setup_data: Option<u64>,
) -> [u8; ZERO_PAGE_LEN] {
    let mut page = [0u8; ZERO_PAGE_LEN];

    put(&mut page, field::BOOT_FLAG, &0xaa55u16.to_le_bytes());
    put(&mut page, field::HEADER, b"HdrS");
    page[field::TYPE_OF_LOADER] = 0xff;
    put(&mut page, field::KERNEL_ALIGNMENT, &KERNEL_ALIGNMENT.to_le_bytes());
    put(&mut page, field::CMD_LINE_PTR, &(layout::CMDLINE as u32).to_le_bytes());
    put(&mut page, field::CMDLINE_SIZE, &(cmdline_len as u32).to_le_bytes());
    if let Some((addr, len)) = initrd {
        // `place_initrd` keeps both below 4 GiB.
        put(&mut page, field::RAMDISK_IMAGE, &(addr as u32).to_le_bytes());
        put(&mut page, field::RAMDISK_SIZE, &(len as u32).to_le_bytes());
    }
    if let Some(addr) = setup_data {
        put(&mut page, field::SETUP_DATA, &addr.to_le_bytes());
    }

    let mut regions = vec![(0, layout::LOW_MEMORY_END.min(memory_size))];
    if memory_size > layout::HIGH_MEMORY_START {
        regions.push((layout::HIGH_MEMORY_START, memory_size - layout::HIGH_MEMORY_START));
    }
    page[field::E820_ENTRIES] = regions.len() as u8;
    for (index, (addr, len)) in regions.into_iter().enumerate() {
        let entry = field::E820_TABLE + index * 20;
        put(&mut page, entry, &addr.to_le_bytes());
        put(&mut page, entry + 8, &len.to_le_bytes());
        put(&mut page, entry + 16, &E820_RAM.to_le_bytes());
    }
    page
}

fn put(page: &mut [u8; ZERO_PAGE_LEN], offset: usize, bytes: &[u8]) {
    page[offset..offset + bytes.len()].copy_from_slice(bytes);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elf::tests::build;

    const MIB: u64 = 1 << 20;

    fn u32_at(memory: &[u8], offset: u64) -> u32 {
        let offset = usize::try_from(offset).expect("fits");
        u32::from_le_bytes(memory[offset..offset + 4].try_into().expect("4 bytes"))
    }

    fn u64_at(memory: &[u8], offset: u64) -> u64 {
        let offset = usize::try_from(offset).expect("fits");
        u64::from_le_bytes(memory[offset..offset + 8].try_into().expect("8 bytes"))
    }

    /// A kernel-shaped file: one piece at 16 MiB, with some reserved memory after it.
    fn kernel() -> Vec<u8> {
        build(0x100_0000, &[(0x100_0000, b"kernel text", 0x4000)])
    }

    #[test]
    fn everything_the_protocol_asks_for_is_in_place() {
        let mut memory = vec![0u8; (32 * MIB) as usize];
        let initrd = vec![0x5Au8; 5000];

        let seed = [0xA5u8; RNG_SEED_LEN];
        let loaded = load(&mut memory, &kernel(), Some(&initrd), "console=ttyS0", Some(&seed))
            .expect("loads");

        // Registers: start at the kernel's entry, with rsi pointing at the zero page and
        // interrupts off.
        assert_eq!(loaded.regs.rip, 0x100_0000);
        assert_eq!(loaded.regs.rsi, layout::ZERO_PAGE);
        assert_eq!(loaded.regs.rflags, 0x2);
        assert_eq!(loaded.long_mode.cr3, layout::PML4);
        assert_eq!(loaded.kernel, (0x100_0000, 0x100_4000));

        // The kernel and the command line.
        assert_eq!(&memory[0x100_0000..0x100_000b], b"kernel text");
        assert_eq!(&memory[0x2_0000..0x2_000e], b"console=ttyS0\0");

        // The initramfs: at the top of memory, on a page boundary, whole.
        let (addr, len) = loaded.initrd.expect("an initramfs was given");
        assert_eq!((addr, len), (32 * MIB - 0x2000, 5000));
        assert!(memory[addr as usize..(addr + len) as usize].iter().all(|&byte| byte == 0x5A));

        // The zero page, read back from guest memory at the offsets the kernel uses.
        let page = layout::ZERO_PAGE;
        assert_eq!(&memory[0x7202..0x7206], b"HdrS");
        assert_eq!(memory[0x71fe..0x7200], [0x55, 0xaa]);
        assert_eq!(memory[0x7210], 0xff);
        assert_eq!(u32_at(&memory, page + 0x228), 0x2_0000);
        assert_eq!(u32_at(&memory, page + 0x238), 14);
        assert_eq!(u64::from(u32_at(&memory, page + 0x218)), addr);
        assert_eq!(u32_at(&memory, page + 0x21c), 5000);

        // The memory map: low memory, then 1 MiB to the end.
        assert_eq!(memory[0x71e8], 2);
        assert_eq!(u64_at(&memory, page + 0x2d0), 0);
        assert_eq!(u64_at(&memory, page + 0x2d8), 0x9_fc00);
        assert_eq!(u32_at(&memory, page + 0x2e0), 1);
        assert_eq!(u64_at(&memory, page + 0x2e4), MIB);
        assert_eq!(u64_at(&memory, page + 0x2ec), 31 * MIB);
        assert_eq!(u32_at(&memory, page + 0x2f4), 1);

        // The seed: the zero page points at one entry of type 9 with 32 bytes of data and
        // no entry after it.
        let entry = u64_at(&memory, page + 0x250);
        assert_eq!(entry, layout::SETUP_DATA);
        assert_eq!(u64_at(&memory, entry), 0);
        assert_eq!(u32_at(&memory, entry + 8), 9);
        assert_eq!(u32_at(&memory, entry + 12), 32);
        assert_eq!(memory[entry as usize + 16..entry as usize + 48], seed);
    }

    #[test]
    fn without_a_seed_the_zero_page_points_at_no_extra_data() {
        let mut memory = vec![0u8; (32 * MIB) as usize];
        load(&mut memory, &kernel(), None, "", None).expect("loads");
        assert_eq!(u64_at(&memory, layout::ZERO_PAGE + 0x250), 0);
        let entry = layout::SETUP_DATA as usize;
        assert!(memory[entry..entry + 48].iter().all(|&byte| byte == 0));
    }

    #[test]
    fn the_boot_tables_do_not_overlap() {
        // Each of these is written by `load`, at a fixed address, with a fixed size.
        let mut ranges = [
            (layout::GDT, 6 * 8),
            (layout::ZERO_PAGE, ZERO_PAGE_LEN as u64),
            (layout::PML4, 4096),
            (layout::PDPT, 4096),
            (layout::PD, 4096),
            (layout::SETUP_DATA, (SETUP_DATA_HEADER_LEN + RNG_SEED_LEN) as u64),
            (layout::CMDLINE, layout::CMDLINE_MAX as u64),
        ];
        ranges.sort_unstable();
        for pair in ranges.windows(2) {
            assert!(pair[0].0 + pair[0].1 <= pair[1].0, "{pair:x?} overlap");
        }
        // The stack grows down from its start into the page above the zero page.
        const {
            assert!(layout::BOOT_STACK > layout::ZERO_PAGE + ZERO_PAGE_LEN as u64);
            assert!(layout::BOOT_STACK <= layout::PML4);
        }
        assert!(ranges.iter().all(|(start, len)| start + len <= layout::LOW_MEMORY_END));
    }

    #[test]
    fn a_field_the_kernel_treats_as_a_sentinel_stays_zero() {
        // The kernel wipes most of the zero page when the byte at 0x1ef is not zero: it takes
        // that as a sign that the boot loader left old data in the page.
        let page = zero_page(64 * MIB, 1, None, None);
        assert_eq!(page[0x1ef], 0);
        // With no initramfs its two fields are zero as well.
        assert_eq!(page[0x218..0x220], [0; 8]);
    }

    #[test]
    fn loading_twice_gives_the_same_memory() {
        let run = || {
            let mut memory = vec![0u8; (32 * MIB) as usize];
            let loaded = load(&mut memory, &kernel(), Some(b"initrd"), "quiet", Some(&[7; 32]))
                .expect("loads");
            (memory, loaded)
        };
        assert!(run() == run());
    }

    #[test]
    fn what_does_not_fit_is_refused() {
        let mut memory = vec![0u8; (32 * MIB) as usize];
        let long_line = "x".repeat(layout::CMDLINE_MAX);
        assert_eq!(
            load(&mut memory, &kernel(), None, &long_line, None),
            Err(BootError::BadCommandLine)
        );
        assert_eq!(
            load(&mut memory, &kernel(), None, "a\0b", None),
            Err(BootError::BadCommandLine)
        );

        // An initramfs that would overlap the kernel.
        let huge = vec![0u8; (16 * MIB) as usize];
        assert_eq!(
            load(&mut memory, &kernel(), Some(&huge), "", None),
            Err(BootError::NoRoomForInitrd)
        );

        // A file that is not a kernel.
        assert_eq!(
            load(&mut memory, b"not a kernel", None, "", None),
            Err(BootError::Kernel(ElfError::NotElf))
        );

        // Memory too small for the kernel's load address.
        let mut small = vec![0u8; (8 * MIB) as usize];
        assert!(matches!(
            load(&mut small, &kernel(), None, "", None),
            Err(BootError::Kernel(ElfError::OutOfRange(_)))
        ));
    }
}
