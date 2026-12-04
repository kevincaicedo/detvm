//! Milestone M7, step 1: a CPU's state is saved and put back.
//!
//! A flat guest is run one exit at a time. At every exit the CPU is brought to a clean point
//! and saved, with the guest's memory and the board. Then every saved state is put back, in
//! turn, into the same CPU, and the guest is run on from there. Each time it must do exactly
//! what it did the first time from that point, and end in the same state. And the run that
//! was stopped and saved at every exit must be the run that never was.
//!
//! Memory is copied whole here: these guests have a megabyte or four. Copying only what
//! changed is a later step.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use detvm_core::guest::{CPUID, FlatImage, HELLO, HELLO64, MMIO, MMIO_ADDR, MSR, RAND, TSC};
use detvm_core::twin::Checkpoint;
use detvm_core::{
    Board, Exit, ExitKind, FirstBoard, Limits, PAGE, Stop, Trace, TraceEvent, Vcpu, VirtualClock,
    run_limited,
};
use detvm_kvm::{Counter, CpuState, Machine, Setup, cores_for_guests, flat_machine, on_cpu};

/// Far more exits than any of these guests causes.
const BUDGET: u64 = 100_000;

fn core() -> usize {
    cores_for_guests().expect("the kernel says where this thread may run")[0]
}

/// Whether this host's KVM hands the guest's time-stamp counter to the monitor. Without
/// that a guest that reads it reads the host's time, and no two runs of it are the same.
fn virtual_counter() -> bool {
    Counter::best_here().expect("KVM answers") == Counter::Virtual
}

/// One saved machine: the CPU, all of memory, the board, the clock, and how far the guest
/// had got.
struct Saved {
    cpu: CpuState,
    memory: Kept,
    board: FirstBoard,
    clock: VirtualClock,
    events: usize,
}

/// All of a guest's memory, kept as the pages that are not zeroes. These guests have a
/// megabyte or more and use a few pages of it, and one of them is saved at 2,500 points:
/// every byte of every one was 2.5 GB, which a small machine does not have. (The test
/// rig's machine killed this test for it.)
struct Kept {
    len: usize,
    pages: Vec<(usize, Vec<u8>)>,
}

impl Kept {
    fn of(memory: &[u8]) -> Self {
        let pages = memory
            .chunks(PAGE)
            .enumerate()
            .filter(|(_, page)| page.iter().any(|byte| *byte != 0))
            .map(|(number, page)| (number, page.to_vec()))
            .collect();
        Self { len: memory.len(), pages }
    }

    /// Every byte again.
    fn whole(&self) -> Vec<u8> {
        let mut memory = vec![0; self.len];
        for (number, page) in &self.pages {
            memory[number * PAGE..][..page.len()].copy_from_slice(page);
        }
        memory
    }
}

/// Where a run ended: why, and the state it left.
#[derive(Debug, PartialEq, Eq)]
struct End {
    stop: Stop,
    state: Checkpoint,
    memory: Vec<u8>,
    console: Vec<u8>,
}

fn machine_for(guest: &FlatImage) -> Machine {
    let setup = Setup::best_here().expect("KVM answers");
    flat_machine(&guest.image(), guest.mode, setup)
        .unwrap_or_else(|error| panic!("could not make a machine for `{}`: {error}", guest.name))
}

/// Runs the guest to its stop, and keeps every event.
fn run_on(
    machine: &mut Machine,
    board: &mut FirstBoard,
    clock: &mut VirtualClock,
    trace: &mut Trace,
) -> End {
    let (stop, _) =
        run_limited(&mut machine.vcpu, board, clock, trace, Limits::exits(BUDGET)).expect("a run");
    End {
        stop,
        state: Checkpoint::take(&machine.vcpu, board, clock, 0, 0).expect("the state"),
        memory: machine.vcpu.vm().ram().to_vec(),
        console: board.console().to_vec(),
    }
}

/// The guest run with nothing done to it.
fn untouched(guest: &FlatImage) -> (Vec<TraceEvent>, End) {
    let mut machine = machine_for(guest);
    let (mut board, mut clock, mut trace) = (FirstBoard::new(), machine.clock(), Trace::new());
    let end = run_on(&mut machine, &mut board, &mut clock, &mut trace);
    (trace.events().to_vec(), end)
}

