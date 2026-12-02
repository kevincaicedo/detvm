//! Twin runs: run the same guest twice and compare everything.
//!
//! This is how detvm measures determinism. A deterministic machine gives two identical
//! records. When the records differ, the first difference says where to look.

use std::fmt;

use crate::exit::Regs;
use crate::machine::Stop;
use crate::trace::{Trace, TraceEvent};

/// Everything observable about one finished run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunRecord {
    /// Why the run ended.
    pub stop: Stop,
    /// Every exit, in order.
    pub trace: Trace,
    /// The general registers at the end.
    pub regs: Regs,
    /// What the guest sent to the serial port.
    pub console: Vec<u8>,
    /// The guest's memory at the end.
    pub memory: Vec<u8>,
}

impl RunRecord {
    /// A short number that stands for the whole record, for showing to a person.
    ///
    /// Equal records give equal fingerprints. Two different records can collide, so comparing
    /// runs is done with [`first_difference`], never with this.
    #[must_use]
    pub fn fingerprint(&self) -> u64 {
        let mut hash = Fnv1a::new();
        hash.write(self.stop.to_string().as_bytes());
        hash.write(self.trace.to_string().as_bytes());
        for (_, value) in self.regs.named() {
            hash.write(&value.to_le_bytes());
        }
        hash.write(&(self.console.len() as u64).to_le_bytes());
        hash.write(&self.console);
        hash.write(&self.memory);
        hash.0
    }
}

/// The first place where two runs of the same guest disagree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Difference {
    /// The traces differ at `index`. `None` means that run's trace had already ended.
    Trace {
        /// Position in the trace.
        index: usize,
        /// The first run's exit.
        first: Option<TraceEvent>,
        /// The second run's exit.
        second: Option<TraceEvent>,
    },
    /// The runs ended for different reasons.
    Stop {
        /// Why the first run ended.
        first: Stop,
        /// Why the second run ended.
        second: Stop,
    },
    /// A register ended with different values.
    Register {
        /// The register's name.
        name: &'static str,
        /// Its value in the first run.
        first: u64,
        /// Its value in the second run.
        second: u64,
    },
    /// The serial output differs from byte `offset` on, or one output is longer.
    Console {
        /// Position of the first differing byte.
        offset: usize,
    },
    /// Guest memory differs at `addr`, or one memory is larger.
    Memory {
        /// The first differing guest physical address.
        addr: usize,
    },
}

impl fmt::Display for Difference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Trace { index, first, second } => {
                write!(f, "exit {index}: ")?;
                write_event(f, first.as_ref())?;
                f.write_str("  vs  ")?;
                write_event(f, second.as_ref())
            }
            Self::Stop { first, second } => write!(f, "stop reason: {first}  vs  {second}"),
            Self::Register { name, first, second } => {
                write!(f, "register {name}: {first:#x}  vs  {second:#x}")
            }
            Self::Console { offset } => write!(f, "serial output from byte {offset}"),
            Self::Memory { addr } => write!(f, "guest memory at {addr:#x}"),
        }
    }
}

fn write_event(f: &mut fmt::Formatter<'_>, event: Option<&TraceEvent>) -> fmt::Result {
    match event {
        Some(event) => write!(f, "{event}"),
        None => f.write_str("(the trace had ended)"),
    }
}

/// Compares two runs and returns the first difference, or `None` when they are identical.
///
/// The trace is compared first, because it is ordered in time: its first differing line is the
/// earliest sign of a divergence. End state comes after.
#[must_use]
pub fn first_difference(first: &RunRecord, second: &RunRecord) -> Option<Difference> {
    let (a, b) = (first.trace.events(), second.trace.events());
    if let Some(index) = first_mismatch(a, b) {
        return Some(Difference::Trace {
            index,
            first: a.get(index).cloned(),
            second: b.get(index).cloned(),
        });
    }
    if first.stop != second.stop {
        return Some(Difference::Stop { first: first.stop.clone(), second: second.stop.clone() });
    }
    for ((name, a), (_, b)) in first.regs.named().into_iter().zip(second.regs.named()) {
        if a != b {
            return Some(Difference::Register { name, first: a, second: b });
        }
    }
    if let Some(offset) = first_mismatch(&first.console, &second.console) {
        return Some(Difference::Console { offset });
    }
    first_mismatch(&first.memory, &second.memory).map(|addr| Difference::Memory { addr })
}

