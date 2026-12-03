//! Guests that never call the monitor: loops whose registers are a plain function of how
//! many instructions they have finished.
//!
//! The monitor can stop a guest after an exact count of work, W. Whether it really does is
//! not something the counter can say about itself, so these guests say it. Each is a loop
//! of a few instructions with no exit in it, and each instruction's effect is written down
//! next to its bytes. From that, [`Spin::state_at`] gives the registers after any number of
//! instructions. Experiment E2 stops a guest at a million chosen counts and compares the
//! registers it finds with the ones the listing gives: one instruction early or late shows.
//!
//! The loops differ in what a CPU makes of them, because that decides how far a guest gets
//! between the moment a counter overflows and the moment the CPU reacts: instructions it
//! finishes several of in one cycle, slow ones, one that takes many rounds, ones that use
//! the stack, a jump that is taken every second time, and the two that switch interrupts.
//!
//! The assembly sources are `guests/spin-*.s`, and `guests/check.sh` checks these bytes
//! against an assembler.

use std::fmt;

use crate::exit::Regs;
use crate::guest::{Devices, FlatImage, LOAD_ADDR_64, Mode};

/// A register one of these loops changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reg {
    /// `rax`
    Rax,
    /// `rbx`
    Rbx,
    /// `rcx`
    Rcx,
    /// `rdx`
    Rdx,
    /// `rsi`
    Rsi,
    /// `rdi`
    Rdi,
    /// `rsp`
    Rsp,
}

impl Reg {
    /// Every register a loop here can change.
    pub const ALL: [Self; 7] =
        [Self::Rax, Self::Rbx, Self::Rcx, Self::Rdx, Self::Rsi, Self::Rdi, Self::Rsp];

    /// The register's name.
    #[must_use]
    pub fn name(self) -> &'static str {
        ["rax", "rbx", "rcx", "rdx", "rsi", "rdi", "rsp"][self as usize]
    }
}

/// What one instruction does to the state the model keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Adds to a register, wrapping at 64 bits. A subtraction is the addition of a large
    /// number.
    Add(Reg, u64),
    /// Gives a register a value.
    Set(Reg, u64),
    /// Switches the guest's interrupts on or off.
    Interrupts(bool),
}

/// One instruction of a loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line {
    /// Where the instruction is, counted in bytes from the start of the code.
    pub at: u64,
    /// How many bytes long it is.
    pub len: u64,
    /// What it does. An empty list: nothing the model keeps.
    pub does: &'static [Effect],
}

/// The state the model keeps: what a guest's registers should be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpinState {
    /// The address of the next instruction.
    pub rip: u64,
    /// The registers, in the order of [`Reg::ALL`].
    pub regs: [u64; 7],
    /// Whether the guest's interrupts are on: the interrupt flag of its flags register.
    pub interrupts: bool,
}

/// The interrupt flag in `rflags`.
const INTERRUPT_FLAG: u64 = 1 << 9;

impl SpinState {
    /// The model's part of a CPU's registers.
    #[must_use]
    pub fn of(regs: &Regs) -> Self {
        Self {
            rip: regs.rip,
            regs: [regs.rax, regs.rbx, regs.rcx, regs.rdx, regs.rsi, regs.rdi, regs.rsp],
            interrupts: regs.rflags & INTERRUPT_FLAG != 0,
        }
    }

    fn apply(&mut self, line: &Line) {
        for effect in line.does {
            match *effect {
                Effect::Add(reg, amount) => {
                    self.regs[reg as usize] = self.regs[reg as usize].wrapping_add(amount);
                }
                Effect::Set(reg, value) => self.regs[reg as usize] = value,
                Effect::Interrupts(on) => self.interrupts = on,
            }
        }
    }

