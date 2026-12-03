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

/// The devices a flat guest finds around it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Devices {
    /// The first board: a serial port to write to, and nothing else. No timer, so nothing
    /// ever interrupts the guest.
    #[default]
    First,
    /// The devices of a PC, as a kernel gets them: the timer and the interrupt controller
    /// among them.
    Pc,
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
    /// The devices the guest needs.
    pub devices: Devices,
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
    devices: Devices::First,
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
    about: "prints the low 4 bytes of the time-stamp counter, which is the monitor's clock",
    mode: Mode::Real,
    devices: Devices::First,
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
    devices: Devices::First,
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
    devices: Devices::First,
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

/// What [`CPUID`] prints for one leaf and sub-leaf: the leaf in eight hex digits, the
/// sub-leaf in one, and the four registers.
#[must_use]
pub fn cpuid_line(function: u32, index: u32, registers: [u32; 4]) -> String {
    let [eax, ebx, ecx, edx] = registers;
    format!("{function:08x} {index}: {eax:08x} {ebx:08x} {ecx:08x} {edx:08x}\n")
}

/// The most sub-leaves [`CPUID`] prints of one leaf: 0 to 4.
pub const CPUID_SUB_LEAVES: u32 = 5;

/// The most leaves [`CPUID`] prints of one range, whatever the CPU claims.
pub const CPUID_RANGE_MAX: u32 = 64;

/// Where the three ranges of leaves start: the basic ones, the ones a hypervisor answers,
/// the extended ones.
pub const CPUID_RANGES: [u32; 3] = [0, 0x4000_0000, 0x8000_0000];

/// Everything [`CPUID`] prints, for a CPU that answers leaf and sub-leaf with `answer`.
///
/// This is the guest's walk, written a second time: tests compare what the guest printed
/// with what this gives for the table the CPU was handed, and a program inside a Linux guest
/// prints the same text from the real instruction.
///
/// Each range runs from its first leaf to the highest one that leaf reports in `eax`, cut to
/// [`CPUID_RANGE_MAX`] leaves. Of each leaf, sub-leaf 0 is printed, then every next one up
/// to [`CPUID_SUB_LEAVES`] for as long as it answers differently from the one before. That
/// shows the leaves that have sub-leaves in full and the others once.
#[must_use]
pub fn cpuid_dump(answer: impl Fn(u32, u32) -> [u32; 4]) -> String {
    let mut text = String::new();
    for first in CPUID_RANGES {
        let last = answer(first, 0)[0].min(first + (CPUID_RANGE_MAX - 1));
        let mut function = first;
        // The first leaf of a range is printed even when it reports a last leaf below itself,
        // as an Intel CPU does for a range it does not have.
        loop {
            let mut before = None;
            for index in 0..CPUID_SUB_LEAVES {
                let registers = answer(function, index);
                if before == Some(registers) {
                    break;
                }
                text.push_str(&cpuid_line(function, index, registers));
                before = Some(registers);
            }
            function += 1;
            if function > last {
                break;
            }
        }
    }
    text
}