/// The whole test for one guest: see the top of this file.
fn saved_at_every_exit(guest: &FlatImage) {
    let (plain_events, plain_end) = untouched(guest);

    let mut machine = machine_for(guest);
    let (mut board, mut clock, mut trace) = (FirstBoard::new(), machine.clock(), Trace::new());
    let mut saved = Vec::new();
    let stop = loop {
        // A clean point, or one more exit to get to one.
        if machine.vcpu.settle().expect("a clean point") {
            saved.push(Saved {
                cpu: machine.vcpu.save().expect("the CPU's state"),
                memory: Kept::of(&machine.vcpu.vm().ram().to_vec()),
                board: board.clone(),
                clock,
                events: trace.len(),
            });
        }
        let (stop, _) =
            run_limited(&mut machine.vcpu, &mut board, &mut clock, &mut trace, Limits::exits(1))
                .expect("a run");
        if stop != Stop::ExitLimit {
            break stop;
        }
    };
    let end = End {
        stop,
        state: Checkpoint::take(&machine.vcpu, &board, &clock, 0, 0).expect("the state"),
        memory: machine.vcpu.vm().ram().to_vec(),
        console: board.console().to_vec(),
    };
    let events = trace.events().to_vec();

    // Saving at every exit changed nothing.
    assert_eq!(events, plain_events, "`{}`: the run that was saved at every exit", guest.name);
    assert_eq!(end, plain_end, "`{}`: where the saved run ended", guest.name);
    // Every one of these guests is at a clean point after every exit. `mmio` has one: its
    // first exit ends the run.
    assert_eq!(saved.len(), events.len().max(1), "`{}`: the points it was saved at", guest.name);

    // Every saved state, put back into the same CPU: first the latest, back to the first,
    // and then forward again, so that the CPU is taken both ways through its own past.
    //
    // From each point the guest runs to its end, so the work grows with the square of the
    // guest's exits: six million exits for the guest that prints its CPUID, which has
    // 2,500. On a CPU that is twenty seconds. In an emulated machine, where an exit costs a
    // hundred times as much, it is a quarter of an hour, so a slow host (the test rig says
    // it is one) puts that guest back at every thirteenth of its points. Its exits are the
    // same few kinds over and over, and the shorter guests keep every point everywhere.
    let step = if saved.len() > 1000 && std::env::var_os("DETVM_SLOW_HOST").is_some() {
        eprintln!(
            "note: `{}` is put back at every thirteenth of its {} points: DETVM_SLOW_HOST is set",
            guest.name,
            saved.len()
        );
        13
    } else {
        1
    };
    let chosen = |index: &usize| index.is_multiple_of(step) || index + 1 == saved.len();
    let backwards = (0..saved.len()).rev();
    let forwards = 0..saved.len();
    for index in backwards.chain(forwards).filter(chosen) {
        let from = &saved[index];
        machine.vcpu.restore(&from.cpu).expect("the state put back");
        machine.vcpu.vm().ram().write(0, &from.memory.whole()).expect("memory put back");
        let (mut board, mut clock, mut trace) = (from.board.clone(), from.clock, Trace::new());

        // What was put back is what was saved, piece for piece.
        let again = machine.vcpu.save().expect("the CPU's state, read again");
        let (now, then) = (format!("{again:?}"), format!("{:?}", from.cpu));
        if now != then {
            let at = now.bytes().zip(then.bytes()).take_while(|(a, b)| a == b).count();
            let from_byte = at.saturating_sub(300);
            panic!(
                "`{}`: the CPU after its state of point {index} was put back differs:\n now: \
                 …{}\nthen: …{}",
                guest.name,
                &now[from_byte..(at + 200).min(now.len())],
                &then[from_byte..(at + 200).min(then.len())],
            );
        }

        let again = run_on(&mut machine, &mut board, &mut clock, &mut trace);
        assert_eq!(
            trace.events(),
            &events[from.events..],
            "`{}`: what the guest did from point {index} on",
            guest.name
        );
        assert_eq!(again, end, "`{}`: where the run from point {index} ended", guest.name);
    }
}

#[test]
fn a_saved_cpu_goes_on_as_if_it_had_never_stopped() {
    on_cpu(core(), || {
        for guest in [HELLO, MMIO, HELLO64, MSR, CPUID] {
            saved_at_every_exit(&guest);
        }
        Ok(())
    })
    .expect("a thread");
}