    /// The parts of the state in which `self` and `other` differ, as words: `rax 5, not 6`.
    #[must_use]
    pub fn differences(&self, other: &Self) -> Vec<String> {
        let mut found = Vec::new();
        if self.rip != other.rip {
            found.push(format!("rip {:#x}, not {:#x}", self.rip, other.rip));
        }
        for reg in Reg::ALL {
            let (mine, theirs) = (self.regs[reg as usize], other.regs[reg as usize]);
            if mine != theirs {
                found.push(format!("{} {mine:#x}, not {theirs:#x}", reg.name()));
            }
        }
        if self.interrupts != other.interrupts {
            let word = |on| if on { "on" } else { "off" };
            found.push(format!(
                "interrupts {}, not {}",
                word(self.interrupts),
                word(other.interrupts)
            ));
        }
        found
    }
}

impl fmt::Display for SpinState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "rip={:#x}", self.rip)?;
        for reg in Reg::ALL {
            write!(f, " {}={:#x}", reg.name(), self.regs[reg as usize])?;
        }
        write!(f, " interrupts {}", if self.interrupts { "on" } else { "off" })
    }
}

/// A loop that never calls the monitor, with what each of its instructions does.
#[derive(Clone, Copy, Debug)]
pub struct Spin {
    /// The name used on the command line.
    pub name: &'static str,
    /// One line about the loop.
    pub about: &'static str,
    /// The machine code: 64-bit, loaded at [`LOAD_ADDR_64`], started at its first byte.
    pub code: &'static [u8],
    /// One trip round the loop, in the order the CPU executes it. The guest goes round for
    /// ever, so instruction number `n` is line `n % trip.len()`.
    pub trip: &'static [Line],
}

impl Spin {
    /// The loop as a flat guest, to run like any other.
    #[must_use]
    pub fn flat(&self) -> FlatImage {
        FlatImage {
            name: self.name,
            about: self.about,
            mode: Mode::Long,
            devices: Devices::First,
            code: self.code,
            data: &[],
        }
    }

    /// The registers after the guest has finished `work` instructions, when it started with
    /// the registers `start`.
    ///
    /// A trip round the loop does the same to every register each time, so whole trips are
    /// worked out and not walked: a register that the loop only adds to has grown by the
    /// trip's sum times the number of trips, and one that the loop sets holds what it held
    /// after the first trip.
    #[must_use]
    pub fn state_at(&self, work: u64, start: &SpinState) -> SpinState {
        let len = self.trip.len() as u64;
        let (trips, rest) = (work / len, work % len);
        let mut state = *start;
        if trips > 0 {
            let mut after_one = *start;
            for line in self.trip {
                after_one.apply(line);
            }
            for reg in Reg::ALL {
                state.regs[reg as usize] = match self.sum_per_trip(reg) {
                    Some(sum) => start.regs[reg as usize].wrapping_add(sum.wrapping_mul(trips)),
                    None => after_one.regs[reg as usize],
                };
            }
            state.interrupts = after_one.interrupts;
        }
        // `rest` is below the trip's length, which fits in memory.
        let rest = rest as usize;
        for line in &self.trip[..rest] {
            state.apply(line);
        }
        state.rip = LOAD_ADDR_64 + self.trip[rest].at;
        state
    }

    /// What one trip adds to `reg`, or `None` when the trip sets it.
    fn sum_per_trip(&self, reg: Reg) -> Option<u64> {
        let mut sum = 0u64;
        for effect in self.trip.iter().flat_map(|line| line.does) {
            match *effect {
                Effect::Add(changed, amount) if changed == reg => sum = sum.wrapping_add(amount),
                Effect::Set(changed, _) if changed == reg => return None,
                _ => {}
            }
        }
        Some(sum)
    }
}

/// Shorter names for the listings below.
const fn add(reg: Reg, amount: u64) -> Effect {
    Effect::Add(reg, amount)
}
const fn line(at: u64, len: u64, does: &'static [Effect]) -> Line {
    Line { at, len, does }
}

