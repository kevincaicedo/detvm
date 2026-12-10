//! The exit trace: one line for every time the guest handed control to the monitor.
//!
//! Two runs of a deterministic machine give the same trace. When they do not, the first line
//! that differs is where determinism broke.

use std::collections::BTreeMap;
use std::fmt;

/// What happened at one exit. This is [`Exit`](crate::Exit) with the data copied out, so it
/// can be kept after the CPU runs again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExitKind {
    /// The guest wrote `data` to an I/O port.
    PortOut {
        /// The port number.
        port: u16,
        /// Bytes per item.
        size: u8,
        /// What the guest wrote.
        data: Vec<u8>,
    },
    /// The guest read from an I/O port, and the devices answered with `data`.
    PortIn {
        /// The port number.
        port: u16,
        /// Bytes per item.
        size: u8,
        /// What the devices answered.
        data: Vec<u8>,
    },
    /// The guest wrote `data` to an address with no memory behind it.
    MmioWrite {
        /// The guest physical address.
        addr: u64,
        /// What the guest wrote.
        data: Vec<u8>,
    },
    /// The guest read `len` bytes from an address with no memory behind it.
    ///
    /// The answer is not kept. No board has a device at such an address yet, so a board that
    /// answers gives the same bytes every time.
    MmioRead {
        /// The guest physical address.
        addr: u64,
        /// How many bytes the guest asked for.
        len: usize,
    },
    /// The guest read a model-specific register that the monitor answers. `None` means the
    /// monitor answered with a fault.
    MsrRead {
        /// The register's number.
        index: u32,
        /// What the monitor answered.
        value: Option<u64>,
    },
    /// The guest wrote `value` to a model-specific register that the monitor handles.
    MsrWrite {
        /// The register's number.
        index: u32,
        /// What the guest wrote.
        value: u64,
        /// Whether the write was accepted. A refused write faults.
        accepted: bool,
    },
    /// The guest read its time-stamp counter, and the monitor answered.
    Tsc {
        /// Whether the instruction was `rdtscp`.
        rdtscp: bool,
        /// What the guest read.
        value: u64,
    },
    /// The guest executed `hlt`.
    Hlt,
    /// The guest became able to take an interrupt, and the monitor had asked to be told.
    InterruptWindow,
    /// Not an exit: the monitor handed the guest an interrupt. It is in the trace because
    /// where interrupts land is the first thing that differs between two runs.
    Injected {
        /// The interrupt vector.
        vector: u8,
    },
    /// Not an exit: the monitor stopped the guest at a W of its choosing, the one at which
    /// a timed event came due or a budget of work ran out. The guest did nothing to cause
    /// it and cannot tell that it happened. It is in the trace because the instruction
    /// pointer of the line is where the guest stood at that W, and two runs that count the
    /// same work must stand at the same instruction.
    Stopped,
    /// Not an exit: the monitor stopped the guest at a W that the run's seed chose, and let
    /// the time up to the guest's next timer deadline pass at once. See
    /// [`Preemption`](crate::Preemption).
    Preempted,
    /// Not an exit: the machine lost its power here, by a fault that was planted for this
    /// moment. The line says where the guest stood. What follows in the trace is the
    /// machine's next boot, with W counted from the beginning again.
    PowerCut,
    /// The guest faulted three times in a row.
    Shutdown,
    /// The CPU refused to enter guest mode.
    FailEntry {
        /// The hardware's reason code.
        hardware_reason: u64,
    },
    /// The host could not go on.
    InternalError {
        /// The host's code for what went wrong.
        suberror: u32,
    },
    /// An exit this monitor does not handle yet.
    Unhandled {
        /// The host's number for the exit.
        reason: u32,
    },
}

impl ExitKind {
    /// The kind's name, as the first word of its line in a trace.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::PortOut { .. } => "out",
            Self::PortIn { .. } => "in",
            Self::MmioWrite { .. } => "mmio-write",
            Self::MmioRead { .. } => "mmio-read",
            Self::MsrRead { .. } => "rdmsr",
            Self::MsrWrite { .. } => "wrmsr",
            Self::Tsc { rdtscp: false, .. } => "rdtsc",
            Self::Tsc { rdtscp: true, .. } => "rdtscp",
            Self::Hlt => "hlt",
            Self::InterruptWindow => "interrupt-window",
            Self::Injected { .. } => "inject",
            Self::Stopped => "stop",
            Self::Preempted => "preempt",
            Self::PowerCut => "power-cut",
            Self::Shutdown => "shutdown",
            Self::FailEntry { .. } => "fail-entry",
            Self::InternalError { .. } => "internal-error",
            Self::Unhandled { .. } => "unhandled",
        }
    }
}

impl ExitKind {
    /// Whether this is something the monitor did, and no exit of the guest's: an injected
    /// interrupt, a stop at a chosen W, or a power cut. Such events are in the trace, and
    /// do not count as exits.
    #[must_use]
    pub fn is_the_monitors(&self) -> bool {
        matches!(self, Self::Injected { .. } | Self::Stopped | Self::Preempted | Self::PowerCut)
    }
}