/// Prints what the CPU says about itself: every leaf of `CPUID`, in three ranges. See
/// [`cpuid_dump`] for which lines, and [`cpuid_line`] for their form.
///
/// This is the guest's own view of the CPU the monitor describes. It runs right after reset,
/// so the few answers that follow the guest's registers show their reset value.
pub const CPUID: FlatImage = FlatImage {
    name: "cpuid",
    about: "prints every CPUID leaf the CPU answers; the same on every host and core",
    mode: Mode::Real,
    devices: Devices::First,
    #[rustfmt::skip]
    code: &[
        0xBC, 0x00, 0x10,                   // 1000  mov sp,0x1000
        0x66, 0x31, 0xF6,                   // 1003  xor esi,esi
        0xE8, 0x13, 0x00,                   // 1006  call 0x101c
        0x66, 0xBE, 0x00, 0x00, 0x00, 0x40, // 1009  mov esi,0x40000000
        0xE8, 0x0A, 0x00,                   // 100f  call 0x101c
        0x66, 0xBE, 0x00, 0x00, 0x00, 0x80, // 1012  mov esi,0x80000000
        0xE8, 0x01, 0x00,                   // 1018  call 0x101c
        0xF4,                               // 101b  hlt
        // range:
        0x66, 0x89, 0xF0,                   // 101c  mov eax,esi
        0x66, 0x31, 0xC9,                   // 101f  xor ecx,ecx
        0x0F, 0xA2,                         // 1022  cpuid
        0x66, 0x89, 0xC5,                   // 1024  mov ebp,eax
        0x66, 0x89, 0xF0,                   // 1027  mov eax,esi
        0x66, 0x83, 0xC0, 0x3F,             // 102a  add eax,0x3f
        0x66, 0x39, 0xC5,                   // 102e  cmp ebp,eax
        0x76, 0x03,                         // 1031  jbe 0x1036
        0x66, 0x89, 0xC5,                   // 1033  mov ebp,eax
        // leaf:
        0x31, 0xFF,                         // 1036  xor di,di
        // subleaf:
        0x66, 0x89, 0xF0,                   // 1038  mov eax,esi
        0x66, 0x0F, 0xB7, 0xCF,             // 103b  movzx ecx,di
        0x0F, 0xA2,                         // 103f  cpuid
        0x85, 0xFF,                         // 1041  test di,di
        0x74, 0x1C,                         // 1043  je 0x1061
        0x66, 0x39, 0x06, 0x00, 0x0F,       // 1045  cmp Dword ds:0xf00,eax
        0x75, 0x15,                         // 104a  jne 0x1061
        0x66, 0x39, 0x1E, 0x04, 0x0F,       // 104c  cmp Dword ds:0xf04,ebx
        0x75, 0x0E,                         // 1051  jne 0x1061
        0x66, 0x39, 0x0E, 0x08, 0x0F,       // 1053  cmp Dword ds:0xf08,ecx
        0x75, 0x07,                         // 1058  jne 0x1061
        0x66, 0x39, 0x16, 0x0C, 0x0F,       // 105a  cmp Dword ds:0xf0c,edx
        0x74, 0x4C,                         // 105f  je 0x10ad
        // print:
        0x66, 0xA3, 0x00, 0x0F,             // 1061  mov ds:0xf00,eax
        0x66, 0x89, 0x1E, 0x04, 0x0F,       // 1065  mov Dword ds:0xf04,ebx
        0x66, 0x89, 0x0E, 0x08, 0x0F,       // 106a  mov Dword ds:0xf08,ecx
        0x66, 0x89, 0x16, 0x0C, 0x0F,       // 106f  mov Dword ds:0xf0c,edx
        0x66, 0x89, 0xF0,                   // 1074  mov eax,esi
        0xE8, 0x3B, 0x00,                   // 1077  call 0x10b5
        0xB0, 0x20,                         // 107a  mov al,0x20
        0xE8, 0x51, 0x00,                   // 107c  call 0x10d0
        0x89, 0xF8,                         // 107f  mov ax,di
        0x04, 0x30,                         // 1081  add al,0x30
        0xE8, 0x4A, 0x00,                   // 1083  call 0x10d0
        0xB0, 0x3A,                         // 1086  mov al,0x3a
        0xE8, 0x45, 0x00,                   // 1088  call 0x10d0
        0xBB, 0x00, 0x0F,                   // 108b  mov bx,0xf00
        // register:
        0xB0, 0x20,                         // 108e  mov al,0x20
        0xE8, 0x3D, 0x00,                   // 1090  call 0x10d0
        0x66, 0x8B, 0x07,                   // 1093  mov eax,Dword [bx]
        0xE8, 0x1C, 0x00,                   // 1096  call 0x10b5
        0x83, 0xC3, 0x04,                   // 1099  add bx,0x4
        0x81, 0xFB, 0x10, 0x0F,             // 109c  cmp bx,0xf10
        0x72, 0xEC,                         // 10a0  jb 0x108e
        0xB0, 0x0A,                         // 10a2  mov al,0xa
        0xE8, 0x29, 0x00,                   // 10a4  call 0x10d0
        0x47,                               // 10a7  inc di
        0x83, 0xFF, 0x05,                   // 10a8  cmp di,0x5
        0x72, 0x8B,                         // 10ab  jb 0x1038
        // next:
        0x66, 0x46,                         // 10ad  inc esi
        0x66, 0x39, 0xEE,                   // 10af  cmp esi,ebp
        0x76, 0x82,                         // 10b2  jbe 0x1036
        0xC3,                               // 10b4  ret
        // hex:
        0x51,                               // 10b5  push cx
        0xB9, 0x08, 0x00,                   // 10b6  mov cx,0x8
        // digit:
        0x66, 0xC1, 0xC0, 0x04,             // 10b9  rol eax,0x4
        0x50,                               // 10bd  push ax
        0x24, 0x0F,                         // 10be  and al,0xf
        0x3C, 0x0A,                         // 10c0  cmp al,0xa
        0x72, 0x02,                         // 10c2  jb 0x10c6
        0x04, 0x27,                         // 10c4  add al,0x27
        // decimal:
        0x04, 0x30,                         // 10c6  add al,0x30
        0xE8, 0x05, 0x00,                   // 10c8  call 0x10d0
        0x58,                               // 10cb  pop ax
        0xE2, 0xEB,                         // 10cc  loop 0x10b9
        0x59,                               // 10ce  pop cx
        0xC3,                               // 10cf  ret
        // putc:
        0x52,                               // 10d0  push dx
        0xBA, 0xF8, 0x03,                   // 10d1  mov dx,0x3f8
        0xEE,                               // 10d4  out dx,al
        0x5A,                               // 10d5  pop dx
        0xC3,                               // 10d6  ret
    ],
    data: &[],
};

/// What [`RAND`] prints when both instructions fault.
pub const RAND_FAULTS: &[u8] = b"rdrand: fault\nrdseed: fault\n";