/// Four counters and a jump.
pub const INCS: Spin = Spin {
    name: "spin-incs",
    about: "four counters and a jump, for ever",
    #[rustfmt::skip]
    code: &[
        0x48, 0xFF, 0xC0, // 100000  inc  rax
        0x48, 0xFF, 0xC3, // 100003  inc  rbx
        0x48, 0xFF, 0xC1, // 100006  inc  rcx
        0x48, 0xFF, 0xC2, // 100009  inc  rdx
        0xEB, 0xF2,       // 10000c  jmp  0x100000
    ],
    trip: &[
        line(0, 3, &[add(Reg::Rax, 1)]),
        line(3, 3, &[add(Reg::Rbx, 1)]),
        line(6, 3, &[add(Reg::Rcx, 1)]),
        line(9, 3, &[add(Reg::Rdx, 1)]),
        line(12, 2, &[]),
    ],
};

/// Thirty instructions that do nothing, a counter and a jump. A CPU finishes several of
/// these in one cycle, so here a counter's interrupt arrives the most instructions late.
pub const NOPS: Spin = Spin {
    name: "spin-nops",
    about: "thirty instructions that do nothing, a counter and a jump, for ever",
    #[rustfmt::skip]
    code: &[
        0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, // 100000  nop, ten times
        0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, // 10000a  nop, ten times
        0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, // 100014  nop, ten times
        0x48, 0xFF, 0xC0,                                           // 10001e  inc  rax
        0xEB, 0xDD,                                                 // 100021  jmp  0x100000
    ],
    trip: &NOPS_TRIP,
};

const NOPS_COUNTER: &[Effect] = &[Effect::Add(Reg::Rax, 1)];

const NOPS_TRIP: [Line; 32] = {
    let mut trip = [line(0, 1, &[]); 32];
    let mut at = 0;
    while at < 30 {
        trip[at].at = at as u64;
        at += 1;
    }
    trip[30] = line(30, 3, NOPS_COUNTER);
    trip[31] = line(33, 2, &[]);
    trip
};

/// How many bytes [`REP`]'s string instruction fills: how many rounds it takes.
pub const REP_ROUNDS: u64 = 64;

/// One instruction that takes [`REP_ROUNDS`] rounds. It can be interrupted between two
/// rounds, and it is counted once, when it is done. Stepped, it takes a step per round.
pub const REP: Spin = Spin {
    name: "spin-rep",
    about: "a string instruction that takes 64 rounds, for ever",
    #[rustfmt::skip]
    code: &[
        0xBF, 0x00, 0x00, 0x20, 0x00, // 100000  mov  edi, 0x200000   the buffer, at 2 MiB
        0xB9, 0x40, 0x00, 0x00, 0x00, // 100005  mov  ecx, 64         how many bytes
        0xF3, 0xAA,                   // 10000a  rep stosb            one instruction, 64 rounds
        0x48, 0xFF, 0xC3,             // 10000c  inc  rbx
        0xEB, 0xEF,                   // 10000f  jmp  0x100000
    ],
    trip: &[
        line(0, 5, &[Effect::Set(Reg::Rdi, 0x20_0000)]),
        line(5, 5, &[Effect::Set(Reg::Rcx, REP_ROUNDS)]),
        line(10, 2, &[Effect::Set(Reg::Rcx, 0), add(Reg::Rdi, REP_ROUNDS)]),
        line(12, 3, &[add(Reg::Rbx, 1)]),
        line(15, 2, &[]),
    ],
};