#[test]
fn so_does_a_guest_that_reads_the_counter_and_one_that_faults() {
    on_cpu(core(), || {
        if virtual_counter() {
            saved_at_every_exit(&TSC);
        } else {
            eprintln!(
                "note: this host's KVM has no detvm patch, so a guest reads the host's \
                 counter and no two runs of it are the same. That guest is left out."
            );
        }
        // The guest that asks for hardware random numbers gets a fault for each on an
        // Intel host. AMD's virtualization cannot take the two instructions away: the
        // guest gets its numbers there and prints others in every run (milestone M2). The
        // test rig's emulated CPU is such a host, and this test was red there until it
        // asked.
        if machine_for(&RAND).host.intel {
            saved_at_every_exit(&RAND);
        } else {
            eprintln!(
                "note: this host is not an Intel one and cannot make RDRAND and RDSEED fault, \
                 so no two runs of the guest that tries them are the same. That guest is \
                 left out."
            );
        }
        Ok(())
    })
    .expect("a thread");
}

/// Sixteen-bit code that copies three bytes from above the end of memory, where a device's
/// registers would be, to address 0x2000, with one instruction: a repeated `movsb`. Then
/// it halts.
///
/// The CPU cannot read there, so KVM executes the instruction itself, and every byte is an
/// exit to the monitor. Only the first of them comes out of the guest. The other two come
/// out of KVM, when it is handed a byte and goes on with the instruction.
const COPY_FROM_A_DEVICE: &[u8] = &[
    0xb8, 0xff, 0xff, // mov ax, 0xffff
    0x8e, 0xd8, // mov ds, ax        the data segment starts at 0xffff0
    0xbe, 0x10, 0x00, // mov si, 0x10      0xffff0 + 0x10 = 0x100000
    0xbf, 0x00, 0x20, // mov di, 0x2000
    0xb9, 0x03, 0x00, // mov cx, 3
    0xfc, // cld
    0xf3, 0xa4, // rep movsb
    0xf4, // hlt
];

/// Runs [`COPY_FROM_A_DEVICE`] to its halt, answering each read with the next of `bytes`.
/// Returns the addresses the guest read, and for every exit whether the CPU was at a clean
/// point before it, when `settle` asks for that.
fn copy_from_a_device(
    machine: &mut Machine,
    bytes: [u8; 3],
    settle: bool,
) -> Result<(Vec<u64>, Vec<bool>), detvm_kvm::Error> {
    let (mut reads, mut clean) = (Vec::new(), Vec::new());
    loop {
        if settle {
            clean.push(machine.vcpu.settle()?);
        }
        match machine.vcpu.run(None)?.1 {
            Exit::MmioRead { addr, data } => {
                data.fill(bytes[reads.len()]);
                reads.push(addr);
            }
            Exit::Hlt => return Ok((reads, clean)),
            Exit::Interrupted => {}
            other => panic!("an exit nobody expected: {other:?}"),
        }
    }
}

#[test]
fn an_instruction_that_goes_on_to_another_exit_is_not_a_clean_point() {
    on_cpu(core(), || {
        let setup = Setup::best_here()?;
        let mut machine = flat_machine(COPY_FROM_A_DEVICE, detvm_core::guest::Mode::Real, setup)?;
        let addresses = [MMIO_ADDR, MMIO_ADDR + 1, MMIO_ADDR + 2];
        let copied = |machine: &Machine| machine.vcpu.vm().ram().to_vec()[0x2000..0x2003].to_vec();

        assert!(machine.vcpu.settle()?);
        let start = (machine.vcpu.save()?, machine.vcpu.vm().ram().to_vec());

        // Before the guest ran: clean. After the first byte and after the second the
        // instruction goes on to its next exit, which waits. After the third it is over.
        let (reads, clean) = copy_from_a_device(&mut machine, *b"abc", true)?;
        assert_eq!(reads, addresses);
        assert_eq!(clean, [true, false, false, true]);
        assert_eq!(copied(&machine), b"abc");

        // The same guest again, not settled: the same three exits.
        machine.vcpu.restore(&start.0)?;
        machine.vcpu.vm().ram().write(0, &start.1)?;
        let (reads, _) = copy_from_a_device(&mut machine, *b"def", false)?;
        assert_eq!(reads, addresses);
        assert_eq!(copied(&machine), b"def");

        // And a state put back while the instruction is half done: the half is given up,
        // and the guest starts the instruction again from its saved registers.
        machine.vcpu.restore(&start.0)?;
        machine.vcpu.vm().ram().write(0, &start.1)?;
        assert!(
            matches!(machine.vcpu.run(None)?.1, Exit::MmioRead { addr, .. } if addr == MMIO_ADDR)
        );
        machine.vcpu.restore(&start.0)?;
        machine.vcpu.vm().ram().write(0, &start.1)?;
        let (reads, _) = copy_from_a_device(&mut machine, *b"ghi", false)?;
        assert_eq!(reads, addresses);
        assert_eq!(copied(&machine), b"ghi");
        Ok(())
    })
    .expect("a guest that copies from a device with one instruction");
}

