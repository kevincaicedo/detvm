//! A stand-in CPU that replays a list of exits.
//!
//! It runs no guest code. It hands the run loop the exits it was given, in order, which is
//! enough to test everything the monitor does between two runs of the real CPU, on any
//! machine.

use std::collections::VecDeque;

use crate::exit::{Exit, MsrReply, Regs, StatePart, Vcpu};
use crate::trace::{ExitKind, Trace, TraceEvent};

/// One thing the scripted CPU does when asked to run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// The guest causes this exit.
    Exit(TraceEvent),
    /// The host interrupts the run. Nothing happens in the guest.
    Interrupted,
    /// The guest does this much work before its next exit. This is not an exit. A CPU that
    /// stops at a chosen W can be stopped anywhere inside it.
    Work(u64),
    /// The guest turns its interrupts on or off before its next exit. This is not an exit:
    /// the CPU goes straight on to the next step.
    Interrupts {
        /// Whether interrupts are enabled from here on.
        on: bool,
    },
}

impl Step {
    /// The guest causes `kind` with the instruction pointer at `rip`, having done no work
    /// since its last exit unless a [`Step::Work`] comes before.
    #[must_use]
    pub fn exit(rip: u64, kind: ExitKind) -> Self {
        Self::Exit(TraceEvent { work: 0, rip, kind })
    }
}

/// The script ran out before the run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScriptEnded;

/// A [`Vcpu`] that replays a script.
///
/// Its guest starts with interrupts off, as a real CPU does.
///
/// It comes in two kinds, like real hosts. The plain one runs from exit to exit and ignores
/// a request to stop at a count of work, as a host does that cannot count or cannot step.
/// The one made with [`ScriptedVcpu::stopping`] stops at the exact count, inside a
/// [`Step::Work`] or in the work a replayed trace shows between two of its lines.
#[derive(Debug)]
pub struct ScriptedVcpu {
    steps: VecDeque<Step>,
    /// Whether this CPU stops at a chosen W.
    stops: bool,
    rip: u64,
    /// W at the last exit.
    work: u64,
    /// Work the guest has done since, which the monitor learns of at the next exit and not
    /// before.
    work_since: u64,
    /// Plays the part of the memory a real CPU shares with the monitor.
    shared: Vec<u8>,
    /// The same, for the answer to a register access.
    msr_value: u64,
    msr_fault: u8,
    /// What the monitor answered to each register access, in order: the value, or `None` for
    /// a fault. A write that was accepted is noted as `Some(0)`.
    msr_answers: Vec<Option<u64>>,
    /// Whether the last exit was a register access whose answer has not been noted yet.
    msr_answer_due: bool,
    /// Plays the part of the field a real CPU shares with the monitor for the time-stamp
    /// counter's value.
    tsc_value: u64,
    /// What the monitor answered to each read of the time-stamp counter, in order.
    tsc_answers: Vec<u64>,
    /// Whether the last exit was such a read, and its answer has not been noted yet.
    tsc_answer_due: bool,
    interrupts_on: bool,
    /// An injected interrupt the guest has not taken yet. It takes it when it next runs.
    holding_interrupt: bool,
    injected: Vec<u8>,
    /// Interrupts that were injected while a fault was waiting to be delivered, and so never
    /// reached the guest.
    dropped: Vec<u8>,
    window_requests: Vec<bool>,
}

impl ScriptedVcpu {
    /// A CPU that will go through `steps` in order.
    #[must_use]
    pub fn new(steps: impl IntoIterator<Item = Step>) -> Self {
        Self {
            steps: steps.into_iter().collect(),
            stops: false,
            rip: 0,
            work: 0,
            work_since: 0,
            shared: Vec::new(),
            msr_value: 0,
            msr_fault: 0,
            msr_answers: Vec::new(),
            msr_answer_due: false,
            tsc_value: 0,
            tsc_answers: Vec::new(),
            tsc_answer_due: false,
            interrupts_on: false,
            holding_interrupt: false,
            injected: Vec::new(),
            dropped: Vec::new(),
            window_requests: Vec::new(),
        }
    }

    /// The same CPU, made able to stop at a chosen W: see [`Vcpu::run`].
    #[must_use]
    pub fn stopping(mut self) -> Self {
        self.stops = true;
        self
    }