/// Asks the CPU for hardware random numbers with `RDRAND` and `RDSEED`, and prints for each
/// either the number or `fault`.
///
/// On the fixed CPU both instructions are gone. An Intel host then makes them fault, and
/// every run prints [`RAND_FAULTS`]. Where an instruction still runs, the guest prints its
/// number, and two runs differ. That is the planted leak of milestone M2.
pub const RAND: FlatImage = FlatImage {
    name: "rand",
    about: "tries RDRAND and RDSEED; both fault on the fixed CPU",
    mode: Mode::Real,
    devices: Devices::First,
    #[rustfmt::skip]
    code: &[
        0xBC, 0x00, 0x10,                   // 1000  mov sp,0x1000
        0xC7, 0x06, 0x18, 0x00, 0x3A, 0x10, // 1003  mov word ds:0x18,0x103a
        0xC7, 0x06, 0x34, 0x00, 0x3A, 0x10, // 1009  mov word ds:0x34,0x103a
        0xBE, 0x72, 0x10,                   // 100f  mov si,0x1072
        0xE8, 0x30, 0x00,                   // 1012  call 0x1045
        0xBD, 0x24, 0x10,                   // 1015  mov bp,0x1024
        0x66, 0x0F, 0xC7, 0xF0,             // 1018  rdrand eax
        0xE8, 0x31, 0x00,                   // 101c  call 0x1050
        0xB0, 0x0A,                         // 101f  mov al,0xa
        0xE8, 0x47, 0x00,                   // 1021  call 0x106b
        // second:
        0xBE, 0x7B, 0x10,                   // 1024  mov si,0x107b
        0xE8, 0x1B, 0x00,                   // 1027  call 0x1045
        0xBD, 0x39, 0x10,                   // 102a  mov bp,0x1039
        0x66, 0x0F, 0xC7, 0xF8,             // 102d  rdseed eax
        0xE8, 0x1C, 0x00,                   // 1031  call 0x1050
        0xB0, 0x0A,                         // 1034  mov al,0xa
        0xE8, 0x32, 0x00,                   // 1036  call 0x106b
        // done:
        0xF4,                               // 1039  hlt
        // fault:
        0x83, 0xC4, 0x06,                   // 103a  add sp,0x6
        0xBE, 0x84, 0x10,                   // 103d  mov si,0x1084
        0xE8, 0x02, 0x00,                   // 1040  call 0x1045
        0xFF, 0xE5,                         // 1043  jmp bp
        // puts:
        0xAC,                               // 1045  lods al,byte ds:[si]
        0x84, 0xC0,                         // 1046  test al,al
        0x74, 0x05,                         // 1048  je 0x104f
        0xE8, 0x1E, 0x00,                   // 104a  call 0x106b
        0xEB, 0xF6,                         // 104d  jmp 0x1045
        // return:
        0xC3,                               // 104f  ret
        // hex:
        0x51,                               // 1050  push cx
        0xB9, 0x08, 0x00,                   // 1051  mov cx,0x8
        // digit:
        0x66, 0xC1, 0xC0, 0x04,             // 1054  rol eax,0x4
        0x50,                               // 1058  push ax
        0x24, 0x0F,                         // 1059  and al,0xf
        0x3C, 0x0A,                         // 105b  cmp al,0xa
        0x72, 0x02,                         // 105d  jb 0x1061
        0x04, 0x27,                         // 105f  add al,0x27
        // decimal:
        0x04, 0x30,                         // 1061  add al,0x30
        0xE8, 0x05, 0x00,                   // 1063  call 0x106b
        0x58,                               // 1066  pop ax
        0xE2, 0xEB,                         // 1067  loop 0x1054
        0x59,                               // 1069  pop cx
        0xC3,                               // 106a  ret
        // putc:
        0x52,                               // 106b  push dx
        0xBA, 0xF8, 0x03,                   // 106c  mov dx,0x3f8
        0xEE,                               // 106f  out dx,al
        0x5A,                               // 1070  pop dx
        0xC3,                               // 1071  ret
    ],
    data: b"rdrand: \0rdseed: \0fault\n\0",
};

/// The registers [`MSR`] reads, in order.
pub const MSR_READS: &[u32] = &[
    0x10,
    0x17,
    0x1b,
    0x3a,
    0x8b,
    0xce,
    0xe7,
    0xe8,
    0x174,
    0x198,
    0x19c,
    0x1a0,
    0x277,
    0x4b56_4d01,
    0xc000_0080,
    0xc000_0100,
    0xc000_0103,
];

/// The registers [`MSR`] then writes zero to, in order.
pub const MSR_WRITES: &[u32] = &[0x10, 0x8b];

/// What [`MSR`] prints for a read of register `index`: the value in sixteen hex digits, or
/// `fault`.
#[must_use]
pub fn msr_read_line(index: u32, value: Option<u64>) -> String {
    match value {
        Some(value) => format!("msr {index:08x} = {value:016x}\n"),
        None => format!("msr {index:08x} fault\n"),
    }
}

/// What [`MSR`] prints for a write to register `index`.
#[must_use]
pub fn msr_write_line(index: u32, accepted: bool) -> String {
    format!("wrmsr {index:08x} {}\n", if accepted { "ok" } else { "fault" })
}

/// What [`MSR`] prints last, when reading a performance counter faults.
pub const MSR_RDPMC_FAULTS: &str = "rdpmc fault\n";

