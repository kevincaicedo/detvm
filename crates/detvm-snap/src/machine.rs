//! Snapshots of a machine under KVM: taken, put back in place, and branched.

use std::rc::Rc;

use detvm_core::{
    Clock as _, Fault, Memory, PAGE, Recorder, RecorderMark, Recording, RunRecord, Seeds, Stop,
    VirtualClock,
};
use detvm_devices::{BoardState, PcBoard};
use detvm_kvm::{
    CpuState, Error, KvmVcpu, Machine, MemoryTracker, SealedMemory, Setup, branch_machine,
};

use crate::image::MemoryImage;

/// A machine at one moment, whole: what it takes to be that machine again.
///
/// It is plain data. It can be kept for as long as wanted, put back any number of times,
/// and handed to another thread.
#[derive(Clone, Debug)]
pub struct Snapshot {
    cpu: CpuState,
    board: BoardState,
    clock: VirtualClock,
    /// Where the run's record stood: its trace, its state hashes, its preemption points.
    mark: RecorderMark,
    memory: MemoryImage,
}

impl Snapshot {
    /// W: how much work the guest had done.
    #[must_use]
    pub fn work(&self) -> u64 {
        self.cpu.work()
    }

    /// The board's clock, in nanoseconds of the guest's time.
    #[must_use]
    pub fn now_ns(&self) -> u64 {
        self.board.now_ns()
    }

    /// How many exits the guest had caused.
    #[must_use]
    pub fn exits(&self) -> u64 {
        self.mark.exits()
    }

    /// The guest's memory.
    #[must_use]
    pub fn memory(&self) -> &MemoryImage {
        &self.memory
    }

    /// The same moment, from which the machine goes another way: every generator starts the
    /// row of its new seed. Putting this one back, or branching from it, gives a run that
    /// differs from the first from here on, and the same seeds give the same run again.
    #[must_use]
    pub fn with_seeds(&self, seeds: Seeds) -> Self {
        Self {
            board: self.board.clone().reseeded(seeds.seed, seeds.timing),
            mark: self.mark.clone().reseeded(seeds.preempt, self.cpu.work()),
            ..self.clone()
        }
    }

    /// The same moment with `faults` planted in the machine, next to whatever it had
    /// planted already: see [`PcBoard::plant`]. Putting this one back, or branching from
    /// it, gives a run in which those things break at their times.
    #[must_use]
    pub fn planted(&self, faults: &[Fault]) -> Self {
        if faults.is_empty() {
            return self.clone();
        }
        Self { board: self.board.clone().planted(faults), ..self.clone() }
    }

    /// Makes the snapshot ready to branch: its memory is written to a file that lives in
    /// memory and is then sealed. This is the one step of a snapshot's life that costs as
    /// much as the snapshot holds: every page that is not zeroes is written once. Every
    /// branch after that costs nothing to start.
    ///
    /// # Errors
    ///
    /// Fails when the kernel refuses to make, fill or seal the file.
    pub fn seal(&self) -> Result<Sealed, Error> {
        let pages = self.memory.held_pages();
        let memory = SealedMemory::new(
            self.memory.pages() * PAGE,
            pages.iter().map(|(page, copy)| (*page, &copy.bytes, copy.term)),
        )?;
        Ok(Sealed { memory, snapshot: self.clone() })
    }
}

/// A piece of state that a restore leaves out: a planted leak, to show that the check of a
/// restore sees a snapshot that forgot something.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Forget {
    /// Nothing: the restore is whole.
    #[default]
    Nothing,
    /// The timer chip: it stays as it is, with the count it has got to.
    Timer,
    /// The CPU's general registers: the guest goes on from where it stands, in a machine
    /// that is otherwise the snapshot's.
    Registers,
    /// The pages only a device wrote. They are not on KVM's list of written pages, which
    /// holds what the guest wrote. A restore that goes by that list alone leaves them.
    DeviceWrites,
}

