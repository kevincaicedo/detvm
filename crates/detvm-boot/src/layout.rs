//! Where things go in guest physical memory.
//!
//! The layout follows Firecracker's, which follows what a PC looks like after its firmware has
//! run. The addresses below 1 MiB are free for us to use because nothing else is there: the
//! guest has no firmware.
//!
//! ```text
//! 0x0000_0500   descriptor table (GDT)
//! 0x0000_7000   boot parameters, the "zero page"
//! 0x0000_8ff0   initial stack pointer
//! 0x0000_9000   page table, level 4
//! 0x0000_a000   page table, level 3
//! 0x0000_b000   page table, level 2: the first 1 GiB, one entry per 2 MiB
//! 0x0000_c000   extra boot data: the seed for the kernel's random numbers
//! 0x0002_0000   kernel command line
//! 0x0009_fc00   end of low memory, as the memory map reports it
//! 0x0010_0000   1 MiB: where a flat 64-bit guest is loaded
//! 0x0100_0000   16 MiB: where the kernel's own file says it wants to be
//! top of RAM    the initramfs
//! 0xd000_0000   device registers (from M6). Memory must end below this.
//! ```

/// The descriptor table.
pub const GDT: u64 = 0x500;

/// The boot parameters the kernel reads first. `rsi` points here when the kernel starts.
pub const ZERO_PAGE: u64 = 0x7000;

/// The stack pointer at entry. The kernel switches to its own stack within a few instructions.
pub const BOOT_STACK: u64 = 0x8ff0;

/// The top-level page table. `cr3` points here.
pub const PML4: u64 = 0x9000;

/// The second level: one entry covers 512 GiB.
pub const PDPT: u64 = 0xa000;

/// The third level: 512 entries of 2 MiB each, which together map the first gibibyte.
pub const PD: u64 = 0xb000;

/// Extra boot data, which the zero page points to: a list of entries, each with a type and a
/// length. detvm passes one, the seed for the kernel's random-number generator.
pub const SETUP_DATA: u64 = 0xc000;

/// The kernel command line, as a C string.
pub const CMDLINE: u64 = 0x2_0000;

/// The longest command line the kernel accepts, with its ending zero byte.
pub const CMDLINE_MAX: usize = 2048;

/// Where low memory ends in the memory map. A PC keeps firmware data from here to 1 MiB.
pub const LOW_MEMORY_END: u64 = 0x9_fc00;

/// 1 MiB. Ordinary memory starts here, and so does a flat 64-bit guest.
pub const HIGH_MEMORY_START: u64 = 0x10_0000;

/// The first address reserved for device registers. Guest memory must end at or below it.
pub const DEVICE_HOLE_START: u64 = 0xd000_0000;

/// The size of the range the boot page tables map one-to-one.
pub const IDENTITY_MAPPED: u64 = 1 << 30;