/// Reads the model-specific registers in [`MSR_READS`], writes the ones in [`MSR_WRITES`],
/// and reads a performance counter with `RDPMC`. For each it prints what happened: a value,
/// `ok`, or `fault`.
///
/// The list mixes the three kinds: registers the guest owns, registers the monitor answers
/// with a fixed value, and registers that tell the truth about the host, which must fault.
pub const MSR: FlatImage = FlatImage {
    name: "msr",
    about: "reads model-specific registers; each gives a fixed value or a fault",
    mode: Mode::Real,
    devices: Devices::First,
    #[rustfmt::skip]
    code: &[
        0xBC, 0x00, 0x10,                   // 1000  mov sp,0x1000
        0xC7, 0x06, 0x18, 0x00, 0x99, 0x10, // 1003  mov word ds:0x18,0x1099
        0xC7, 0x06, 0x34, 0x00, 0x99, 0x10, // 1009  mov word ds:0x34,0x1099
        0xBF, 0xD1, 0x10,                   // 100f  mov di,0x10d1
        // next:
        0x66, 0x8B, 0x0D,                   // 1012  mov ecx,Dword [di]
        0x66, 0x83, 0xF9, 0xFF,             // 1015  cmp ecx,0xffffffff
        0x74, 0x2E,                         // 1019  je 0x1049
        0xBE, 0x19, 0x11,                   // 101b  mov si,0x1119
        0xE8, 0x83, 0x00,                   // 101e  call 0x10a4
        0x66, 0x89, 0xC8,                   // 1021  mov eax,ecx
        0xE8, 0x88, 0x00,                   // 1024  call 0x10af
        0xBD, 0x44, 0x10,                   // 1027  mov bp,0x1044
        0x0F, 0x32,                         // 102a  rdmsr
        0x66, 0x50,                         // 102c  push eax
        0xBE, 0x1E, 0x11,                   // 102e  mov si,0x111e
        0xE8, 0x70, 0x00,                   // 1031  call 0x10a4
        0x66, 0x89, 0xD0,                   // 1034  mov eax,edx
        0xE8, 0x75, 0x00,                   // 1037  call 0x10af
        0x66, 0x58,                         // 103a  pop eax
        0xE8, 0x70, 0x00,                   // 103c  call 0x10af
        0xB0, 0x0A,                         // 103f  mov al,0xa
        0xE8, 0x86, 0x00,                   // 1041  call 0x10ca
        // after:
        0x83, 0xC7, 0x04,                   // 1044  add di,0x4
        0xEB, 0xC9,                         // 1047  jmp 0x1012
        // writes:
        0x66, 0xB9, 0x10, 0x00, 0x00, 0x00, // 1049  mov ecx,0x10
        0xE8, 0x2A, 0x00,                   // 104f  call 0x107c
        0x66, 0xB9, 0x8B, 0x00, 0x00, 0x00, // 1052  mov ecx,0x8b
        0xE8, 0x21, 0x00,                   // 1058  call 0x107c
        0xBE, 0x36, 0x11,                   // 105b  mov si,0x1136
        0xE8, 0x43, 0x00,                   // 105e  call 0x10a4
        0xBD, 0x7B, 0x10,                   // 1061  mov bp,0x107b
        0x66, 0x31, 0xC9,                   // 1064  xor ecx,ecx
        0x0F, 0x33,                         // 1067  rdpmc
        0x66, 0x50,                         // 1069  push eax
        0xBE, 0x1E, 0x11,                   // 106b  mov si,0x111e
        0xE8, 0x33, 0x00,                   // 106e  call 0x10a4
        0x66, 0x58,                         // 1071  pop eax
        0xE8, 0x39, 0x00,                   // 1073  call 0x10af
        0xB0, 0x0A,                         // 1076  mov al,0xa
        0xE8, 0x4F, 0x00,                   // 1078  call 0x10ca
        // done:
        0xF4,                               // 107b  hlt
        // write:
        0xBE, 0x22, 0x11,                   // 107c  mov si,0x1122
        0xE8, 0x22, 0x00,                   // 107f  call 0x10a4
        0x66, 0x89, 0xC8,                   // 1082  mov eax,ecx
        0xE8, 0x27, 0x00,                   // 1085  call 0x10af
        0x5D,                               // 1088  pop bp
        0x66, 0x31, 0xC0,                   // 1089  xor eax,eax
        0x66, 0x31, 0xD2,                   // 108c  xor edx,edx
        0x0F, 0x30,                         // 108f  wrmsr
        0xBE, 0x29, 0x11,                   // 1091  mov si,0x1129
        0xE8, 0x0D, 0x00,                   // 1094  call 0x10a4
        0xFF, 0xE5,                         // 1097  jmp bp
        // fault:
        0x83, 0xC4, 0x06,                   // 1099  add sp,0x6
        0xBE, 0x2E, 0x11,                   // 109c  mov si,0x112e
        0xE8, 0x02, 0x00,                   // 109f  call 0x10a4
        0xFF, 0xE5,                         // 10a2  jmp bp
        // puts:
        0xAC,                               // 10a4  lods al,byte ds:[si]
        0x84, 0xC0,                         // 10a5  test al,al
        0x74, 0x05,                         // 10a7  je 0x10ae
        0xE8, 0x1E, 0x00,                   // 10a9  call 0x10ca
        0xEB, 0xF6,                         // 10ac  jmp 0x10a4
        // return:
        0xC3,                               // 10ae  ret
        // hex:
        0x51,                               // 10af  push cx
        0xB9, 0x08, 0x00,                   // 10b0  mov cx,0x8
        // digit:
        0x66, 0xC1, 0xC0, 0x04,             // 10b3  rol eax,0x4
        0x50,                               // 10b7  push ax
        0x24, 0x0F,                         // 10b8  and al,0xf
        0x3C, 0x0A,                         // 10ba  cmp al,0xa
        0x72, 0x02,                         // 10bc  jb 0x10c0
        0x04, 0x27,                         // 10be  add al,0x27
        // decimal:
        0x04, 0x30,                         // 10c0  add al,0x30
        0xE8, 0x05, 0x00,                   // 10c2  call 0x10ca
        0x58,                               // 10c5  pop ax
        0xE2, 0xEB,                         // 10c6  loop 0x10b3
        0x59,                               // 10c8  pop cx
        0xC3,                               // 10c9  ret
        // putc:
        0x52,                               // 10ca  push dx
        0xBA, 0xF8, 0x03,                   // 10cb  mov dx,0x3f8
        0xEE,                               // 10ce  out dx,al
        0x5A,                               // 10cf  pop dx
        0xC3,                               // 10d0  ret
    ],
    #[rustfmt::skip]
    data: &[
        0x10, 0x00, 0x00, 0x00, // 00000010  the time-stamp counter
        0x17, 0x00, 0x00, 0x00, // 00000017  which board the CPU is on
        0x1B, 0x00, 0x00, 0x00, // 0000001b  where the local interrupt controller is
        0x3A, 0x00, 0x00, 0x00, // 0000003a  feature control
        0x8B, 0x00, 0x00, 0x00, // 0000008b  the microcode version
        0xCE, 0x00, 0x00, 0x00, // 000000ce  platform information
        0xE7, 0x00, 0x00, 0x00, // 000000e7  a counter that runs with real time
        0xE8, 0x00, 0x00, 0x00, // 000000e8  a counter that runs with the real CPU speed
        0x74, 0x01, 0x00, 0x00, // 00000174  a system-call register the guest owns
        0x98, 0x01, 0x00, 0x00, // 00000198  the speed the CPU runs at now
        0x9C, 0x01, 0x00, 0x00, // 0000019c  the temperature
        0xA0, 0x01, 0x00, 0x00, // 000001a0  miscellaneous switches
        0x77, 0x02, 0x00, 0x00, // 00000277  page attributes, which the guest owns
        0x01, 0x4D, 0x56, 0x4B, // 4b564d01  the clock KVM offers its guests
        0x80, 0x00, 0x00, 0xC0, // c0000080  long-mode switches, which the guest owns
        0x00, 0x01, 0x00, 0xC0, // c0000100  the FS base, which the guest owns
        0x03, 0x01, 0x00, 0xC0, // c0000103  the number RDTSCP returns, which the guest owns
        0xFF, 0xFF, 0xFF, 0xFF, // ffffffff  the end of the list
        0x6D, 0x73, 0x72, 0x20, 0x00, // "msr "
        0x20, 0x3D, 0x20, 0x00, // " = "
        0x77, 0x72, 0x6D, 0x73, 0x72, 0x20, 0x00, // "wrmsr "
        0x20, 0x6F, 0x6B, 0x0A, 0x00, // " ok\n"
        0x20, 0x66, 0x61, 0x75, 0x6C, 0x74, 0x0A, 0x00, // " fault\n"
        0x72, 0x64, 0x70, 0x6D, 0x63, 0x00, // "rdpmc"
    ],
};