    /// A CPU that causes the exits of a recorded trace again.
    ///
    /// Injections are left out, because they are the monitor's doing and it does them again.
    /// The answers the devices gave to port reads are not replayed either: the devices
    /// answer again, and a deterministic device gives the same answer. Each exit comes after
    /// the work the trace records for it.
    ///
    /// The lines of a trace that say where the monitor stopped the guest are no exits
    /// either. They are kept as marks of where the guest stood at that W: when the monitor
    /// stops the replayed guest at the same W, it finds the same instruction pointer. A
    /// trace with such lines came from a CPU that stops at a chosen W, and so does this one.
    #[must_use]
    pub fn replay(trace: &Trace) -> Self {
        let exits = trace
            .events()
            .iter()
            .filter(|event| !matches!(event.kind, ExitKind::Injected { .. }))
            .cloned()
            .map(Step::Exit);
        let mut vcpu = Self::new(exits);
        vcpu.stops = trace.events().iter().any(|event| is_mark(&event.kind));
        vcpu
    }

    /// Where the guest really stands: the work the monitor has been told of, and what the
    /// guest has done since.
    fn position(&self) -> u64 {
        self.work + self.work_since
    }

    /// The guest reached `target`, and is stopped there. A mark for that W, when the
    /// script has one next, says where the guest stands.
    fn stop_at(&mut self, target: u64) {
        self.work = target;
        self.work_since = 0;
        // The guest ran to get here, so it took whatever interrupt it was holding.
        self.holding_interrupt = false;
        if let Some(Step::Exit(event)) = self.steps.front()
            && is_mark(&event.kind)
            && event.work == target
        {
            self.rip = event.rip;
            self.steps.pop_front();
        }
    }

    /// Every vector injected so far that the guest took or will take, in order.
    #[must_use]
    pub fn injected(&self) -> &[u8] {
        &self.injected
    }

    /// Every vector that was injected while the CPU had a fault to deliver. KVM drops such an
    /// interrupt without a word, and so does this CPU. A correct monitor leaves this empty.
    #[must_use]
    pub fn dropped(&self) -> &[u8] {
        &self.dropped
    }

    /// Whether the monitor answered the last exit with a fault that the guest has not been
    /// given yet.
    fn fault_waiting(&self) -> bool {
        self.msr_answer_due && self.msr_fault != 0
    }

    /// Every change of the interrupt-window request, in order.
    #[must_use]
    pub fn window_requests(&self) -> &[bool] {
        &self.window_requests
    }

    /// What the monitor answered to each register access so far, in order: the value it gave,
    /// or `None` for a fault. An accepted write is `Some(0)`.
    ///
    /// The answer to the last access is included once the CPU has been asked to run again, or
    /// to show its state.
    #[must_use]
    pub fn msr_answers(&mut self) -> &[Option<u64>] {
        self.note_msr_answer();
        &self.msr_answers
    }

    /// Copies the monitor's answer to the last register access out of the shared fields.
    fn note_msr_answer(&mut self) {
        if self.msr_answer_due {
            self.msr_answer_due = false;
            self.msr_answers.push((self.msr_fault == 0).then_some(self.msr_value));
        }
    }

    /// What the monitor answered to each read of the time-stamp counter, in order.
    ///
    /// The answer to the last read is included once the CPU has been asked to run again, or
    /// to show its state.
    #[must_use]
    pub fn tsc_answers(&mut self) -> &[u64] {
        self.note_tsc_answer();
        &self.tsc_answers
    }

    fn note_tsc_answer(&mut self) {
        if self.tsc_answer_due {
            self.tsc_answer_due = false;
            self.tsc_answers.push(self.tsc_value);
        }
    }
}

/// Whether a line of a trace says where the monitor stopped the guest.
fn is_mark(kind: &ExitKind) -> bool {
    matches!(kind, ExitKind::Stopped | ExitKind::Preempted)
}

impl Vcpu for ScriptedVcpu {
    type Error = ScriptEnded;

