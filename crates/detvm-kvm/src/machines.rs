//! Ready-made machines: the pieces of this crate put together for the kinds of guest detvm
//! can start.
//!
//! Every machine made here has the same CPU, whatever the guest: the fixed `CPUID` table, no
//! model-specific register beyond the allow list, no performance counters, and a time-stamp
//! counter that reads the monitor's clock. A flat guest of twenty bytes gets it as much as a
//! kernel does, which is what lets small guests test it.
//!
//! A machine can also count its guest's work, W, with a hardware counter of the host. That
//! counter belongs to the monitor. The guest still has none.
//!
//! And a machine that counts can stop its guest at a chosen W, on a host whose KVM can step
//! a guest: see [`Stops`].

use detvm_boot::cpuid::{self, Leak, Shortfall};
use detvm_boot::{layout, linux, long_mode};
use detvm_core::clock::NS_PER_EXIT;
use detvm_core::guest::{LOAD_ADDR, Mode};
use detvm_core::{FirstBoard, MemoryHash, Recording, Regs, RunRecord, VirtualClock, WorkUnit, msr};
use detvm_progress::{Alarm, GuestCounter, HostCpu, MARGIN, Measured, Scope, measured};

use crate::linux::{CpuState, Error, Kvm, KvmVcpu, Pmu, Stops, Vm, cores_for_guests, pin_to_cpu};
use crate::ram::SealedMemory;

// The core crate names the load address of a 64-bit flat guest without depending on the boot
// crate. The two must agree.
const _: () = assert!(detvm_core::guest::LOAD_ADDR_64 == layout::HIGH_MEMORY_START);

/// Guest memory for a flat 16-bit guest: the first mebibyte, all that real mode can address.
pub const FLAT_RAM_LEN: usize = 1 << 20;

/// Guest memory for a flat 64-bit guest: room for the boot tables below 1 MiB and the guest
/// above it.
pub const FLAT64_RAM_LEN: usize = 4 << 20;

/// How many exits pass between two state hashes when nothing else is asked for.
pub const CHECKPOINT_EVERY: u64 = 100;

/// Where the guest's time-stamp counter comes from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Counter {
    /// From the monitor's clock. The guest's `rdtsc` and `rdtscp` exit, and the run loop
    /// answers them. This needs a host whose KVM has the patch in `host/patches`.
    #[default]
    Virtual,
    /// From the host's CPU, as stock KVM gives it. The guest then reads real time, and no
    /// two runs of a guest that looks at it are the same. This is a leak, and it is here for
    /// two reasons: to show that the twin check catches it, and to run on a host that has no
    /// patch.
    Host,
}

impl Counter {
    /// The best this host can do: [`Counter::Virtual`] where KVM has the patch, and
    /// [`Counter::Host`] elsewhere. For tests, which have to run on both kinds of host and
    /// say which they found.
    ///
    /// # Errors
    ///
    /// Fails when KVM cannot be opened or refuses the question.
    pub fn best_here() -> Result<Self, Error> {
        Ok(if Kvm::open()?.has_counter_exit()? { Self::Virtual } else { Self::Host })
    }
}

/// What a machine counts of its guest's work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Work {
    /// What is counted.
    pub unit: WorkUnit,
    /// Where: in the guest only, or, as a planted leak, in the host too.
    pub scope: Scope,
}

impl Work {
    /// The chosen unit, counted in the guest only.
    pub const CHOSEN: Self = Self { unit: WorkUnit::CHOSEN, scope: Scope::Guest };

    /// [`Work::CHOSEN`] on a host that can count it, and `None` on one that cannot: a
    /// virtual machine or an emulator without hardware counters, a CPU whose events detvm
    /// does not know, or a core that was measured and does not count exactly. For tests,
    /// which have to run on both kinds of host and say which they found. Call it on the
    /// thread the guest will run on.
    #[must_use]
    pub fn best_here() -> Option<Self> {
        Self::CHOSEN.counter().ok().map(|_| Self::CHOSEN)
    }