/// The port the [`COUNT`] guest writes to after every round. Nothing listens there. It
/// stands in for the port a guest will call the monitor on from milestone M6.
pub const COUNT_PORT: u16 = 0x80;

/// Where the [`COUNT`] guest keeps the buffer of its string instructions: at 2 MiB. The
/// copy follows the buffer, and the pages it touches follow the copy.
pub const COUNT_BUFFER: u64 = 0x20_0000;

/// The four numbers the [`COUNT`] guest works by. They follow its code, eight bytes each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CountWork {
    /// How many rounds before the guest halts. Zero means: for ever.
    pub rounds: u64,
    /// How often the compute loop goes round, per round.
    pub spins: u64,
    /// How many bytes the two string instructions each handle. Zero leaves them out.
    pub length: u64,
    /// How many pages the guest writes one byte to. Zero leaves the part out.
    pub pages: u64,
}

impl CountWork {
    /// The numbers built into [`COUNT`]: small enough for the 4 MiB a flat guest gets.
    pub const DEFAULT: Self = Self { rounds: 8, spins: 1000, length: 65536, pages: 64 };

    /// The guest's image with these numbers in place of the built-in ones.
    #[must_use]
    pub fn image(&self) -> Vec<u8> {
        let mut image = COUNT.code.to_vec();
        for number in [self.rounds, self.spins, self.length, self.pages] {
            image.extend(number.to_le_bytes());
        }
        image
    }

    /// How many instructions the guest finishes between two calls to the monitor, and
    /// before the first. Read off the listing: see `guests/count.s`.
    ///
    /// The instruction that makes the call is not one of them. The host finishes it, and a
    /// counter that runs in guest mode only never sees it finish.
    #[must_use]
    pub fn instructions_per_round(&self) -> u64 {
        let strings = if self.length > 0 { 4 } else { 0 };
        let memory = if self.pages > 0 { 2 + 4 * self.pages } else { 0 };
        13 + 15 * self.spins + strings + memory
    }

    /// How many conditional branches the guest finishes between two calls to the monitor.
    /// Before the first call it is one fewer: the branch that closes a round has not
    /// happened yet.
    #[must_use]
    pub fn branches_per_round(&self) -> u64 {
        4 + 2 * self.spins + self.pages
    }

    /// The first address past everything the guest touches: its buffer, the copy, and the
    /// pages. Guest memory must reach at least this far.
    #[must_use]
    pub fn memory_end(&self) -> u64 {
        (COUNT_BUFFER + 2 * self.length).next_multiple_of(4096) + 4096 * self.pages
    }
}

/// The guest of experiment E1: it does the same work round after round, and calls the
/// monitor on [`COUNT_PORT`] after each. See [`CountWork`] for what a round is and how much
/// work it comes to, and `guests/count.s` for why each part is there.
pub const COUNT: FlatImage = FlatImage {
    name: "count",
    about: "does the same work round after round and calls the monitor after each (E1)",
    mode: Mode::Long,
    devices: Devices::First,
    #[rustfmt::skip]
    code: &[
        0x48, 0x8D, 0x2D, 0x96, 0x00, 0x00, 0x00, // 100000  lea  rbp, [rip + 0x96]    the four numbers
        0x48, 0xB8, 0x15, 0x7C, 0x4A, 0x7F, 0xB9, // 100007  mov  rax, 0x9e3779b97f4a7c15
        0x79, 0x37, 0x9E,
        0x45, 0x31, 0xC9,                         // 100011  xor  r9d, r9d             rounds done
        // round:
        0x48, 0x8B, 0x4D, 0x08,                   // 100014  mov  rcx, [rbp + 8]       spins
        0x48, 0x85, 0xC9,                         // 100018  test rcx, rcx
        0x74, 0x30,                               // 10001b  jz   0x10004d
        // spin:
        0x48, 0x89, 0xC2,                         // 10001d  mov  rdx, rax
        0x48, 0xC1, 0xE2, 0x0D,                   // 100020  shl  rdx, 13
        0x48, 0x31, 0xD0,                         // 100024  xor  rax, rdx
        0x48, 0x89, 0xC2,                         // 100027  mov  rdx, rax
        0x48, 0xC1, 0xEA, 0x07,                   // 10002a  shr  rdx, 7
        0x48, 0x31, 0xD0,                         // 10002e  xor  rax, rdx
        0x48, 0x89, 0xC2,                         // 100031  mov  rdx, rax
        0x48, 0xC1, 0xE2, 0x11,                   // 100034  shl  rdx, 17
        0x48, 0x31, 0xD0,                         // 100038  xor  rax, rdx
        0xA8, 0x01,                               // 10003b  test al, 1
        0x74, 0x05,                               // 10003d  jz   0x100044
        0x49, 0x01, 0xC2,                         // 10003f  add  r10, rax
        0xEB, 0x04,                               // 100042  jmp  0x100048
        // even:
        0x49, 0x29, 0xC2,                         // 100044  sub  r10, rax
        0x90,                                     // 100047  nop
        // joined:
        0x48, 0xFF, 0xC9,                         // 100048  dec  rcx
        0x75, 0xD0,                               // 10004b  jnz  0x10001d
        // strings:
        0xBF, 0x00, 0x00, 0x20, 0x00,             // 10004d  mov  edi, 0x200000        the buffer
        0x48, 0x8B, 0x4D, 0x10,                   // 100052  mov  rcx, [rbp + 16]      length
        0x48, 0x85, 0xC9,                         // 100056  test rcx, rcx
        0x74, 0x0D,                               // 100059  jz   0x100068
        0xF3, 0xAA,                               // 10005b  rep stosb                 fill
        0x48, 0x8B, 0x4D, 0x10,                   // 10005d  mov  rcx, [rbp + 16]
        0xBE, 0x00, 0x00, 0x20, 0x00,             // 100061  mov  esi, 0x200000
        0xF3, 0xA4,                               // 100066  rep movsb                 copy
        // memory:
        0x48, 0x8B, 0x4D, 0x18,                   // 100068  mov  rcx, [rbp + 24]      pages
        0x48, 0x85, 0xC9,                         // 10006c  test rcx, rcx
        0x74, 0x1C,                               // 10006f  jz   0x10008d
        0x48, 0x81, 0xC7, 0xFF, 0x0F, 0x00, 0x00, // 100071  add  rdi, 4095
        0x48, 0x81, 0xE7, 0x00, 0xF0, 0xFF, 0xFF, // 100078  and  rdi, -4096
        // touch:
        0x88, 0x07,                               // 10007f  mov  [rdi], al
        0x48, 0x81, 0xC7, 0x00, 0x10, 0x00, 0x00, // 100081  add  rdi, 4096
        0x48, 0xFF, 0xC9,                         // 100088  dec  rcx
        0x75, 0xF2,                               // 10008b  jnz  0x10007f
        // call:
        0xE6, 0x80,                               // 10008d  out  0x80, al             exit to the monitor
        0x49, 0xFF, 0xC1,                         // 10008f  inc  r9
        0x4C, 0x3B, 0x4D, 0x00,                   // 100092  cmp  r9, [rbp]            rounds
        0x0F, 0x85, 0x78, 0xFF, 0xFF, 0xFF,       // 100096  jne  0x100014
        0xF4,                                     // 10009c  hlt
    ],
    #[rustfmt::skip]
    data: &[
        0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // rounds: 8
        0xE8, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // spins: 1000
        0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, // length: 65536
        0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // pages: 64
    ],
};