/// The first index where two slices differ. A missing element differs from a present one.
fn first_mismatch<T: PartialEq>(a: &[T], b: &[T]) -> Option<usize> {
    match a.iter().zip(b).position(|(x, y)| x != y) {
        Some(index) => Some(index),
        None if a.len() != b.len() => Some(a.len().min(b.len())),
        None => None,
    }
}

/// The 64-bit FNV-1a hash. Written out here because its definition is fixed, so a fingerprint
/// means the same thing on every machine and every compiler version.
struct Fnv1a(u64);

impl Fnv1a {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 ^= u64::from(byte);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trace::ExitKind;

    fn record() -> RunRecord {
        let mut trace = Trace::new();
        trace.push(TraceEvent {
            rip: 0x100b,
            kind: ExitKind::PortOut { port: 0x3f8, size: 1, data: vec![b'a'] },
        });
        trace.push(TraceEvent { rip: 0x100f, kind: ExitKind::Hlt });
        RunRecord {
            stop: Stop::Halted,
            trace,
            regs: Regs { rip: 0x100f, rflags: 0x2, ..Regs::default() },
            console: b"a".to_vec(),
            memory: vec![0; 64],
        }
    }

    #[test]
    fn identical_runs_have_no_difference_and_one_fingerprint() {
        let (a, b) = (record(), record());
        assert_eq!(first_difference(&a, &b), None);
        assert_eq!(a.fingerprint(), b.fingerprint());
    }

    #[test]
    fn the_fnv1a_hash_matches_its_published_test_vectors() {
        let hash_of = |bytes: &[u8]| {
            let mut hash = Fnv1a::new();
            hash.write(bytes);
            hash.0
        };
        assert_eq!(hash_of(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(hash_of(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(hash_of(b"foobar"), 0x8594_4171_f739_67e8);
    }

    #[test]
    fn a_trace_difference_is_reported_before_anything_else() {
        let a = record();
        let mut b = record();
        let mut trace = Trace::new();
        trace.push(TraceEvent {
            rip: 0x100b,
            kind: ExitKind::PortOut { port: 0x3f8, size: 1, data: vec![b'b'] },
        });
        trace.push(TraceEvent { rip: 0x100f, kind: ExitKind::Hlt });
        b.trace = trace;
        b.console = b"b".to_vec();
        b.regs.rax = 7;

        let difference = first_difference(&a, &b).expect("the runs differ");
        assert!(matches!(difference, Difference::Trace { index: 0, .. }), "{difference:?}");
        assert_ne!(a.fingerprint(), b.fingerprint());
    }

    #[test]
    fn a_shorter_trace_differs_where_it_ends() {
        let a = record();
        let mut b = record();
        let mut trace = Trace::new();
        trace.push(a.trace.events()[0].clone());
        b.trace = trace;

        let difference = first_difference(&a, &b).expect("the runs differ");
        assert_eq!(
            difference,
            Difference::Trace { index: 1, first: Some(a.trace.events()[1].clone()), second: None }
        );
    }

    #[test]
    fn end_state_differences_are_found_in_order() {
        let a = record();

        let mut b = record();
        b.stop = Stop::ExitLimit;
        b.regs.rcx = 1;
        assert!(matches!(first_difference(&a, &b), Some(Difference::Stop { .. })));

        let mut b = record();
        b.regs.rcx = 1;
        b.memory[9] = 1;
        assert_eq!(
            first_difference(&a, &b),
            Some(Difference::Register { name: "rcx", first: 0, second: 1 })
        );

        let mut b = record();
        b.console.push(b'!');
        assert_eq!(first_difference(&a, &b), Some(Difference::Console { offset: 1 }));

        let mut b = record();
        b.memory[9] = 1;
        assert_eq!(first_difference(&a, &b), Some(Difference::Memory { addr: 9 }));
        assert_ne!(a.fingerprint(), b.fingerprint());
    }
}