    /// Opens the counter for the calling thread, on the CPU it is pinned to.
    ///
    /// # Errors
    ///
    /// Fails when the host cannot count, and when experiment E1 measured this counter on
    /// this CPU and found it wrong ([`detvm_progress::Error::NotExact`]): a clock that
    /// follows a count the host can change is the leak this crate exists to close.
    pub fn counter(self) -> Result<GuestCounter, Error> {
        let cpu = HostCpu::here().map_err(|source| Error::Os { call: "sched_getcpu", source })?;
        if let Measured::NotExact(why) = measured(&cpu, self.unit) {
            return Err(Error::Counter(detvm_progress::Error::NotExact {
                unit: self.unit.about(),
                cpu: format!("{}, a core of the {} kind", cpu.model_line(), cpu.core.name()),
                why,
            }));
        }
        Ok(GuestCounter::open(self.unit, self.scope)?)
    }
}

impl Stops {
    /// The best this host can do for a machine that counts `work`: [`Stops::Exact`] where
    /// the work is counted and KVM can step a guest, and [`Stops::AtExits`] elsewhere. For
    /// tests, which have to run on both kinds of host and say which they found.
    ///
    /// # Errors
    ///
    /// Fails when KVM cannot be opened or refuses the question.
    pub fn best_here(work: Option<Work>) -> Result<Self, Error> {
        Ok(if work.is_some() && Kvm::open()?.has_step_exit()? {
            Self::Exact
        } else {
            Self::AtExits
        })
    }
}

/// What a machine is built with, beyond its guest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Setup {
    /// A leak in the CPU's description to plant, when a test asks for one.
    pub leak: Option<Leak>,
    /// Where the time-stamp counter comes from.
    pub counter: Counter,
    /// What to count of the guest's work. `None` counts nothing: W then reads zero, and
    /// only a clock that needs no W can run the guest.
    pub work: Option<Work>,
    /// How the machine brings its guest to a W it is asked to stop at. Anything but
    /// [`Stops::AtExits`] needs `work`.
    pub stops: Stops,
}

impl Setup {
    /// No planted leak, and the best this host can give: its time-stamp counter from the
    /// monitor where KVM has the first part of the patch, a count of guest work where the
    /// host has hardware counters, and stops at an exact W where KVM has the second part.
    /// See [`Counter::best_here`], [`Work::best_here`] and [`Stops::best_here`].
    ///
    /// # Errors
    ///
    /// As for [`Counter::best_here`].
    pub fn best_here() -> Result<Self, Error> {
        let work = Work::best_here();
        Ok(Self {
            leak: None,
            counter: Counter::best_here()?,
            work,
            stops: Stops::best_here(work)?,
        })
    }
}

/// What setting a machine up found out about the host it runs on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostReport {
    /// Whether the host's CPU is an Intel one. Only an Intel host can make `RDRAND` and
    /// `RDSEED` fault: AMD's virtualization has no way to intercept the two instructions.
    pub intel: bool,
    /// The features of the fixed CPU that this host lacks. Empty on the reference CPU. When
    /// it is not empty, the guest's CPU is not the fixed one, and the run is not comparable
    /// with one made on the reference CPU.
    pub shortfalls: Vec<Shortfall>,
    /// What became of the guest's performance counters.
    pub pmu: Pmu,
    /// Where the guest's time-stamp counter comes from.
    pub counter: Counter,
}

/// A machine ready to run: its CPU, and what was learned about the host on the way.
#[derive(Debug)]
pub struct Machine {
    /// The CPU, with the VM and its memory.
    pub vcpu: KvmVcpu,
    /// What the host is like.
    pub host: HostReport,
}

impl Machine {
    /// The clock for this machine when nothing else is asked for. On a machine that counts
    /// its guest's work, the guest's work moves it, at the unit's own pace. On one that
    /// does not, only exits do: the clock of milestone M3.
    #[must_use]
    pub fn clock(&self) -> VirtualClock {
        match self.vcpu.counter() {
            Some(counter) => VirtualClock::on_work(counter.unit().pace(), NS_PER_EXIT),
            None => VirtualClock::on_exits(NS_PER_EXIT),
        }
    }

    /// Puts the CPU and its report together, starts the count of guest work if the set-up
    /// asks for one, and makes the CPU able to stop at a chosen W if it asks for that. The
    /// counters belong to the calling thread, which is why a machine must run on the thread
    /// that made it.
    fn assemble(mut vcpu: KvmVcpu, host: HostReport, setup: Setup) -> Result<Self, Error> {
        if let Some(work) = setup.work {
            vcpu.count_work(work.counter()?);
        }
        if setup.stops != Stops::AtExits {
            // The alarm counts what the counter of W counts, in the guest only, whatever a
            // planted leak does to the scope of W.
            let work = setup.work.ok_or(Error::StopsNeedWork)?;
            vcpu.stop_at_work(Alarm::open(work.unit)?, setup.stops, MARGIN)?;
        }
        Ok(Self { vcpu, host })
    }
}