#[test]
fn a_state_is_not_read_away_from_a_clean_point() {
    on_cpu(core(), || {
        let mut machine = machine_for(&HELLO);
        assert!(machine.vcpu.save().is_err(), "a CPU that was never settled gave its state");
        assert!(machine.vcpu.settle()?);
        assert!(machine.vcpu.save().is_ok());
        // One exit later the clean point is behind the guest.
        let (mut board, mut clock, mut trace) = (FirstBoard::new(), machine.clock(), Trace::new());
        let (stop, _) =
            run_limited(&mut machine.vcpu, &mut board, &mut clock, &mut trace, Limits::exits(1))?;
        assert_eq!(stop, Stop::ExitLimit);
        assert!(matches!(trace.events()[0].kind, ExitKind::PortOut { .. }));
        assert!(machine.vcpu.save().is_err(), "a CPU in the middle of a port write gave its state");
        Ok(())
    })
    .expect("a thread");
}

/// At a clean point the kernel has moved the guest past its last instruction, and the run
/// loop must not see that: it writes the instruction pointer into the trace when it hands
/// the guest an interrupt, and a run with a snapshot in it has to write what the run
/// without writes. Found by a run of the database with a snapshot every 5 ms, in which one
/// such line was three bytes off (milestone M7).
#[test]
fn the_run_loop_sees_the_registers_of_the_last_exit_while_the_cpu_stands_at_a_clean_point() {
    on_cpu(core(), || {
        let mut machine = machine_for(&HELLO);
        let (mut board, mut clock, mut trace) = (FirstBoard::new(), machine.clock(), Trace::new());
        let one_exit =
            |machine: &mut Machine, board: &mut FirstBoard, clock: &mut _, trace: &mut _| {
                run_limited(&mut machine.vcpu, board, clock, trace, Limits::exits(1)).map(|_| ())
            };
        one_exit(&mut machine, &mut board, &mut clock, &mut trace)?;
        assert!(matches!(trace.events()[0].kind, ExitKind::PortOut { .. }));

        // In the middle of the port write the pointer is on the instruction.
        let at_exit = machine.vcpu.regs()?;
        assert_eq!(at_exit.rip, trace.events()[0].rip);
        assert_eq!(machine.vcpu.regs_now()?, at_exit);

        // At the clean point the kernel has finished the instruction. The state says so,
        // and the run loop goes on being told what the exit left.
        assert!(machine.vcpu.settle()?);
        let saved = machine.vcpu.save()?;
        assert!(saved.rip() > at_exit.rip, "the instruction was not finished");
        assert_eq!(machine.vcpu.regs_now()?.rip, saved.rip());
        assert_eq!(machine.vcpu.regs()?, at_exit);

        // Once the guest has run, both are the next exit's. This guest writes from a loop,
        // so the pointer is on the same instruction again, and other registers have moved.
        one_exit(&mut machine, &mut board, &mut clock, &mut trace)?;
        let next = machine.vcpu.regs()?;
        assert_eq!(next.rip, trace.events()[1].rip);
        assert_ne!(next, at_exit);
        assert_eq!(machine.vcpu.regs_now()?, next);

        // Put back, the CPU answers as it did when the state was saved: the snapshot's own
        // last exit, not the one this CPU came from.
        machine.vcpu.restore(&saved)?;
        assert_eq!(machine.vcpu.regs()?, at_exit);
        assert_eq!(machine.vcpu.regs_now()?.rip, saved.rip());
        Ok(())
    })
    .expect("a thread");
}