    fn run(&mut self, stop_at: Option<u64>) -> Result<(u64, Exit<'_>), ScriptEnded> {
        self.note_msr_answer();
        self.note_tsc_answer();
        let stop_at = stop_at.filter(|_| self.stops);
        // A guest that already stands at the count, or past it, is reported where it is.
        if let Some(target) = stop_at
            && self.position() >= target
        {
            let here = self.position();
            self.stop_at(here);
            return Ok((self.work, Exit::WorkReached));
        }
        let event = loop {
            let step = self.steps.pop_front().ok_or(ScriptEnded)?;
            // How far the guest gets in this step before anything else happens.
            let ahead = match &step {
                Step::Work(amount) => self.position() + amount,
                Step::Exit(event) => self.position().max(event.work),
                Step::Interrupted | Step::Interrupts { .. } => self.position(),
            };
            // The count lies inside this step: the guest is stopped there, and what is left
            // of the step waits for the next run.
            if let Some(target) = stop_at
                && ahead >= target
                && self.position() < target
            {
                match step {
                    Step::Work(_) if ahead > target => {
                        self.steps.push_front(Step::Work(ahead - target));
                    }
                    Step::Work(_) => {}
                    other => self.steps.push_front(other),
                }
                self.stop_at(target);
                return Ok((self.work, Exit::WorkReached));
            }
            match step {
                // The guest may have worked since its last exit. The monitor is not told
                // how much: that would be the host's timing.
                Step::Interrupted => return Ok((self.work, Exit::Interrupted)),
                Step::Interrupts { on } => self.interrupts_on = on,
                Step::Work(amount) => self.work_since += amount,
                // A mark the monitor did not stop at. The guest goes on past it.
                Step::Exit(event) if is_mark(&event.kind) => {
                    self.work_since = self.work_since.max(event.work.saturating_sub(self.work));
                }
                Step::Exit(event) => break event,
            }
        };
        // The guest ran, so it took whatever interrupt it was holding.
        self.holding_interrupt = false;
        self.rip = event.rip;
        // A replayed trace says where W stood at each exit. A script written by hand says
        // how much was added.
        self.work = (self.work + self.work_since).max(event.work);
        self.work_since = 0;
        let exit = match event.kind {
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
            ExitKind::MsrRead { index, .. } => {
                (self.msr_value, self.msr_fault, self.msr_answer_due) = (0, 0, true);
                let reply = MsrReply::new(&mut self.msr_value, &mut self.msr_fault);
                Exit::MsrRead { index, reply }
            }
            ExitKind::MsrWrite { index, value, .. } => {
                (self.msr_value, self.msr_fault, self.msr_answer_due) = (0, 0, true);
                let reply = MsrReply::new(&mut self.msr_value, &mut self.msr_fault);
                Exit::MsrWrite { index, value, reply }
            }
            ExitKind::Tsc { rdtscp, .. } => {
                (self.tsc_value, self.tsc_answer_due) = (0, true);
                Exit::Tsc { rdtscp, value: &mut self.tsc_value }
            }
            ExitKind::Hlt => Exit::Hlt,
            ExitKind::InterruptWindow => Exit::InterruptWindow,
            ExitKind::Shutdown => Exit::Shutdown,
            ExitKind::FailEntry { hardware_reason } => Exit::FailEntry { hardware_reason },
            ExitKind::InternalError { suberror } => Exit::InternalError { suberror },
            ExitKind::Unhandled { reason } => Exit::Unhandled { reason },
            // Not exits, so they cannot be scripted as one. A script that tries is wrong.
            // (The two kinds of stop are marks, and were dealt with above.)
            ExitKind::Injected { .. }
            | ExitKind::Stopped
            | ExitKind::Preempted
            | ExitKind::PowerCut => {
                return Err(ScriptEnded);
            }
        };
        Ok((self.work, exit))
    }

    fn work(&self) -> u64 {
        self.work
    }

    fn stops_at_work(&self) -> bool {
        self.stops
    }

    fn regs(&self) -> Result<Regs, ScriptEnded> {
        Ok(Regs { rip: self.rip, ..Regs::default() })
    }

    fn state(&self) -> Result<Vec<StatePart>, ScriptEnded> {
        Ok(vec![self.regs()?.to_part()])
    }

    fn ready_for_interrupt(&self) -> bool {
        self.interrupts_on && !self.holding_interrupt && !self.fault_waiting()
    }

    fn interrupts_enabled(&self) -> bool {
        self.interrupts_on
    }

    fn inject_interrupt(&mut self, vector: u8) -> Result<(), ScriptEnded> {
        if self.fault_waiting() {
            // The next run delivers the fault, and the interrupt is gone.
            self.dropped.push(vector);
        } else {
            self.holding_interrupt = true;
            self.injected.push(vector);
        }
        Ok(())
    }

    fn request_interrupt_window(&mut self, wanted: bool) {
        if self.window_requests.last().copied().unwrap_or(false) != wanted {
            self.window_requests.push(wanted);
        }
    }
}
