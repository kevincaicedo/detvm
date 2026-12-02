//! Loading an ELF file into guest memory.
//!
//! The kernel build produces `vmlinux`, an ordinary ELF executable. Its program headers say
//! which pieces of the file go to which physical addresses, and its header says where
//! execution starts. Loading it is copying those pieces. Nothing is decompressed and nothing
//! is relocated, which is why a monitor prefers this file to the compressed `bzImage` a boot
//! loader uses.

use std::fmt;

use crate::{GuestMemory, OutOfRange};

/// What loading an ELF file found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Loaded {
    /// The address of the first instruction.
    pub entry: u64,
    /// The lowest address any piece was loaded at.
    pub start: u64,
    /// The first address after the last piece, including memory the file only reserves.
    pub end: u64,
}

/// Why a file could not be loaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElfError {
    /// The file does not start with the ELF signature.
    NotElf,
    /// The file is not a 64-bit, little-endian ELF.
    NotElf64,
    /// The file is for another kind of CPU.
    NotX86_64,
    /// The file is not an executable with fixed addresses. A compressed kernel image
    /// (`bzImage`) and a relocatable object both end up here.
    NotExecutable,
    /// The file ends before the data its headers describe.
    Truncated,
    /// The file has nothing to load.
    NoSegments,
    /// A piece does not fit inside guest memory.
    OutOfRange(OutOfRange),
}

impl fmt::Display for ElfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotElf => f.write_str("not an ELF file (a kernel must be the `vmlinux` file)"),
            Self::NotElf64 => f.write_str("not a 64-bit little-endian ELF file"),
            Self::NotX86_64 => f.write_str("not built for x86-64"),
            Self::NotExecutable => f.write_str("not an executable with fixed load addresses"),
            Self::Truncated => f.write_str("the file ends before the data its headers describe"),
            Self::NoSegments => f.write_str("the file has nothing to load"),
            Self::OutOfRange(error) => write!(f, "a piece of the file does not fit: {error}"),
        }
    }
}

impl std::error::Error for ElfError {}

impl From<OutOfRange> for ElfError {
    fn from(error: OutOfRange) -> Self {
        Self::OutOfRange(error)
    }
}

/// Sizes and field offsets of the ELF64 file header and program header.
const HEADER_LEN: usize = 64;
const PROGRAM_HEADER_LEN: usize = 56;
/// The program header type of a piece to load.
const PT_LOAD: u32 = 1;
/// The file type of an executable with fixed addresses.
const ET_EXEC: u16 = 2;
/// The machine number of x86-64.
const EM_X86_64: u16 = 62;

fn bytes<const N: usize>(file: &[u8], offset: usize) -> Result<[u8; N], ElfError> {
    let end = offset.checked_add(N).ok_or(ElfError::Truncated)?;
    file.get(offset..end).and_then(|slice| slice.try_into().ok()).ok_or(ElfError::Truncated)
}

fn u16_at(file: &[u8], offset: usize) -> Result<u16, ElfError> {
    bytes(file, offset).map(u16::from_le_bytes)
}

fn u32_at(file: &[u8], offset: usize) -> Result<u32, ElfError> {
    bytes(file, offset).map(u32::from_le_bytes)
}

fn u64_at(file: &[u8], offset: usize) -> Result<u64, ElfError> {
    bytes(file, offset).map(u64::from_le_bytes)
}

fn to_usize(value: u64) -> Result<usize, ElfError> {
    usize::try_from(value).map_err(|_| ElfError::Truncated)
}

