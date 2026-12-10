//! The real thing: machines under KVM, for the orchestrator.
//!
//! The pieces are milestone M7's: a recorded run in bursts, snapshots taken and put back
//! in place, a sealed snapshot and its branches. This module puts one door in front of
//! them, the two traits of [`crate::engine`].
//!
//! What it does not know is how the guest's first machine is made: which kernel, which
//! devices, which seeds. That is a [`Guest`], and whoever starts a campaign brings one.

use std::sync::{Arc, OnceLock};

use detvm_core::twin::{Hash, PartHash};
use detvm_core::{
    Fault, Menu, PAGE, Recorder, Recording, RunRecord, Seeds, Stop, Vcpu as _, VirtualClock,
};
use detvm_devices::PcBoard;
use detvm_kvm::{Error, Setup, StallGuard, check_memory, pin_to_cpu};
pub use detvm_snap::Forget;
use detvm_snap::{Sealed, Snapshot, Snapshots};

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

    /// What the faults of a run are drawn from, when the campaign plants any (milestone
    /// M9). A run that is given seeds gets the schedule its fourth seed draws from this
    /// menu, for the guest's time from where the run begins.
    fn menu(&self) -> Option<&Menu> {
        None
    }

    /// Whether a run of this guest can meet a power cut: one that its menu can draw, or
    /// one that was planted in the first machine. The first machine is then saved before
    /// its first instruction, which is what the power comes back to.
    fn power_cuts(&self) -> bool {
        self.menu().is_some_and(Menu::has_power_cuts)
    }
}

/// The engine that runs a [`Guest`] under KVM.
#[derive(Debug)]
pub struct OnKvm<G> {
    guest: Arc<G>,
    /// What a machine keeps of its last run when it is used for another: a planted leak.
    stale: Forget,
    /// The guest's machine before its first instruction: what a power cut comes back to.
    /// Kept from the first machine that is booted, when the guest's runs can meet one.
    cold: OnceLock<Arc<Snapshot>>,
}

impl<G: Guest> OnKvm<G> {
    /// An engine for `guest`.
    #[must_use]
    pub fn new(guest: G) -> Self {
        Self { guest: Arc::new(guest), stale: Forget::Nothing, cold: OnceLock::new() }
    }

    /// Plants a leak: a machine that is used for a second run keeps `stale` of its first,
    /// as if putting a snapshot into a used machine had forgotten that piece. With the
    /// timer chip, a run then depends on which run its worker did before it, and that is
    /// the host's doing. Only a check that a campaign is the same campaign twice should
    /// call this.
    #[must_use]
    pub fn keeping(mut self, stale: Forget) -> Self {
        self.stale = stale;
        self
    }

    /// The guest.
    #[must_use]
    pub fn guest(&self) -> &G {
        &self.guest
    }

    /// The faults of a run with `seeds` that begins at `from_ns` of the guest's time.
    fn faults(&self, seeds: Option<Seeds>, from_ns: u64) -> Vec<Fault> {
        match (seeds, self.guest.menu()) {
            (Some(seeds), Some(menu)) => menu.draw(seeds.faults, from_ns),
            _ => Vec::new(),
        }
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
    /// What a power cut comes back to: see [`OnKvm`].
    cold: Option<Arc<Snapshot>>,
}

impl<G: Guest> KvmMachine<G> {
    /// Puts `to` into the machine, with other seeds if there are any, and with the
    /// faults that those seeds draw from the guest's menu if it has one.
    fn put_back(
        &mut self,
        to: &Snapshot,
        seeds: Option<Seeds>,
        forget: Forget,
    ) -> Result<(), Error> {
        let with_seeds;
        let to = match seeds {
            Some(seeds) => {
                let faults = match self.guest.menu() {
                    Some(menu) => menu.draw(seeds.faults, to.now_ns()),
                    None => Vec::new(),
                };
                with_seeds = to.with_seeds(seeds).planted(&faults);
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
            forget,
        )?;
        Ok(())
    }
}

impl<G: Guest> Machine for KvmMachine<G> {
    type Snapshot = Snapshot;
    type Record = RunRecord;
    type Error = Error;

    fn burst(&mut self) -> Result<Option<Stop>, Error> {
        let stop = self.recorder.burst(&mut self.machine.vcpu, &mut self.board, &mut self.clock)?;
        // A power cut is not the end of a run: the machine boots again with what its
        // disks kept, and the run goes on. Without a cold machine to come back to, it is
        // the end.
        if stop == Some(Stop::PowerCut)
            && let Some(cold) = &self.cold
        {
            self.snapshots.power_cycle(
                cold,
                &mut self.machine.vcpu,
                &mut self.board,
                &mut self.clock,
                &mut self.recorder,
            )?;
            return Ok(None);
        }
        Ok(stop)
    }

    fn jumped_ns(&self) -> u64 {
        self.board.jumped_ns()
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
        self.put_back(to, seeds, Forget::Nothing)
    }