/// How many timer ticks [`TICK`] takes before it halts.
pub const TICK_TICKS: usize = 8;

/// The address of the first instruction of [`TICK`]'s loop. The other one is two bytes on.
pub const TICK_LOOP: u64 = 0x1036;

/// The line [`TICK`] prints for a tick that found its loop about to execute the
/// instruction at `rip`, with `count` in the loop's counter.
#[must_use]
pub fn tick_line(rip: u64, count: u32) -> String {
    format!("{rip:08x} {count:08x}\n")
}

/// A loop with no call to the monitor in it, and a timer that interrupts it.
///
/// The guest sets up a PC's interrupt controller and timer, switches interrupts on, and
/// counts in a loop for ever. About every millisecond of its own time the timer interrupts
/// it, and the handler prints where the tick found the loop: see [`tick_line`]. After
/// [`TICK_TICKS`] ticks the guest halts.
///
/// Its clock moves only with its work between two ticks, so a monitor that cannot stop a
/// guest at a chosen count of work never gets it out of the loop. One that can stops it at
/// the same instruction in every run, and every run prints the same lines.
pub const TICK: FlatImage = FlatImage {
    name: "tick",
    about: "counts in a loop that a timer interrupts; prints where each tick found it",
    mode: Mode::Real,
    devices: Devices::Pc,
    #[rustfmt::skip]
    code: &[
        0xFA,                               // 1000  cli
        0xBC, 0x00, 0x10,                   // 1001  mov  sp, 0x1000        a stack, below the code
        0xC7, 0x06, 0x20, 0x00, 0x3A, 0x10, // 1004  mov  word [0x20], 0x103a   interrupt 8: the handler
        0xC7, 0x06, 0x22, 0x00, 0x00, 0x00, // 100a  mov  word [0x22], 0
        0xB0, 0x11,                         // 1010  mov  al, 0x11          the controller: set-up starts
        0xE6, 0x20,                         // 1012  out  0x20, al
        0xB0, 0x08,                         // 1014  mov  al, 0x08          its lines are interrupts 8 to 15
        0xE6, 0x21,                         // 1016  out  0x21, al
        0xB0, 0x04,                         // 1018  mov  al, 0x04          the second chip is on line 2
        0xE6, 0x21,                         // 101a  out  0x21, al
        0xB0, 0x01,                         // 101c  mov  al, 0x01          the mode of a PC
        0xE6, 0x21,                         // 101e  out  0x21, al
        0xB0, 0xFE,                         // 1020  mov  al, 0xfe          listen to line 0 only
        0xE6, 0x21,                         // 1022  out  0x21, al
        0xB0, 0x34,                         // 1024  mov  al, 0x34          the timer: counter 0, periodic
        0xE6, 0x43,                         // 1026  out  0x43, al
        0xB0, 0xA9,                         // 1028  mov  al, 0xa9          a tick every 1193 counts
        0xE6, 0x40,                         // 102a  out  0x40, al
        0xB0, 0x04,                         // 102c  mov  al, 0x04
        0xE6, 0x40,                         // 102e  out  0x40, al
        0x66, 0x31, 0xDB,                   // 1030  xor  ebx, ebx          the count
        0x31, 0xED,                         // 1033  xor  bp, bp            ticks seen
        0xFB,                               // 1035  sti
        // spin:
        0x66, 0x43,                         // 1036  inc  ebx
        0xEB, 0xFC,                         // 1038  jmp  0x1036
        // handler:
        0x89, 0xE6,                         // 103a  mov  si, sp
        0x66, 0x0F, 0xB7, 0x04,             // 103c  movzx eax, word [si]   where the loop was
        0xE8, 0x1C, 0x00,                   // 1040  call 0x105f
        0xB0, 0x20,                         // 1043  mov  al, 0x20
        0xE8, 0x32, 0x00,                   // 1045  call 0x107a
        0x66, 0x89, 0xD8,                   // 1048  mov  eax, ebx          how far it had counted
        0xE8, 0x11, 0x00,                   // 104b  call 0x105f
        0xB0, 0x0A,                         // 104e  mov  al, 0x0a
        0xE8, 0x27, 0x00,                   // 1050  call 0x107a
        0xB0, 0x20,                         // 1053  mov  al, 0x20          end of interrupt
        0xE6, 0x20,                         // 1055  out  0x20, al
        0x45,                               // 1057  inc  bp
        0x83, 0xFD, 0x08,                   // 1058  cmp  bp, 8
        0x73, 0x01,                         // 105b  jae  0x105e
        0xCF,                               // 105d  iret
        // done:
        0xF4,                               // 105e  hlt
        // hex:
        0x51,                               // 105f  push cx
        0xB9, 0x08, 0x00,                   // 1060  mov  cx, 8
        // digit:
        0x66, 0xC1, 0xC0, 0x04,             // 1063  rol  eax, 4
        0x50,                               // 1067  push ax
        0x24, 0x0F,                         // 1068  and  al, 0x0f
        0x3C, 0x0A,                         // 106a  cmp  al, 10
        0x72, 0x02,                         // 106c  jb   0x1070
        0x04, 0x27,                         // 106e  add  al, 0x27
        // decimal:
        0x04, 0x30,                         // 1070  add  al, 0x30
        0xE8, 0x05, 0x00,                   // 1072  call 0x107a
        0x58,                               // 1075  pop  ax
        0xE2, 0xEB,                         // 1076  loop 0x1063
        0x59,                               // 1078  pop  cx
        0xC3,                               // 1079  ret
        // putc:
        0x52,                               // 107a  push dx
        0xBA, 0xF8, 0x03,                   // 107b  mov  dx, 0x3f8
        0xEE,                               // 107e  out  dx, al
        0x5A,                               // 107f  pop  dx
        0xC3,                               // 1080  ret
    ],
    data: &[],
};