/// Copies every loadable piece of `file` to the physical address it asks for.
///
/// Memory the file reserves without providing bytes for (the kernel's zero-initialised data)
/// is written as zeroes, so the result does not depend on what guest memory held before.
///
/// # Errors
///
/// Fails when the file is not a 64-bit x86 executable, when it is cut short, or when a piece
/// falls outside guest memory.
pub fn load(memory: &mut impl GuestMemory, file: &[u8]) -> Result<Loaded, ElfError> {
    if file.get(..4) != Some(b"\x7fELF") {
        return Err(ElfError::NotElf);
    }
    if file.len() < HEADER_LEN {
        return Err(ElfError::Truncated);
    }
    // Byte 4: 2 means 64-bit. Byte 5: 1 means little-endian.
    if file[4] != 2 || file[5] != 1 {
        return Err(ElfError::NotElf64);
    }
    if u16_at(file, 18)? != EM_X86_64 {
        return Err(ElfError::NotX86_64);
    }
    if u16_at(file, 16)? != ET_EXEC {
        return Err(ElfError::NotExecutable);
    }

    let entry = u64_at(file, 24)?;
    let table = to_usize(u64_at(file, 32)?)?;
    let entry_len = usize::from(u16_at(file, 54)?);
    let count = usize::from(u16_at(file, 56)?);
    if entry_len < PROGRAM_HEADER_LEN {
        return Err(ElfError::Truncated);
    }

    let mut span: Option<(u64, u64)> = None;
    for index in 0..count {
        let header = index
            .checked_mul(entry_len)
            .and_then(|offset| offset.checked_add(table))
            .ok_or(ElfError::Truncated)?;
        if u32_at(file, header)? != PT_LOAD {
            continue;
        }
        let offset = to_usize(u64_at(file, header + 8)?)?;
        let addr = u64_at(file, header + 24)?;
        let file_len = u64_at(file, header + 32)?;
        let memory_len = u64_at(file, header + 40)?;
        if memory_len == 0 {
            continue;
        }
        let out_of_range = OutOfRange { addr, len: memory_len };
        let end = addr.checked_add(memory_len).ok_or(out_of_range)?;
        if end > memory.size() || file_len > memory_len {
            return Err(out_of_range.into());
        }

        let data_end = offset.checked_add(to_usize(file_len)?).ok_or(ElfError::Truncated)?;
        memory.write(addr, file.get(offset..data_end).ok_or(ElfError::Truncated)?)?;
        write_zeroes(memory, addr + file_len, memory_len - file_len)?;

        span = Some(match span {
            Some((start, last)) => (start.min(addr), last.max(end)),
            None => (addr, end),
        });
    }

    let (start, end) = span.ok_or(ElfError::NoSegments)?;
    Ok(Loaded { entry, start, end })
}

