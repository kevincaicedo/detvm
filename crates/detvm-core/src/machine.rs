//! The run loop: deliver what is due, let the guest run, handle its exit, repeat.

use std::fmt;

use crate::clock::{Clock, TSC_HZ};
use crate::devices::Board;
use crate::exit::{Exit, Vcpu};
use crate::preempt::Preemption;
use crate::trace::{ExitKind, Trace, TraceEvent};

/// Why a run ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stop {
    /// The guest executed `hlt` and nothing can wake it: its interrupts are off, or no device
    /// will ever raise one. This is how a guest ends a run on purpose.
    Halted,
    /// The guest asked for a reset, as a kernel does to reboot or after a panic.
    Reset,
    /// The guest ended the run itself and gave an exit code, through the board's channel
    /// to the monitor. This is how a test inside the guest says how it went.
    Exited {
        /// The code. Zero means success, as for a process.
        code: u8,
    },
    /// The guest faulted three times in a row.
    Shutdown,
    /// The machine lost its power: a fault that was planted for this moment of the guest's
    /// time (milestone M9). The guest did nothing to cause it, and stands where it stood.
    /// A caller that models the power coming back makes the machine a cold one again,
    /// with what its disks kept, and runs on: see `detvm-snap`.
    PowerCut,
    /// The guest touched an address that no memory backs, and the board had no answer.
    UnmappedMmio {
        /// The guest physical address.
        addr: u64,
        /// Whether the guest was writing.
        write: bool,
    },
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
    /// The guest used up the exit budget it was given. The run can be continued by calling
    /// [`run`] again.
    ExitLimit,
    /// The guest did all the work it was given. On a CPU that stops at a chosen W the guest
    /// stands at exactly that W, whether it ever exits or not. The run can be continued
    /// with a larger budget.
    WorkLimit,
}

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Halted => f.write_str("halted"),
            Self::Reset => f.write_str("reset requested by the guest"),
            Self::Exited { code } => write!(f, "the guest ended the run with exit code {code}"),
            Self::Shutdown => f.write_str("shutdown (triple fault)"),
            Self::PowerCut => f.write_str("the machine lost its power"),
            Self::UnmappedMmio { addr, write: true } => {
                write!(f, "write to unmapped address {addr:#x}")
            }
            Self::UnmappedMmio { addr, write: false } => {
                write!(f, "read from unmapped address {addr:#x}")
            }
            Self::FailEntry { hardware_reason } => {
                write!(f, "the CPU refused to enter guest mode (reason {hardware_reason:#x})")
            }
            Self::InternalError { suberror } => {
                write!(f, "host internal error (suberror {suberror})")
            }
            Self::Unhandled { reason } => write!(f, "unhandled exit (reason {reason})"),
            Self::ExitLimit => f.write_str("exit limit reached"),
            Self::WorkLimit => f.write_str("work limit reached"),
        }
    }
}

/// What the loop does once an exit has been handled and recorded.
enum Next {
    /// Run the guest again.
    Resume,
    /// The guest halted. Wait for something that can wake it.
    Idle,
    /// The run is over.
    Stop(Stop),
}

/// What a run may use up, and what is done to its guest on the way.
#[derive(Debug)]
pub struct Limits<'a> {
    /// The most exits the guest may cause in this call. The run then ends with
    /// [`Stop::ExitLimit`].
    pub max_exits: u64,
    /// The W at which the run ends with [`Stop::WorkLimit`], counted like the CPU counts
    /// it: since the machine was created. A CPU that stops at a chosen W ends the run at
    /// exactly this count. Any other ends it at the first exit at or after the count, and
    /// not at all when the guest never exits.
    pub max_work: Option<u64>,
    /// Seeded preemption, when the run has it. Only a CPU that stops at a chosen W reaches
    /// its points.
    pub preemption: Option<&'a mut Preemption>,
}

impl Limits<'_> {
    /// At most `max_exits` exits, any amount of work, and no preemption.
    #[must_use]
    pub fn exits(max_exits: u64) -> Self {
        Self { max_exits, max_work: None, preemption: None }
    }
}

/// Runs the guest until it stops, or until it has caused `max_exits` exits.
///
/// Each trip round the loop has five steps:
///
/// 1. **Deliver.** The board catches up with the clock. If its interrupt controller wants the
///    CPU and the guest can take an interrupt, the interrupt is injected. If the guest cannot,
///    the CPU is asked to exit as soon as it can.
/// 2. **Aim.** The loop works out the W at which the next thing is due that the guest does
///    not cause itself: the board's next timed event, by the clock's own arithmetic read
///    backwards, a point of seeded preemption, the end of a budget of work. The CPU is told
///    to stop there. The answer holds until the next exit, which moves the clock, so it is
///    worked out again on every trip.
/// 3. **Run.** The guest executes until its next exit, or until its work reaches that W.
/// 4. **Count.** The CPU says how much work the guest has done, and the clock is told of
///    that, and of the exit if there was one. Then the board catches up again. With a
///    virtual clock this is the only way time moves while the guest is busy, so the time at
///    every exit and every stop follows from the guest's own past.
/// 5. **Handle.** Port accesses go to the board, and so do accesses to addresses that no
///    memory backs and to model-specific registers the host leaves to us. A read of the
///    time-stamp counter is answered from the clock. A halt jumps to the next thing that can
///    wake the guest, and ends the run when nothing can. A stop at a chosen W needs no
///    handling: the next trip delivers what came due.
///
/// Every exit, every injection and every stop is added to `trace`.
///
/// The loop reads no clock but `clock`, and decides nothing by anything else. A host signal
/// that interrupts the CPU is not counted and changes nothing: the clock is not told, and
/// how far the guest had got at that moment reaches nothing the guest can see.
///
/// **A CPU that cannot stop at a chosen W** skips step 2: see [`Vcpu::stops_at_work`]. The
/// guest then runs from exit to exit, whatever came due in between is delivered at the
/// later exit, and a guest that spins without ever exiting is never interrupted. That is
/// still deterministic. It is what every host did before milestone M5, and what a host
/// without hardware counters still does.
///
/// The budget counts exits, which the guest's own instructions decide. Returning
/// [`Stop::ExitLimit`] loses nothing: call `run` again to go on. [`run_limited`] can also
/// end a run by the guest's work, which stops a guest that never exits.
///
/// # Errors
///
/// Fails only when the host side fails. Whatever the guest does wrong ends the run with a
/// [`Stop`] instead.
pub fn run<V: Vcpu, B: Board, C: Clock>(
    vcpu: &mut V,
    board: &mut B,
    clock: &mut C,
    trace: &mut Trace,
    max_exits: u64,
) -> Result<Stop, V::Error> {
    run_counted(vcpu, board, clock, trace, max_exits).map(|(stop, _)| stop)
}

/// [`run`], which also returns how many exits the guest caused. The count is `max_exits`
/// exactly when the run ends with [`Stop::ExitLimit`].
///
/// # Errors
///
/// As for [`run`].
pub fn run_counted<V: Vcpu, B: Board, C: Clock>(
    vcpu: &mut V,
    board: &mut B,
    clock: &mut C,
    trace: &mut Trace,
    max_exits: u64,
) -> Result<(Stop, u64), V::Error> {
    run_limited(vcpu, board, clock, trace, Limits::exits(max_exits))
}