    fn finish(&mut self, stop: Stop) -> Result<RunRecord, Error> {
        // The recording ends here. The machine gets a new one, which begins wherever the
        // machine is put next.
        let recorder = std::mem::replace(&mut self.recorder, Recorder::new(self.guest.recording()));
        let mut record = recorder.finish(stop, &self.machine.vcpu, &self.board, &self.clock)?;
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
        let Started { mut machine, board, clock } = self.guest.start(cpu)?;
        let recorder = Recorder::new(self.guest.recording());
        let mut snapshots = Snapshots::of(&machine.vcpu);
        // What a power cut comes back to: this machine, before its first instruction.
        // Every machine of the guest is this one then, so the first one's is kept for
        // all the branches.
        let cold = if self.guest.power_cuts() {
            let taken = snapshots.take(&mut machine.vcpu, &board, &clock, &recorder)?;
            let cold = taken.map(|taken| Arc::new(taken.snapshot)).ok_or(Error::Unsettled(
                "a machine that has not run could not be saved for its power cuts",
            ))?;
            Some(Arc::clone(self.cold.get_or_init(|| cold)))
        } else {
            None
        };
        Ok(KvmMachine {
            _guard: self.guest.guard(&machine)?,
            recorder,
            snapshots,
            machine,
            board,
            clock,
            guest: Arc::clone(&self.guest),
            cold,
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
        let faults = self.faults(seeds, from.snapshot().now_ns());
        let branch = from.branch(self.guest.setup()?, seeds, &faults)?;
        Ok(KvmMachine {
            _guard: self.guest.guard(&branch.machine)?,
            recorder: Recorder::from_mark(self.guest.recording(), &branch.mark),
            machine: branch.machine,
            board: branch.board,
            clock: branch.clock,
            snapshots: branch.snapshots,
            guest: Arc::clone(&self.guest),
            cold: self.cold.get().cloned(),
        })
    }

    fn rebase(
        &self,
        machine: &mut KvmMachine<G>,
        from: &Sealed,
        seeds: Option<Seeds>,
    ) -> Result<(), Error> {
        // A snapshot can be put into any machine of the guest, whatever that machine did
        // before: the pages that differ between where it stands and the snapshot are
        // written, and nothing else of memory is touched. The machine's recording was
        // ended with its last run, so the new one begins at the snapshot, as a branch's.
        if machine.cold.is_none() {
            machine.cold = self.cold.get().cloned();
        }
        machine.put_back(from.snapshot(), seeds, self.stale)
    }

    fn size(&self, sealed: &Sealed) -> u64 {
        (sealed.memory().held_pages() * PAGE) as u64
    }

    fn fingerprint(&self, record: &RunRecord) -> Hash {
        end_of(record)
    }
}

/// The fingerprint of a campaign's run: how it ended, where, and the state at the end,
/// piece by piece. Not the trace and not the state hashes along the way: a branch's
/// record holds those from its snapshot on, and a boot's from the boot.
///
/// A disk is one of the pieces. Its piece is not a hash over its content, which would
/// mean reading all of it for every run, but over its history: every write with where it
/// went and what it held, every flush, every power cut with what became of each write.
/// From the same image, the same history is the same content.
fn end_of(record: &RunRecord) -> Hash {
    let mut said = format!("{}\n{}\n", record.stop, record.end);
    for byte in record.end.parts.iter().flat_map(|part| part.hash) {
        said.push_str(&format!("{byte:02x}"));
    }
    PartHash::of("the end of a run", said.as_bytes()).hash
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use detvm_core::scripted::ScriptedVcpu;
    use detvm_core::{Seed, VecMemory};
    use detvm_devices::{Devices, Disk};

    use super::*;

    /// The record of a machine that did nothing, with one disk that took `writes`.
    fn with_disk(writes: &[(u64, &[u8])], flushed: bool) -> RunRecord {
        let mut disk = Disk::blank(1 << 20).expect("whole sectors");
        for (offset, bytes) in writes {
            assert!(disk.write(*offset, bytes));
        }
        if flushed {
            disk.made_durable(disk.mark());
        }
        let devices = Devices { disks: vec![disk], ..Devices::none(Seed(1)) };
        let board = PcBoard::with_devices(Rc::new(VecMemory::new(4096)), devices);
        let recorder = Recorder::new(Recording::every(100, 1));
        recorder
            .finish(Stop::Halted, &ScriptedVcpu::new([]), &board, &VirtualClock::new())
            .expect("a scripted CPU's state can be read")
    }

    /// M8 left open whether a run's fingerprint covers a disk. It does: two runs that
    /// end in the same place with the same CPU, memory and devices, and with one other
    /// byte on a disk, are two runs to a campaign.
    #[test]
    fn the_fingerprint_of_a_run_covers_what_its_disk_was_sent() {
        let one = with_disk(&[(0, b"first"), (4096, b"second")], false);
        assert_eq!(end_of(&one), end_of(&with_disk(&[(0, b"first"), (4096, b"second")], false)));

        // Another byte, another place, another order, one write less, and a flush.
        for (what, other) in [
            ("another byte", with_disk(&[(0, b"first"), (4096, b"secone")], false)),
            ("another place", with_disk(&[(0, b"first"), (8192, b"second")], false)),
            ("another order", with_disk(&[(4096, b"second"), (0, b"first")], false)),
            ("a write less", with_disk(&[(0, b"first")], false)),
            ("a flush", with_disk(&[(0, b"first"), (4096, b"second")], true)),
        ] {
            assert_ne!(end_of(&one), end_of(&other), "{what}");
            // And the disk's piece is the only one that differs.
            let differing: Vec<&str> = one
                .end
                .parts
                .iter()
                .zip(&other.end.parts)
                .filter(|(a, b)| a.hash != b.hash)
                .map(|(a, _)| a.name)
                .collect();
            assert_eq!(differing, ["disk 0"], "{what}");
        }
    }
}