/// What taking a snapshot came to.
#[derive(Debug)]
pub struct Taken {
    /// The snapshot.
    pub snapshot: Snapshot,
    /// How many pages were copied: those that changed since the last snapshot was taken or
    /// put back.
    pub pages: usize,
}

/// What putting a snapshot back came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PutBack {
    /// How many pages were written back.
    pub pages: usize,
    /// Whether the recording still holds one whole run: the snapshot lay on the path the
    /// recording was on. See [`Recorder::rewind`].
    pub on_the_path: bool,
}

/// Takes snapshots of one machine and puts them back into it.
///
/// It knows what the machine's memory held at the last snapshot it took or put back, as a
/// [`MemoryImage`], and asks the VM which pages changed since. So taking a snapshot copies
/// those pages, and putting one back writes those pages, and neither reads the rest of
/// memory.
#[derive(Debug)]
pub struct Snapshots {
    memory: MemoryTracker,
    /// The memory as of the last snapshot taken or put back.
    head: MemoryImage,
}

impl Snapshots {
    /// For a machine that was just made. Its memory was zeroes then, and every page
    /// written since is on the VM's list, so the first snapshot holds the whole memory.
    #[must_use]
    pub fn of(vcpu: &KvmVcpu) -> Self {
        let memory = vcpu.vm().memory();
        Self { head: MemoryImage::zeroes(memory.pages()), memory }
    }

    /// For a machine whose memory held `image` when it was made: a branch.
    fn starting_from(vcpu: &KvmVcpu, image: MemoryImage) -> Self {
        Self { memory: vcpu.vm().memory(), head: image }
    }

    /// Takes a snapshot of the machine as it stands, between two bursts of a recording.
    ///
    /// Returns `None` when the CPU is not at a clean point and cannot be brought to one
    /// without the guest noticing: see [`KvmVcpu::settle`]. That is rare. Run one more
    /// burst and ask again.
    ///
    /// The machine goes on afterwards as if nothing had been: a run with snapshots in it is
    /// the run without, exit for exit.
    ///
    /// # Errors
    ///
    /// Fails when KVM refuses a call.
    pub fn take(
        &mut self,
        vcpu: &mut KvmVcpu,
        board: &PcBoard,
        clock: &VirtualClock,
        recorder: &Recorder,
    ) -> Result<Option<Taken>, Error> {
        // First the clean point: finishing the guest's last instruction can write to its
        // memory, and the pages are asked for after that.
        if !vcpu.settle()? {
            return Ok(None);
        }
        let cpu = vcpu.save()?;
        let mut image = self.head.clone();
        let pages =
            self.memory.changed_pages(|page, content, term| image.set(page, content, term))?;
        self.head = image.clone();
        let snapshot = Snapshot {
            cpu,
            board: board.save(),
            clock: *clock,
            mark: recorder.mark(),
            memory: image,
        };
        Ok(Some(Taken { snapshot, pages }))
    }

    /// Puts a snapshot back: the machine, its board, its clock and the recording become
    /// what they were when it was taken. The snapshot may be any one taken of this machine
    /// or of the machine it is a branch of, not only the latest.
    ///
    /// `forget` plants a leak: see [`Forget`].
    ///
    /// # Errors
    ///
    /// Fails when KVM refuses a call.
    pub fn restore(
        &mut self,
        to: &Snapshot,
        vcpu: &mut KvmVcpu,
        board: &mut PcBoard,
        clock: &mut VirtualClock,
        recorder: &mut Recorder,
        forget: Forget,
    ) -> Result<PutBack, Error> {
        // The CPU first. It gives up what it was in the middle of, and that can write to
        // the guest's memory one last time: the pages are asked for after it.
        if forget == Forget::Registers {
            let now = vcpu.regs_now()?;
            vcpu.restore(&to.cpu.clone().without_general_registers(&now))?;
        } else {
            vcpu.restore(&to.cpu)?;
        }

        let pages = self.put_memory(&to.memory, forget != Forget::DeviceWrites)?;

        if forget == Forget::Timer {
            board.restore(&to.board.clone().without_timer(board));
        } else {
            board.restore(&to.board);
        }
        *clock = to.clock;
        let on_the_path = recorder.rewind(&to.mark);
        Ok(PutBack { pages, on_the_path })
    }
}

