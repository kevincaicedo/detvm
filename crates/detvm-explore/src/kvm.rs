//! The real thing: machines under KVM, for the orchestrator.
//!
//! The pieces are milestone M7's: a recorded run in bursts, snapshots taken and put back
//! in place, a sealed snapshot and its branches. This module puts one door in front of
//! them, the two traits of [`crate::engine`].
//!
//! What it does not know is how the guest's first machine is made: which kernel, which
//! devices, which seeds. That is a [`Guest`], and whoever starts a campaign brings one.

use std::sync::Arc;

use detvm_core::twin::{Hash, PartHash};
use detvm_core::{PAGE, Recorder, Recording, RunRecord, Seeds, Stop, Vcpu as _, VirtualClock};
use detvm_devices::PcBoard;
use detvm_kvm::{Error, Setup, StallGuard, check_memory, pin_to_cpu};
use detvm_snap::{Forget, Sealed, Snapshot, Snapshots};

use crate::engine::{Engine, Machine, Point, Seen};

/// A guest's first machine, as it stands before its first instruction.
#[derive(Debug)]
pub struct Started {
    /// The VM and its CPU.
    pub machine: detvm_kvm::Machine,
    /// The board, with the guest's devices.
    pub board: PcBoard,
    /// The clock.
    pub clock: VirtualClock,
}

/// What a campaign runs: how to make the guest's first machine, and how its runs are
/// recorded.
pub trait Guest: Send + Sync + 'static {
    /// Makes the guest's machine, new, on the calling thread, which stays on CPU `cpu`.
    ///
    /// # Errors
    ///
    /// Fails when KVM fails, or when the guest cannot be loaded.
    fn start(&self, cpu: usize) -> Result<Started, Error>;

    /// What a machine of this guest is set up with. A branch's machine has to be made the
    /// way the first one was.
    ///
    /// # Errors
    ///
    /// Fails when the host cannot be asked what it can do.
    fn setup(&self) -> Result<Setup, Error>;

    /// How a run is recorded: the length of a burst, what is kept.
    fn recording(&self) -> Recording;

    /// A guard against a guest that never exits, for a machine that is about to run.
    ///
    /// # Errors
    ///
    /// Fails when the guard cannot be set up.
    fn guard(&self, _machine: &detvm_kvm::Machine) -> Result<Option<StallGuard>, Error> {
        Ok(None)
    }

    /// Whether the end of every run reads all of the guest's memory once, to check the
    /// hash that was kept page by page along the run. That costs the time to hash what
    /// the guest's memory holds, at every run, whatever the run's length.
    fn checks_memory(&self) -> bool {
        true
    }

    /// Adds to a run's record what only the guest's maker knows how to read off the
    /// machine, such as the content of its disks.
    fn finish(&self, _record: &mut RunRecord, _machine: &detvm_kvm::Machine, _board: &PcBoard) {}
}

/// The engine that runs a [`Guest`] under KVM.
#[derive(Debug)]
pub struct OnKvm<G> {
    guest: Arc<G>,
}

impl<G: Guest> OnKvm<G> {
    /// An engine for `guest`.
    #[must_use]
    pub fn new(guest: G) -> Self {
        Self { guest: Arc::new(guest) }
    }

    /// The guest.
    #[must_use]
    pub fn guest(&self) -> &G {
        &self.guest
    }
}

/// A machine under KVM with its board, its clock and its recording.
pub struct KvmMachine<G> {
    // The guard first: it must be gone before the CPU it watches.
    _guard: Option<StallGuard>,
    machine: detvm_kvm::Machine,
    board: PcBoard,
    clock: VirtualClock,
    recorder: Recorder,
    snapshots: Snapshots,
    guest: Arc<G>,
}

impl<G: Guest> Machine for KvmMachine<G> {
    type Snapshot = Snapshot;
    type Record = RunRecord;
    type Error = Error;

    fn burst(&mut self) -> Result<Option<Stop>, Error> {
        self.recorder.burst(&mut self.machine.vcpu, &mut self.board, &mut self.clock)
    }

    fn point(&self) -> Point {
        Point {
            now_ns: self.board.now_ns(),
            work: self.machine.vcpu.work(),
            exits: self.recorder.exits(),
            idle_ns: self.clock.warp_ns(),
        }
    }

