//! Putting a CPU straight into 64-bit mode.
//!
//! "Long mode" is the 64-bit mode of x86. A CPU is in it when four things hold at once:
//!
//! 1. **Paging is on** (`cr0.PG`), with page tables in the 4-level format (`cr4.PAE`), and
//!    `cr3` points at the top table.
//! 2. **Long mode is enabled and active** (`efer.LME` and `efer.LMA`).
//! 3. **The code segment is a 64-bit one** (its `L` bit is set).
//! 4. **Protected mode is on** (`cr0.PE`), which paging requires.
//!
//! Real hardware cannot be handed that state. It has to walk there, turning the switches in
//! a fixed order. A virtual CPU can simply be told. This module writes the tables that state
//! refers to, and describes the registers.

use crate::{GuestMemory, OutOfRange, layout};

/// `cr0`: protected mode.
pub const CR0_PE: u64 = 1 << 0;
/// `cr0`: a bit that is always set on any CPU with a built-in floating-point unit.
pub const CR0_ET: u64 = 1 << 4;
/// `cr0`: paging.
pub const CR0_PG: u64 = 1 << 31;
/// `cr4`: page tables with 64-bit entries, which long mode requires.
pub const CR4_PAE: u64 = 1 << 5;
/// `efer`: long mode enabled.
pub const EFER_LME: u64 = 1 << 8;
/// `efer`: long mode active. The CPU sets this itself when paging is turned on with `LME`.
pub const EFER_LMA: u64 = 1 << 10;

/// The selector of the 64-bit code segment. The Linux boot protocol fixes this value.
pub const CODE_SELECTOR: u16 = 0x10;
/// The selector of the data segment. The Linux boot protocol fixes this value.
pub const DATA_SELECTOR: u16 = 0x18;
/// The selector of the task segment.
pub const TASK_SELECTOR: u16 = 0x20;

/// A page-table entry bit: the entry is valid.
const PRESENT: u64 = 1 << 0;
/// A page-table entry bit: writes are allowed.
const WRITABLE: u64 = 1 << 1;
/// A page-table entry bit: this entry maps a large page itself and points to no further table.
const LARGE: u64 = 1 << 7;

/// One segment register: the selector a program loads, and the hidden part the CPU keeps
/// beside it, copied from the descriptor table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    /// Where the segment starts. Zero for all of ours: in long mode segments no longer move
    /// addresses.
    pub base: u64,
    /// The last valid offset.
    pub limit: u32,
    /// The index into the descriptor table, times eight.
    pub selector: u16,
    /// What the segment is: code, data or a task segment, and whether it was used.
    pub kind: u8,
    /// Whether the descriptor is valid.
    pub present: bool,
    /// The privilege level. Zero is the kernel's.
    pub dpl: u8,
    /// For a data segment: 32-bit stack operations.
    pub db: bool,
    /// Code or data (`true`), or a system segment such as a task segment (`false`).
    pub s: bool,
    /// 64-bit code.
    pub l: bool,
    /// The limit counts 4 KiB pages, not bytes.
    pub g: bool,
}

/// The register state of a CPU in long mode, apart from the general registers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LongMode {
    /// Control register 0: protected mode and paging.
    pub cr0: u64,
    /// Control register 3: the address of the top page table.
    pub cr3: u64,
    /// Control register 4: the page-table format.
    pub cr4: u64,
    /// The extended feature register: long mode.
    pub efer: u64,
    /// Where the descriptor table is.
    pub gdt_base: u64,
    /// The descriptor table's size in bytes, minus one.
    pub gdt_limit: u16,
    /// The code segment.
    pub code: Segment,
    /// The segment for data and the stack.
    pub data: Segment,
    /// The task segment. Nothing uses it before the kernel loads its own, but the CPU
    /// refuses to start without a valid one.
    pub task: Segment,
}