/// A division: a slow instruction, of which a CPU finishes few per cycle.
pub const DIV: Spin = Spin {
    name: "spin-div",
    about: "a division, for ever",
    #[rustfmt::skip]
    code: &[
        0xB8, 0x43, 0x42, 0x0F, 0x00, // 100000  mov  eax, 1000003
        0x31, 0xD2,                   // 100005  xor  edx, edx
        0xBE, 0x07, 0x00, 0x00, 0x00, // 100007  mov  esi, 7
        0xF7, 0xF6,                   // 10000c  div  esi             eax = 142857, edx = 4
        0x48, 0xFF, 0xC3,             // 10000e  inc  rbx
        0xEB, 0xED,                   // 100011  jmp  0x100000
    ],
    trip: &[
        line(0, 5, &[Effect::Set(Reg::Rax, 1_000_003)]),
        line(5, 2, &[Effect::Set(Reg::Rdx, 0)]),
        line(7, 5, &[Effect::Set(Reg::Rsi, 7)]),
        line(12, 2, &[Effect::Set(Reg::Rax, 142_857), Effect::Set(Reg::Rdx, 4)]),
        line(14, 3, &[add(Reg::Rbx, 1)]),
        line(17, 2, &[]),
    ],
};

/// A call and a return: instructions that use the stack.
pub const CALLS: Spin = Spin {
    name: "spin-calls",
    about: "a call and a return, for ever",
    #[rustfmt::skip]
    code: &[
        0xE8, 0x05, 0x00, 0x00, 0x00, // 100000  call 0x10000a
        0x48, 0xFF, 0xC0,             // 100005  inc  rax
        0xEB, 0xF6,                   // 100008  jmp  0x100000
        0x48, 0xFF, 0xC1,             // 10000a  inc  rcx
        0xC3,                         // 10000d  ret
    ],
    trip: &[
        line(0, 5, &[add(Reg::Rsp, 8u64.wrapping_neg())]),
        line(10, 3, &[add(Reg::Rcx, 1)]),
        line(13, 1, &[add(Reg::Rsp, 8)]),
        line(5, 3, &[add(Reg::Rax, 1)]),
        line(8, 2, &[]),
    ],
};

/// Interrupts on and off again. The instruction after `sti` runs with interrupts still
/// held off, the CPU's "interrupt shadow", and a stepped guest must keep that.
pub const STI: Spin = Spin {
    name: "spin-sti",
    about: "interrupts on and off again, for ever",
    #[rustfmt::skip]
    code: &[
        0xFB,             // 100000  sti
        0x48, 0xFF, 0xC0, // 100001  inc  rax
        0xFA,             // 100004  cli
        0x48, 0xFF, 0xC3, // 100005  inc  rbx
        0xEB, 0xF6,       // 100008  jmp  0x100000
    ],
    trip: &[
        line(0, 1, &[Effect::Interrupts(true)]),
        line(1, 3, &[add(Reg::Rax, 1)]),
        line(4, 1, &[Effect::Interrupts(false)]),
        line(5, 3, &[add(Reg::Rbx, 1)]),
        line(8, 2, &[]),
    ],
};

/// A conditional jump that is taken every second time. One trip is two rounds of the code:
/// the first with `rax` odd, the second with it even.
pub const JUMPS: Spin = Spin {
    name: "spin-jumps",
    about: "a conditional jump that is taken every second time, for ever",
    #[rustfmt::skip]
    code: &[
        0x48, 0xFF, 0xC0, // 100000  inc  rax
        0xA8, 0x01,       // 100003  test al, 1
        0x74, 0x05,       // 100005  jz   0x10000c
        0x48, 0xFF, 0xC3, // 100007  inc  rbx                rax is odd
        0xEB, 0xF4,       // 10000a  jmp  0x100000
        0x48, 0xFF, 0xC1, // 10000c  inc  rcx                rax is even
        0xEB, 0xEF,       // 10000f  jmp  0x100000
    ],
    trip: &[
        line(0, 3, &[add(Reg::Rax, 1)]),
        line(3, 2, &[]),
        line(5, 2, &[]),
        line(7, 3, &[add(Reg::Rbx, 1)]),
        line(10, 2, &[]),
        line(0, 3, &[add(Reg::Rax, 1)]),
        line(3, 2, &[]),
        line(5, 2, &[]),
        line(12, 3, &[add(Reg::Rcx, 1)]),
        line(15, 2, &[]),
    ],
};