/// A VM with nothing in it yet, and the rules every detvm machine has: no performance
/// counters, no model-specific register beyond the allow list, and a time-stamp counter
/// that the monitor supplies, unless the host's is asked for.
fn new_vm(kvm: &Kvm, ram_len: usize, counter: Counter) -> Result<(Vm, Pmu), Error> {
    with_rules(Vm::new(kvm, ram_len)?, counter)
}

/// Gives a VM the rules every detvm machine has: see [`new_vm`].
fn with_rules(vm: Vm, counter: Counter) -> Result<(Vm, Pmu), Error> {
    if counter == Counter::Virtual {
        vm.take_over_counter()?;
    }
    let pmu = vm.switch_off_pmu()?;
    // What a snapshot reads of a CPU has to be what it puts back.
    vm.tell_pending_exceptions_apart()?;
    // A host that cannot do this still runs guests. Its count of guest work is then open
    // to the one-instruction difference the call exists to close.
    vm.keep_pause_in_guest()?;
    let allowed: Vec<u32> = msr::IN_KERNEL.iter().map(|register| register.index).collect();
    vm.deny_msrs_except(&allowed)?;
    Ok((vm, pmu))
}

/// Gives a new CPU its `CPUID` table: the fixed one, or a leaking one when a test asks. The
/// local interrupt controller is also switched off in the CPU, or `CPUID` would go on
/// reporting it.
///
/// This has to come before the CPU is put in long mode. A CPU with no table claims no
/// features at all, 64-bit mode included, and KVM then refuses the long-mode registers.
fn describe_cpu(kvm: &Kvm, vcpu: &KvmVcpu, setup: Setup, pmu: Pmu) -> Result<HostReport, Error> {
    let host = kvm.supported_cpuid()?;
    let (table, shortfalls) =
        cpuid::for_guest(&host, setup.leak, setup.counter == Counter::Virtual);
    vcpu.set_cpuid(&table)?;
    vcpu.switch_off_local_apic()?;
    Ok(HostReport { intel: cpuid::is_intel(&host), shortfalls, pmu, counter: setup.counter })
}

/// Creates a VM with a flat guest loaded and its CPU ready to execute the first byte.
///
/// The machine runs on whatever thread calls it. Pin that thread first: see [`on_cpu`].
///
/// A 16-bit image is copied to [`LOAD_ADDR`] in [`FLAT_RAM_LEN`] bytes of zeroed memory, and
/// the CPU starts there in real mode. A 64-bit image is copied to 1 MiB in [`FLAT64_RAM_LEN`]
/// bytes, and the CPU starts there already in long mode, with the first gibibyte of addresses
/// mapped to themselves: the CPU set-up of a Linux boot, with no kernel.
///
/// # Errors
///
/// Fails when the image does not fit, or when KVM fails. [`Error::NoCounterExit`] when the
/// set-up asks for the virtual counter and the host's KVM has no patch.
pub fn flat_machine(image: &[u8], mode: Mode, setup: Setup) -> Result<Machine, Error> {
    flat_machine_with_ram(image, mode, setup, 0)
}

/// [`flat_machine`] for a 64-bit guest that needs more than [`FLAT64_RAM_LEN`] bytes of
/// memory: it gets `ram_len`, which the boot page tables must be able to reach (1 GiB). A
/// 16-bit guest gets [`FLAT_RAM_LEN`] whatever is asked: it cannot address more.
///
/// # Errors
///
/// As for [`flat_machine`].
pub fn flat_machine_with_ram(
    image: &[u8],
    mode: Mode,
    setup: Setup,
    ram_len: usize,
) -> Result<Machine, Error> {
    let kvm = Kvm::open()?;
    match mode {
        Mode::Real => {
            // 16-bit code with its segment at 0 reaches addresses below 64 KiB.
            let reach = 0x1_0000 - LOAD_ADDR;
            if u64::try_from(image.len()).is_ok_and(|len| len > reach) {
                return Err(Error::ImageTooLarge(image.len()));
            }
            let (vm, pmu) = new_vm(&kvm, FLAT_RAM_LEN, setup.counter)?;
            vm.ram().write(LOAD_ADDR, image)?;
            let vcpu = vm.into_vcpu()?;
            let host = describe_cpu(&kvm, &vcpu, setup, pmu)?;
            vcpu.start_in_real_mode(LOAD_ADDR)?;
            Machine::assemble(vcpu, host, setup)
        }
        Mode::Long => {
            let (vm, pmu) = new_vm(&kvm, ram_len.max(FLAT64_RAM_LEN), setup.counter)?;
            vm.ram().write(layout::HIGH_MEMORY_START, image)?;
            let state = long_mode::set_up(&mut vm.ram()).map_err(linux::BootError::from)?;
            let vcpu = vm.into_vcpu()?;
            let host = describe_cpu(&kvm, &vcpu, setup, pmu)?;
            let regs = Regs {
                rip: layout::HIGH_MEMORY_START,
                rsp: layout::BOOT_STACK,
                rflags: 0x2,
                ..Regs::default()
            };
            vcpu.enter_long_mode(&state, &regs)?;
            Machine::assemble(vcpu, host, setup)
        }
    }
}