/// Builds one entry of the descriptor table.
///
/// `flags` holds the access byte in its low eight bits (present, privilege, type) and the
/// granularity bits in its top four.
const fn descriptor(flags: u16, base: u32, limit: u32) -> u64 {
    let (flags, base, limit) = (flags as u64, base as u64, limit as u64);
    ((base & 0xff00_0000) << 32)
        | ((flags & 0xf0ff) << 40)
        | ((limit & 0x000f_0000) << 32)
        | ((base & 0x00ff_ffff) << 16)
        | (limit & 0x0000_ffff)
}

/// Present, privilege 0, code, readable, accessed. 64-bit, limit in pages.
const CODE: u64 = descriptor(0xa09b, 0, 0xf_ffff);
/// Present, privilege 0, data, writable, accessed. 32-bit stack operations, limit in pages.
const DATA: u64 = descriptor(0xc093, 0, 0xf_ffff);
/// Present, privilege 0, a busy 64-bit task segment.
const TASK: u64 = descriptor(0x808b, 0, 0xf_ffff);

/// The descriptor table. Entry 0 must be empty. Entry 1 is unused, so that code and data get
/// the selectors the Linux boot protocol names. A task descriptor is two entries long.
const TABLE: [u64; 6] = [0, 0, CODE, DATA, TASK, 0];

/// What the CPU would copy into a segment register on loading `selector`.
fn segment(selector: u16) -> Segment {
    let entry = TABLE[usize::from(selector / 8)];
    let granular = entry >> 55 & 1 == 1;
    let raw_limit = ((entry & 0xffff) | (entry >> 48 & 0xf) << 16) as u32;
    Segment {
        base: (entry >> 16 & 0xff_ffff) | (entry >> 56 & 0xff) << 24,
        limit: if granular { raw_limit << 12 | 0xfff } else { raw_limit },
        selector,
        kind: (entry >> 40 & 0xf) as u8,
        s: entry >> 44 & 1 == 1,
        dpl: (entry >> 45 & 0x3) as u8,
        present: entry >> 47 & 1 == 1,
        l: entry >> 53 & 1 == 1,
        db: entry >> 54 & 1 == 1,
        g: granular,
    }
}

/// Writes the page tables and the descriptor table into guest memory, and returns the
/// register state that refers to them.
///
/// The page tables map the first gibibyte of memory to itself, so an address means the same
/// thing with paging on as with paging off. Three tables are enough: one entry at the top
/// level, one at the second, and 512 entries of 2 MiB at the third.
///
/// # Errors
///
/// Fails when guest memory is too small to hold the tables.
pub fn set_up(memory: &mut impl GuestMemory) -> Result<LongMode, OutOfRange> {
    write_entries(memory, layout::PML4, &[layout::PDPT | PRESENT | WRITABLE])?;
    write_entries(memory, layout::PDPT, &[layout::PD | PRESENT | WRITABLE])?;
    let large_pages: Vec<u64> =
        (0..512u64).map(|index| index << 21 | PRESENT | WRITABLE | LARGE).collect();
    write_entries(memory, layout::PD, &large_pages)?;

    write_entries(memory, layout::GDT, &TABLE)?;

    Ok(LongMode {
        cr0: CR0_PE | CR0_ET | CR0_PG,
        cr3: layout::PML4,
        cr4: CR4_PAE,
        efer: EFER_LME | EFER_LMA,
        gdt_base: layout::GDT,
        gdt_limit: (size_of_val(&TABLE) - 1) as u16,
        code: segment(CODE_SELECTOR),
        data: segment(DATA_SELECTOR),
        task: segment(TASK_SELECTOR),
    })
}