/// How many times [`PAIRS`] repeats its group of four instructions.
const PAIRS_GROUPS: usize = 8;

/// The densest code a CPU can be given: a compare and a conditional jump that is never
/// taken, which the CPU joins into one operation, and two instructions that do nothing,
/// eight times over. A CPU that handles six operations in a cycle finishes eight of these
/// instructions in it, so a counter's interrupt, which takes its time in cycles, arrives
/// more instructions late here than anywhere else.
pub const PAIRS: Spin = Spin {
    name: "spin-pairs",
    about: "compares and jumps that are never taken, between instructions that do nothing",
    #[rustfmt::skip]
    code: &[
        0x48, 0x39, 0xCB, 0x75, 0x00, 0x90, 0x90, // 100000  cmp rbx, rcx; jne 0x100005; nop; nop
        0x48, 0x39, 0xCB, 0x75, 0x00, 0x90, 0x90, // 100007  the same, seven more times
        0x48, 0x39, 0xCB, 0x75, 0x00, 0x90, 0x90, // 10000e
        0x48, 0x39, 0xCB, 0x75, 0x00, 0x90, 0x90, // 100015
        0x48, 0x39, 0xCB, 0x75, 0x00, 0x90, 0x90, // 10001c
        0x48, 0x39, 0xCB, 0x75, 0x00, 0x90, 0x90, // 100023
        0x48, 0x39, 0xCB, 0x75, 0x00, 0x90, 0x90, // 10002a
        0x48, 0x39, 0xCB, 0x75, 0x00, 0x90, 0x90, // 100031
        0x48, 0xFF, 0xC0,                         // 100038  inc  rax
        0xEB, 0xC3,                               // 10003b  jmp  0x100000
    ],
    trip: &PAIRS_TRIP,
};

const PAIRS_TRIP: [Line; 4 * PAIRS_GROUPS + 2] = {
    let mut trip = [line(0, 1, &[]); 4 * PAIRS_GROUPS + 2];
    let mut group = 0;
    while group < PAIRS_GROUPS {
        let at = 7 * group as u64;
        // The jump goes to the instruction after it whether it is taken or not, and it
        // never is: the loop leaves `rbx` and `rcx` as they started, the same.
        trip[4 * group] = line(at, 3, &[]);
        trip[4 * group + 1] = line(at + 3, 2, &[]);
        trip[4 * group + 2] = line(at + 5, 1, &[]);
        trip[4 * group + 3] = line(at + 6, 1, &[]);
        group += 1;
    }
    trip[4 * PAIRS_GROUPS] = line(56, 3, NOPS_COUNTER);
    trip[4 * PAIRS_GROUPS + 1] = line(59, 2, &[]);
    trip
};

/// Every loop here.
pub const ALL: &[Spin] = &[INCS, NOPS, REP, DIV, CALLS, STI, JUMPS, PAIRS];