impl Snapshots {
    /// Makes the machine's memory hold `image`: writes the pages that changed since the
    /// last snapshot taken or put back, and the pages in which that snapshot differs from
    /// `image`. Returns how many pages were written.
    ///
    /// Without `whole` the pages only a device wrote are left as they are: the planted
    /// leak of [`Forget::DeviceWrites`].
    fn put_memory(&mut self, image: &MemoryImage, whole: bool) -> Result<usize, Error> {
        let (mut changed, by_devices) = self.memory.take_changed_apart()?;
        if whole {
            changed.add(&by_devices);
        }
        let mut pages = 0;
        let mut put = |page: usize| -> Result<(), Error> {
            pages += 1;
            match image.get(page) {
                Some(copy) => self.memory.put_back(page, Some(&copy.bytes), copy.term),
                None => self.memory.put_back(page, None, None),
            }
        };
        for page in changed.iter() {
            put(page)?;
        }
        let mut differing = Vec::new();
        self.head.differences(image, |page| {
            if !changed.contains(page) {
                differing.push(page);
            }
        });
        for page in differing {
            put(page)?;
        }
        self.head = image.clone();
        Ok(pages)
    }

    /// The machine lost its power ([`detvm_core::Stop::PowerCut`]), and the power comes
    /// back: the machine boots again (milestone M9).
    ///
    /// `cold` is a snapshot of this guest's machine from before its first instruction,
    /// taken of this machine or of the one it is a branch of. What a power cut leaves of
    /// a machine is put together from the two:
    ///
    /// - **From `cold`:** the CPU and all of memory. The guest begins again at its first
    ///   instruction, and W is counted from the beginning again.
    /// - **From the machine as it stands:** what its disks kept, and everything outside
    ///   the machine. [`PcBoard::power_cycle`] says which is which.
    /// - **The clock goes on.** It reads what it read when the power went, and the time
    ///   the power stays off more. Inside it is a cold machine's clock that has skipped
    ///   that far, as if the guest had been idle: the time is in the warp.
    /// - **The recording goes on.** It holds both boots, and its exits are counted on.
    ///
    /// Returns how many pages were written, or `None`, with nothing done, when the
    /// board's power has not gone.
    ///
    /// # Errors
    ///
    /// Fails when KVM refuses a call.
    pub fn power_cycle(
        &mut self,
        cold: &Snapshot,
        vcpu: &mut KvmVcpu,
        board: &mut PcBoard,
        clock: &mut VirtualClock,
        recorder: &mut Recorder,
    ) -> Result<Option<usize>, Error> {
        let Some(off_ns) = board.power_cycle() else { return Ok(None) };
        // The CPU first, as for a restore: giving up what it was in the middle of can
        // write to the guest's memory one last time.
        vcpu.restore(&cold.cpu)?;
        let pages = self.put_memory(&cold.memory, true)?;

        let back_at_ns = clock.now_ns().saturating_add(off_ns);
        let mut cold_clock = cold.clock;
        let skipped = back_at_ns.saturating_sub(cold_clock.now_ns());
        cold_clock.jump(skipped);
        *clock = cold_clock;
        recorder.power_cycled(cold.cpu.work());
        Ok(Some(pages))
    }
}