/// Runs a flat guest's machine on M0's board and the machine's own clock (see
/// [`Machine::clock`]), and collects the record, memory included.
///
/// # Errors
///
/// Fails when KVM fails.
pub fn record_flat(machine: &mut Machine, how: Recording) -> Result<RunRecord, Error> {
    let mut clock = machine.clock();
    record_flat_on(machine, how, &mut clock)
}

/// [`record_flat`] on a clock of the caller's choice. A test that plants a leak in the clock
/// uses this.
///
/// # Errors
///
/// Fails when KVM fails.
pub fn record_flat_on(
    machine: &mut Machine,
    how: Recording,
    clock: &mut impl detvm_core::Clock,
) -> Result<RunRecord, Error> {
    let mut board = FirstBoard::new();
    let record = detvm_core::record(&mut machine.vcpu, &mut board, clock, how, |_| {})?;
    with_memory(record, &machine.vcpu)
}

/// Adds guest memory to a record: every byte of it, as it is at the end.
///
/// The record already holds a hash of memory, at the end and at every checkpoint: the
/// `memory` piece of the state, which is kept up to date page by page (see
/// [`crate::MemoryTracker`]). That hash rests on the notes of which pages changed. Here,
/// with all of memory in hand, it is **checked**: the hash is worked out again from every
/// byte and compared.
///
/// # Errors
///
/// [`Error::StaleMemoryHash`] when the two differ: a write to guest memory went unnoted,
/// and no state hash of this run can be trusted. Otherwise fails when KVM does.
pub fn with_memory(mut record: RunRecord, vcpu: &KvmVcpu) -> Result<RunRecord, Error> {
    record.memory = vcpu.vm().ram().to_vec();
    let kept = vcpu.vm().memory().hash()?;
    if MemoryHash::of(&record.memory) != kept {
        return Err(Error::StaleMemoryHash);
    }
    Ok(record)
}

/// The check of [`with_memory`] alone, for a run whose record is not to hold its memory:
/// every page is read where it lies and hashed, and nothing is copied. Many branches that
/// end at the same time would otherwise each hold a second memory for a moment.
///
/// # Errors
///
/// As [`with_memory`].
pub fn check_memory(vcpu: &KvmVcpu) -> Result<(), Error> {
    let kept = vcpu.vm().memory().hash()?;
    if vcpu.vm().ram().hash_from_nothing() != kept {
        return Err(Error::StaleMemoryHash);
    }
    Ok(())
}

/// How the convenience functions below record: every exit, and a state hash every
/// [`CHECKPOINT_EVERY`] exits.
fn recording(max_exits: u64) -> Recording {
    Recording::every(max_exits, CHECKPOINT_EVERY)
}