/// One exit: how far the guest had got, where it was, and what it did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceEvent {
    /// W at the exit: the work the guest had done since the machine was created. The
    /// instruction that caused the exit is not in it, because the host finishes that one.
    /// Zero on a CPU that does not count.
    ///
    /// It is the first column of a trace. Two runs that do the same things after different
    /// amounts of work are not the same run, and this is where it shows.
    pub work: u64,
    /// The instruction pointer the CPU reported at the exit.
    ///
    /// For port I/O this is still the address of the `in` or `out` instruction: the host
    /// finishes that instruction when the CPU runs again. For `hlt` it is the address after
    /// the instruction.
    pub rip: u64,
    /// What happened.
    pub kind: ExitKind,
}

/// Every exit of one run, in order.
///
/// Exits caused by the host (a signal) are left out on purpose: when they happen depends on
/// the host, and the trace must depend on the guest alone.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Trace {
    events: Vec<TraceEvent>,
    off: bool,
    /// How many events of each kind there were, by [`ExitKind::name`]. Kept even when the
    /// trace is off: counting costs nothing, and the counts say what a run was made of.
    counts: BTreeMap<&'static str, u64>,
}

impl Trace {
    /// An empty trace that records.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A trace that records nothing. The run loop then also skips reading the instruction
    /// pointer at every exit, which costs a system call each time.
    #[must_use]
    pub fn off() -> Self {
        Self { events: Vec::new(), off: true, counts: BTreeMap::new() }
    }

    /// Whether events are being kept.
    #[must_use]
    pub fn is_recording(&self) -> bool {
        !self.off
    }

    /// Adds one event at the end, unless the trace is off. It is counted either way.
    pub fn push(&mut self, event: TraceEvent) {
        self.count(&event.kind);
        if !self.off {
            self.events.push(event);
        }
    }

    /// Counts an event without keeping it. For a trace that is off, where building the whole
    /// event would cost a read of the CPU's registers.
    pub fn count(&mut self, kind: &ExitKind) {
        *self.counts.entry(kind.name()).or_default() += 1;
    }

    /// How many events of each kind the run had, by name, in alphabetical order. Injected
    /// interrupts are in here as `inject`, although they are not exits.
    #[must_use]
    pub fn counts(&self) -> &BTreeMap<&'static str, u64> {
        &self.counts
    }

    /// The exits, in order.
    #[must_use]
    pub fn events(&self) -> &[TraceEvent] {
        &self.events
    }

    /// How many exits were recorded.
    #[must_use]
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// Whether no exit was recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Where the trace stands now, to come back to with [`Trace::rewind`].
    #[must_use]
    pub fn mark(&self) -> TraceMark {
        TraceMark { len: self.events.len(), counts: self.counts.clone() }
    }

    /// Forgets everything recorded and counted since `mark` was taken: what a run does to
    /// its trace when the machine is put back to a snapshot.
    pub fn rewind(&mut self, mark: &TraceMark) {
        self.events.truncate(mark.len);
        self.counts.clone_from(&mark.counts);
    }
}

/// A place in a [`Trace`]: see [`Trace::mark`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceMark {
    len: usize,
    counts: BTreeMap<&'static str, u64>,
}

impl TraceMark {
    /// How many exits the trace held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether the trace held no exit.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

struct Hex<'a>(&'a [u8]);

impl fmt::Display for Hex<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Display for ExitKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PortOut { port, size, data } => {
                write!(f, "out port={port:#x} size={size} data={}", Hex(data))
            }
            Self::PortIn { port, size, data } => {
                write!(f, "in port={port:#x} size={size} data={}", Hex(data))
            }
            Self::MmioWrite { addr, data } => {
                write!(f, "mmio-write addr={addr:#x} data={}", Hex(data))
            }
            Self::MmioRead { addr, len } => write!(f, "mmio-read addr={addr:#x} len={len}"),
            Self::MsrRead { index, value: Some(value) } => {
                write!(f, "rdmsr index={index:#x} value={value:#x}")
            }
            Self::MsrRead { index, value: None } => write!(f, "rdmsr index={index:#x} fault"),
            Self::MsrWrite { index, value, accepted: true } => {
                write!(f, "wrmsr index={index:#x} value={value:#x} ignored")
            }
            Self::MsrWrite { index, value, accepted: false } => {
                write!(f, "wrmsr index={index:#x} value={value:#x} fault")
            }
            Self::Tsc { value, .. } => write!(f, "{} value={value}", self.name()),
            Self::Hlt => f.write_str("hlt"),
            Self::InterruptWindow => f.write_str("interrupt-window"),
            Self::Injected { vector } => write!(f, "inject vector={vector:#x}"),
            Self::Stopped => f.write_str("stop"),
            Self::Preempted => f.write_str("preempt"),
            Self::PowerCut => f.write_str("power-cut"),
            Self::Shutdown => f.write_str("shutdown"),
            Self::FailEntry { hardware_reason } => {
                write!(f, "fail-entry reason={hardware_reason:#x}")
            }
            Self::InternalError { suberror } => write!(f, "internal-error suberror={suberror}"),
            Self::Unhandled { reason } => write!(f, "unhandled reason={reason}"),
        }
    }
}

impl fmt::Display for TraceEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "w={} rip={:#x} {}", self.work, self.rip, self.kind)
    }
}

impl fmt::Display for Trace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, event) in self.events.iter().enumerate() {
            writeln!(f, "{index:>6} {event}")?;
        }
        Ok(())
    }
}