    fn seen(&self) -> Seen {
        let dst = &self.board.dst;
        let (held, failed) = dst.assertions().values().fold((0, 0), |(held, failed), verdicts| {
            (held + verdicts.passed, failed + verdicts.failed)
        });
        Seen {
            setup_complete: dst.setup_complete_ns().is_some(),
            lines: dst.journal().len() as u64,
            held,
            failed,
            exit_code: dst.exit_code(),
        }
    }

    fn said(&self, from: u64) -> Vec<String> {
        let journal = self.board.dst.journal().to_vec();
        let from = usize::try_from(from).unwrap_or(usize::MAX).min(journal.len());
        // A line of the journal begins with its time, `t=N`. What was said comes after.
        journal[from..]
            .iter()
            .map(|line| line.split_once(' ').map_or(line.as_str(), |(_, said)| said).to_owned())
            .collect()
    }

    fn snapshot(&mut self) -> Result<Option<Snapshot>, Error> {
        let taken = self.snapshots.take(
            &mut self.machine.vcpu,
            &self.board,
            &self.clock,
            &self.recorder,
        )?;
        Ok(taken.map(|taken| taken.snapshot))
    }

    fn restore(&mut self, to: &Snapshot, seeds: Option<Seeds>) -> Result<(), Error> {
        let with_seeds;
        let to = match seeds {
            Some(seeds) => {
                with_seeds = to.with_seeds(seeds);
                &with_seeds
            }
            None => to,
        };
        self.snapshots.restore(
            to,
            &mut self.machine.vcpu,
            &mut self.board,
            &mut self.clock,
            &mut self.recorder,
            Forget::default(),
        )?;
        Ok(())
    }

    fn finish(self, stop: Stop) -> Result<RunRecord, Error> {
        let mut record =
            self.recorder.finish(stop, &self.machine.vcpu, &self.board, &self.clock)?;
        // The hash of memory was kept page by page along the run. Here all of memory is
        // read once and the two are compared: a page that changed behind the lists'
        // backs would show.
        if self.guest.checks_memory() {
            check_memory(&self.machine.vcpu)?;
        }
        self.guest.finish(&mut record, &self.machine, &self.board);
        Ok(record)
    }
}

impl<G: Guest> Engine for OnKvm<G> {
    type Machine = KvmMachine<G>;
    type Snapshot = Snapshot;
    type Sealed = Sealed;
    type Record = RunRecord;
    type Error = Error;

    fn boot(&self, cpu: usize) -> Result<KvmMachine<G>, Error> {
        pin_to_cpu(cpu)?;
        let Started { machine, board, clock } = self.guest.start(cpu)?;
        Ok(KvmMachine {
            _guard: self.guest.guard(&machine)?,
            recorder: Recorder::new(self.guest.recording()),
            snapshots: Snapshots::of(&machine.vcpu),
            machine,
            board,
            clock,
            guest: Arc::clone(&self.guest),
        })
    }

    fn seal(&self, snapshot: &Snapshot) -> Result<Sealed, Error> {
        snapshot.seal()
    }

    fn branch(
        &self,
        from: &Sealed,
        cpu: usize,
        seeds: Option<Seeds>,
    ) -> Result<KvmMachine<G>, Error> {
        pin_to_cpu(cpu)?;
        let branch = from.branch(self.guest.setup()?, seeds)?;
        Ok(KvmMachine {
            _guard: self.guest.guard(&branch.machine)?,
            recorder: Recorder::from_mark(self.guest.recording(), &branch.mark),
            machine: branch.machine,
            board: branch.board,
            clock: branch.clock,
            snapshots: branch.snapshots,
            guest: Arc::clone(&self.guest),
        })
    }

    fn size(&self, sealed: &Sealed) -> u64 {
        (sealed.memory().held_pages() * PAGE) as u64
    }

    fn fingerprint(&self, record: &RunRecord) -> Hash {
        // The state at the end, piece by piece, and how the run got there. Not the trace
        // and not the state hashes along the way: a branch's record holds those from its
        // snapshot on, and a boot's from the boot.
        let mut said = format!("{}\n{}\n", record.stop, record.end);
        for byte in record.end.parts.iter().flat_map(|part| part.hash) {
            said.push_str(&format!("{byte:02x}"));
        }
        PartHash::of("the end of a run", said.as_bytes()).hash
    }
}