/// Runs a guest from before its first instruction to its stop, in bursts, as
/// [`detvm_core::record`] does, and through every power cut on the way: where the run
/// loop stops for one, the machine is made a cold one with what its disks kept
/// ([`Snapshots::power_cycle`]), and the run goes on as the next boot.
///
/// The machine must not have run yet: a snapshot of it as it stands is what the power
/// comes back to. `after_burst` is called at every burst boundary, with the guest
/// standing still.
///
/// The record's `memory` is left empty, as by [`detvm_core::record`].
///
/// # Errors
///
/// Fails when KVM refuses a call, and when the machine cannot be saved where it stands,
/// which a machine that has not run always can.
pub fn record_through_power_cuts(
    vcpu: &mut KvmVcpu,
    board: &mut PcBoard,
    clock: &mut VirtualClock,
    how: Recording,
    mut after_burst: impl FnMut(&PcBoard),
) -> Result<RunRecord, Error> {
    let mut recorder = Recorder::new(how);
    let mut snapshots = Snapshots::of(vcpu);
    let Some(cold) = snapshots.take(vcpu, board, clock, &recorder)? else {
        return Err(Error::Unsettled(
            "a machine that is to boot again after a power cut has to be saved before its \
             first instruction, and this one has run",
        ));
    };
    let cold = cold.snapshot;
    let stop = loop {
        let stop = recorder.burst(vcpu, board, clock)?;
        after_burst(board);
        match stop {
            Some(Stop::PowerCut) => {
                snapshots.power_cycle(&cold, vcpu, board, clock, &mut recorder)?;
            }
            Some(stop) => break stop,
            None => {}
        }
    };
    recorder.finish(stop, vcpu, board, clock)
}

/// A snapshot made ready to branch: see [`Snapshot::seal`].
///
/// Every thread may read it. Each branch is made on the thread that is to run it.
#[derive(Debug)]
pub struct Sealed {
    memory: SealedMemory,
    snapshot: Snapshot,
}

/// A machine that began its life at a snapshot, with everything it needs to go on.
#[derive(Debug)]
pub struct Branch {
    /// The machine: a new VM over a private copy of the snapshot's memory, and its CPU.
    pub machine: Machine,
    /// The board, with every device as the snapshot held it.
    pub board: PcBoard,
    /// The clock.
    pub clock: VirtualClock,
    /// Where the first machine's recording stood: start this one's with
    /// [`Recorder::from_mark`].
    pub mark: RecorderMark,
    /// For snapshots of the branch itself. It can also go back to any snapshot of the
    /// machine it came from.
    pub snapshots: Snapshots,
}

impl Sealed {
    /// The snapshot that was sealed.
    #[must_use]
    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// The sealed memory.
    #[must_use]
    pub fn memory(&self) -> &SealedMemory {
        &self.memory
    }

    /// Starts a branch on the calling thread: a new VM whose memory is a private mapping of
    /// the sealed file, with the snapshot's CPU, board and clock.
    ///
    /// Without `seeds` the branch is the first machine again, and does what that one did
    /// from the snapshot on. With `seeds` every generator starts the row of its new seed:
    /// the branch goes its own way, and the same seeds give the same way again.
    ///
    /// `faults` are planted in the branch's machine: see [`Snapshot::planted`].
    ///
    /// `setup` must be the first machine's.
    ///
    /// # Errors
    ///
    /// Fails when KVM fails, or refuses the state.
    pub fn branch(
        &self,
        setup: Setup,
        seeds: Option<Seeds>,
        faults: &[Fault],
    ) -> Result<Branch, Error> {
        let machine = branch_machine(&self.memory, &self.snapshot.cpu, setup)?;
        let ram: Rc<dyn Memory> = machine.vcpu.vm().shared_ram();
        let from = match seeds {
            Some(seeds) => self.snapshot.with_seeds(seeds),
            None => self.snapshot.clone(),
        }
        .planted(faults);
        let snapshots = Snapshots::starting_from(&machine.vcpu, from.memory);
        Ok(Branch {
            board: PcBoard::from_state(Some(ram), &from.board),
            clock: from.clock,
            mark: from.mark,
            snapshots,
            machine,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_snapshot_can_go_to_another_thread() {
        fn plain<T: Send + Sync + 'static>() {}
        plain::<Snapshot>();
        plain::<Sealed>();
    }
}