fn write_zeroes(memory: &mut impl GuestMemory, addr: u64, len: u64) -> Result<(), OutOfRange> {
    const CHUNK: [u8; 4096] = [0; 4096];
    let mut done = 0;
    while done < len {
        let step = (len - done).min(CHUNK.len() as u64);
        // `step` is at most 4096, so the cast cannot lose anything.
        memory.write(addr + done, &CHUNK[..step as usize])?;
        done += step;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// One piece to load: (physical address, bytes in the file, size in memory).
    pub(crate) type Piece<'a> = (u64, &'a [u8], u64);

    /// Builds a small ELF64 executable with the given pieces, and one header that is not a
    /// piece to load, as a real kernel has.
    pub(crate) fn build(entry: u64, pieces: &[Piece<'_>]) -> Vec<u8> {
        let count = pieces.len() + 1;
        let mut file = vec![0u8; HEADER_LEN + count * PROGRAM_HEADER_LEN];
        file[..4].copy_from_slice(b"\x7fELF");
        file[4] = 2;
        file[5] = 1;
        file[16..18].copy_from_slice(&ET_EXEC.to_le_bytes());
        file[18..20].copy_from_slice(&EM_X86_64.to_le_bytes());
        file[24..32].copy_from_slice(&entry.to_le_bytes());
        file[32..40].copy_from_slice(&(HEADER_LEN as u64).to_le_bytes());
        file[54..56].copy_from_slice(&(PROGRAM_HEADER_LEN as u16).to_le_bytes());
        file[56..58].copy_from_slice(&(count as u16).to_le_bytes());

        // A note header first: type 4, which the loader must skip.
        file[HEADER_LEN..HEADER_LEN + 4].copy_from_slice(&4u32.to_le_bytes());

        for (index, (addr, data, memory_len)) in pieces.iter().enumerate() {
            let header = HEADER_LEN + (index + 1) * PROGRAM_HEADER_LEN;
            let offset = file.len() as u64;
            file.extend_from_slice(data);
            file[header..header + 4].copy_from_slice(&PT_LOAD.to_le_bytes());
            file[header + 8..header + 16].copy_from_slice(&offset.to_le_bytes());
            file[header + 24..header + 32].copy_from_slice(&addr.to_le_bytes());
            file[header + 32..header + 40].copy_from_slice(&(data.len() as u64).to_le_bytes());
            file[header + 40..header + 48].copy_from_slice(&memory_len.to_le_bytes());
        }
        file
    }

    #[test]
    fn pieces_land_at_their_addresses_and_reserved_memory_is_zeroed() {
        let file = build(0x2000, &[(0x2000, b"code", 4), (0x3000, b"data", 0x100)]);
        // Memory starts full of 0xAA, to show that the loader writes the zeroes itself.
        let mut memory = vec![0xAAu8; 0x8000];

        let loaded = load(&mut memory, &file).expect("a valid file");

        assert_eq!(loaded, Loaded { entry: 0x2000, start: 0x2000, end: 0x3100 });
        assert_eq!(&memory[0x2000..0x2004], b"code");
        assert_eq!(&memory[0x3000..0x3004], b"data");
        assert!(memory[0x3004..0x3100].iter().all(|&byte| byte == 0));
        // Bytes outside the pieces are untouched.
        assert_eq!(memory[0x1fff], 0xAA);
        assert_eq!(memory[0x2004], 0xAA);
        assert_eq!(memory[0x3100], 0xAA);
    }

    #[test]
    fn files_of_the_wrong_kind_are_refused() {
        let mut memory = vec![0u8; 0x8000];
        let good = build(0x2000, &[(0x2000, b"code", 4)]);

        assert_eq!(load(&mut memory, b"MZ, not a kernel"), Err(ElfError::NotElf));

        let mut wrong_class = good.clone();
        wrong_class[4] = 1;
        assert_eq!(load(&mut memory, &wrong_class), Err(ElfError::NotElf64));

        let mut wrong_machine = good.clone();
        wrong_machine[18] = 183; // 64-bit ARM
        assert_eq!(load(&mut memory, &wrong_machine), Err(ElfError::NotX86_64));

        let mut relocatable = good.clone();
        relocatable[16] = 1;
        assert_eq!(load(&mut memory, &relocatable), Err(ElfError::NotExecutable));

        assert_eq!(load(&mut memory, &build(0x2000, &[])), Err(ElfError::NoSegments));
    }

    #[test]
    fn a_file_cut_short_is_an_error_at_every_length() {
        let good = build(0x2000, &[(0x2000, b"code and more code", 18)]);
        for len in 4..good.len() {
            let mut memory = vec![0u8; 0x8000];
            assert_eq!(load(&mut memory, &good[..len]), Err(ElfError::Truncated), "length {len}");
        }
    }

    #[test]
    fn a_piece_outside_memory_is_an_error() {
        let mut memory = vec![0u8; 0x8000];
        let file = build(0x7000, &[(0x7000, b"code", 0x2000)]);
        assert_eq!(
            load(&mut memory, &file),
            Err(ElfError::OutOfRange(OutOfRange { addr: 0x7000, len: 0x2000 }))
        );

        // An address so high that adding the size would wrap round.
        let file = build(0, &[(u64::MAX - 1, b"code", 4)]);
        assert!(matches!(load(&mut memory, &file), Err(ElfError::OutOfRange(_))));
    }
}