fn write_entries(
    memory: &mut impl GuestMemory,
    addr: u64,
    entries: &[u64],
) -> Result<(), OutOfRange> {
    let bytes: Vec<u8> = entries.iter().flat_map(|entry| entry.to_le_bytes()).collect();
    memory.write(addr, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(memory: &[u8], addr: u64) -> u64 {
        let start = usize::try_from(addr).expect("fits");
        u64::from_le_bytes(memory[start..start + 8].try_into().expect("8 bytes"))
    }

    /// Walks the page tables the way the CPU does, for an address in the first gibibyte.
    fn translate(memory: &[u8], cr3: u64, addr: u64) -> u64 {
        let level4 = entry(memory, cr3 + (addr >> 39 & 0x1ff) * 8);
        assert_eq!(level4 & PRESENT, PRESENT);
        let level3 = entry(memory, (level4 & !0xfff) + (addr >> 30 & 0x1ff) * 8);
        assert_eq!(level3 & PRESENT, PRESENT);
        assert_eq!(level3 & LARGE, 0);
        let level2 = entry(memory, (level3 & !0xfff) + (addr >> 21 & 0x1ff) * 8);
        assert_eq!(level2 & (PRESENT | WRITABLE | LARGE), PRESENT | WRITABLE | LARGE);
        (level2 & !0x1f_ffff) + (addr & 0x1f_ffff)
    }

    #[test]
    fn the_first_gibibyte_maps_to_itself() {
        let mut memory = vec![0u8; 1 << 20];
        let state = set_up(&mut memory).expect("the tables fit in 1 MiB");
        for addr in [0, 0x7000, 0x10_0000, 0x100_0000, 0x1234_5678, (1 << 30) - 1] {
            assert_eq!(translate(&memory, state.cr3, addr), addr, "address {addr:#x}");
        }
    }

    #[test]
    fn nothing_is_mapped_above_the_first_gibibyte() {
        let mut memory = vec![0u8; 1 << 20];
        let state = set_up(&mut memory).expect("the tables fit");
        // The second entry of each upper table is empty.
        assert_eq!(entry(&memory, state.cr3 + 8), 0);
        assert_eq!(entry(&memory, layout::PDPT + 8), 0);
    }

    #[test]
    fn the_registers_describe_long_mode() {
        let mut memory = vec![0u8; 1 << 20];
        let state = set_up(&mut memory).expect("the tables fit");

        assert_eq!(state.cr0, 0x8000_0011);
        assert_eq!(state.cr4, 0x20);
        assert_eq!(state.efer, 0x500);
        assert_eq!(state.cr3, layout::PML4);
        assert_eq!((state.gdt_base, state.gdt_limit), (layout::GDT, 47));

        let code = state.code;
        assert_eq!((code.selector, code.kind, code.l, code.db), (0x10, 0xb, true, false));
        assert!(code.present && code.s && code.g);
        assert_eq!((code.base, code.limit, code.dpl), (0, 0xffff_ffff, 0));

        let data = state.data;
        assert_eq!((data.selector, data.kind, data.l, data.db), (0x18, 0x3, false, true));
        assert!(data.present && data.s);

        let task = state.task;
        assert_eq!((task.selector, task.kind, task.s), (0x20, 0xb, false));
        assert!(task.present);
    }

    #[test]
    fn the_descriptor_table_in_memory_matches_the_registers() {
        let mut memory = vec![0u8; 1 << 20];
        set_up(&mut memory).expect("the tables fit");
        // The values every x86 boot loader ends up with for flat 64-bit code and data.
        assert_eq!(entry(&memory, layout::GDT), 0);
        assert_eq!(entry(&memory, layout::GDT + 0x10), 0x00af_9b00_0000_ffff);
        assert_eq!(entry(&memory, layout::GDT + 0x18), 0x00cf_9300_0000_ffff);
        assert_eq!(entry(&memory, layout::GDT + 0x20), 0x008f_8b00_0000_ffff);
    }

    #[test]
    fn memory_too_small_for_the_tables_is_an_error() {
        let mut memory = vec![0u8; 0x9000];
        assert_eq!(set_up(&mut memory), Err(OutOfRange { addr: layout::PML4, len: 8 }));
    }
}
