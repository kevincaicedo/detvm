//! A stand-in CPU that replays a list of exits.
//!
//! It runs no guest code. It hands the run loop the exits it was given, in order, which is
//! enough to test everything the monitor does between two runs of the real CPU, on any
//! machine.

use std::collections::VecDeque;

use crate::exit::{Exit, Regs, Vcpu};
use crate::trace::{ExitKind, Trace, TraceEvent};

/// One thing the scripted CPU does when asked to run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// The guest causes this exit.
    Exit(TraceEvent),
    /// The host interrupts the run. Nothing happens in the guest.
    Interrupted,
    /// The guest turns its interrupts on or off before its next exit. This is not an exit:
    /// the CPU goes straight on to the next step.
    Interrupts {
        /// Whether interrupts are enabled from here on.
        on: bool,
    },
}

impl Step {
    /// The guest causes `kind` with the instruction pointer at `rip`.
    #[must_use]
    pub fn exit(rip: u64, kind: ExitKind) -> Self {
        Self::Exit(TraceEvent { rip, kind })
    }
}

/// The script ran out before the run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScriptEnded;

/// A [`Vcpu`] that replays a script.
///
/// Its guest starts with interrupts off, as a real CPU does.
#[derive(Debug)]
pub struct ScriptedVcpu {
    steps: VecDeque<Step>,
    rip: u64,
    /// Plays the part of the memory a real CPU shares with the monitor.
    shared: Vec<u8>,
    interrupts_on: bool,
    /// An injected interrupt the guest has not taken yet. It takes it when it next runs.
    holding_interrupt: bool,
    injected: Vec<u8>,
    window_requests: Vec<bool>,
}

impl ScriptedVcpu {
    /// A CPU that will go through `steps` in order.
    #[must_use]
    pub fn new(steps: impl IntoIterator<Item = Step>) -> Self {
        Self {
            steps: steps.into_iter().collect(),
            rip: 0,
            shared: Vec::new(),
            interrupts_on: false,
            holding_interrupt: false,
            injected: Vec::new(),
            window_requests: Vec::new(),
        }
    }

    /// A CPU that causes the exits of a recorded trace again.
    ///
    /// Injections are left out, because they are the monitor's doing and it does them again.
    /// The answers the devices gave to port reads are not replayed either: the devices
    /// answer again, and a deterministic device gives the same answer.
    #[must_use]
    pub fn replay(trace: &Trace) -> Self {
        let exits = trace
            .events()
            .iter()
            .filter(|event| !matches!(event.kind, ExitKind::Injected { .. }))
            .cloned()
            .map(Step::Exit);
        Self::new(exits)
    }

    /// Every vector injected so far, in order.
    #[must_use]
    pub fn injected(&self) -> &[u8] {
        &self.injected
    }

    /// Every change of the interrupt-window request, in order.
    #[must_use]
    pub fn window_requests(&self) -> &[bool] {
        &self.window_requests
    }
}

impl Vcpu for ScriptedVcpu {
    type Error = ScriptEnded;

    fn run(&mut self) -> Result<Exit<'_>, ScriptEnded> {
        let event = loop {
            match self.steps.pop_front().ok_or(ScriptEnded)? {
                Step::Interrupted => return Ok(Exit::Interrupted),
                Step::Interrupts { on } => self.interrupts_on = on,
                Step::Exit(event) => break event,
            }
        };
        // The guest ran, so it took whatever interrupt it was holding.
        self.holding_interrupt = false;
        self.rip = event.rip;
        Ok(match event.kind {
            ExitKind::PortOut { port, size, data } => {
                self.shared = data;
                Exit::PortOut { port, size, data: &self.shared }
            }
            ExitKind::PortIn { port, size, data } => {
                self.shared = vec![0; data.len()];
                Exit::PortIn { port, size, data: &mut self.shared }
            }
            ExitKind::MmioWrite { addr, data } => {
                self.shared = data;
                Exit::MmioWrite { addr, data: &self.shared }
            }
            ExitKind::MmioRead { addr, len } => {
                self.shared = vec![0; len];
                Exit::MmioRead { addr, data: &mut self.shared }
            }
            ExitKind::Hlt => Exit::Hlt,
            ExitKind::InterruptWindow => Exit::InterruptWindow,
            ExitKind::Shutdown => Exit::Shutdown,
            ExitKind::FailEntry { hardware_reason } => Exit::FailEntry { hardware_reason },
            ExitKind::InternalError { suberror } => Exit::InternalError { suberror },
            ExitKind::Unhandled { reason } => Exit::Unhandled { reason },
            // Not an exit, so it cannot be scripted as one. A script that tries is wrong.
            ExitKind::Injected { .. } => return Err(ScriptEnded),
        })
    }

    fn regs(&self) -> Result<Regs, ScriptEnded> {
        Ok(Regs { rip: self.rip, ..Regs::default() })
    }

    fn ready_for_interrupt(&self) -> bool {
        self.interrupts_on && !self.holding_interrupt
    }

    fn interrupts_enabled(&self) -> bool {
        self.interrupts_on
    }

    fn inject_interrupt(&mut self, vector: u8) -> Result<(), ScriptEnded> {
        self.holding_interrupt = true;
        self.injected.push(vector);
        Ok(())
    }

    fn request_interrupt_window(&mut self, wanted: bool) {
        if self.window_requests.last().copied().unwrap_or(false) != wanted {
            self.window_requests.push(wanted);
        }
    }
}