/// Runs `work` on a thread of its own that stays on CPU `cpu`, and returns what it gives.
///
/// A guest should run on one known core from start to end. Where a thread runs is otherwise
/// the host's choice, and on a CPU with two kinds of core the choice shows: the two kinds
/// do not keep the floating-point registers' "in use" marks the same way, and a guest can
/// read those marks. Milestone M2's state hash found that.
///
/// The thread is a new one so that the caller keeps its own CPUs.
///
/// # Errors
///
/// Fails when the thread cannot be pinned to `cpu`, or when `work` fails.
pub fn on_cpu<T: Send>(
    cpu: usize,
    work: impl FnOnce() -> Result<T, Error> + Send,
) -> Result<T, Error> {
    std::thread::scope(|scope| {
        let thread = scope.spawn(move || {
            pin_to_cpu(cpu)?;
            work()
        });
        // A panic inside `work` is the caller's panic.
        thread.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

/// Runs a flat 16-bit guest from start to stop in a fresh VM, on the first core that is fit
/// for guests, and returns everything observable about the run. The time-stamp counter is
/// the best this host can give: see [`Counter::best_here`].
///
/// # Errors
///
/// Fails when the image is too large for 16-bit code to reach, or when KVM fails.
pub fn run_flat(image: &[u8], max_exits: u64) -> Result<RunRecord, Error> {
    on_cpu(cores_for_guests()?[0], || {
        let setup = Setup::best_here()?;
        record_flat(&mut flat_machine(image, Mode::Real, setup)?, recording(max_exits))
    })
}

/// Runs a flat 64-bit guest from start to stop in a fresh VM, on the first core that is fit
/// for guests.
///
/// # Errors
///
/// Fails when the image does not fit in guest memory, or when KVM fails.
pub fn run_flat64(image: &[u8], max_exits: u64) -> Result<RunRecord, Error> {
    on_cpu(cores_for_guests()?[0], || {
        let setup = Setup::best_here()?;
        record_flat(&mut flat_machine(image, Mode::Long, setup)?, recording(max_exits))
    })
}

/// A kernel to boot, and what to hand it.
#[derive(Clone, Copy, Debug)]
pub struct LinuxBoot<'a> {
    /// The contents of a `vmlinux` file.
    pub kernel: &'a [u8],
    /// The contents of an initramfs, when there is one.
    pub initrd: Option<&'a [u8]>,
    /// The kernel command line.
    pub cmdline: &'a str,
    /// How much memory the guest gets, in bytes.
    pub ram_len: usize,
    /// The seed for the kernel's random-number generator. `None` hands it none, which only
    /// a test of the seed should do.
    pub rng_seed: Option<&'a [u8; linux::RNG_SEED_LEN]>,
    /// Leaks to plant, and where the time-stamp counter comes from.
    pub setup: Setup,
}

/// Creates a VM with a Linux kernel loaded and its CPU ready to execute the kernel's first
/// instruction.
///
/// # Errors
///
/// Fails when the kernel cannot be loaded into the memory asked for, or when KVM fails.
/// [`Error::NoCounterExit`] when the set-up asks for the virtual counter and the host's KVM
/// has no patch.
pub fn linux_machine(boot: &LinuxBoot<'_>) -> Result<Machine, Error> {
    let kvm = Kvm::open()?;
    let (vm, pmu) = new_vm(&kvm, boot.ram_len, boot.setup.counter)?;
    let loaded = linux::load(&mut vm.ram(), boot.kernel, boot.initrd, boot.cmdline, boot.rng_seed)?;

    let vcpu = vm.into_vcpu()?;
    let host = describe_cpu(&kvm, &vcpu, boot.setup, pmu)?;
    vcpu.enter_long_mode(&loaded.long_mode, &loaded.regs)?;
    Machine::assemble(vcpu, host, boot.setup)
}

/// Creates a machine that is a **branch** of another: its memory starts as a private copy
/// of `memory`, and its CPU stands where `cpu` was saved. Run on, it does what the first
/// machine did from that point, as long as it is given the same board and clock.
///
/// The machine is made by the calling thread and must run there, like every other: see
/// [`on_cpu`]. Several branches of one snapshot run at once, each on a thread and a core
/// of its own. `memory` and `cpu` are plain data that every thread may read.
///
/// `setup` must be the first machine's. A CPU with another `CPUID` table or another
/// counter is another CPU, and the state would not fit it.
///
/// # Errors
///
/// Fails when KVM fails, or refuses the state.
pub fn branch_machine(
    memory: &SealedMemory,
    cpu: &CpuState,
    setup: Setup,
) -> Result<Machine, Error> {
    let kvm = Kvm::open()?;
    let (vm, pmu) = with_rules(Vm::branch(&kvm, memory)?, setup.counter)?;
    let vcpu = vm.into_vcpu()?;
    let host = describe_cpu(&kvm, &vcpu, setup, pmu)?;
    let mut machine = Machine::assemble(vcpu, host, setup)?;
    machine.vcpu.restore(cpu)?;
    Ok(machine)
}