/// KVM goes on reporting the number and the error code of the last exception it queued,
/// long after the guest has taken it: see `KvmVcpu::defined_events`. Those leftovers are
/// not state, and they follow what the host did as much as what the guest did. A restore
/// in a virtual machine on the reference box found that. With no exception waiting and
/// none on its way, a saved state and the state hash hold none.
///
/// The guest here is refused a model-specific register, which is an exception that KVM
/// queues itself, so the leftover is there on every host.
#[test]
fn an_exception_the_guest_has_taken_is_not_in_its_state() {
    on_cpu(core(), || {
        let mut machine = machine_for(&MSR);
        let (mut board, mut clock, mut trace) = (FirstBoard::new(), machine.clock(), Trace::new());
        let mut waiting = 0;
        let mut after = 0;
        loop {
            let (stop, _) = run_limited(
                &mut machine.vcpu,
                &mut board,
                &mut clock,
                &mut trace,
                Limits::exits(1),
            )?;
            if machine.vcpu.settle()? {
                let text = format!("{:?}", machine.vcpu.save()?);
                let field = |name: &str| {
                    let from = text.find(name).expect("the field is in the state") + name.len();
                    text[from..]
                        .split([',', ' ', '}'])
                        .find(|word| !word.is_empty())
                        .map(str::to_owned)
                };
                let there = field("exception_injected:") != Some("0".to_owned())
                    || field("exception_pending:") != Some("0".to_owned());
                if there {
                    // The fault for the refused register, on its way to the guest.
                    waiting += 1;
                    assert_eq!(field("exception_nr:"), Some("13".to_owned()), "{text}");
                } else {
                    after += usize::from(waiting > 0);
                    for name in
                        ["exception_nr:", "exception_has_error_code:", "exception_error_code:"]
                    {
                        assert_eq!(field(name), Some("0".to_owned()), "{name} in {text}");
                    }
                }
            }
            if stop != Stop::ExitLimit {
                break;
            }
        }
        assert!(waiting > 0, "the guest was never refused a register");
        assert!(after > 0, "no state was read after a fault had been taken");
        Ok(())
    })
    .expect("a thread");
}

/// Sixty-four-bit code that loads the null selector into three segment registers, calls
/// the monitor, and halts. A segment loaded that way is one the CPU marks as not usable.
const NULL_SEGMENTS: &[u8] = &[
    0x31, 0xc0, // xor eax, eax
    0x8e, 0xd8, // mov ds, eax
    0x8e, 0xc0, // mov es, eax
    0x8e, 0xe8, // mov gs, eax
    0xe6, 0x80, // out 0x80, al
    0xf4, // hlt
];

/// A segment that is not usable has a type the CPU does not define, and KVM changes it
/// when a state is put back: see `KvmVcpu::defined_sregs`. A Linux guest's first restore
/// found this. The state hash and the saved state leave that one field out, and with that
/// the CPU that was put back is the CPU that was saved.
#[test]
fn segments_that_are_not_usable_come_back_as_they_were_saved() {
    on_cpu(core(), || {
        let setup = Setup::best_here()?;
        let mut machine = flat_machine(NULL_SEGMENTS, detvm_core::guest::Mode::Long, setup)?;
        let (board, clock) = (FirstBoard::new(), machine.clock());
        assert!(matches!(machine.vcpu.run(None)?.1, Exit::PortOut { port: 0x80, .. }));
        assert!(machine.vcpu.settle()?);
        let saved = machine.vcpu.save()?;
        let memory = machine.vcpu.vm().ram().to_vec();
        let hashes = Checkpoint::take(&machine.vcpu, &board, &clock, 0, 0)?;
        // The guest did load the null selector: three of its segments are not usable.
        let text = format!("{saved:?}");
        assert_eq!(text.matches("unusable: 1").count(), 3, "{text}");

        machine.vcpu.restore(&saved)?;
        machine.vcpu.vm().ram().write(0, &memory)?;
        assert_eq!(format!("{:?}", machine.vcpu.save()?), text);
        assert_eq!(Checkpoint::take(&machine.vcpu, &board, &clock, 0, 0)?, hashes);
        // And it goes on to its halt.
        assert!(matches!(machine.vcpu.run(None)?.1, Exit::Hlt));
        Ok(())
    })
    .expect("a guest with null segments");
}