/// [`run_counted`] with every limit a run can have: see [`Limits`].
///
/// # Errors
///
/// As for [`run`].
pub fn run_limited<V: Vcpu, B: Board, C: Clock>(
    vcpu: &mut V,
    board: &mut B,
    clock: &mut C,
    trace: &mut Trace,
    mut limits: Limits<'_>,
) -> Result<(Stop, u64), V::Error> {
    let mut exits = 0u64;
    loop {
        if exits == limits.max_exits {
            return Ok((Stop::ExitLimit, exits));
        }
        if limits.max_work.is_some_and(|max_work| vcpu.work() >= max_work) {
            return Ok((Stop::WorkLimit, exits));
        }

        catch_up(board, clock);
        // A machine without power runs nothing. The line in the trace says where the
        // guest stood, and is no exit of its own.
        if board.power_lost() {
            record(vcpu, trace, ExitKind::PowerCut)?;
            return Ok((Stop::PowerCut, exits));
        }
        deliver_interrupt(vcpu, board, trace)?;

        let stop_at = where_to_stop(vcpu, board, clock, &limits);
        let (work, exit) = vcpu.run(stop_at)?;
        // The time at which this exit is handled. A host interruption is no exit of the
        // guest's, and neither is a stop the monitor asked for: the first moves nothing,
        // the second moves the clock by the guest's work alone.
        let now_ns = match exit {
            Exit::Interrupted | Exit::WorkReached => clock.now_ns(),
            _ => {
                clock.exit_taken(work);
                catch_up(board, clock);
                clock.now_ns()
            }
        };
        let (kind, next) = match exit {
            // The host interrupted us. The guest saw nothing, so neither does the trace.
            Exit::Interrupted => continue,
            // The guest stands at the W the loop aimed for. The clock learns of the work,
            // and the next trip round the loop finds what is due there: a timer's
            // interrupt, the end of the budget.
            Exit::WorkReached => {
                clock.work_reached(work);
                let preempted =
                    limits.preemption.as_deref_mut().is_some_and(|points| points.reached_at(work));
                record(
                    vcpu,
                    trace,
                    if preempted { ExitKind::Preempted } else { ExitKind::Stopped },
                )?;
                // A point of seeded preemption: the time up to the guest's next timer
                // deadline passes at once, as it does when the guest halts. With no
                // deadline to jump to, the point passes and nothing happens.
                if preempted && let Some(deadline) = board.next_deadline_ns() {
                    clock.wait_until(deadline);
                }
                continue;
            }
            Exit::InterruptWindow => (ExitKind::InterruptWindow, Next::Resume),
            Exit::PortOut { port, size, data } => {
                for item in data.chunks(item_len(size)) {
                    board.port_out(port, item);
                }
                (ExitKind::PortOut { port, size, data: data.to_vec() }, Next::Resume)
            }
            Exit::PortIn { port, size, data } => {
                for item in data.chunks_mut(item_len(size)) {
                    board.port_in(port, item);
                }
                (ExitKind::PortIn { port, size, data: data.to_vec() }, Next::Resume)
            }
            Exit::MmioWrite { addr, data } => {
                let next = if board.memory_write(addr, data) {
                    Next::Resume
                } else {
                    Next::Stop(Stop::UnmappedMmio { addr, write: true })
                };
                (ExitKind::MmioWrite { addr, data: data.to_vec() }, next)
            }
            Exit::MmioRead { addr, data } => {
                let next = if board.memory_read(addr, data) {
                    Next::Resume
                } else {
                    Next::Stop(Stop::UnmappedMmio { addr, write: false })
                };
                (ExitKind::MmioRead { addr, len: data.len() }, next)
            }
            Exit::Tsc { rdtscp, value } => {
                *value = tsc(now_ns);
                (ExitKind::Tsc { rdtscp, value: *value }, Next::Resume)
            }
            Exit::MsrRead { index, mut reply } => {
                let value = board.msr_read(index, tsc(now_ns));
                match value {
                    Some(value) => reply.value(value),
                    None => reply.fault(),
                }
                (ExitKind::MsrRead { index, value }, Next::Resume)
            }
            Exit::MsrWrite { index, value, mut reply } => {
                let accepted = board.msr_write(index, value);
                if accepted {
                    reply.accept();
                } else {
                    reply.fault();
                }
                (ExitKind::MsrWrite { index, value, accepted }, Next::Resume)
            }
            Exit::Hlt => (ExitKind::Hlt, Next::Idle),
            Exit::Shutdown => (ExitKind::Shutdown, Next::Stop(Stop::Shutdown)),
            Exit::FailEntry { hardware_reason } => (
                ExitKind::FailEntry { hardware_reason },
                Next::Stop(Stop::FailEntry { hardware_reason }),
            ),
            Exit::InternalError { suberror } => {
                (ExitKind::InternalError { suberror }, Next::Stop(Stop::InternalError { suberror }))
            }
            Exit::Unhandled { reason } => {
                (ExitKind::Unhandled { reason }, Next::Stop(Stop::Unhandled { reason }))
            }
        };
        exits += 1;
        record(vcpu, trace, kind)?;

        match next {
            Next::Stop(stop) => return Ok((stop, exits)),
            Next::Resume => {}
            Next::Idle => {
                if !wait_for_wake_up(vcpu, board, clock) {
                    return Ok((Stop::Halted, exits));
                }
            }
        }
        if let Some(code) = board.exit_code() {
            return Ok((Stop::Exited { code }, exits));
        }
        if board.reset_requested() {
            return Ok((Stop::Reset, exits));
        }
    }
}

/// The board catches up with the clock: what came due happens. A fault among it may be
/// one of the clock's own, a jump or another rate. The clock then does as ordered, and
/// the board catches up again, with whatever the jump brought due.
fn catch_up<B: Board, C: Clock>(board: &mut B, clock: &mut C) {
    loop {
        board.advance(clock.now_ns());
        let Some(order) = board.clock_order() else { return };
        clock.obey(order);
    }
}

/// Step 2 of the loop: the W at which the CPU should stop if the guest does not exit first.
/// It is the earliest of three: the W at which the board's next timed event is due, the
/// next point of seeded preemption, and the end of the budget of work. `None` when there is
/// nothing to stop for, or when this CPU cannot stop at a chosen W.
///
/// Whatever it answers is greater than the W the guest stands at, so a run always gets
/// somewhere.
fn where_to_stop<V: Vcpu, B: Board, C: Clock>(
    vcpu: &V,
    board: &B,
    clock: &mut C,
    limits: &Limits<'_>,
) -> Option<u64> {
    if !vcpu.stops_at_work() {
        return None;
    }
    let now_ns = clock.now_ns();
    // An event whose time has come was handled when the board caught up, a moment ago. A
    // board that still names such a time is not waited for: its event goes out at the next
    // exit, as on a CPU that cannot stop.
    let timed = board
        .next_deadline_ns()
        .filter(|deadline| *deadline > now_ns)
        .and_then(|deadline| clock.work_at(deadline));
    let preempted = limits.preemption.as_ref().map(|points| points.next_at());
    [timed, preempted, limits.max_work].into_iter().flatten().filter(|at| *at > vcpu.work()).min()
}

/// Step 1 of the loop: hand the guest the interrupt its controller is holding, or arrange to
/// be told when it can take one.
fn deliver_interrupt<V: Vcpu, B: Board>(
    vcpu: &mut V,
    board: &mut B,
    trace: &mut Trace,
) -> Result<(), V::Error> {
    if board.interrupt_pending()
        && vcpu.ready_for_interrupt()
        && let Some(vector) = board.acknowledge_interrupt()
    {
        vcpu.inject_interrupt(vector)?;
        record(vcpu, trace, ExitKind::Injected { vector })?;
    }
    // Whatever is still pending could not be delivered now: the guest has interrupts off, or
    // it has just been given one. Ask to be told the moment that changes.
    vcpu.request_interrupt_window(board.interrupt_pending());
    Ok(())
}

/// The guest halted. Waits until the board has an interrupt for it.
///
/// Returns `false` when nothing can ever wake the guest. The CPU is not run again before an
/// interrupt is ready: running a halted CPU with nothing to deliver would make it carry on
/// past the `hlt` at a moment chosen by the host.
fn wait_for_wake_up<V: Vcpu, B: Board, C: Clock>(vcpu: &V, board: &mut B, clock: &mut C) -> bool {
    if !vcpu.interrupts_enabled() {
        return false;
    }
    loop {
        catch_up(board, clock);
        // A power cut wakes nobody, and it is the run loop's to see: back to its top.
        if board.interrupt_pending() || board.power_lost() {
            return true;
        }
        match board.next_deadline_ns() {
            Some(deadline) => clock.wait_until(deadline),
            None => return false,
        }
    }
}

/// What the guest's time-stamp counter shows at virtual time `now_ns`.
///
/// The counter runs at [`TSC_HZ`], which is one tick per nanosecond, so the two numbers are
/// the same. The function is where that is said, and the check below is where it is enforced.
fn tsc(now_ns: u64) -> u64 {
    const { assert!(TSC_HZ == 1_000_000_000) };
    now_ns
}

fn record<V: Vcpu>(vcpu: &V, trace: &mut Trace, kind: ExitKind) -> Result<(), V::Error> {
    if trace.is_recording() {
        let rip = vcpu.regs()?.rip;
        trace.push(TraceEvent { work: vcpu.work(), rip, kind });
    } else {
        trace.count(&kind);
    }
    Ok(())
}

