//! Flat guests: a few bytes of machine code, assembled by hand, with no kernel around them.
//!
//! A CPU starts in real mode, the 16-bit mode of the 8086, so the smallest possible guest is
//! 16-bit code. There is no kernel, no stack and no interrupt table: only these bytes at
//! [`LOAD_ADDR`], with the instruction pointer set to the first one.
//!
//! A 64-bit flat guest is the same idea one step later: the monitor has already put the CPU
//! in long mode, and the bytes are at [`LOAD_ADDR_64`].
//!
//! The assembly sources are in `guests/` at the top of the repository, with a script that
//! checks these bytes against an assembler.

/// Where a 16-bit flat image is placed in guest memory, and where the CPU starts executing.
pub const LOAD_ADDR: u64 = 0x1000;

/// Where a 64-bit flat image is placed: at 1 MiB, above the tables long mode needs.
pub const LOAD_ADDR_64: u64 = 0x10_0000;

/// The mode the CPU is in when a flat guest starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// 16-bit real mode, as after a reset.
    Real,
    /// 64-bit long mode, with the first gibibyte of addresses mapped to themselves.
    Long,
}

/// A guest given as raw bytes: code first, data after.
#[derive(Clone, Copy, Debug)]
pub struct FlatImage {
    /// The name used on the command line.
    pub name: &'static str,
    /// One line about what the guest does.
    pub about: &'static str,
    /// The mode the code is written for.
    pub mode: Mode,
    /// The machine code, loaded at [`LOAD_ADDR`], or at [`LOAD_ADDR_64`] for a 64-bit guest.
    pub code: &'static [u8],
    /// Bytes placed right after the code.
    pub data: &'static [u8],
}

impl FlatImage {
    /// The bytes to copy into guest memory at the load address.
    #[must_use]
    pub fn image(&self) -> Vec<u8> {
        [self.code, self.data].concat()
    }
}

/// What [`HELLO`] prints.
pub const HELLO_TEXT: &[u8] = b"hello from the guest\n";

/// Prints [`HELLO_TEXT`] on the serial port, one byte per exit, then halts.
///
/// It reads no clock and no randomness, so every run is the same.
pub const HELLO: FlatImage = FlatImage {
    name: "hello",
    about: "prints a line on the serial port and halts; the same on every run",
    mode: Mode::Real,
    #[rustfmt::skip]
    code: &[
        0xBE, 0x0F, 0x10, // 1000  mov  si, 0x100f   address of the text, right after the code
        0xBA, 0xF8, 0x03, // 1003  mov  dx, 0x3f8    the serial port
        0xAC,             // 1006  lodsb             al = [si], then si += 1
        0x84, 0xC0,       // 1007  test al, al       a zero byte ends the text
        0x74, 0x03,       // 1009  jz   0x100e
        0xEE,             // 100b  out  dx, al       exit to the monitor: one byte to the port
        0xEB, 0xF8,       // 100c  jmp  0x1006
        0xF4,             // 100e  hlt               exit to the monitor: nothing left to do
    ],
    data: b"hello from the guest\n\0",
};

/// Reads the CPU's time-stamp counter and sends its low four bytes to the serial port.
///
/// The counter is real time leaking into the guest, so two runs print different bytes. This
/// guest exists to prove that the twin-run check can fail: a check that has never been seen
/// red proves nothing. Milestone M3 makes this guest print the same bytes on every run.
pub const TSC: FlatImage = FlatImage {
    name: "tsc",
    about: "prints the low 4 bytes of the time-stamp counter; differs between runs until M3",
    mode: Mode::Real,
    #[rustfmt::skip]
    code: &[
        0x0F, 0x31,             // 1000  rdtsc             edx:eax = ticks since the CPU started
        0xBA, 0xF8, 0x03,       // 1002  mov  dx, 0x3f8    the serial port (the high half is dropped)
        0xB9, 0x04, 0x00,       // 1005  mov  cx, 4        four bytes to send
        0xEE,                   // 1008  out  dx, al       lowest byte first
        0x66, 0xC1, 0xE8, 0x08, // 1009  shr  eax, 8       next byte into al
        0xE2, 0xF9,             // 100d  loop 0x1008       cx -= 1, jump while it is not zero
        0xF4,                   // 100f  hlt
    ],
    data: &[],
};

/// The first address above the memory a flat guest gets, and the address [`MMIO`] writes to.
pub const MMIO_ADDR: u64 = 0x10_0000;

/// The byte [`MMIO`] writes.
pub const MMIO_BYTE: u8 = 0x5A;

/// Writes one byte just above the end of guest memory.
///
/// No memory is there, so the CPU cannot finish the write and hands it to the monitor. This is
/// how a guest talks to a memory-mapped device: from M6 the virtio devices answer such
/// accesses. Until then nothing does, and the run ends.
pub const MMIO: FlatImage = FlatImage {
    name: "mmio",
    about: "writes one byte above the end of memory, the way a device register is written",
    mode: Mode::Real,
    #[rustfmt::skip]
    code: &[
        0xB8, 0xFF, 0xFF,             // 1000  mov  ax, 0xffff
        0x8E, 0xD8,                   // 1003  mov  ds, ax             data segment starts at 0xffff0
        0xC6, 0x06, 0x10, 0x00, 0x5A, // 1005  mov  byte [0x10], 0x5a  0xffff0 + 0x10 = 0x100000
        0xF4,                         // 100a  hlt                     never reached in M0
    ],
    data: &[],
};