/// The built-in guests. The loops of [`crate::spins`] are guests too, and [`by_name`]
/// finds them.
pub const ALL: &[FlatImage] = &[HELLO, TSC, MMIO, HELLO64, CPUID, RAND, MSR, COUNT, TICK];

/// Looks a built-in guest up by name.
#[must_use]
pub fn by_name(name: &str) -> Option<FlatImage> {
    ALL.iter()
        .copied()
        .find(|guest| guest.name == name)
        .or_else(|| crate::spins::by_name(name).map(|spin| spin.flat()))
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
    fn the_tick_guest_points_its_interrupt_at_its_handler() {
        let code = TICK.code;
        // `mov word [0x20], imm16` at offset 4 carries the handler's address, and the
        // handler starts right after the loop's jump.
        assert_eq!(&code[4..8], &[0xC7, 0x06, 0x20, 0x00]);
        let handler = u64::from(u16::from_le_bytes([code[8], code[9]]));
        let spin = (TICK_LOOP - LOAD_ADDR) as usize;
        assert_eq!(handler, TICK_LOOP + 4);
        // The loop: a counter and a jump back to it.
        assert_eq!(&code[spin..spin + 4], &[0x66, 0x43, 0xEB, 0xFC]);
        // The timer's count is 1193: about a millisecond.
        assert_eq!(u16::from_le_bytes([code[0x29], code[0x2d]]), 1193);
        assert_eq!(tick_line(0x1038, 0x2a), "00001038 0000002a\n");
        // The loops of the stop experiment are guests by name too.
        assert_eq!(by_name("spin-incs").map(|guest| guest.mode), Some(Mode::Long));
        assert_eq!(by_name("tick").map(|guest| guest.devices), Some(Devices::Pc));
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
    fn the_msr_guest_reads_the_list_the_tests_expect() {
        let list = MSR.data;
        let numbers: Vec<u32> = list
            .chunks_exact(4)
            .map(|word| u32::from_le_bytes([word[0], word[1], word[2], word[3]]))
            .take_while(|number| *number != u32::MAX)
            .collect();
        assert_eq!(numbers, MSR_READS);

        // `mov di, imm16` at offset 15 carries the address of the list: the first byte after
        // the code.
        assert_eq!(MSR.code[15], 0xBF);
        let operand = u64::from(u16::from_le_bytes([MSR.code[16], MSR.code[17]]));
        assert_eq!(operand, LOAD_ADDR + MSR.code.len() as u64);
    }

    #[test]
    fn the_msr_guest_covers_all_three_kinds_of_register() {
        use crate::msr;
        let owned = |index: &u32| msr::IN_KERNEL.iter().any(|register| register.index == *index);
        let ruled = |index: &u32| msr::rule(*index).is_some();
        assert!(MSR_READS.iter().any(owned));
        assert!(MSR_READS.iter().any(ruled));
        assert!(MSR_READS.iter().any(|index| !owned(index) && !ruled(index)));
        // Every register the monitor answers is read by the guest.
        assert!(msr::RULES.iter().all(|rule| MSR_READS.contains(&rule.index)));
    }

    #[test]
    fn the_rand_guest_points_at_its_texts_and_its_handler() {
        let code = RAND.code;
        let end = LOAD_ADDR + code.len() as u64;
        // `mov si, imm16` at offset 15: the first text, right after the code.
        assert_eq!(code[15], 0xBE);
        assert_eq!(u64::from(u16::from_le_bytes([code[16], code[17]])), end);
        // The two handler slots both hold the address of `add sp, 6`.
        for at in [7, 13] {
            let handler = usize::from(u16::from_le_bytes([code[at], code[at + 1]]));
            let offset = handler - LOAD_ADDR as usize;
            assert_eq!(code[offset..offset + 3], [0x83, 0xC4, 0x06]);
        }
        // The two instructions under test.
        assert_eq!(code[24..28], [0x66, 0x0F, 0xC7, 0xF0], "rdrand eax");
        assert_eq!(code[45..49], [0x66, 0x0F, 0xC7, 0xF8], "rdseed eax");
        assert_eq!(RAND.data, b"rdrand: \0rdseed: \0fault\n\0");
    }

    #[test]
    fn the_cpuid_walk_prints_sub_leaves_while_they_differ() {
        // A CPU with two basic leaves and nothing else. Leaf 1 has three sub-leaves, and a
        // leaf outside every range answers like the last basic leaf, as on an Intel CPU.
        let answer = |function: u32, index: u32| match (function, index) {
            (0, _) => [1, 0xa, 0xb, 0xc],
            (1, 0..3) => [index, 0, 0, 0],
            _ => [0; 4],
        };
        let lines: Vec<String> = cpuid_dump(answer).lines().map(str::to_owned).collect();
        assert_eq!(
            lines,
            [
                "00000000 0: 00000001 0000000a 0000000b 0000000c",
                "00000001 0: 00000000 00000000 00000000 00000000",
                "00000001 1: 00000001 00000000 00000000 00000000",
                "00000001 2: 00000002 00000000 00000000 00000000",
                // Sub-leaf 3 is zero, which differs from sub-leaf 2. Sub-leaf 4 repeats it.
                "00000001 3: 00000000 00000000 00000000 00000000",
                // The two other ranges do not exist: their first leaf, once.
                "40000000 0: 00000000 00000000 00000000 00000000",
                "80000000 0: 00000000 00000000 00000000 00000000",
            ]
        );
    }

    #[test]
    fn the_cpuid_walk_stops_after_64_leaves_and_5_sub_leaves() {
        // Every leaf claims the range never ends, and every sub-leaf differs from the last.
        let dump = cpuid_dump(|function, index| [u32::MAX, function, index, 0]);
        assert_eq!(dump.lines().count(), 3 * 64 * 5);
        assert!(dump.lines().any(|line| line.starts_with("0000003f 4:")));
        assert!(!dump.contains("00000040 0:"));
    }

    #[test]
    fn the_lines_the_guests_print_have_a_fixed_form() {
        assert_eq!(
            cpuid_line(0xd, 1, [7, 0x240, 0, 0]),
            "0000000d 1: 00000007 00000240 00000000 00000000\n"
        );
        assert_eq!(msr_read_line(0x8b, Some(0x133 << 32)), "msr 0000008b = 0000013300000000\n");
        assert_eq!(msr_read_line(0x10, None), "msr 00000010 fault\n");
        assert_eq!(msr_write_line(0x8b, true), "wrmsr 0000008b ok\n");
        assert_eq!(msr_write_line(0x10, false), "wrmsr 00000010 fault\n");
    }

    #[test]
    fn the_count_guest_carries_its_numbers_and_points_at_them() {
        // `lea rbp, [rip + disp]` counts from the end of the instruction, 7 bytes in, and
        // must land on the first byte after the code.
        let code = COUNT.code;
        let displacement = u32::from_le_bytes([code[3], code[4], code[5], code[6]]) as usize;
        assert_eq!(7 + displacement, code.len());
        // The built-in numbers are the ones `CountWork::DEFAULT` names.
        assert_eq!(CountWork::DEFAULT.image(), COUNT.image());
        // The call to the monitor, and the halt that ends the last round.
        assert_eq!(code[0x8d..0x8f], [0xE6, COUNT_PORT as u8]);
        assert_eq!(code.last(), Some(&0xF4));
        // The buffer's address is the operand of both `mov`s that load it.
        let buffer = (COUNT_BUFFER as u32).to_le_bytes();
        assert_eq!(code[0x4e..0x52], buffer);
        assert_eq!(code[0x62..0x66], buffer);
    }

    #[test]
    fn a_round_of_the_count_guest_is_as_much_work_as_the_listing_says() {
        let work = CountWork { rounds: 0, spins: 0, length: 0, pages: 0 };
        // With every part left out a round is the thirteen instructions around the parts,
        // and four of them are conditional branches.
        assert_eq!((work.instructions_per_round(), work.branches_per_round()), (13, 4));
        // One spin is fifteen instructions, and two of them are conditional branches.
        let work = CountWork { spins: 1, ..work };
        assert_eq!((work.instructions_per_round(), work.branches_per_round()), (28, 6));
        // The string part is four instructions whatever its length, and no branch.
        let work = CountWork { length: 1 << 20, ..work };
        assert_eq!((work.instructions_per_round(), work.branches_per_round()), (32, 6));
        // A page is four instructions and one branch, after two instructions of set-up.
        let work = CountWork { pages: 3, ..work };
        assert_eq!((work.instructions_per_round(), work.branches_per_round()), (46, 9));

        // The built-in numbers fit in the memory a flat 64-bit guest gets.
        assert!(CountWork::DEFAULT.memory_end() <= 4 << 20);
        assert_eq!(CountWork { length: 1, pages: 1, ..work }.memory_end(), COUNT_BUFFER + 8192);
    }

    #[test]
    fn guests_are_found_by_name() {
        assert_eq!(by_name("hello").map(|guest| guest.name), Some("hello"));
        assert_eq!(by_name("tsc").map(|guest| guest.name), Some("tsc"));
        assert!(by_name("nope").is_none());
        // Every guest has its own name.
        for guest in ALL {
            assert_eq!(ALL.iter().filter(|other| other.name == guest.name).count(), 1);
        }
    }
}