/// Looks a loop up by name.
#[must_use]
pub fn by_name(name: &str) -> Option<Spin> {
    ALL.iter().copied().find(|spin| spin.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start() -> SpinState {
        SpinState { rip: LOAD_ADDR_64, regs: [0, 0, 0, 0, 0, 0, 0x8ff0], interrupts: false }
    }

    #[test]
    fn the_lines_of_a_loop_are_its_code_and_nothing_else() {
        for spin in ALL {
            let mut covered = vec![false; spin.code.len()];
            for line in spin.trip {
                let (at, len) = (line.at as usize, line.len as usize);
                assert!(len > 0 && at + len <= spin.code.len(), "{}: a line is outside", spin.name);
                // A trip may pass the same instruction twice. Two lines may not overlap
                // in any other way.
                let seen: Vec<bool> = covered[at..at + len].to_vec();
                assert!(
                    seen.iter().all(|byte| *byte) || !seen.iter().any(|byte| *byte),
                    "{}: two lines overlap at {at}",
                    spin.name
                );
                covered[at..at + len].fill(true);
            }
            assert!(covered.iter().all(|byte| *byte), "{}: bytes that no line names", spin.name);
            // A trip ends with the jump back to the start.
            assert_eq!(spin.trip[0].at, 0, "{}", spin.name);
            assert_eq!(
                spin.code[spin.trip[spin.trip.len() - 1].at as usize],
                0xEB,
                "{}",
                spin.name
            );
        }
    }

    #[test]
    fn the_worked_out_state_is_the_walked_one() {
        for spin in ALL {
            let mut walked = start();
            for work in 0..2_000u64 {
                let at = (work % spin.trip.len() as u64) as usize;
                walked.rip = LOAD_ADDR_64 + spin.trip[at].at;
                assert_eq!(spin.state_at(work, &start()), walked, "{} at w={work}", spin.name);
                walked.apply(&spin.trip[at]);
            }
        }
    }

    #[test]
    fn the_state_far_along_is_what_the_listing_says() {
        // A million and three instructions of four counters and a jump: 200,000 trips and
        // three instructions more.
        let state = INCS.state_at(1_000_003, &start());
        assert_eq!(state.rip, LOAD_ADDR_64 + 9);
        assert_eq!(state.regs, [200_001, 200_001, 200_001, 200_000, 0, 0, 0x8ff0]);
        // The string instruction is one instruction: after it the count is spent and the
        // pointer has moved its whole length.
        let state = REP.state_at(5 * 7 + 3, &start());
        assert_eq!(state.regs[Reg::Rcx as usize], 0);
        assert_eq!(state.regs[Reg::Rdi as usize], 0x20_0000 + REP_ROUNDS);
        assert_eq!(state.regs[Reg::Rbx as usize], 7);
        // Inside a call the stack is one return address deeper.
        assert_eq!(CALLS.state_at(1, &start()).regs[Reg::Rsp as usize], 0x8ff0 - 8);
        assert_eq!(CALLS.state_at(3, &start()).regs[Reg::Rsp as usize], 0x8ff0);
        // Interrupts are on for two instructions of five.
        let on: Vec<bool> = (0..6).map(|work| STI.state_at(work, &start()).interrupts).collect();
        assert_eq!(on, [false, true, true, false, false, false]);
        // The jump: odd, even, odd.
        let state = JUMPS.state_at(25, &start());
        assert_eq!(&state.regs[..3], &[5, 3, 2]);
    }

    #[test]
    fn a_state_one_instruction_off_is_told_apart() {
        for spin in ALL {
            for work in 0..200u64 {
                let (here, next) =
                    (spin.state_at(work, &start()), spin.state_at(work + 1, &start()));
                assert!(!here.differences(&next).is_empty(), "{} at w={work}", spin.name);
            }
        }
        let (here, next) = (INCS.state_at(7, &start()), INCS.state_at(8, &start()));
        assert_eq!(here.differences(&next), ["rip 0x100006, not 0x100009", "rcx 0x1, not 0x2"]);
        assert!(here.differences(&here).is_empty());
    }

    #[test]
    fn the_model_reads_a_cpus_registers() {
        let regs = Regs {
            rax: 1,
            rbx: 2,
            rcx: 3,
            rdx: 4,
            rsi: 5,
            rdi: 6,
            rsp: 7,
            rip: 8,
            rflags: 0x202,
            ..Regs::default()
        };
        let state = SpinState::of(&regs);
        assert_eq!(state, SpinState { rip: 8, regs: [1, 2, 3, 4, 5, 6, 7], interrupts: true });
        assert_eq!(by_name("spin-rep").map(|spin| spin.name), Some("spin-rep"));
        assert!(by_name("spin").is_none());
    }
}