/// What [`HELLO64`] prints.
pub const HELLO64_TEXT: &[u8] = b"hello from long mode\n";

/// The value [`HELLO64`] leaves in `r15`. A register that exists only in 64-bit mode, loaded
/// with a number that fits only in 64 bits: if it is there after the run, the CPU really was
/// in long mode.
pub const HELLO64_MARK: u64 = 0x1122_3344_5566_7788;

/// Prints [`HELLO64_TEXT`] from 64-bit code, then halts.
///
/// It checks the CPU set-up of a Linux boot with no kernel involved: the page tables (the
/// code and its text are reached through them), the 64-bit code segment, and the registers.
pub const HELLO64: FlatImage = FlatImage {
    name: "hello64",
    about: "the same line, from 64-bit code: tests long mode with no kernel involved",
    mode: Mode::Long,
    #[rustfmt::skip]
    code: &[
        0x48, 0x8D, 0x35, 0x17, 0x00, 0x00, 0x00, // 100000  lea  rsi, [rip + 0x17]   the text
        0x66, 0xBA, 0xF8, 0x03,                   // 100007  mov  dx, 0x3f8           the serial port
        0x49, 0xBF, 0x88, 0x77, 0x66, 0x55,       // 10000b  mov  r15, 0x1122334455667788
        0x44, 0x33, 0x22, 0x11,
        0xAC,                                     // 100015  lodsb                    al = [rsi], rsi += 1
        0x84, 0xC0,                               // 100016  test al, al
        0x74, 0x03,                               // 100018  jz   0x10001d
        0xEE,                                     // 10001a  out  dx, al
        0xEB, 0xF8,                               // 10001b  jmp  0x100015
        0xF4,                                     // 10001d  hlt
    ],
    data: b"hello from long mode\n\0",
};

/// The built-in guests.
pub const ALL: &[FlatImage] = &[HELLO, TSC, MMIO, HELLO64];

/// Looks a built-in guest up by name.
#[must_use]
pub fn by_name(name: &str) -> Option<FlatImage> {
    ALL.iter().copied().find(|guest| guest.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_points_at_its_own_text() {
        // `mov si, imm16` carries the address of the text. It must be the first byte after
        // the code, or the guest prints its own instructions.
        let operand = u64::from(u16::from_le_bytes([HELLO.code[1], HELLO.code[2]]));
        assert_eq!(operand, LOAD_ADDR + HELLO.code.len() as u64);

        // The text ends with the zero byte that the loop stops on, and has none before it.
        let (text, end) = HELLO.data.split_at(HELLO.data.len() - 1);
        assert_eq!(text, HELLO_TEXT);
        assert_eq!(end, [0]);
        assert!(!text.contains(&0));
    }

    #[test]
    fn hello_jumps_land_on_instructions() {
        let code = HELLO.code;
        // jz at offset 9: opcode, then a displacement counted from the next instruction.
        assert_eq!(code[9], 0x74);
        assert_eq!(code[9 + 2 + usize::from(code[10])], 0xF4, "jz must land on hlt");
        // jmp at offset 12, with a negative displacement back to lodsb.
        assert_eq!(code[12], 0xEB);
        let target = 12 + 2 - usize::from(code[13].wrapping_neg());
        assert_eq!(code[target], 0xAC, "jmp must land on lodsb");
    }

    #[test]
    fn tsc_loop_lands_on_the_port_write() {
        let code = TSC.code;
        assert_eq!(code[13], 0xE2);
        let target = 13 + 2 - usize::from(code[14].wrapping_neg());
        assert_eq!(code[target], 0xEE, "loop must land on out");
    }

    #[test]
    fn hello64_points_at_its_own_text() {
        // `lea rsi, [rip + disp]` counts from the end of the instruction, 7 bytes in.
        let code = HELLO64.code;
        let displacement = u32::from_le_bytes([code[3], code[4], code[5], code[6]]) as usize;
        assert_eq!(7 + displacement, code.len());

        let (text, end) = HELLO64.data.split_at(HELLO64.data.len() - 1);
        assert_eq!(text, HELLO64_TEXT);
        assert_eq!(end, [0]);

        // The mark is the operand of `mov r15, imm64`.
        let mark: [u8; 8] = code[13..21].try_into().expect("8 bytes");
        assert_eq!(u64::from_le_bytes(mark), HELLO64_MARK);

        // The two jumps land on `hlt` and on `lodsb`.
        assert_eq!(code[24 + 2 + usize::from(code[25])], 0xF4);
        assert_eq!(code[27 + 2 - usize::from(code[28].wrapping_neg())], 0xAC);
    }

    #[test]
    fn guests_are_found_by_name() {
        assert_eq!(by_name("hello").map(|guest| guest.name), Some("hello"));
        assert_eq!(by_name("tsc").map(|guest| guest.name), Some("tsc"));
        assert!(by_name("nope").is_none());
    }
}