/// Bytes per item of a port access. A width of zero would never end the loop over the items,
/// so it is read as one.
fn item_len(size: u8) -> usize {
    usize::from(size.max(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::{ManualClock, NS_PER_EXIT, VirtualClock};
    use crate::devices::{COM1, FirstBoard, PortIo};
    use crate::msr;
    use crate::scripted::{ScriptEnded, ScriptedVcpu, Step};
    use crate::seed::Seed;
    use crate::work::Pace;

    fn out(rip: u64, port: u16, data: &[u8]) -> Step {
        Step::exit(rip, ExitKind::PortOut { port, size: 1, data: data.to_vec() })
    }

    fn hlt(rip: u64) -> Step {
        Step::exit(rip, ExitKind::Hlt)
    }

    fn run_script(
        steps: Vec<Step>,
        max_exits: u64,
    ) -> (Result<Stop, ScriptEnded>, FirstBoard, Trace) {
        let mut vcpu = ScriptedVcpu::new(steps);
        let mut board = FirstBoard::new();
        let mut trace = Trace::new();
        let stop = run(&mut vcpu, &mut board, &mut ManualClock::new(), &mut trace, max_exits);
        (stop, board, trace)
    }

    #[test]
    fn port_writes_reach_the_console_and_hlt_ends_the_run() {
        let steps = vec![out(0x100b, COM1, b"h"), out(0x100b, COM1, b"i"), hlt(0x100f)];
        let (stop, board, trace) = run_script(steps, 100);
        assert_eq!(stop, Ok(Stop::Halted));
        assert_eq!(board.console(), b"hi");
        assert_eq!(trace.len(), 3);
        assert_eq!(trace.events()[2], TraceEvent { work: 0, rip: 0x100f, kind: ExitKind::Hlt });
    }

    #[test]
    fn a_string_write_is_delivered_item_by_item() {
        let steps = vec![out(0x1000, COM1, b"abc"), hlt(0x1002)];
        let (stop, board, trace) = run_script(steps, 100);
        assert_eq!(stop, Ok(Stop::Halted));
        assert_eq!(board.console(), b"abc");
        // One exit, however many items it carried.
        assert_eq!(trace.len(), 2);
    }

    #[test]
    fn a_register_with_a_rule_reads_its_fixed_value_and_one_without_faults() {
        let steps = vec![
            // The microcode version, the way the manual says to read it: write zero first.
            Step::exit(0x2000, ExitKind::MsrWrite { index: 0x8b, value: 0, accepted: false }),
            Step::exit(0x2002, ExitKind::MsrRead { index: 0x8b, value: None }),
            // A counter of real CPU cycles has no rule: it does not exist as a register.
            Step::exit(0x2004, ExitKind::MsrRead { index: 0xe7, value: None }),
            Step::exit(0x2006, ExitKind::MsrWrite { index: 0xe7, value: 5, accepted: true }),
            hlt(0x2008),
        ];
        let mut vcpu = ScriptedVcpu::new(steps);
        let mut board = FirstBoard::new();
        let mut trace = Trace::new();
        let stop = run(&mut vcpu, &mut board, &mut ManualClock::new(), &mut trace, 100);
        assert_eq!(stop, Ok(Stop::Halted));

        // What the guest was given.
        assert_eq!(vcpu.msr_answers(), [Some(0), Some(0x133 << 32), None, None]);
        // What the trace says happened. The script's own idea of the answers is not copied.
        let kinds: Vec<ExitKind> = trace.events().iter().map(|event| event.kind.clone()).collect();
        assert_eq!(
            kinds,
            [
                ExitKind::MsrWrite { index: 0x8b, value: 0, accepted: true },
                ExitKind::MsrRead { index: 0x8b, value: Some(0x133 << 32) },
                ExitKind::MsrRead { index: 0xe7, value: None },
                ExitKind::MsrWrite { index: 0xe7, value: 5, accepted: false },
                ExitKind::Hlt,
            ]
        );
        assert_eq!(
            trace.events()[1].to_string(),
            "w=0 rip=0x2002 rdmsr index=0x8b value=0x13300000000"
        );
        assert_eq!(trace.events()[2].to_string(), "w=0 rip=0x2004 rdmsr index=0xe7 fault");
        assert_eq!(
            trace.events()[3].to_string(),
            "w=0 rip=0x2006 wrmsr index=0xe7 value=0x5 fault"
        );
    }

    #[test]
    fn the_exit_count_comes_back_with_the_stop() {
        let steps = vec![out(0x100b, COM1, b"h"), out(0x100b, COM1, b"i"), hlt(0x100f)];
        let mut vcpu = ScriptedVcpu::new(steps);
        let mut board = FirstBoard::new();
        let mut clock = ManualClock::new();
        let mut trace = Trace::off();
        let first = run_counted(&mut vcpu, &mut board, &mut clock, &mut trace, 2);
        assert_eq!(first, Ok((Stop::ExitLimit, 2)));
        let second = run_counted(&mut vcpu, &mut board, &mut clock, &mut trace, 2);
        assert_eq!(second, Ok((Stop::Halted, 1)));
    }

    #[test]
    fn a_host_interruption_is_retried_and_leaves_no_trace() {
        let quiet = vec![out(0x100b, COM1, b"a"), hlt(0x100f)];
        let noisy = vec![
            Step::Interrupted,
            out(0x100b, COM1, b"a"),
            Step::Interrupted,
            Step::Interrupted,
            hlt(0x100f),
        ];
        let (quiet_stop, quiet_board, quiet_trace) = run_script(quiet, 2);
        let (noisy_stop, noisy_board, noisy_trace) = run_script(noisy, 2);
        assert_eq!(quiet_stop, Ok(Stop::Halted));
        assert_eq!(noisy_stop, quiet_stop);
        assert_eq!(noisy_board.console(), quiet_board.console());
        assert_eq!(noisy_trace, quiet_trace);
    }

    #[test]
    fn a_port_nothing_listens_on_reads_all_ones_and_swallows_writes() {
        let steps = vec![
            Step::exit(0x1000, ExitKind::PortIn { port: 0x60, size: 1, data: vec![0] }),
            Step::exit(0x1001, ExitKind::PortIn { port: 0x70, size: 2, data: vec![0, 0] }),
            out(0x1003, 0x80, b"x"),
            hlt(0x1005),
        ];
        let (stop, board, trace) = run_script(steps, 100);
        assert_eq!(stop, Ok(Stop::Halted));
        assert!(board.console().is_empty());
        assert_eq!(
            trace.events()[0].kind,
            ExitKind::PortIn { port: 0x60, size: 1, data: vec![0xFF] }
        );
        assert_eq!(
            trace.events()[1].kind,
            ExitKind::PortIn { port: 0x70, size: 2, data: vec![0xFF, 0xFF] }
        );
    }

    #[test]
    fn the_exit_budget_ends_a_run_and_the_run_can_go_on() {
        let steps: Vec<Step> =
            (0..6).map(|_| out(0x1000, COM1, b".")).chain([hlt(0x1002)]).collect();
        let mut vcpu = ScriptedVcpu::new(steps);
        let mut board = FirstBoard::new();
        let mut clock = ManualClock::new();
        let mut trace = Trace::new();

        let stop = run(&mut vcpu, &mut board, &mut clock, &mut trace, 4);
        assert_eq!(stop, Ok(Stop::ExitLimit));
        assert_eq!(board.console(), b"....");

        let stop = run(&mut vcpu, &mut board, &mut clock, &mut trace, 4);
        assert_eq!(stop, Ok(Stop::Halted));
        assert_eq!(board.console(), b"......");
        assert_eq!(trace.len(), 7);
    }

    #[test]
    fn touching_unmapped_memory_ends_the_run() {
        let steps =
            vec![Step::exit(0x1000, ExitKind::MmioWrite { addr: 0xD000_0000, data: vec![1, 2] })];
        let (stop, _, trace) = run_script(steps, 100);
        assert_eq!(stop, Ok(Stop::UnmappedMmio { addr: 0xD000_0000, write: true }));
        assert_eq!(trace.len(), 1);

        let steps = vec![Step::exit(0x1000, ExitKind::MmioRead { addr: 0xD000_0000, len: 4 })];
        let (stop, _, _) = run_script(steps, 100);
        assert_eq!(stop, Ok(Stop::UnmappedMmio { addr: 0xD000_0000, write: false }));
    }

    /// A board that answers every address, the way an empty bus does.
    #[derive(Default)]
    struct EmptyBusBoard {
        reads: Vec<(u64, usize)>,
        writes: Vec<(u64, Vec<u8>)>,
    }

    impl PortIo for EmptyBusBoard {
        fn port_out(&mut self, _port: u16, _data: &[u8]) {}

        fn port_in(&mut self, _port: u16, data: &mut [u8]) {
            data.fill(0xFF);
        }
    }

    impl Board for EmptyBusBoard {
        fn memory_read(&mut self, addr: u64, data: &mut [u8]) -> bool {
            self.reads.push((addr, data.len()));
            data.fill(0xFF);
            true
        }

        fn memory_write(&mut self, addr: u64, data: &[u8]) -> bool {
            self.writes.push((addr, data.to_vec()));
            true
        }
    }

    #[test]
    fn a_board_that_answers_a_memory_access_keeps_the_guest_running() {
        let steps = vec![
            Step::exit(0x1000, ExitKind::MmioRead { addr: 0xFED8_03C0, len: 4 }),
            Step::exit(0x1004, ExitKind::MmioWrite { addr: 0xFED8_03C4, data: vec![1, 2] }),
            hlt(0x1008),
        ];
        let mut vcpu = ScriptedVcpu::new(steps);
        let mut board = EmptyBusBoard::default();
        let mut trace = Trace::new();

        let stop = run(&mut vcpu, &mut board, &mut ManualClock::new(), &mut trace, 100);

        assert_eq!(stop, Ok(Stop::Halted));
        assert_eq!(board.reads, [(0xFED8_03C0, 4)]);
        assert_eq!(board.writes, [(0xFED8_03C4, vec![1, 2])]);
        // Both accesses are in the trace, like any other exit.
        assert_eq!(trace.len(), 3);
        assert_eq!(trace.events()[0].kind, ExitKind::MmioRead { addr: 0xFED8_03C0, len: 4 });
    }

    #[test]
    fn a_guest_fault_is_a_stop_and_a_host_failure_is_an_error() {
        let (stop, _, _) = run_script(vec![Step::exit(0x1000, ExitKind::Shutdown)], 100);
        assert_eq!(stop, Ok(Stop::Shutdown));

        // The script ends without a halt: the stand-in for "the host could not run the CPU".
        let (stop, _, trace) = run_script(vec![out(0x1000, COM1, b"a")], 100);
        assert_eq!(stop, Err(ScriptEnded));
        assert_eq!(trace.len(), 1);
    }

    #[test]
    fn replaying_a_recorded_trace_reproduces_it() {
        let steps = vec![
            out(0x100b, COM1, b"o"),
            Step::Interrupted,
            Step::exit(0x100c, ExitKind::PortIn { port: 0x64, size: 1, data: vec![0] }),
            out(0x100b, COM1, b"k"),
            hlt(0x100f),
        ];
        let (stop, board, trace) = run_script(steps, 100);

        let mut replayed_vcpu = ScriptedVcpu::replay(&trace);
        let mut replayed_board = FirstBoard::new();
        let mut replayed_trace = Trace::new();
        let replayed_stop = run(
            &mut replayed_vcpu,
            &mut replayed_board,
            &mut ManualClock::new(),
            &mut replayed_trace,
            100,
        );

        assert_eq!(replayed_stop, stop);
        assert_eq!(replayed_board.console(), board.console());
        assert_eq!(replayed_trace, trace);
    }

    #[test]
    fn a_trace_that_is_off_records_nothing() {
        let mut vcpu = ScriptedVcpu::new(vec![out(0x100b, COM1, b"a"), hlt(0x100f)]);
        let mut board = FirstBoard::new();
        let mut trace = Trace::off();
        let stop = run(&mut vcpu, &mut board, &mut ManualClock::new(), &mut trace, 100);
        assert_eq!(stop, Ok(Stop::Halted));
        assert_eq!(board.console(), b"a");
        assert!(trace.is_empty());
    }

    /// A board with one timer that asks for interrupt `VECTOR` every `PERIOD` nanoseconds, and
    /// a reset port.
    struct TimerBoard {
        now_ns: u64,
        next_ns: Option<u64>,
        pending: bool,
        acknowledged: u32,
        reset: bool,
        /// The exit code the guest wrote to the port for it, if it did.
        exit: Option<u8>,
    }

    const VECTOR: u8 = 0x30;
    const PERIOD: u64 = 4_000_000;
    const RESET_PORT: u16 = 0x64;
    const EXIT_PORT: u16 = 0xd51;

    impl TimerBoard {
        fn new() -> Self {
            Self {
                now_ns: 0,
                next_ns: Some(PERIOD),
                pending: false,
                acknowledged: 0,
                reset: false,
                exit: None,
            }
        }
    }

    impl PortIo for TimerBoard {
        fn port_out(&mut self, port: u16, data: &[u8]) {
            if port == RESET_PORT {
                self.reset = true;
            }
            if port == EXIT_PORT {
                self.exit = data.first().copied();
            }
        }

        fn port_in(&mut self, _port: u16, data: &mut [u8]) {
            data.fill(0xFF);
        }
    }

    impl Board for TimerBoard {
        fn advance(&mut self, now_ns: u64) {
            self.now_ns = now_ns;
            if let Some(next) = self.next_ns
                && now_ns >= next
            {
                self.pending = true;
                self.next_ns = Some(next + PERIOD);
            }
        }

        fn next_deadline_ns(&self) -> Option<u64> {
            self.next_ns
        }

        fn interrupt_pending(&self) -> bool {
            self.pending
        }

        fn acknowledge_interrupt(&mut self) -> Option<u8> {
            self.pending.then(|| {
                self.pending = false;
                self.acknowledged += 1;
                VECTOR
            })
        }

        fn reset_requested(&self) -> bool {
            self.reset
        }

        fn exit_code(&self) -> Option<u8> {
            self.exit
        }
    }

    fn injections(trace: &Trace) -> Vec<usize> {
        trace
            .events()
            .iter()
            .enumerate()
            .filter(|(_, event)| event.kind == ExitKind::Injected { vector: VECTOR })
            .map(|(index, _)| index)
            .collect()
    }

    #[test]
    fn an_idle_guest_jumps_to_the_next_timer_tick_and_gets_its_interrupt() {
        // The guest halts with interrupts on, three times. Each halt must end with a tick.
        let steps = vec![
            Step::Interrupts { on: true },
            hlt(0x2000),
            out(0x2001, COM1, b"1"),
            hlt(0x2000),
            out(0x2001, COM1, b"2"),
            Step::Interrupts { on: false },
            hlt(0x3000),
        ];
        let mut vcpu = ScriptedVcpu::new(steps);
        let mut board = TimerBoard::new();
        let mut clock = ManualClock::new();
        let mut trace = Trace::new();

        let stop = run(&mut vcpu, &mut board, &mut clock, &mut trace, 100);

        assert_eq!(stop, Ok(Stop::Halted));
        assert_eq!(vcpu.injected(), [VECTOR, VECTOR]);
        // No real time passed. The clock was moved to each tick.
        assert_eq!(clock.now_ns(), 2 * PERIOD);
        // hlt, inject, out, hlt, inject, out, hlt
        assert_eq!(injections(&trace), [1, 4]);
    }

    #[test]
    fn a_halt_with_interrupts_off_ends_the_run_even_with_a_timer_running() {
        let mut vcpu = ScriptedVcpu::new(vec![Step::Interrupts { on: false }, hlt(0x2000)]);
        let mut board = TimerBoard::new();
        let mut clock = ManualClock::new();
        let stop = run(&mut vcpu, &mut board, &mut clock, &mut Trace::new(), 100);
        assert_eq!(stop, Ok(Stop::Halted));
        assert!(vcpu.injected().is_empty());
        assert_eq!(clock.now_ns(), 0);
    }

    #[test]
    fn a_halt_that_no_device_can_end_is_the_end_of_the_run() {
        let mut vcpu = ScriptedVcpu::new(vec![Step::Interrupts { on: true }, hlt(0x2000)]);
        let mut board = TimerBoard::new();
        board.next_ns = None;
        let stop = run(&mut vcpu, &mut board, &mut ManualClock::new(), &mut Trace::new(), 100);
        assert_eq!(stop, Ok(Stop::Halted));
    }

    #[test]
    fn an_interrupt_waits_for_the_guest_to_turn_interrupts_on() {
        let mut board = TimerBoard::new();
        board.pending = true;
        board.next_ns = None;
        let steps = vec![
            Step::Interrupts { on: false },
            out(0x2000, COM1, b"a"),
            out(0x2001, COM1, b"b"),
            // The guest executes `sti`. The CPU reports the open window, as it was asked to.
            Step::Interrupts { on: true },
            Step::exit(0x2003, ExitKind::InterruptWindow),
            out(0x2004, COM1, b"c"),
            Step::Interrupts { on: false },
            hlt(0x2005),
        ];
        let mut vcpu = ScriptedVcpu::new(steps);
        let mut trace = Trace::new();

        let stop = run(&mut vcpu, &mut board, &mut ManualClock::new(), &mut trace, 100);

        assert_eq!(stop, Ok(Stop::Halted));
        assert_eq!(vcpu.injected(), [VECTOR]);
        // out a, out b, interrupt-window, inject, out c, hlt
        assert_eq!(injections(&trace), [3]);
        // The window was asked for while the interrupt waited, and given up once it was in.
        assert_eq!(vcpu.window_requests(), [true, false]);
    }

    #[test]
    fn an_interrupt_is_not_injected_twice_before_the_guest_runs() {
        // Two host interruptions in a row after an injection: the CPU still holds the first
        // interrupt, so the second tick has to wait.
        let steps = vec![
            Step::Interrupts { on: true },
            out(0x2000, COM1, b"a"),
            Step::Interrupted,
            Step::Interrupted,
            out(0x2001, COM1, b"b"),
            Step::Interrupts { on: false },
            hlt(0x2002),
        ];
        let mut vcpu = ScriptedVcpu::new(steps);
        let mut board = TimerBoard::new();
        board.pending = true;
        board.next_ns = None;
        let stop = run(&mut vcpu, &mut board, &mut ManualClock::new(), &mut Trace::new(), 100);
        assert_eq!(stop, Ok(Stop::Halted));
        assert_eq!(vcpu.injected(), [VECTOR]);
        assert_eq!(board.acknowledged, 1);
    }

    /// A read of a register that has no rule, a counter of real CPU cycles: the monitor
    /// answers with a fault.
    fn faulting_read(rip: u64) -> Step {
        Step::exit(rip, ExitKind::MsrRead { index: 0xe7, value: None })
    }

    #[test]
    fn an_interrupt_is_not_handed_over_together_with_a_fault() {
        // A tick is due while the monitor answers a register read with a fault. The CPU's
        // next run delivers the fault. An interrupt handed over with it would be lost, so it
        // waits for the next moment the guest can take one.
        let steps = vec![
            Step::Interrupts { on: true },
            faulting_read(0x2000),
            // The guest's fault handler has run, and the CPU reports the open window.
            Step::exit(0x2002, ExitKind::InterruptWindow),
            out(0x2003, COM1, b"a"),
            Step::Interrupts { on: false },
            hlt(0x2004),
        ];
        let mut vcpu = ScriptedVcpu::new(steps);
        let mut board = TimerBoard::new();
        board.pending = true;
        board.next_ns = None;
        let mut trace = Trace::new();

        let stop = run(&mut vcpu, &mut board, &mut ManualClock::new(), &mut trace, 100);

        assert_eq!(stop, Ok(Stop::Halted));
        assert_eq!(vcpu.dropped(), [0u8; 0]);
        assert_eq!(vcpu.injected(), [VECTOR]);
        // rdmsr, interrupt-window, inject, out a, hlt
        assert_eq!(injections(&trace), [2]);
        assert_eq!(vcpu.window_requests(), [true, false]);
        assert_eq!(board.acknowledged, 1);
    }

    #[test]
    fn a_fault_still_waits_when_the_run_is_taken_up_again() {
        // The same, with the exit budget running out right after the faulting read. This is
        // where a state hash is taken, and where milestone M2 lost a timer tick: the loop
        // starts afresh, and must still know that the CPU has a fault to deliver.
        let steps = vec![
            Step::Interrupts { on: true },
            faulting_read(0x2000),
            Step::exit(0x2002, ExitKind::InterruptWindow),
            Step::Interrupts { on: false },
            hlt(0x2004),
        ];
        let mut vcpu = ScriptedVcpu::new(steps);
        let mut board = TimerBoard::new();
        board.next_ns = None;
        let mut clock = ManualClock::new();
        let mut trace = Trace::new();

        assert_eq!(run(&mut vcpu, &mut board, &mut clock, &mut trace, 1), Ok(Stop::ExitLimit));
        // The tick comes due while the guest is stopped.
        board.pending = true;
        assert_eq!(run(&mut vcpu, &mut board, &mut clock, &mut trace, 100), Ok(Stop::Halted));

        assert_eq!(vcpu.dropped(), [0u8; 0]);
        assert_eq!(vcpu.injected(), [VECTOR]);
        assert_eq!(injections(&trace), [2]);
    }

    #[test]
    fn the_scripted_cpu_drops_an_interrupt_that_comes_with_a_fault() {
        // The two tests above pass only if the stand-in CPU really loses such an interrupt,
        // as KVM does. Hand it one by force.
        let mut vcpu =
            ScriptedVcpu::new(vec![Step::Interrupts { on: true }, faulting_read(0x2000)]);
        match vcpu.run(None) {
            Ok((_, Exit::MsrRead { mut reply, .. })) => reply.fault(),
            other => panic!("expected a register read, got {other:?}"),
        }
        assert!(!vcpu.ready_for_interrupt());
        vcpu.inject_interrupt(VECTOR).expect("the stand-in takes anything");
        assert_eq!(vcpu.dropped(), [VECTOR]);
        assert_eq!(vcpu.injected(), [0u8; 0]);

        // A read that is answered with a value leaves the CPU ready.
        let read = Step::exit(0x2000, ExitKind::MsrRead { index: 0x8b, value: None });
        let mut vcpu = ScriptedVcpu::new(vec![Step::Interrupts { on: true }, read]);
        match vcpu.run(None) {
            Ok((_, Exit::MsrRead { mut reply, .. })) => reply.value(7),
            other => panic!("expected a register read, got {other:?}"),
        }
        assert!(vcpu.ready_for_interrupt());
    }

    #[test]
    fn a_reset_request_ends_the_run_at_that_exit() {
        let steps = vec![out(0x2000, COM1, b"a"), out(0x2001, RESET_PORT, &[0xFE]), hlt(0x2002)];
        let mut vcpu = ScriptedVcpu::new(steps);
        let mut board = TimerBoard::new();
        board.next_ns = None;
        let mut trace = Trace::new();
        let stop = run(&mut vcpu, &mut board, &mut ManualClock::new(), &mut trace, 100);
        assert_eq!(stop, Ok(Stop::Reset));
        assert_eq!(trace.len(), 2);
    }

    #[test]
    fn an_exit_code_from_the_guest_ends_the_run_at_that_exit() {
        let steps = vec![out(0x2000, COM1, b"a"), out(0x2001, EXIT_PORT, &[7]), hlt(0x2002)];
        let mut vcpu = ScriptedVcpu::new(steps);
        let mut board = TimerBoard::new();
        board.next_ns = None;
        let mut trace = Trace::new();
        let stop = run(&mut vcpu, &mut board, &mut ManualClock::new(), &mut trace, 100);
        assert_eq!(stop, Ok(Stop::Exited { code: 7 }));
        // The exit that carried the code is the run's last: the halt after it never ran.
        assert_eq!(trace.len(), 2);
        assert_eq!(
            Stop::Exited { code: 7 }.to_string(),
            "the guest ended the run with exit code 7"
        );

        // An exit code of zero is an exit all the same, and it comes before a reset asked
        // for in the same breath.
        let steps = vec![out(0x2000, EXIT_PORT, &[0]), hlt(0x2002)];
        let mut vcpu = ScriptedVcpu::new(steps);
        let mut board = TimerBoard::new();
        board.next_ns = None;
        board.reset = true;
        let stop = run(&mut vcpu, &mut board, &mut ManualClock::new(), &mut trace, 100);
        assert_eq!(stop, Ok(Stop::Exited { code: 0 }));
    }

    // ---- Virtual time ----------------------------------------------------------------------

    fn read_tsc(rip: u64) -> Step {
        Step::exit(rip, ExitKind::Tsc { rdtscp: false, value: 0 })
    }

    #[test]
    fn the_counter_reads_the_clock_whichever_way_the_guest_asks() {
        let steps = vec![
            read_tsc(0x1000),
            out(0x1002, COM1, b"x"),
            Step::exit(0x1004, ExitKind::Tsc { rdtscp: true, value: 0 }),
            Step::exit(0x1007, ExitKind::MsrRead { index: msr::TIME_STAMP_COUNTER, value: None }),
            hlt(0x1009),
        ];
        let mut vcpu = ScriptedVcpu::new(steps);
        let mut board = FirstBoard::new();
        let mut clock = VirtualClock::new();
        let mut trace = Trace::new();

        let stop = run(&mut vcpu, &mut board, &mut clock, &mut trace, 100);

        assert_eq!(stop, Ok(Stop::Halted));
        // The instruction at the first and third exit, the register at the fourth. Every
        // exit moved the clock one step, the port write included.
        assert_eq!(vcpu.tsc_answers(), [NS_PER_EXIT, 3 * NS_PER_EXIT]);
        assert_eq!(vcpu.msr_answers(), [Some(4 * NS_PER_EXIT)]);
        assert_eq!(clock.exits(), 5);

        let kinds: Vec<ExitKind> = trace.events().iter().map(|event| event.kind.clone()).collect();
        assert_eq!(kinds[0], ExitKind::Tsc { rdtscp: false, value: NS_PER_EXIT });
        assert_eq!(kinds[2], ExitKind::Tsc { rdtscp: true, value: 3 * NS_PER_EXIT });
        assert_eq!(
            kinds[3],
            ExitKind::MsrRead { index: msr::TIME_STAMP_COUNTER, value: Some(4 * NS_PER_EXIT) }
        );
        assert_eq!(trace.events()[0].to_string(), "w=0 rip=0x1000 rdtsc value=1000");
        assert_eq!(trace.events()[2].to_string(), "w=0 rip=0x1004 rdtscp value=3000");
    }

    #[test]
    fn two_reads_of_the_counter_never_give_the_same_value() {
        let steps: Vec<Step> = (0..50).map(|n| read_tsc(0x1000 + n)).chain([hlt(0x2000)]).collect();
        let mut vcpu = ScriptedVcpu::new(steps);
        let mut clock = VirtualClock::new();
        let stop = run(&mut vcpu, &mut FirstBoard::new(), &mut clock, &mut Trace::off(), 100);
        assert_eq!(stop, Ok(Stop::Halted));
        let answers = vcpu.tsc_answers();
        assert_eq!(answers.len(), 50);
        assert!(answers.windows(2).all(|pair| pair[0] < pair[1]));
    }

    /// Runs a busy guest on a clock where four exits make one timer period, and returns the
    /// trace. `interruptions` are positions in the script where the host interrupts the CPU.
    fn busy_guest_trace(interruptions: &[usize]) -> Trace {
        let mut steps = vec![Step::Interrupts { on: true }];
        steps.extend((0..10).map(|n| out(0x1000 + n, COM1, b".")));
        steps.extend([Step::Interrupts { on: false }, hlt(0x3000)]);
        for &at in interruptions.iter().rev() {
            steps.insert(at, Step::Interrupted);
        }
        let mut vcpu = ScriptedVcpu::new(steps);
        let mut board = TimerBoard::new();
        let mut clock = VirtualClock::on_exits(PERIOD / 4);
        let mut trace = Trace::new();
        let stop = run(&mut vcpu, &mut board, &mut clock, &mut trace, 100);
        assert_eq!(stop, Ok(Stop::Halted));
        trace
    }

    #[test]
    fn a_busy_guest_gets_its_tick_at_the_exit_where_the_time_has_come() {
        let trace = busy_guest_trace(&[]);
        // Exits 4 and 8 bring the clock to a tick. Each tick is injected before the guest
        // runs again: out out out out INJECT out out out out INJECT out out hlt.
        assert_eq!(injections(&trace), [4, 9]);
        assert_eq!(trace.len(), 13);
    }

    #[test]
    fn host_interruptions_do_not_move_a_tick() {
        // On the host's clock, where a tick lands depended on when the host interrupted the
        // guest. On the virtual clock it must not: only the guest's own exits count.
        let quiet = busy_guest_trace(&[]);
        for interruptions in [&[1usize][..], &[2, 3, 4], &[5, 5, 5, 9], &[1, 3, 5, 7, 9, 11]] {
            let noisy = busy_guest_trace(interruptions);
            assert_eq!(noisy.events(), quiet.events(), "interrupted at {interruptions:?}");
        }
    }

    #[test]
    fn an_idle_guest_skips_to_its_tick_and_the_clock_accounts_for_every_nanosecond() {
        let steps = vec![
            Step::Interrupts { on: true },
            hlt(0x2000),
            out(0x2001, COM1, b"1"),
            hlt(0x2000),
            out(0x2001, COM1, b"2"),
            Step::Interrupts { on: false },
            hlt(0x3000),
        ];
        let mut vcpu = ScriptedVcpu::new(steps);
        let mut board = TimerBoard::new();
        let mut clock = VirtualClock::new();
        let mut trace = Trace::new();

        let stop = run(&mut vcpu, &mut board, &mut clock, &mut trace, 100);

        assert_eq!(stop, Ok(Stop::Halted));
        assert_eq!(vcpu.injected(), [VECTOR, VECTOR]);
        assert_eq!(injections(&trace), [1, 4]);
        // Five exits, and two jumps: each from one exit past a tick to the next tick.
        assert_eq!(clock.exits(), 5);
        assert_eq!(clock.warp_ns(), (PERIOD - NS_PER_EXIT) + (PERIOD - 2 * NS_PER_EXIT));
        assert_eq!(clock.now_ns(), 2 * PERIOD + 2 * NS_PER_EXIT);
        assert_eq!(clock.now_ns(), clock.exits() * NS_PER_EXIT + clock.warp_ns());
    }

    #[test]
    fn the_same_guest_gives_the_same_times_on_every_run() {
        let run_once = || {
            let steps = vec![
                Step::Interrupts { on: true },
                read_tsc(0x1000),
                hlt(0x1002),
                read_tsc(0x1003),
                out(0x1005, COM1, b"a"),
                hlt(0x1002),
                read_tsc(0x1003),
                Step::Interrupts { on: false },
                hlt(0x3000),
            ];
            let mut vcpu = ScriptedVcpu::new(steps);
            let mut clock = VirtualClock::new();
            let mut trace = Trace::new();
            let stop = run(&mut vcpu, &mut TimerBoard::new(), &mut clock, &mut trace, 100);
            assert_eq!(stop, Ok(Stop::Halted));
            (vcpu.tsc_answers().to_vec(), trace)
        };
        let (first_times, first_trace) = run_once();
        let (second_times, second_trace) = run_once();
        assert_eq!(first_times, second_times);
        assert_eq!(first_trace.events(), second_trace.events());
        // Before the first halt, one tick later, two ticks later.
        assert_eq!(first_times, [NS_PER_EXIT, PERIOD + NS_PER_EXIT, 2 * PERIOD + NS_PER_EXIT]);
    }

    // ---- Time from W ------------------------------------------------------------------------

    #[test]
    fn every_event_of_the_trace_says_how_much_work_came_before_it() {
        let steps = vec![
            Step::Interrupts { on: true },
            Step::Work(5),
            out(0x100b, COM1, b"h"),
            Step::Work(4),
            out(0x100b, COM1, b"i"),
            // Nothing between these two exits: the second comes after the same work.
            read_tsc(0x100c),
            Step::Work(4),
            Step::Interrupts { on: false },
            hlt(0x100f),
        ];
        let mut vcpu = ScriptedVcpu::new(steps);
        let mut board = TimerBoard::new();
        board.pending = true;
        board.next_ns = None;
        let mut trace = Trace::new();
        let stop = run(&mut vcpu, &mut board, &mut ManualClock::new(), &mut trace, 100);
        assert_eq!(stop, Ok(Stop::Halted));

        let lines: Vec<String> = trace.events().iter().map(ToString::to_string).collect();
        assert_eq!(
            lines,
            [
                "w=5 rip=0x100b out port=0x3f8 size=1 data=68",
                // An injection is not an exit. The guest has not run since the exit before
                // it, so it comes after the same work.
                "w=5 rip=0x100b inject vector=0x30",
                "w=9 rip=0x100b out port=0x3f8 size=1 data=69",
                "w=9 rip=0x100c rdtsc value=0",
                "w=13 rip=0x100f hlt",
            ]
        );
        assert_eq!(vcpu.work(), 13);
    }

    #[test]
    fn the_guests_counter_reads_its_work_and_its_exits() {
        // A nanosecond for every four instructions, and 1,000 for an exit.
        let steps = vec![
            Step::Work(4_000),
            read_tsc(0x1000),
            read_tsc(0x1002),
            Step::Work(8_000),
            Step::exit(0x1004, ExitKind::MsrRead { index: msr::TIME_STAMP_COUNTER, value: None }),
            hlt(0x1006),
        ];
        let mut vcpu = ScriptedVcpu::new(steps);
        let mut clock = VirtualClock::on_work(Pace::new(1, 4), 1_000);
        let stop = run(&mut vcpu, &mut FirstBoard::new(), &mut clock, &mut Trace::off(), 100);
        assert_eq!(stop, Ok(Stop::Halted));
        // The first read: 1,000 ns of work and one exit. The second follows with no work
        // between, and still reads later. The third: 3,000 ns of work and three exits.
        assert_eq!(vcpu.tsc_answers(), [2_000, 3_000]);
        assert_eq!(vcpu.msr_answers(), [Some(6_000)]);
        assert_eq!((clock.work(), clock.exits()), (12_000, 4));
    }

    /// Runs a guest that computes between its exits on a clock that only work moves, where
    /// `PERIOD` units of work make one timer period. Returns the trace.
    fn working_guest_trace(steps: Vec<Step>) -> Trace {
        let mut vcpu = ScriptedVcpu::new(steps);
        let mut board = TimerBoard::new();
        let mut clock = VirtualClock::on_work(Pace::new(1, 1), 0);
        let mut trace = Trace::new();
        let stop = run(&mut vcpu, &mut board, &mut clock, &mut trace, 100);
        assert_eq!(stop, Ok(Stop::Halted));
        trace
    }

    #[test]
    fn a_guest_that_computes_gets_its_tick_at_the_first_exit_after_the_work_is_done() {
        let trace = working_guest_trace(vec![
            Step::Interrupts { on: true },
            Step::Work(PERIOD / 2),
            out(0x1000, COM1, b"a"),
            // The tick comes due somewhere in this stretch. This CPU cannot be stopped
            // there, so nobody sees it: the guest is delivered its tick at its next exit,
            // late, and at the same exit in every run. A CPU that stops at a chosen W
            // delivers it at the exact point: see the tests further down.
            Step::Work(PERIOD),
            out(0x1001, COM1, b"b"),
            Step::Work(10),
            out(0x1002, COM1, b"c"),
            Step::Interrupts { on: false },
            hlt(0x3000),
        ]);
        // out a, out b, INJECT, out c, hlt
        assert_eq!(injections(&trace), [2]);
        let injected = &trace.events()[2];
        assert_eq!(injected.work, PERIOD / 2 + PERIOD);
    }

    #[test]
    fn exits_alone_bring_no_tick_on_a_clock_that_only_work_moves() {
        let mut steps = vec![Step::Interrupts { on: true }];
        steps.extend((0..20).map(|n| out(0x1000 + n, COM1, b".")));
        steps.extend([Step::Interrupts { on: false }, hlt(0x3000)]);
        assert_eq!(injections(&working_guest_trace(steps)), [0usize; 0]);
    }

    #[test]
    fn a_host_interruption_in_the_middle_of_the_work_changes_nothing() {
        // The host interrupts the guest halfway through a stretch of work. The guest has
        // done half the work by then, and the monitor must not learn of it: if it did, the
        // tick below would be delivered at a point the host chose.
        let quiet = working_guest_trace(vec![
            Step::Interrupts { on: true },
            Step::Work(2 * PERIOD),
            out(0x1000, COM1, b"a"),
            Step::Work(10),
            out(0x1001, COM1, b"b"),
            Step::Interrupts { on: false },
            hlt(0x3000),
        ]);
        let noisy = working_guest_trace(vec![
            Step::Interrupts { on: true },
            Step::Work(PERIOD + 1),
            Step::Interrupted,
            Step::Interrupted,
            Step::Work(PERIOD - 1),
            out(0x1000, COM1, b"a"),
            Step::Work(3),
            Step::Interrupted,
            Step::Work(7),
            out(0x1001, COM1, b"b"),
            Step::Interrupts { on: false },
            hlt(0x3000),
        ]);
        assert_eq!(noisy.events(), quiet.events());
        // out a, INJECT, out b, hlt: the tick went in at the first exit, in both.
        assert_eq!(injections(&quiet), [1]);
    }

    #[test]
    fn a_replayed_trace_comes_with_the_work_it_was_recorded_with() {
        let steps = vec![
            Step::Work(5),
            out(0x100b, COM1, b"o"),
            Step::Interrupted,
            Step::Work(4),
            out(0x100b, COM1, b"k"),
            Step::Work(4),
            hlt(0x100f),
        ];
        let record = |mut vcpu: ScriptedVcpu| {
            let mut clock = VirtualClock::on_work(Pace::new(1, 4), 1_000);
            let mut trace = Trace::new();
            let stop = run(&mut vcpu, &mut FirstBoard::new(), &mut clock, &mut trace, 100);
            assert_eq!(stop, Ok(Stop::Halted));
            (trace, clock.now_ns())
        };
        let (trace, ended_at) = record(ScriptedVcpu::new(steps));
        let (replayed, replay_ended_at) = record(ScriptedVcpu::replay(&trace));
        assert_eq!(replayed, trace);
        assert_eq!(replay_ended_at, ended_at);
        assert_eq!(trace.events().iter().map(|event| event.work).collect::<Vec<_>>(), [5, 9, 13]);
    }

    // ---- Stopping at an exact W -------------------------------------------------------------

    /// What a run on a CPU that stops at a chosen W left behind.
    struct Stopped {
        stop: Stop,
        exits: u64,
        trace: Trace,
        clock: VirtualClock,
        /// What the clock read when the run ended.
        now_ns: u64,
        vcpu: ScriptedVcpu,
    }

    /// Runs `steps` on a CPU that stops at a chosen W, with the timer board and `clock`.
    fn run_stopping(steps: Vec<Step>, mut clock: VirtualClock, limits: Limits<'_>) -> Stopped {
        let mut vcpu = ScriptedVcpu::new(steps).stopping();
        let mut board = TimerBoard::new();
        let mut trace = Trace::new();
        let (stop, exits) = run_limited(&mut vcpu, &mut board, &mut clock, &mut trace, limits)
            .expect("the script is long enough");
        let now_ns = clock.now_ns();
        Stopped { stop, exits, trace, clock, now_ns, vcpu }
    }

    /// A clock on which one unit of work is one nanosecond and an exit is none: `PERIOD`
    /// units of work make one timer period.
    fn work_clock() -> VirtualClock {
        VirtualClock::on_work(Pace::new(1, 1), 0)
    }

    fn lines(trace: &Trace) -> Vec<String> {
        trace.events().iter().map(ToString::to_string).collect()
    }

    #[test]
    fn a_guest_that_computes_gets_its_tick_at_the_exact_work() {
        // The guest of the test above, on a CPU that can be stopped. The tick comes due in
        // the middle of the long stretch, and that is where it goes in.
        let ran = run_stopping(
            vec![
                Step::Interrupts { on: true },
                Step::Work(PERIOD / 2),
                out(0x1000, COM1, b"a"),
                Step::Work(PERIOD),
                out(0x1001, COM1, b"b"),
                Step::Work(10),
                out(0x1002, COM1, b"c"),
                Step::Interrupts { on: false },
                hlt(0x3000),
            ],
            work_clock(),
            Limits::exits(100),
        );
        assert_eq!(ran.stop, Stop::Halted);
        assert_eq!(
            lines(&ran.trace),
            [
                "w=2000000 rip=0x1000 out port=0x3f8 size=1 data=61",
                // Not an exit: the monitor stopped the guest where the tick was due.
                "w=4000000 rip=0x1000 stop",
                "w=4000000 rip=0x1000 inject vector=0x30",
                "w=6000000 rip=0x1001 out port=0x3f8 size=1 data=62",
                "w=6000010 rip=0x1002 out port=0x3f8 size=1 data=63",
                "w=6000010 rip=0x3000 hlt",
            ]
        );
        // Four exits. The stop is none.
        assert_eq!(ran.exits, 4);
        assert_eq!(ran.clock.exits(), 4);
    }

    #[test]
    fn a_guest_that_never_exits_is_interrupted_at_every_tick() {
        // The guest that hung every monitor before this one: interrupts on, and a loop with
        // no exit in it.
        let ran = run_stopping(
            vec![
                Step::Interrupts { on: true },
                Step::Work(3 * PERIOD + 5),
                Step::Interrupts { on: false },
                hlt(0x3000),
            ],
            work_clock(),
            Limits::exits(100),
        );
        assert_eq!(ran.stop, Stop::Halted);
        assert_eq!(ran.vcpu.injected(), [VECTOR, VECTOR, VECTOR]);
        let ticks: Vec<u64> = ran
            .trace
            .events()
            .iter()
            .filter(|event| event.kind == ExitKind::Injected { vector: VECTOR })
            .map(|event| event.work)
            .collect();
        assert_eq!(ticks, [PERIOD, 2 * PERIOD, 3 * PERIOD]);
        assert_eq!(ran.trace.counts().get("stop"), Some(&3));
        assert_eq!(ran.exits, 1);
    }

    #[test]
    fn the_work_a_tick_is_due_at_moves_with_every_exit() {
        // The default clock: a nanosecond for every eight instructions, 1,000 for an exit.
        // Three exits are worth 3,000 ns, so the tick at 4 ms is due 24,000 instructions
        // sooner than it would be without them.
        let ran = run_stopping(
            vec![
                Step::Interrupts { on: true },
                out(0x1000, COM1, b"a"),
                out(0x1001, COM1, b"b"),
                out(0x1002, COM1, b"c"),
                Step::Work(40_000_000),
                Step::Interrupts { on: false },
                hlt(0x3000),
            ],
            VirtualClock::on_work(Pace::new(1, 8), 1_000),
            Limits::exits(100),
        );
        assert_eq!(ran.stop, Stop::Halted);
        let stop = ran
            .trace
            .events()
            .iter()
            .find(|event| event.kind == ExitKind::Stopped)
            .expect("the guest was stopped");
        assert_eq!(stop.work, 8 * (PERIOD - 3_000));
    }

    #[test]
    fn a_tick_that_comes_due_with_interrupts_off_goes_in_when_they_come_on() {
        let ran = run_stopping(
            vec![
                Step::Interrupts { on: false },
                Step::Work(PERIOD + 100),
                // The guest executes `sti`. The CPU reports the open window.
                Step::Interrupts { on: true },
                Step::exit(0x2003, ExitKind::InterruptWindow),
                out(0x2004, COM1, b"a"),
                Step::Interrupts { on: false },
                hlt(0x2005),
            ],
            work_clock(),
            Limits::exits(100),
        );
        assert_eq!(ran.stop, Stop::Halted);
        assert_eq!(
            lines(&ran.trace),
            [
                // The tick is due here, and the guest cannot take it.
                "w=4000000 rip=0x0 stop",
                // Where it can is the guest's own doing, so it is the same in every run.
                "w=4000100 rip=0x2003 interrupt-window",
                "w=4000100 rip=0x2003 inject vector=0x30",
                "w=4000100 rip=0x2004 out port=0x3f8 size=1 data=61",
                "w=4000100 rip=0x2005 hlt",
            ]
        );
        assert_eq!(ran.vcpu.window_requests(), [true, false]);
    }

    #[test]
    fn host_interruptions_do_not_move_a_stop() {
        let quiet = run_stopping(
            vec![
                Step::Interrupts { on: true },
                Step::Work(2 * PERIOD + 7),
                out(0x1000, COM1, b"a"),
                Step::Interrupts { on: false },
                hlt(0x3000),
            ],
            work_clock(),
            Limits::exits(100),
        );
        // The same work, cut up by the host: before the first tick, on it, between the two.
        let noisy = run_stopping(
            vec![
                Step::Interrupts { on: true },
                Step::Work(PERIOD - 1),
                Step::Interrupted,
                Step::Work(1),
                Step::Interrupted,
                Step::Interrupted,
                Step::Work(5),
                Step::Interrupted,
                Step::Work(PERIOD + 2),
                out(0x1000, COM1, b"a"),
                Step::Interrupts { on: false },
                hlt(0x3000),
            ],
            work_clock(),
            Limits::exits(100),
        );
        assert_eq!(noisy.trace.events(), quiet.trace.events());
        assert_eq!(noisy.vcpu.injected(), [VECTOR, VECTOR]);
        assert_eq!(noisy.now_ns, quiet.now_ns);
    }

    #[test]
    fn a_budget_of_work_ends_a_guest_that_never_exits() {
        let steps = vec![Step::Work(1_000_000)];
        let mut vcpu = ScriptedVcpu::new(steps).stopping();
        let mut board = FirstBoard::new();
        let mut clock = work_clock();
        let mut trace = Trace::new();
        let limits =
            |max_work| Limits { max_exits: 100, max_work: Some(max_work), preemption: None };

        let first = run_limited(&mut vcpu, &mut board, &mut clock, &mut trace, limits(600));
        assert_eq!(first, Ok((Stop::WorkLimit, 0)));
        assert_eq!(vcpu.work(), 600);
        assert_eq!(clock.now_ns(), 600);
        // The run can go on with a larger budget, and ends as exactly again.
        let second = run_limited(&mut vcpu, &mut board, &mut clock, &mut trace, limits(900));
        assert_eq!(second, Ok((Stop::WorkLimit, 0)));
        assert_eq!(lines(&trace), ["w=600 rip=0x0 stop", "w=900 rip=0x0 stop"]);
        // A budget that is used up already ends the run before the guest moves.
        let third = run_limited(&mut vcpu, &mut board, &mut clock, &mut trace, limits(900));
        assert_eq!(third, Ok((Stop::WorkLimit, 0)));
        assert_eq!(trace.len(), 2);
    }

    #[test]
    fn a_cpu_that_cannot_stop_ends_on_its_budget_at_the_next_exit() {
        let steps = vec![
            Step::Work(500),
            out(0x1000, COM1, b"a"),
            Step::Work(500),
            out(0x1001, COM1, b"b"),
            Step::Work(500),
            hlt(0x1002),
        ];
        let mut vcpu = ScriptedVcpu::new(steps);
        let mut trace = Trace::new();
        let limits = Limits { max_exits: 100, max_work: Some(600), preemption: None };
        let stop =
            run_limited(&mut vcpu, &mut FirstBoard::new(), &mut work_clock(), &mut trace, limits);
        // Past the budget, at the first exit after it. Later than asked, and the same in
        // every run.
        assert_eq!(stop, Ok((Stop::WorkLimit, 2)));
        assert_eq!(vcpu.work(), 1_000);
    }

    #[test]
    fn a_run_with_stops_replays_to_the_same_trace() {
        let record = |vcpu: ScriptedVcpu| {
            let mut vcpu = vcpu;
            let mut clock = work_clock();
            let mut trace = Trace::new();
            let stop = run(&mut vcpu, &mut TimerBoard::new(), &mut clock, &mut trace, 100);
            assert_eq!(stop, Ok(Stop::Halted));
            trace
        };
        // The guest keeps its interrupts off: a trace does not say when a guest turns them
        // on, so a replay could not take the ticks. The stops are there all the same, one
        // at every tick that came due.
        let steps = vec![
            Step::Work(PERIOD / 2),
            out(0x1000, COM1, b"a"),
            Step::Work(2 * PERIOD),
            out(0x1001, COM1, b"b"),
            hlt(0x3000),
        ];
        let trace = record(ScriptedVcpu::new(steps).stopping());
        assert_eq!(trace.counts().get("stop"), Some(&2));
        assert_eq!(trace.len(), 5);
        // The trace says where the guest was stopped, so its replay can be stopped there.
        let replayed = record(ScriptedVcpu::replay(&trace));
        assert_eq!(replayed, trace);
    }

    // ---- Seeded preemption ------------------------------------------------------------------

    /// Runs a guest that spins for `work` with interrupts on, with points of preemption from
    /// `seed`, a thousand units of work apart on average.
    fn preempted_guest(seed: u64, work: u64) -> Stopped {
        let mut points = Preemption::new(Seed(seed), 1_000);
        run_stopping(
            vec![
                Step::Interrupts { on: true },
                Step::Work(work),
                Step::Interrupts { on: false },
                hlt(0x3000),
            ],
            work_clock(),
            Limits { max_exits: 100, max_work: None, preemption: Some(&mut points) },
        )
    }

    #[test]
    fn a_point_of_preemption_makes_the_timer_fire_there() {
        let ran = preempted_guest(1, 10_000);
        assert_eq!(ran.stop, Stop::Halted);
        let events = ran.trace.events();
        let points: Vec<usize> =
            (0..events.len()).filter(|&at| events[at].kind == ExitKind::Preempted).collect();
        assert!(points.len() >= 5, "ten thousand units of work hold about ten points");
        for &at in &points {
            // The tick goes in at the very W of the point: the time up to the timer's
            // deadline passed at once.
            assert_eq!(events[at + 1].kind, ExitKind::Injected { vector: VECTOR });
            assert_eq!(events[at + 1].work, events[at].work);
        }
        // No tick came due by work alone: ten thousand units are far less than a period.
        assert_eq!(ran.trace.counts().get("stop"), None);
        // Each point skipped to the next tick, so the clock stands at as many periods.
        assert_eq!(ran.now_ns / PERIOD, points.len() as u64);
        assert_eq!(ran.clock.work(), 10_000);
    }

    #[test]
    fn the_seed_decides_where_the_guest_is_preempted() {
        let first = preempted_guest(1, 10_000);
        let again = preempted_guest(1, 10_000);
        let other = preempted_guest(2, 10_000);
        assert_eq!(first.trace.events(), again.trace.events());
        assert_ne!(first.trace.events(), other.trace.events());
    }

    #[test]
    fn a_point_with_no_timer_to_fire_passes_and_nothing_happens() {
        let mut points = Preemption::new(Seed(1), 1_000);
        let mut vcpu = ScriptedVcpu::new(vec![Step::Work(5_000), hlt(0x1000)]).stopping();
        let mut clock = work_clock();
        let mut trace = Trace::new();
        let limits = Limits { max_exits: 100, max_work: None, preemption: Some(&mut points) };
        // M0's board has no timer.
        let stop = run_limited(&mut vcpu, &mut FirstBoard::new(), &mut clock, &mut trace, limits);
        assert_eq!(stop, Ok((Stop::Halted, 1)));
        assert!(trace.counts().get("preempt").is_some_and(|count| *count >= 2));
        assert_eq!(trace.counts().get("inject"), None);
        assert_eq!(clock.warp_ns(), 0);
        assert_eq!(clock.now_ns(), 5_000);
    }

    #[test]
    fn a_cpu_that_cannot_stop_reaches_no_point_of_preemption() {
        let mut points = Preemption::new(Seed(1), 1_000);
        let mut vcpu = ScriptedVcpu::new(vec![Step::Work(5_000), hlt(0x1000)]);
        let mut trace = Trace::new();
        let limits = Limits { max_exits: 100, max_work: None, preemption: Some(&mut points) };
        let stop =
            run_limited(&mut vcpu, &mut FirstBoard::new(), &mut work_clock(), &mut trace, limits);
        assert_eq!(stop, Ok((Stop::Halted, 1)));
        assert_eq!(trace.len(), 1);
        assert_eq!(points.reached(), 0);
    }

    /// A board on which things break at times of the clock (milestone M9): the power
    /// goes, and the clock is given orders. It has no device that interrupts.
    #[derive(Default)]
    struct BreakingBoard {
        now_ns: u64,
        power_goes_at_ns: Option<u64>,
        /// Orders for the clock that are still to come, earliest first.
        orders: std::collections::VecDeque<(u64, crate::ClockOrder)>,
        due: std::collections::VecDeque<crate::ClockOrder>,
    }

    impl PortIo for BreakingBoard {
        fn port_out(&mut self, _port: u16, _data: &[u8]) {}

        fn port_in(&mut self, _port: u16, data: &mut [u8]) {
            data.fill(0xFF);
        }
    }

    impl Board for BreakingBoard {
        fn advance(&mut self, now_ns: u64) {
            self.now_ns = now_ns;
            while self.orders.front().is_some_and(|(at_ns, _)| *at_ns <= now_ns) {
                self.due.extend(self.orders.pop_front().map(|(_, order)| order));
            }
        }

        fn next_deadline_ns(&self) -> Option<u64> {
            let power = self.power_goes_at_ns.filter(|at_ns| *at_ns > self.now_ns);
            let order = self.orders.front().map(|(at_ns, _)| *at_ns);
            [power, order].into_iter().flatten().min()
        }

        fn interrupt_pending(&self) -> bool {
            false
        }

        fn acknowledge_interrupt(&mut self) -> Option<u8> {
            None
        }

        fn power_lost(&self) -> bool {
            self.power_goes_at_ns.is_some_and(|at_ns| self.now_ns >= at_ns)
        }

        fn clock_order(&mut self) -> Option<crate::ClockOrder> {
            self.due.pop_front()
        }
    }

    #[test]
    fn a_busy_guest_loses_its_power_at_the_work_the_cut_is_due_at() {
        // The power goes in the middle of the second stretch of work. A CPU that can be
        // stopped is stopped there, and that is where the run ends.
        let steps = vec![
            Step::Work(1_000),
            out(0x1000, COM1, b"a"),
            Step::Work(5_000),
            out(0x1001, COM1, b"b"),
            hlt(0x3000),
        ];
        let mut vcpu = ScriptedVcpu::new(steps).stopping();
        let mut board = BreakingBoard { power_goes_at_ns: Some(3_000), ..Default::default() };
        let mut clock = work_clock();
        let mut trace = Trace::new();
        let stop = run_limited(&mut vcpu, &mut board, &mut clock, &mut trace, Limits::exits(100));

        // One exit: the guest never got to its second write.
        assert_eq!(stop, Ok((Stop::PowerCut, 1)));
        assert_eq!(clock.now_ns(), 3_000);
        let last = trace.events().last().expect("the cut leaves a line");
        assert_eq!((last.kind.clone(), last.work), (ExitKind::PowerCut, 3_000));
        assert_eq!(trace.counts().get("power-cut"), Some(&1));
    }

    #[test]
    fn a_cpu_that_cannot_be_stopped_loses_its_power_at_its_next_exit() {
        let steps = vec![
            Step::Work(1_000),
            out(0x1000, COM1, b"a"),
            Step::Work(5_000),
            out(0x1001, COM1, b"b"),
            hlt(0x3000),
        ];
        let mut vcpu = ScriptedVcpu::new(steps);
        let mut board = BreakingBoard { power_goes_at_ns: Some(3_000), ..Default::default() };
        let mut clock = work_clock();
        let mut trace = Trace::new();
        let stop = run_limited(&mut vcpu, &mut board, &mut clock, &mut trace, Limits::exits(100));
        // The second write happened: the cut was seen when the guest came back from it.
        assert_eq!(stop, Ok((Stop::PowerCut, 2)));
        assert_eq!(trace.events().last().map(|event| event.work), Some(6_000));
    }

    #[test]
    fn a_power_cut_ends_the_wait_of_an_idle_guest() {
        // The guest halts with interrupts on, and no device will ever interrupt it. The
        // power cut is the next thing due, so the clock goes there, and the run ends as a
        // power cut and not as a halt.
        let mut vcpu = ScriptedVcpu::new(vec![Step::Interrupts { on: true }, hlt(0x2000)]);
        let mut board = BreakingBoard { power_goes_at_ns: Some(7_000_000), ..Default::default() };
        let mut clock = ManualClock::new();
        let mut trace = Trace::new();
        let stop = run(&mut vcpu, &mut board, &mut clock, &mut trace, 100);
        assert_eq!(stop, Ok(Stop::PowerCut));
        assert_eq!(clock.now_ns(), 7_000_000);
        assert_eq!(trace.events().last().map(|event| event.kind.clone()), Some(ExitKind::PowerCut));
    }

    #[test]
    fn a_machine_that_has_lost_its_power_runs_nothing_until_it_is_given_it_back() {
        // Running on without making the machine a cold one changes nothing: the board
        // still says that the power is gone.
        let mut vcpu = ScriptedVcpu::new(vec![out(0x1000, COM1, b"a"), hlt(0x3000)]);
        let mut board = BreakingBoard { power_goes_at_ns: Some(0), ..Default::default() };
        let mut trace = Trace::new();
        for _ in 0..2 {
            let stop = run(&mut vcpu, &mut board, &mut ManualClock::new(), &mut trace, 100);
            assert_eq!(stop, Ok(Stop::PowerCut));
        }
        assert_eq!(trace.counts().get("power-cut"), Some(&2));
        assert_eq!(trace.counts().get("out"), None);
    }

    #[test]
    fn a_jump_of_the_clock_happens_at_its_time_and_the_board_hears_of_it_at_once() {
        use crate::ClockOrder;
        // 1.5 microseconds of work, a write, the same again. The jump is due at 2.
        let steps = vec![
            Step::Work(1_500),
            out(0x1000, COM1, b"a"),
            Step::Work(1_500),
            out(0x1001, COM1, b"b"),
            hlt(0x3000),
        ];
        for stopping in [true, false] {
            let vcpu = ScriptedVcpu::new(steps.clone());
            let mut vcpu = if stopping { vcpu.stopping() } else { vcpu };
            let mut board = BreakingBoard::default();
            board.orders.push_back((2_000, ClockOrder::Jump { ns: 1_000_000 }));
            let mut clock = work_clock();
            let mut trace = Trace::new();
            let stop =
                run_limited(&mut vcpu, &mut board, &mut clock, &mut trace, Limits::exits(100));
            assert_eq!(stop, Ok((Stop::Halted, 3)), "stopping: {stopping}");
            // All the work, and the jump on top of it.
            assert_eq!(clock.now_ns(), 3_000 + 1_000_000);
            assert_eq!(clock.warp_ns(), 1_000_000);
            // The board was told the new time before the guest ran on.
            assert_eq!(board.now_ns, clock.now_ns());
        }
    }

    #[test]
    fn a_clock_told_to_run_fast_makes_the_same_work_take_longer() {
        use crate::ClockOrder;
        // Three stretches of the same work. The clock runs twice as fast for the second.
        let steps = vec![
            Step::Work(1_000),
            out(0x1000, COM1, b"a"),
            Step::Work(1_000),
            out(0x1001, COM1, b"b"),
            Step::Work(1_000),
            out(0x1002, COM1, b"c"),
            hlt(0x3000),
        ];
        let mut vcpu = ScriptedVcpu::new(steps).stopping();
        let mut board = BreakingBoard::default();
        board.orders.push_back((1_000, ClockOrder::Rate { ns: 2, per: 1 }));
        board.orders.push_back((3_000, ClockOrder::Rate { ns: 1, per: 1 }));
        let mut clock = work_clock();
        let mut trace = Trace::new();
        let stop = run_limited(&mut vcpu, &mut board, &mut clock, &mut trace, Limits::exits(100));
        assert_eq!(stop, Ok((Stop::Halted, 4)));
        // 1,000 and 2,000 and 1,000 nanoseconds, for 3,000 units of work, and no jump.
        assert_eq!((clock.now_ns(), clock.work(), clock.warp_ns()), (4_000, 3_000, 0));
    }
}
