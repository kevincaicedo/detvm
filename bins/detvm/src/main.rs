//! The `detvm` command.
//!
//! It runs two kinds of guest: flat ones, which are a few bytes of machine code with nothing
//! around them, and a Linux kernel.

#![forbid(unsafe_code)]

mod report;
mod saved;

use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;

use detvm_boot::cpuid::{self, Leak};
use detvm_core::clock::NS_PER_EXIT;
use detvm_core::guest::CountWork;
use detvm_core::guest::{self, Mode};
use detvm_core::twin::short;
use detvm_core::{Pace, RunRecord, Seed, Stop, WorkUnit, first_difference, msr};

const USAGE: &str = "\
detvm, a deterministic virtual machine monitor (milestone M4)

Usage:
  detvm run <guest> [--trace] [--max-exits N] [--long]
      Run a flat guest once. Its serial output goes to standard output.

  detvm boot --kernel <vmlinux> [--initrd <cpio>] [--cmdline <text>] [--mem-mib N]
             [--seed N] [--trace] [--max-exits N]
      Boot a Linux kernel. Its console goes to standard output as it is written.

  detvm twin <guest> [--runs N] [--max-exits N]
  detvm twin --kernel <vmlinux> [--initrd <cpio>] ... [--runs N]
      Run the guest N times (default 2), each time on another core, and compare each
      run with the first: every exit and injected interrupt, a hash of the machine's
      state every so many exits, the registers, the serial output and all of memory.
      When two runs differ, show where.

  detvm count [--rounds N] [--spins N] [--length BYTES] [--pages N] [--cpu LIST]
              [--storm CYCLES] [--neighbour HZ] [--forget-every N] [--keep N]
      Experiment E1: is the count of guest work exact on this CPU? Run the `count`
      guest for N rounds (default 1000), with a counter of instructions and one of
      conditional branches, and compare every round with the guest's listing. One
      guest on the first core of `detvm cores`, or with --cpu one on each CPU of the
      list, all at once. The other options make the host disturb the guest: a counter
      interrupt on its CPU every so many cycles, a second thread on its CPU that wakes
      so many times a second, and the guest's memory handed back to the host every so
      many rounds. Exit status 0 when every round was exact, 1 when one was not.
      `scripts/e1.sh` runs the whole experiment.

  detvm replay <dir> [--run N] [--cpu LIST] [--out DIR]
      Run a recorded run again and compare. <dir> is a directory that --out wrote, and
      N the number of the run in it (default 1). The record says what was run and how,
      and on which CPU model with which microcode. On another model, another microcode
      or another kind of core the replay is refused.

  detvm cpu [--host]
      Describe the CPU every guest gets: its CPUID table and what each model-specific
      register answers. With --host, print the table KVM offers on this machine.

  detvm cores
      List the CPUs detvm runs guests on when --cpu is not given.

  detvm host
      Say what this machine can do for a guest: whether its KVM has the detvm patch,
      which lets the monitor supply the guest's time-stamp counter, whether it can
      count a guest's work and what experiment E1 found about that count on this
      CPU, and whether its CPU can make RDRAND fault.

  detvm guests
      List the built-in flat guests.

  detvm image <guest>
      Write a built-in guest's raw bytes to standard output.

<guest> is the name of a built-in guest, or the path of a file holding raw machine
code: 16-bit code loaded at 0x1000, or with --long 64-bit code loaded at 0x100000.

Options for run, boot and twin:
  --seed N              The seed all of the run's randomness comes from (default 0).
                        A kernel gets its random-number seed from it.
  --cpu LIST            The CPUs to run on, such as 2 or 2,6 or 0-7. Run k of a twin
                        check uses entry k of the list. Default: one CPU per core, the
                        fast cores only on a machine with two kinds.
  --out DIR             Write each run's record, trace, console and state hashes to
                        files in DIR. The record names the host's CPU and microcode.
  --trace               Print every exit and every injected interrupt to standard error.
  --checkpoint-every N  For twin: hash the machine's state every N exits (default 100).
  --context N           For twin: show N events before and after the first difference
                        (default 3).

  --clock work|exits    What moves the guest's clock. `work` (the default): the work
                        the guest has done, W, read from a hardware counter that runs
                        in guest mode only, and each exit by a fixed step more.
                        `exits`: the exits alone, as in milestone M3. That clock needs
                        no counter, and stands still while the guest computes.
  --work UNIT           What W counts: `instructions` or `branches` (conditional ones).
                        Default with --clock work: instructions. With --clock exits
                        nothing is counted unless this is given, and W is then in the
                        trace without moving the clock.
  --pace NS/UNITS       What work is worth in guest time, as a fraction (default 1/8
                        for instructions, 1/1 for branches).
  --ns-per-exit N       How far one exit moves the guest's clock, in nanoseconds
                        (default 1000). Runs with different values are different runs.
  --stall-seconds N     Give up on a guest that executes for N seconds of real time
                        without one exit (default 60). 0 waits for ever.

Options that break determinism on purpose, to show that the checks catch it. --leak
can be given more than once:
  --leak rdrand         Put the RDRAND instruction back in the CPU's description.
  --leak host-cpuid     Describe the host's CPU to the guest, not the fixed one.
  --leak host-tsc       Let the guest read the host's time-stamp counter, as stock KVM
                        does. The only way to run on a host without the detvm patch.
  --leak host-time      Add the host's clock to the guest's clock.
  --leak host-work      Let the counter of guest work run in the host too.
  --no-rng-seed         Boot the kernel without a seed for its random numbers.

Exit status: 0 the guest ran and halted, 1 twin runs differ (or a replay is not its
record, or a round of `count` was not exact), 2 detvm could not run the guest, refused
to, or gave up on it, 3 the guest ended in another way (reset, fault, exit limit).
";

/// The command line a kernel gets when none is given.
///
/// - `console=ttyS0`: messages go to the serial port.
/// - `earlyprintk=serial,ttyS0`: so do the ones from before the console driver is up.
/// - `noapic`: use the old interrupt controller. The CPU reports no local one either.
/// - `tsc=reliable`: keep time by the CPU's time-stamp counter, and do not check it against
///   another clock. Since M3 that counter is the monitor's clock, and the fixed CPU states its
///   speed, so the kernel has nothing to measure and nothing to doubt.
/// - `random.trust_cpu=off`: do not credit the CPU's random-number instruction.
/// - `panic=-1`: after a panic, reset at once, which ends the run.
const DEFAULT_CMDLINE: &str =
    "console=ttyS0 earlyprintk=serial,ttyS0 noapic tsc=reliable random.trust_cpu=off panic=-1";

/// Exits a flat guest may cause before a run is cut short.
const FLAT_MAX_EXITS: u64 = 1_000_000;
/// The same for a kernel, which causes an exit for every byte it prints and more.
const LINUX_MAX_EXITS: u64 = 100_000_000;
/// Guest memory for a kernel, in MiB.
const DEFAULT_MEM_MIB: u64 = 128;
/// How long a guest may execute without one exit before detvm gives up on it, in seconds of
/// real time. A kernel's longest stretch of that kind, unpacking its initramfs, is a fraction
/// of a second on the reference machine and a few seconds under emulation.
const DEFAULT_STALL_SECONDS: u64 = 60;
/// How many exits pass between two state hashes of a twin check.
const DEFAULT_CHECKPOINT_EVERY: u64 = 100;
/// How many exits pass between two looks at the console of a booting kernel. Output appears
/// on the terminal at most this many exits late.
const LIVE_BURST: u64 = 64;

/// What the kernel's random-number seed is derived for. Part of the derivation: changing it
/// changes every seed's bytes.
const RNG_SEED_PURPOSE: &str = "detvm 2026: the seed of the guest kernel's random-number generator";

/// The exit status when twin runs differ.
const DIFFERENT: u8 = 1;
/// The exit status when detvm itself could not do what was asked.
const FAILED: u8 = 2;
/// The exit status when the guest ran but did not end by halting.
const GUEST_ENDED_BADLY: u8 = 3;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match command(&args) {
        Ok(code) => code,
        Err(message) => {
            eprintln!("detvm: {message}");
            ExitCode::from(FAILED)
        }
    }
}

fn command(args: &[String]) -> Result<ExitCode, String> {
    let Some((name, rest)) = args.split_first() else {
        print!("{USAGE}");
        return Ok(ExitCode::from(FAILED));
    };
    match name.as_str() {
        "run" => run(&Options::parse(rest)?),
        "boot" => boot(&Options::parse(rest)?),
        "twin" => twin(&Options::parse(rest)?),
        "count" => count(&Options::parse(rest)?),
        "replay" => replay(&Options::parse(rest)?),
        "image" => image(&Options::parse(rest)?),
        "cpu" => cpu(&Options::parse(rest)?),
        "cores" => {
            let cores: Vec<String> = guest_cores()?.iter().map(usize::to_string).collect();
            println!("{}", cores.join(" "));
            Ok(ExitCode::SUCCESS)
        }
        "host" => {
            print!("{}", host_text()?);
            Ok(ExitCode::SUCCESS)
        }
        "guests" => {
            for guest in guest::ALL {
                println!("{:<8} {}", guest.name, guest.about);
            }
            Ok(ExitCode::SUCCESS)
        }
        "help" | "--help" | "-h" => {
            print!("{USAGE}");
            Ok(ExitCode::SUCCESS)
        }
        other => Err(format!("unknown command `{other}`. Try `detvm help`.")),
    }
}

struct Options {
    guest: Option<String>,
    kernel: Option<String>,
    initrd: Option<String>,
    cmdline: String,
    mem_mib: u64,
    long: bool,
    trace: bool,
    runs: u64,
    max_exits: Option<u64>,
    seed: u64,
    rng_seed: bool,
    cpus: Option<Vec<usize>>,
    leaks: Leaks,
    ns_per_exit: u64,
    /// What moves the clock.
    clock: ClockKind,
    /// The unit of W, when the user named one.
    work: Option<WorkUnit>,
    /// What a unit of work is worth, when the user said.
    pace: Option<Pace>,
    stall_seconds: u64,
    out: Option<String>,
    checkpoint_every: u64,
    context: usize,
    host: bool,
    /// For `count`: the experiment's own numbers.
    count: CountOptions,
    /// For `replay`: which run of the directory.
    run: u64,
}

/// What moves the guest's clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClockKind {
    /// The guest's work, and its exits.
    Work,
    /// Its exits alone.
    Exits,
}

/// What `detvm count` was asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CountOptions {
    rounds: u64,
    work: CountWork,
    storm_cycles: u64,
    neighbour_hz: u64,
    forget_every: u64,
    keep: usize,
}

impl Options {
    /// What a command gets when no option is given.
    fn defaults() -> Self {
        Self {
            guest: None,
            kernel: None,
            initrd: None,
            cmdline: DEFAULT_CMDLINE.to_owned(),
            mem_mib: DEFAULT_MEM_MIB,
            long: false,
            trace: false,
            runs: 2,
            max_exits: None,
            seed: 0,
            rng_seed: true,
            cpus: None,
            leaks: Leaks::default(),
            ns_per_exit: NS_PER_EXIT,
            clock: ClockKind::Work,
            work: None,
            pace: None,
            stall_seconds: DEFAULT_STALL_SECONDS,
            out: None,
            checkpoint_every: DEFAULT_CHECKPOINT_EVERY,
            context: 3,
            host: false,
            count: CountOptions {
                rounds: 1000,
                work: CountWork { rounds: 0, ..CountWork::DEFAULT },
                storm_cycles: 0,
                neighbour_hz: 0,
                forget_every: 0,
                keep: 10,
            },
            run: 1,
        }
    }

    fn parse(args: &[String]) -> Result<Self, String> {
        let mut options = Self::defaults();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--trace" => options.trace = true,
                "--long" => options.long = true,
                "--host" => options.host = true,
                "--no-rng-seed" => options.rng_seed = false,
                "--runs" => options.runs = number(arg, args.next())?,
                "--run" => options.run = number(arg, args.next())?,
                "--max-exits" => options.max_exits = Some(number(arg, args.next())?),
                "--mem-mib" => options.mem_mib = number(arg, args.next())?,
                "--seed" => options.seed = number(arg, args.next())?,
                "--checkpoint-every" => options.checkpoint_every = number(arg, args.next())?,
                "--context" => {
                    options.context = usize::try_from(number(arg, args.next())?)
                        .map_err(|_| "--context is too large".to_owned())?;
                }
                "--kernel" => options.kernel = Some(text(arg, args.next())?),
                "--initrd" => options.initrd = Some(text(arg, args.next())?),
                "--cmdline" => options.cmdline = text(arg, args.next())?,
                "--out" => options.out = Some(text(arg, args.next())?),
                "--cpu" => options.cpus = Some(cpu_list(&text(arg, args.next())?)?),
                "--ns-per-exit" => options.ns_per_exit = number(arg, args.next())?,
                "--clock" => {
                    options.clock = match text(arg, args.next())?.as_str() {
                        "work" => ClockKind::Work,
                        "exits" => ClockKind::Exits,
                        other => {
                            return Err(format!("--clock takes `work` or `exits`, got `{other}`"));
                        }
                    };
                }
                "--work" => {
                    let name = text(arg, args.next())?;
                    options.work = Some(WorkUnit::by_name(&name).ok_or_else(|| {
                        format!("--work takes `instructions` or `branches`, got `{name}`")
                    })?);
                }
                "--pace" => options.pace = Some(text(arg, args.next())?.parse()?),
                "--rounds" => options.count.rounds = number(arg, args.next())?,
                "--spins" => options.count.work.spins = number(arg, args.next())?,
                "--length" => options.count.work.length = number(arg, args.next())?,
                "--pages" => options.count.work.pages = number(arg, args.next())?,
                "--storm" => options.count.storm_cycles = number(arg, args.next())?,
                "--neighbour" => options.count.neighbour_hz = number(arg, args.next())?,
                "--forget-every" => options.count.forget_every = number(arg, args.next())?,
                "--keep" => {
                    options.count.keep = usize::try_from(number(arg, args.next())?)
                        .map_err(|_| "--keep is too large".to_owned())?;
                }
                "--stall-seconds" => options.stall_seconds = number(arg, args.next())?,
                "--leak" => options.leaks.plant(&text(arg, args.next())?)?,
                flag if flag.starts_with("--") => return Err(format!("unknown option `{flag}`")),
                name if options.guest.is_none() => options.guest = Some(name.to_owned()),
                extra => return Err(format!("unexpected argument `{extra}`")),
            }
        }
        if options.runs < 2 {
            return Err("--runs needs at least 2: a twin check compares runs".to_owned());
        }
        if options.checkpoint_every == 0 {
            return Err("--checkpoint-every needs at least 1".to_owned());
        }
        if options.clock == ClockKind::Exits && options.pace.is_some() {
            return Err("--pace is what work is worth on the clock, and --clock exits does not \
                        follow work"
                .to_owned());
        }
        if options.leaks.host_work && options.unit().is_none() {
            return Err("--leak host-work needs a count of guest work: give --work with \
                        --clock exits"
                .to_owned());
        }
        Ok(options)
    }

    /// The options a recorded run was made with, and the command that made it.
    fn from_record(record: &saved::Header) -> Result<(Self, Kind), String> {
        let mut options = Self::defaults();
        let command = record.need("command")?;
        let kind = Kind::by_name(command).ok_or_else(|| {
            format!("the record's command is `{command}`, which detvm cannot replay")
        })?;

        let unit = match record.need("work")? {
            "none" => None,
            name => Some(WorkUnit::by_name(name).ok_or_else(|| {
                format!("the record counts work in `{name}`, which this detvm does not know")
            })?),
        };
        options.work = unit;
        options.clock = match record.need("clock")? {
            "work" => ClockKind::Work,
            "exits" => ClockKind::Exits,
            other => return Err(format!("the record's clock is `{other}`")),
        };
        if options.clock == ClockKind::Work {
            if unit.is_none() {
                return Err("the record's clock follows work, and it counts none".to_owned());
            }
            options.pace = Some(record.need("pace")?.parse()?);
        }
        options.ns_per_exit = record.number("ns per exit")?;

        if let Some(kernel) = record.get("kernel") {
            options.kernel = Some(kernel.to_owned());
            options.initrd =
                record.get("initrd").filter(|path| !path.is_empty()).map(str::to_owned);
            options.cmdline = record.need("cmdline")?.to_owned();
            options.mem_mib = record.number("memory mib")?;
            options.rng_seed = record.flag("rng seed")?;
        } else {
            options.guest = Some(record.need("guest")?.to_owned());
            options.long = record.flag("long mode")?;
        }
        options.seed = record.number("seed")?;
        for leak in record.need("leaks")?.split(' ').filter(|name| *name != "none") {
            options.leaks.plant(leak)?;
        }
        options.max_exits = Some(record.number("max exits")?);
        options.checkpoint_every = record.number("checkpoint every")?;
        Ok((options, kind))
    }

    /// What W counts in a run with these options, or `None` when nothing is counted.
    fn unit(&self) -> Option<WorkUnit> {
        match self.clock {
            ClockKind::Work => Some(self.work.unwrap_or(WorkUnit::CHOSEN)),
            ClockKind::Exits => self.work,
        }
    }

    /// What a unit of work is worth on the clock of a run with these options.
    fn clock_pace(&self) -> Pace {
        match (self.clock, self.unit()) {
            (ClockKind::Work, Some(unit)) => self.pace.unwrap_or(unit.pace()),
            _ => Pace::STILL,
        }
    }

    /// The guest these options describe.
    fn guest(&self) -> Result<Guest, String> {
        match (&self.guest, &self.kernel) {
            (Some(_), Some(_)) => Err("give a flat guest or --kernel, not both".to_owned()),
            (None, None) => Err("which guest? Try `detvm guests`, or give --kernel.".to_owned()),
            (Some(name), None) => self.flat(name),
            (None, Some(kernel)) => self.linux(kernel),
        }
    }

    fn flat(&self, name: &str) -> Result<Guest, String> {
        if let Some(guest) = guest::by_name(name) {
            return Ok(Guest::Flat { image: guest.image(), mode: guest.mode });
        }
        let image = std::fs::read(name).map_err(|error| {
            format!("`{name}` is not a built-in guest, and reading it as a file failed: {error}")
        })?;
        Ok(Guest::Flat { image, mode: if self.long { Mode::Long } else { Mode::Real } })
    }

    fn linux(&self, kernel: &str) -> Result<Guest, String> {
        let read = |path: &str| {
            std::fs::read(path).map_err(|error| format!("reading `{path}` failed: {error}"))
        };
        let ram_len = self
            .mem_mib
            .checked_mul(1 << 20)
            .and_then(|bytes| usize::try_from(bytes).ok())
            .ok_or("--mem-mib is too large")?;
        Ok(Guest::Linux {
            kernel: read(kernel)?,
            initrd: self.initrd.as_deref().map(read).transpose()?,
            cmdline: self.cmdline.clone(),
            ram_len,
            rng_seed: self.rng_seed.then(|| Seed(self.seed).bytes_for(RNG_SEED_PURPOSE)),
        })
    }

    /// How run number `index` (counting from zero) of this command should behave.
    fn mode(&self, guest: &Guest, index: usize, kind: Kind) -> RunMode {
        RunMode {
            max_exits: self.max_exits.unwrap_or(guest.default_max_exits()),
            trace: kind != Kind::Boot || self.trace || self.out.is_some(),
            live: kind == Kind::Boot,
            keep_memory: kind != Kind::Boot,
            burst: if kind == Kind::Boot { LIVE_BURST } else { self.checkpoint_every },
            checkpoints: kind != Kind::Boot,
            leaks: self.leaks,
            ns_per_exit: self.ns_per_exit,
            unit: self.unit(),
            pace: self.clock_pace(),
            stall_seconds: self.stall_seconds,
            cpu: self.cpus.as_ref().map(|cpus| cpus[index % cpus.len()]),
            index,
        }
    }
}

/// What a run breaks on purpose.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Leaks {
    /// A leak in the CPU's description.
    cpu: Option<Leak>,
    /// The guest reads the host's time-stamp counter.
    host_tsc: bool,
    /// The host's clock is added to the guest's.
    host_time: bool,
    /// The counter of guest work also runs while the host works for the guest.
    host_work: bool,
}

impl Leaks {
    /// The planted leaks by name, with spaces between, or `none`.
    fn names(&self) -> String {
        let mut names: Vec<&str> = Vec::new();
        names.extend(self.cpu.map(Leak::name));
        names.extend(self.host_tsc.then_some("host-tsc"));
        names.extend(self.host_time.then_some("host-time"));
        names.extend(self.host_work.then_some("host-work"));
        if names.is_empty() { "none".to_owned() } else { names.join(" ") }
    }

    /// Adds the leak called `name`.
    fn plant(&mut self, name: &str) -> Result<(), String> {
        match name {
            "host-tsc" => self.host_tsc = true,
            "host-time" => self.host_time = true,
            "host-work" => self.host_work = true,
            _ => {
                let leak = Leak::by_name(name).ok_or_else(|| {
                    format!(
                        "--leak takes `rdrand`, `host-cpuid`, `host-tsc`, `host-time` or \
                         `host-work`, got `{name}`"
                    )
                })?;
                if self.cpu.is_some_and(|planted| planted != leak) {
                    return Err("the CPU's description can carry one leak: `rdrand` or \
                                `host-cpuid`, not both"
                        .to_owned());
                }
                self.cpu = Some(leak);
            }
        }
        Ok(())
    }
}

/// Which command a run is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Run,
    Boot,
    Twin,
}

impl Kind {
    const ALL: [Self; 3] = [Self::Run, Self::Boot, Self::Twin];

    fn name(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::Boot => "boot",
            Self::Twin => "twin",
        }
    }

    fn by_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }
}

/// A number, in decimal or, after `0x`, in hex.
fn number(flag: &str, value: Option<&String>) -> Result<u64, String> {
    let value = value.ok_or_else(|| format!("{flag} needs a number"))?;
    let parsed = match value.strip_prefix("0x") {
        Some(hex) => u64::from_str_radix(hex, 16),
        None => value.parse(),
    };
    parsed.map_err(|_| format!("{flag} needs a number, got `{value}`"))
}

fn text(flag: &str, value: Option<&String>) -> Result<String, String> {
    value.cloned().ok_or_else(|| format!("{flag} needs a value"))
}

/// A list of CPU numbers such as `2`, `2,6` or `0-3,8`.
fn cpu_list(text: &str) -> Result<Vec<usize>, String> {
    let bad = || format!("--cpu needs a list of CPU numbers such as 2,6 or 0-7, got `{text}`");
    let mut cpus = Vec::new();
    for part in text.split(',') {
        let (first, last) = part.split_once('-').unwrap_or((part, part));
        let first: usize = first.trim().parse().map_err(|_| bad())?;
        let last: usize = last.trim().parse().map_err(|_| bad())?;
        if first > last || last - first > 4096 {
            return Err(bad());
        }
        cpus.extend(first..=last);
    }
    Ok(cpus)
}

/// Something detvm can run.
enum Guest {
    /// Raw machine code.
    Flat { image: Vec<u8>, mode: Mode },
    /// A Linux kernel, given as the contents of its `vmlinux` file.
    Linux {
        kernel: Vec<u8>,
        initrd: Option<Vec<u8>>,
        cmdline: String,
        ram_len: usize,
        rng_seed: Option<[u8; 32]>,
    },
}

impl Guest {
    fn default_max_exits(&self) -> u64 {
        match self {
            Self::Flat { .. } => FLAT_MAX_EXITS,
            Self::Linux { .. } => LINUX_MAX_EXITS,
        }
    }
}

/// How a run should behave beyond running.
#[derive(Clone, Copy)]
struct RunMode {
    max_exits: u64,
    /// Keep every exit. Costs a system call per exit.
    trace: bool,
    /// Write console output to standard output as it appears, and say afterwards what the
    /// guest asked for that the machine does not have.
    live: bool,
    /// Keep a copy of guest memory at the end, for comparing runs.
    keep_memory: bool,
    /// How many exits pass between two stops.
    burst: u64,
    /// Hash the machine's state at every stop.
    checkpoints: bool,
    /// Leaks to plant.
    leaks: Leaks,
    /// How far one exit moves the guest's clock.
    ns_per_exit: u64,
    /// What W counts. `None`: nothing is counted.
    unit: Option<WorkUnit>,
    /// What a unit of work is worth on the clock. [`Pace::STILL`] when work does not move it.
    pace: Pace,
    /// How long a guest may execute without an exit before detvm gives up, in seconds of
    /// real time. Zero waits for ever.
    stall_seconds: u64,
    /// The CPU to run on, when the user chose.
    cpu: Option<usize>,
    /// Which run of the command this is, counting from zero. Without a chosen CPU, run k
    /// goes to the k-th core.
    index: usize,
}

/// A finished run, and where it ran.
struct Ran {
    record: RunRecord,
    /// The CPU the run was pinned to.
    cpu: usize,
    /// What the guest's clock read when the run ended, in nanoseconds.
    clock_ns: u64,
    /// How long the run took on the host. For people only: it reaches no guest and decides
    /// nothing.
    real: std::time::Duration,
    /// The CPU model, microcode and kind of core the run was made on.
    host: saved::Host,
    /// The counter of guest work, in words, or `none`.
    work_counter: String,
}

/// A time in nanoseconds, written in seconds.
fn seconds(ns: u64) -> String {
    format!("{}.{:09} s", ns / 1_000_000_000, ns % 1_000_000_000)
}

fn image(options: &Options) -> Result<ExitCode, String> {
    let name = options.guest.as_deref().ok_or("which guest? Try `detvm guests`.")?;
    let guest = guest::by_name(name).ok_or_else(|| format!("`{name}` is not a built-in guest"))?;
    write_stdout(&guest.image())?;
    Ok(ExitCode::SUCCESS)
}

/// `detvm cpu`: the CPU every guest gets, as text.
fn cpu(options: &Options) -> Result<ExitCode, String> {
    if options.host {
        print!("{}", host_cpuid_text()?);
        return Ok(ExitCode::SUCCESS);
    }
    let table = cpuid::fixed();
    println!("The CPU every guest gets: {}", cpuid::BRAND);
    println!("Its clock runs at {} MHz, by its own description.", cpuid::CLOCK_HZ / 1_000_000);
    println!(
        "Its time-stamp counter is the monitor's clock: one tick is one nanosecond of the \
         guest's time, and one exit moves it {NS_PER_EXIT} ticks."
    );
    println!();
    println!("Features ({}):", cpuid::FEATURES.len());
    let names: Vec<&str> = cpuid::FEATURES.iter().map(|feature| feature.name).collect();
    for line in wrap(&names.join(", "), 86) {
        println!("  {line}");
    }
    println!();
    println!(
        "CPUID table ({} entries). A leaf outside both ranges answers like the last basic \
         leaf, as on an Intel CPU:",
        table.len()
    );
    for line in cpuid::to_text(&table).lines() {
        println!("  {line}");
    }
    println!();
    println!("Model-specific registers the guest reaches directly ({}):", msr::IN_KERNEL.len());
    for register in msr::IN_KERNEL {
        println!("  {:#010x}  {:<22} {}", register.index, register.name, squeeze(register.why));
    }
    println!();
    println!("Model-specific registers the monitor answers ({}):", msr::RULES.len());
    for rule in msr::RULES {
        let read = match rule.read {
            msr::OnRead::Value(value) => format!("reads {value:#x}"),
            msr::OnRead::Clock => "reads the monitor's clock".to_owned(),
            msr::OnRead::Fault => "a read faults".to_owned(),
        };
        let write = match rule.write {
            msr::OnWrite::Ignore => "a write is ignored",
            msr::OnWrite::Fault => "a write faults",
        };
        println!("  {:#010x}  {:<22} {read}, {write}", rule.index, rule.name);
        println!("  {:<10}  {}", "", squeeze(rule.why));
    }
    println!();
    println!("Every other model-specific register faults, read or written.");
    Ok(ExitCode::SUCCESS)
}

/// Collapses the line breaks of a long description into single spaces.
fn squeeze(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Breaks `text` into lines of at most `width` characters, at spaces.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split(' ') {
        match lines.last_mut() {
            Some(line) if line.len() + 1 + word.len() <= width => {
                line.push(' ');
                line.push_str(word);
            }
            _ => lines.push(word.to_owned()),
        }
    }
    lines
}

fn run(options: &Options) -> Result<ExitCode, String> {
    let guest = options.guest()?;
    if matches!(guest, Guest::Linux { .. }) {
        return Err("`run` is for flat guests. Use `detvm boot` for a kernel.".to_owned());
    }
    let ran = run_guest(&guest, options.mode(&guest, 0, Kind::Run))?;
    let record = &ran.record;
    if options.trace {
        eprint!("{}", record.trace);
    }
    save(options, &guest, Kind::Run, 1, &ran)?;
    write_stdout(&record.console)?;
    eprintln!("detvm: on CPU {}: {}", ran.cpu, summary(record));
    eprintln!("detvm: the guest's clock reads {}", seconds(ran.clock_ns));
    Ok(match record.stop {
        // A flat guest that pokes at missing memory did what it was written to do.
        Stop::Halted | Stop::UnmappedMmio { .. } => ExitCode::SUCCESS,
        _ => ExitCode::from(GUEST_ENDED_BADLY),
    })
}

fn boot(options: &Options) -> Result<ExitCode, String> {
    let guest = options.guest()?;
    if matches!(guest, Guest::Flat { .. }) {
        return Err("`boot` needs --kernel. Use `detvm run` for a flat guest.".to_owned());
    }
    let ran = run_guest(&guest, options.mode(&guest, 0, Kind::Boot))?;
    let record = &ran.record;
    if options.trace {
        eprint!("{}", record.trace);
    }
    save(options, &guest, Kind::Boot, 1, &ran)?;
    eprintln!(
        "detvm: the guest ended: {} (on CPU {}, after {} exits, w={})",
        record.stop, ran.cpu, record.exits, record.work
    );
    let kinds: Vec<String> =
        record.trace.counts().iter().map(|(kind, count)| format!("{kind} {count}")).collect();
    eprintln!("detvm: exits and injected interrupts by kind: {}", kinds.join(", "));
    eprintln!(
        "detvm: the guest's clock reads {}. The run took {:.2} s of real time.",
        seconds(ran.clock_ns),
        ran.real.as_secs_f64()
    );
    Ok(match record.stop {
        Stop::Halted => ExitCode::SUCCESS,
        _ => ExitCode::from(GUEST_ENDED_BADLY),
    })
}

fn twin(options: &Options) -> Result<ExitCode, String> {
    let guest = options.guest()?;
    let first = run_guest(&guest, options.mode(&guest, 0, Kind::Twin))?;
    eprintln!("detvm: run 1 on CPU {}: {}", first.cpu, summary(&first.record));
    save(options, &guest, Kind::Twin, 1, &first)?;

    let mut cpus = vec![first.cpu];
    for index in 2..=options.runs {
        let slot = usize::try_from(index - 1).map_err(|_| "--runs is too large".to_owned())?;
        let again = run_guest(&guest, options.mode(&guest, slot, Kind::Twin))?;
        eprintln!("detvm: run {index} on CPU {}: {}", again.cpu, summary(&again.record));
        save(options, &guest, Kind::Twin, index, &again)?;
        cpus.push(again.cpu);

        if let Some(difference) = first_difference(&first.record, &again.record) {
            println!("DIFFERENT: run {index} is not run 1. First difference: {difference}");
            print!("{}", report::differences(&first.record, &again.record, index, options.context));
            return Ok(ExitCode::from(DIFFERENT));
        }
    }
    cpus.sort_unstable();
    cpus.dedup();
    let cores = if cpus.len() == 1 {
        format!("all on CPU {} (the only one on offer)", cpus[0])
    } else {
        let names: Vec<String> = cpus.iter().map(usize::to_string).collect();
        format!("on CPUs {}", names.join(", "))
    };
    println!(
        "identical: {} runs {cores}, {} state hashes each, fingerprint {}",
        options.runs,
        first.record.checkpoints.len() + 1,
        short(&first.record.fingerprint()),
    );
    Ok(ExitCode::SUCCESS)
}

/// What a run was, as its record says it: the machine that made it, what was run and how,
/// and how it ended.
fn record_of(options: &Options, guest: &Guest, kind: Kind, ran: &Ran) -> saved::Header {
    let yes_no = |flag: bool| if flag { "yes" } else { "no" };
    let mut record = saved::Header::new();
    record.set("command", kind.name());
    record.set("host cpu", ran.host.cpu.as_str());
    record.set("host microcode", ran.host.microcode.as_str());
    record.set("host core", ran.host.core.as_str());
    let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    record.set("host kernel", kernel.trim());
    record.set("ran on cpu", ran.cpu.to_string());

    record.set("counter", if options.leaks.host_tsc { "host" } else { "virtual" });
    record.set("clock", if options.clock == ClockKind::Work { "work" } else { "exits" });
    record.set("work", options.unit().map_or("none", WorkUnit::name));
    record.set("work counter", ran.work_counter.as_str());
    record.set("pace", options.clock_pace().to_string());
    record.set("ns per exit", options.ns_per_exit.to_string());

    match guest {
        Guest::Flat { image, mode } => {
            record.set("guest", options.guest.as_deref().unwrap_or_default());
            record.set("long mode", yes_no(*mode == Mode::Long));
            record.set("image hash", saved::hash_hex(image));
        }
        Guest::Linux { kernel, initrd, cmdline, rng_seed, .. } => {
            record.set("kernel", options.kernel.as_deref().unwrap_or_default());
            record.set("kernel hash", saved::hash_hex(kernel));
            record.set("initrd", options.initrd.as_deref().unwrap_or_default());
            record.set("initrd hash", initrd.as_deref().map(saved::hash_hex).unwrap_or_default());
            record.set("cmdline", cmdline.as_str());
            record.set("memory mib", options.mem_mib.to_string());
            record.set("rng seed", yes_no(rng_seed.is_some()));
        }
    }
    record.set("seed", options.seed.to_string());
    record.set("leaks", options.leaks.names());
    record.set("max exits", options.max_exits.unwrap_or(guest.default_max_exits()).to_string());
    record.set("checkpoint every", options.checkpoint_every.to_string());

    record.set("stop", ran.record.stop.to_string());
    record.set("exits", ran.record.exits.to_string());
    record.set("work at end", ran.record.work.to_string());
    record.set("clock at end ns", ran.clock_ns.to_string());
    record.set("fingerprint", saved::hex(&ran.record.fingerprint()));
    record
}

/// Writes one run to files in the directory `--out` names, if it was given: its record and
/// its evidence.
fn save(options: &Options, guest: &Guest, kind: Kind, index: u64, ran: &Ran) -> Result<(), String> {
    let Some(dir) = &options.out else { return Ok(()) };
    let dir = Path::new(dir);
    std::fs::create_dir_all(dir)
        .map_err(|error| format!("creating `{}` failed: {error}", dir.display()))?;
    let evidence = saved::Evidence::of(&ran.record);
    let files: [(&str, Vec<u8>); 4] = [
        ("record", record_of(options, guest, kind, ran).to_text().into_bytes()),
        ("trace", evidence.trace.into_bytes()),
        ("console", evidence.console),
        ("checkpoints", evidence.checkpoints.into_bytes()),
    ];
    for (kind, bytes) in files {
        let path = dir.join(format!("run-{index}.{kind}"));
        std::fs::write(&path, bytes)
            .map_err(|error| format!("writing `{}` failed: {error}", path.display()))?;
    }
    Ok(())
}

/// `detvm replay`: run a recorded run again, on the same kind of CPU, and compare.
fn replay(own: &Options) -> Result<ExitCode, String> {
    let dir = own.guest.as_deref().ok_or("which record? Give the directory that --out wrote.")?;
    let file = |kind: &str| Path::new(dir).join(format!("run-{}.{kind}", own.run));
    let read = |kind: &str| {
        let path = file(kind);
        std::fs::read(&path)
            .map_err(|error| format!("reading `{}` failed: {error}", path.display()))
    };
    let text = |kind: &str| {
        String::from_utf8(read(kind)?)
            .map_err(|_| format!("`{}` is not text", file(kind).display()))
    };

    let recorded = saved::Header::parse(&text("record")?)
        .map_err(|error| format!("`{}`: {error}", file("record").display()))?;
    let (mut options, kind) = Options::from_record(&recorded)?;

    // Where the replay runs is this command's choice. What CPU that is decides whether it
    // runs at all.
    let cpu = match &own.cpus {
        Some(cpus) => cpus[0],
        None => guest_cores()?[0],
    };
    if let Some(why) = saved::refusal(&recorded.host()?, &host_on(cpu)?) {
        return Err(why);
    }
    options.cpus = Some(vec![cpu]);
    options.stall_seconds = own.stall_seconds;
    options.out.clone_from(&own.out);

    // The guest must be the bytes the record was made with, not only a file of that name.
    let guest = options.guest()?;
    let hashes: Vec<(&str, String)> = match &guest {
        Guest::Flat { image, .. } => vec![("image hash", saved::hash_hex(image))],
        Guest::Linux { kernel, initrd, .. } => vec![
            ("kernel hash", saved::hash_hex(kernel)),
            ("initrd hash", initrd.as_deref().map(saved::hash_hex).unwrap_or_default()),
        ],
    };
    for (name, now) in hashes {
        let then = recorded.need(name)?;
        if then != now {
            return Err(format!(
                "the guest is not the one the record was made with: `{name}` was {then} and \
                 is now {now}"
            ));
        }
    }

    let ran = run_guest(&guest, options.mode(&guest, 0, kind))?;
    eprintln!("detvm: replayed on CPU {}: {}", ran.cpu, summary(&ran.record));
    save(&options, &guest, kind, 1, &ran)?;

    let fingerprint = saved::hex(&ran.record.fingerprint());
    if recorded.need("fingerprint")? == fingerprint {
        println!(
            "identical: the replay is the recorded run, {} exits, w={}, fingerprint {}",
            ran.record.exits,
            ran.record.work,
            short(&ran.record.fingerprint())
        );
        return Ok(ExitCode::SUCCESS);
    }
    let then = saved::Evidence {
        trace: text("trace")?,
        console: read("console")?,
        checkpoints: text("checkpoints")?,
    };
    let difference =
        then.first_difference(&saved::Evidence::of(&ran.record)).unwrap_or_else(|| {
            "nothing in the trace, the state hashes or the serial output. What is left is what \
         only the fingerprint covers: the guest's memory"
                .to_owned()
        });
    println!("DIFFERENT: the replay is not the recorded run. First difference: {difference}");
    Ok(ExitCode::from(DIFFERENT))
}

fn summary(record: &RunRecord) -> String {
    format!(
        "{} after {} exits, w={}, rip={:#x}, {} bytes of serial output, fingerprint {}",
        record.stop,
        record.exits,
        record.work,
        record.regs.rip,
        record.console.len(),
        short(&record.fingerprint()),
    )
}

/// A whole number with its thousands set apart, for people.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn grouped(number: u64) -> String {
    let digits = number.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

fn write_stdout(bytes: &[u8]) -> Result<(), String> {
    let mut stdout = io::stdout().lock();
    stdout
        .write_all(bytes)
        .and_then(|()| stdout.flush())
        .map_err(|error| format!("writing to standard output failed: {error}"))
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn kvm_error(error: &detvm_kvm::Error) -> String {
    match error {
        detvm_kvm::Error::Os { call: "open /dev/kvm", .. } => format!(
            "{error}\n  detvm needs KVM. Check that /dev/kvm exists (virtualization enabled in \
             the firmware, the kvm_intel or kvm_amd module loaded) and that this user may open \
             it (usually: membership of the `kvm` group)."
        ),
        detvm_kvm::Error::Counter(detvm_progress::Error::NotExact { .. }) => format!(
            "{error}\n  A guest's clock must not follow a count the host can change. Run the \
             guest on a fast core (`detvm cores` lists them), or count with `--work branches`."
        ),
        detvm_kvm::Error::Counter(detvm_progress::Error::Lost) => format!(
            "{error}\n  The run was ended: a clock that followed this count would have followed \
             the host. `scripts/host-check.sh` says what else on this machine uses the counters."
        ),
        detvm_kvm::Error::Counter(detvm_progress::Error::Os { source, .. })
            if source.kind() == std::io::ErrorKind::PermissionDenied =>
        {
            format!(
                "{error}\n  This user may not open that counter. The setting \
                 `kernel.perf_event_paranoid` decides it: 1 or lower to count a guest's work, 0 \
                 or lower for the storm of `detvm count`. `scripts/host-check.sh` says what it \
                 is set to. `--clock exits` runs a guest on the clock of milestone M3, which \
                 needs no counter."
            )
        }
        detvm_kvm::Error::Counter(_) => format!(
            "{error}\n  The guest's clock follows the guest's work, and this host cannot count \
             it. `--clock exits` runs the guest on the clock of milestone M3, which needs no \
             counter. `detvm host` says what this machine can do."
        ),
        _ => error.to_string(),
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn run_guest(guest: &Guest, mode: RunMode) -> Result<Ran, String> {
    on_kvm::run_guest(guest, mode).map_err(|error| kvm_error(&error))
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn guest_cores() -> Result<Vec<usize>, String> {
    detvm_kvm::cores_for_guests().map_err(|error| kvm_error(&error))
}

/// `detvm count`: experiment E1.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn count(options: &Options) -> Result<ExitCode, String> {
    let asked = &options.count;
    let work = asked.work;
    println!(
        "count: {} rounds, each {} instructions and {} conditional branches by the guest's \
         listing ({} spins, {} bytes, {} pages)",
        grouped(asked.rounds),
        grouped(work.instructions_per_round()),
        grouped(work.branches_per_round()),
        grouped(work.spins),
        grouped(work.length),
        grouped(work.pages),
    );
    let mut disturbances = Vec::new();
    if asked.storm_cycles > 0 {
        disturbances.push(format!(
            "a counter interrupt on the guest's CPU every {} cycles",
            grouped(asked.storm_cycles)
        ));
    }
    if asked.neighbour_hz > 0 {
        disturbances.push(format!(
            "a second thread on the guest's CPU that wakes {} times a second",
            grouped(asked.neighbour_hz)
        ));
    }
    if asked.forget_every > 0 {
        disturbances.push(format!(
            "the guest's memory handed back to the host every {} rounds",
            grouped(asked.forget_every)
        ));
    }
    if options.leaks.host_work {
        disturbances.push("the counters run in the host too (--leak host-work)".to_owned());
    }
    if disturbances.is_empty() {
        println!("count: the host is left as it is");
    } else {
        println!("count: {}", disturbances.join("; "));
    }

    let reports = on_kvm::count(options).map_err(|error| kvm_error(&error))?;
    let mut exact = true;
    let mut totals = [0u64; 2];
    for (report, real) in &reports {
        let cpu = report.cpu.number;
        println!("CPU {cpu}: {}", report.cpu);
        for (tally, total) in report.tallies.iter().zip(&mut totals) {
            *total += tally.total;
            // The most common amounts. A leak can be off by another amount in every round.
            let mut by_times: Vec<(&i64, &u64)> = tally.offsets.iter().collect();
            by_times.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
            let mut offsets: Vec<String> = by_times
                .iter()
                .take(6)
                .map(|(offset, times)| format!("{offset:+} in {} rounds", grouped(**times)))
                .collect();
            if by_times.len() > 6 {
                offsets.push(format!("{} other amounts", by_times.len() - 6));
            }
            println!(
                "CPU {cpu}: {}: {} counted, {} of {} rounds wrong{}",
                tally.counter,
                grouped(tally.total),
                grouped(tally.wrong),
                grouped(report.rounds),
                if offsets.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", offsets.join(", "))
                },
            );
            if tally.wrong > 0 {
                println!(
                    "CPU {cpu}:   {} of the {} wrong rounds are over by exactly the number of \
                     times the guest left guest mode in the round",
                    grouped(tally.over_by_exits),
                    grouped(tally.wrong),
                );
            }
            exact &= tally.wrong == 0;
        }
        let host = &report.host;
        println!(
            "CPU {cpu}: the host took the guest out of guest mode {} times beyond the guest's \
             own {} calls: interrupts {}, page faults {}, other {}. In {} of {} rounds, at \
             most {} in one round. The scheduler took the CPU away {} times. Signals {}.",
            grouped(host.all.saturating_sub(host.ports)),
            grouped(host.ports),
            grouped(host.interrupts),
            grouped(host.page_faults),
            grouped(host.others()),
            grouped(report.disturbed_rounds),
            grouped(report.rounds),
            grouped(report.most_in_one_round),
            grouped(host.preemptions),
            grouped(host.signals),
        );
        let smis = report.smis.map_or_else(|| "not reported".to_owned(), grouped);
        println!(
            "CPU {cpu}: system-management interrupts {smis}. The run took {:.2} s.",
            real.as_secs_f64()
        );
        for wrong in &report.wrong {
            println!(
                "CPU {cpu}:   round {}: {} {}, by the listing {} ({:+}). The host in that \
                 round: interrupts {}, page faults {}, other {}, scheduler {}",
                wrong.round,
                wrong.unit.name(),
                grouped(wrong.counted),
                grouped(wrong.expected),
                i128::from(wrong.counted) - i128::from(wrong.expected),
                wrong.host.interrupts,
                wrong.host.page_faults,
                wrong.host.others(),
                wrong.host.preemptions,
            );
        }
    }
    println!(
        "count: {} instructions and {} conditional branches in all",
        grouped(totals[0]),
        grouped(totals[1])
    );
    if exact {
        println!("exact: every round of every counter came to the listing's count");
        Ok(ExitCode::SUCCESS)
    } else {
        println!("NOT EXACT: at least one round came to another count than the listing's");
        Ok(ExitCode::from(DIFFERENT))
    }
}

/// The CPU model, microcode and kind of core of CPU `cpu`, as a record names them.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn host_on(cpu: usize) -> Result<saved::Host, String> {
    detvm_kvm::on_cpu(cpu, || {
        detvm_progress::HostCpu::here()
            .map_err(|source| detvm_kvm::Error::Os { call: "sched_getcpu", source })
    })
    .map(|cpu| on_kvm::host_of(&cpu))
    .map_err(|error| kvm_error(&error))
}

/// What `detvm host` prints. The first word of each line is fixed, for scripts.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn host_text() -> Result<String, String> {
    let kvm = detvm_kvm::Kvm::open().map_err(|error| kvm_error(&error))?;
    let patched = kvm.has_counter_exit().map_err(|error| kvm_error(&error))?;
    let intel = kvm
        .supported_cpuid()
        .map(|table| cpuid::is_intel(&table))
        .map_err(|error| kvm_error(&error))?;
    let cores = guest_cores()?;
    // The CPU and its counters are asked about on the core a guest would run on.
    let (cpu, work, exact) = detvm_kvm::on_cpu(cores[0], || {
        let cpu = detvm_progress::HostCpu::here()
            .map_err(|source| detvm_kvm::Error::Os { call: "sched_getcpu", source })?;
        let work: Vec<String> = WorkUnit::ALL
            .into_iter()
            .map(|unit| {
                match detvm_progress::GuestCounter::open(unit, detvm_progress::Scope::Guest) {
                    Ok(counter) => format!("{} ({})", unit.name(), counter.describe()),
                    Err(error) => format!("no {} ({error})", unit.name()),
                }
            })
            .collect();
        // What experiment E1 found on this CPU, counter by counter.
        let exact: Vec<String> = WorkUnit::ALL
            .into_iter()
            .map(|unit| {
                let found = match detvm_progress::measured(&cpu, unit) {
                    detvm_progress::Measured::Exact => "exact",
                    detvm_progress::Measured::NotExact(_) => "not exact",
                    detvm_progress::Measured::NotMeasured => "not measured",
                };
                format!("{} {found}", unit.name())
            })
            .collect();
        Ok((cpu, work, exact))
    })
    .map_err(|error| kvm_error(&error))?;
    let counts = WorkUnit::ALL.into_iter().any(|unit| {
        detvm_kvm::on_cpu(cores[0], || {
            Ok(detvm_progress::GuestCounter::open(unit, detvm_progress::Scope::Guest).is_ok())
        })
        .unwrap_or(false)
    });
    let work = if counts {
        format!(
            "work: counted. This machine can count a guest's work: {}. The default is {}.\n\
             exact: {}. What experiment E1 found on this CPU with this microcode, on the \
             cores guests run on. `detvm count` measures it.",
            work.join("; "),
            WorkUnit::CHOSEN.name(),
            exact.join(", ")
        )
    } else {
        format!(
            "work: none. This machine cannot count a guest's work: {}. detvm runs a guest \
             here only with --clock exits.",
            work.join("; ")
        )
    };
    let cores: Vec<String> = cores.iter().map(usize::to_string).collect();
    let counter = if patched {
        "counter: virtual. This KVM has the detvm patch: a guest's time-stamp counter is the \
         monitor's clock."
    } else {
        "counter: host. This KVM is stock, without the detvm patch: a guest would read the \
         host's time-stamp counter, so detvm runs one only with --leak host-tsc."
    };
    let random = if intel {
        "rdrand: faults. This CPU is an Intel one, and can make RDRAND and RDSEED fault."
    } else {
        "rdrand: hidden. This CPU is not an Intel one: RDRAND and RDSEED are hidden from the \
         guest, and a guest that executes them anyway gets hardware randomness."
    };
    Ok(format!(
        "{counter}\n{work}\n{random}\ncores: {}\ncpu: {}\nmicrocode: {}\n",
        cores.join(" "),
        cpu.model_line(),
        cpu.microcode_word()
    ))
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn host_cpuid_text() -> Result<String, String> {
    let table = detvm_kvm::Kvm::open()
        .and_then(|kvm| kvm.supported_cpuid())
        .map_err(|error| kvm_error(&error))?;
    Ok(cpuid::to_text(&table))
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod on_kvm {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, Ordering};

    use std::time::{Duration, Instant};

    use detvm_core::{Board, Clock, Recording, StatePart, VirtualClock, msr};
    use detvm_devices::PcBoard;
    use detvm_kvm::{
        CountPlan, CountReport, Counter, Error, HostReport, LeakyClock, LinuxBoot, Machine, Setup,
        StallGuard, Work,
    };
    use detvm_progress::{HostCpu, Scope};

    use super::{Guest, Options, Ran, RunMode, saved, write_stdout};

    /// A CPU as a record names it.
    pub fn host_of(cpu: &HostCpu) -> saved::Host {
        saved::Host {
            cpu: cpu.model_line(),
            microcode: cpu.microcode_word(),
            core: cpu.core.name().to_owned(),
        }
    }

    /// The clock a run is on: the virtual one, or the one with the planted leak.
    enum RunClock {
        Virtual(VirtualClock),
        Leaky(LeakyClock),
    }

    impl Clock for RunClock {
        fn now_ns(&mut self) -> u64 {
            match self {
                Self::Virtual(clock) => clock.now_ns(),
                Self::Leaky(clock) => clock.now_ns(),
            }
        }

        fn exit_taken(&mut self, work: u64) {
            match self {
                Self::Virtual(clock) => clock.exit_taken(work),
                Self::Leaky(clock) => clock.exit_taken(work),
            }
        }

        fn state(&self) -> StatePart {
            match self {
                Self::Virtual(clock) => clock.state(),
                Self::Leaky(clock) => clock.state(),
            }
        }

        fn wait_until(&mut self, deadline_ns: u64) {
            match self {
                Self::Virtual(clock) => clock.wait_until(deadline_ns),
                Self::Leaky(clock) => clock.wait_until(deadline_ns),
            }
        }
    }

    /// Whether the note about this host's CPU has been printed. Once is enough, however
    /// many runs a command makes.
    static HOST_NOTED: AtomicBool = AtomicBool::new(false);
    /// Whether the note about an unmeasured CPU has been printed.
    static WORK_NOTED: AtomicBool = AtomicBool::new(false);

    pub fn run_guest(guest: &Guest, mode: RunMode) -> Result<Ran, Error> {
        // Pin first: the host's own description of the CPU is read on the core the thread is
        // on, and guest memory should be touched from there too.
        let cpu = choose_cpu(mode)?;
        detvm_kvm::pin_to_cpu(cpu)?;
        let here = HostCpu::here().map_err(|source| Error::Os { call: "sched_getcpu", source })?;
        let host = host_of(&here);
        if let Some(unit) = mode.unit
            && detvm_progress::measured(&here, unit) == detvm_progress::Measured::NotMeasured
            && !WORK_NOTED.swap(true, Ordering::Relaxed)
        {
            eprintln!(
                "detvm: note: nobody has measured whether this CPU counts {} exactly ({}, \
                 microcode {}, a core of the {} kind). `detvm count` measures it.",
                unit.name(),
                host.cpu,
                host.microcode,
                host.core
            );
        }

        let how = Recording {
            max_exits: mode.max_exits,
            burst: mode.burst,
            trace: mode.trace,
            checkpoints: mode.checkpoints,
        };
        let scope = if mode.leaks.host_work { Scope::GuestAndHost } else { Scope::Guest };
        let setup = Setup {
            leak: mode.leaks.cpu,
            counter: if mode.leaks.host_tsc { Counter::Host } else { Counter::Virtual },
            work: mode.unit.map(|unit| Work { unit, scope }),
        };
        let virtual_clock = VirtualClock::on_work(mode.pace, mode.ns_per_exit);
        let mut clock = if mode.leaks.host_time {
            RunClock::Leaky(LeakyClock::around(virtual_clock))
        } else {
            RunClock::Virtual(virtual_clock)
        };
        // How long the run takes is measured for the person at the terminal. It reaches no
        // guest and decides nothing.
        #[allow(clippy::disallowed_methods)]
        let started = Instant::now();
        let describe = |machine: &Machine| {
            machine.vcpu.counter().map_or_else(|| "none".to_owned(), |counter| counter.describe())
        };
        let (record, work_counter) = match guest {
            Guest::Flat { image, mode: cpu_mode } => {
                let mut machine = detvm_kvm::flat_machine(image, *cpu_mode, setup)?;
                note_host(&machine.host, cpu);
                let _guard = guard(&machine, mode)?;
                let work_counter = describe(&machine);
                (detvm_kvm::record_flat_on(&mut machine, how, &mut clock)?, work_counter)
            }
            Guest::Linux { kernel, initrd, cmdline, ram_len, rng_seed } => {
                let boot = LinuxBoot {
                    kernel,
                    initrd: initrd.as_deref(),
                    cmdline,
                    ram_len: *ram_len,
                    rng_seed: rng_seed.as_ref(),
                    setup,
                };
                let machine = detvm_kvm::linux_machine(&boot)?;
                note_host(&machine.host, cpu);
                let _guard = guard(&machine, mode)?;
                let work_counter = describe(&machine);
                (boot_linux(machine, how, mode, &mut clock)?, work_counter)
            }
        };
        let (clock_ns, real) = (clock.now_ns(), started.elapsed());
        Ok(Ran { record, cpu, clock_ns, real, host, work_counter })
    }

    /// Experiment E1 on every CPU the options name, all at once: one guest each. Returns
    /// each CPU's report with how long its run took.
    pub fn count(options: &Options) -> Result<Vec<(CountReport, Duration)>, Error> {
        let cpus = match &options.cpus {
            Some(cpus) => cpus.clone(),
            None => vec![detvm_kvm::cores_for_guests()?[0]],
        };
        let plan = CountPlan {
            work: options.count.work,
            rounds: options.count.rounds,
            scope: if options.leaks.host_work { Scope::GuestAndHost } else { Scope::Guest },
            counter: if options.leaks.host_tsc { Counter::Host } else { Counter::Virtual },
            storm_cycles: options.count.storm_cycles,
            neighbour_hz: options.count.neighbour_hz,
            forget_every: options.count.forget_every,
            keep: options.count.keep,
        };
        std::thread::scope(|scope| {
            let threads: Vec<_> = cpus
                .iter()
                .map(|&cpu| {
                    scope.spawn(move || {
                        detvm_kvm::pin_to_cpu(cpu)?;
                        // How long the run takes is measured for the person at the
                        // terminal. It reaches no guest and decides nothing.
                        #[allow(clippy::disallowed_methods)]
                        let started = Instant::now();
                        let report = detvm_kvm::count(&plan)?;
                        Ok((report, started.elapsed()))
                    })
                })
                .collect();
            threads
                .into_iter()
                .map(|thread| {
                    thread.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
                })
                .collect()
        })
    }

    /// The guard against a guest that stops causing exits, unless the user switched it off.
    fn guard(machine: &Machine, mode: RunMode) -> Result<Option<StallGuard>, Error> {
        if mode.stall_seconds == 0 {
            return Ok(None);
        }
        machine.vcpu.guard_against_stall(Duration::from_secs(mode.stall_seconds)).map(Some)
    }

    /// The cores this process may run guests on, as they were before the first run pinned the
    /// thread to one of them. Asking again later would find only that one.
    static CORES: OnceLock<Vec<usize>> = OnceLock::new();

    /// The CPU for this run: the user's choice, or the core whose turn it is.
    fn choose_cpu(mode: RunMode) -> Result<usize, Error> {
        if let Some(cpu) = mode.cpu {
            return Ok(cpu);
        }
        let cores = match CORES.get() {
            Some(cores) => cores,
            None => {
                let cores = detvm_kvm::cores_for_guests()?;
                CORES.get_or_init(|| cores)
            }
        };
        // The list is never empty: the thread is running somewhere.
        Ok(cores[mode.index % cores.len()])
    }

    /// Says, once, when this host cannot give the guest the fixed CPU.
    fn note_host(host: &HostReport, cpu: usize) {
        let small = detvm_kvm::is_small_core(cpu);
        let own_counter = host.counter == Counter::Virtual;
        if (host.shortfalls.is_empty() && host.intel && !small && own_counter)
            || HOST_NOTED.swap(true, Ordering::Relaxed)
        {
            return;
        }
        if !own_counter {
            eprintln!(
                "detvm: note: the guest reads the host's time-stamp counter (--leak host-tsc). \
                 A guest that looks at it does not run the same way twice."
            );
        }
        if !host.shortfalls.is_empty() {
            let names: Vec<&str> = host.shortfalls.iter().map(|s| s.feature.name).collect();
            eprintln!(
                "detvm: note: this host's CPU lacks {} of the fixed CPU's features ({}). The \
                 guest gets the fixed CPU without them, and this run is not comparable with \
                 one on the reference CPU.",
                names.len(),
                names.join(", ")
            );
        }
        if !host.intel {
            eprintln!(
                "detvm: note: this host's CPU is not an Intel one. It cannot make RDRAND and \
                 RDSEED fault, so a guest that executes them anyway gets hardware randomness."
            );
        }
        if small {
            eprintln!(
                "detvm: note: CPU {cpu} is a small core. The fixed CPU describes a fast one."
            );
        }
    }

    fn boot_linux(
        mut machine: Machine,
        how: Recording,
        mode: RunMode,
        clock: &mut RunClock,
    ) -> Result<detvm_core::RunRecord, Error> {
        let mut board = PcBoard::new();

        // The guest runs in bursts. Between two bursts it is stopped, which is where the
        // console is copied out, and later where snapshots and commands will go.
        let mut printed = 0;
        let record =
            detvm_core::record(&mut machine.vcpu, &mut board, clock, how, |board: &PcBoard| {
                if mode.live {
                    // A console that cannot be written to is no reason to stop the guest.
                    let _ = write_stdout(&board.console()[printed..]);
                    printed = board.console().len();
                }
            })?;

        if mode.live {
            note_what_the_guest_looked_for(&board);
        }
        Ok(if mode.keep_memory { detvm_kvm::with_memory(record, &machine.vcpu) } else { record })
    }

    /// After a boot: what the guest reached for that this machine does not have, and which
    /// model-specific registers it asked the monitor for.
    fn note_what_the_guest_looked_for(board: &PcBoard) {
        if !board.unanswered_ports().is_empty() {
            let ports: Vec<String> =
                board.unanswered_ports().iter().map(|port| format!("{port:#x}")).collect();
            eprintln!("detvm: ports the guest touched that no device answers: {}", ports.join(" "));
        }
        if !board.unanswered_addresses().is_empty() {
            let addresses: Vec<String> =
                board.unanswered_addresses().iter().map(|addr| format!("{addr:#x}")).collect();
            eprintln!(
                "detvm: addresses outside memory the guest touched, which read as all ones: {}",
                addresses.join(" ")
            );
        }
        let accesses = board.msr_accesses();
        if !accesses.is_empty() {
            eprintln!("detvm: model-specific registers the guest asked the monitor for:");
        }
        for (access, count) in accesses {
            let name = msr::rule(access.index).map_or("no rule", |rule| rule.name);
            let what = match (access.write, access.ok) {
                (false, true) => "read",
                (false, false) => "read, which faulted",
                (true, true) => "written, and the write dropped",
                (true, false) => "written, which faulted",
            };
            eprintln!("detvm:   {:#x} ({name}): {what}, {count} time(s)", access.index);
        }
    }
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
const NO_KVM: &str = "this machine cannot run guests: detvm uses KVM, which exists only on \
                      Linux, and supports x86-64 only.";

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn guest_cores() -> Result<Vec<usize>, String> {
    Err(NO_KVM.to_owned())
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn count(_options: &Options) -> Result<ExitCode, String> {
    Err(NO_KVM.to_owned())
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn host_on(_cpu: usize) -> Result<saved::Host, String> {
    Err(NO_KVM.to_owned())
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn host_text() -> Result<String, String> {
    Err(NO_KVM.to_owned())
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn host_cpuid_text() -> Result<String, String> {
    Err(format!("{NO_KVM}\n  `detvm cpu` without --host describes the fixed CPU on any machine."))
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn run_guest(guest: &Guest, mode: RunMode) -> Result<Ran, String> {
    let what = match guest {
        Guest::Flat { image, mode: Mode::Real } => {
            format!(
                "a 16-bit flat guest of {} bytes, loaded at {:#x}",
                image.len(),
                guest::LOAD_ADDR
            )
        }
        Guest::Flat { image, mode: Mode::Long } => {
            format!(
                "a 64-bit flat guest of {} bytes, loaded at {:#x}",
                image.len(),
                guest::LOAD_ADDR_64
            )
        }
        Guest::Linux { kernel, initrd, cmdline, ram_len, rng_seed } => format!(
            "a kernel of {} bytes with {} MiB of memory, an initramfs of {} bytes, {}, and the \
             command line `{cmdline}`",
            kernel.len(),
            ram_len >> 20,
            initrd.as_ref().map_or(0, Vec::len),
            if rng_seed.is_some() { "a random-number seed" } else { "no random-number seed" },
        ),
    };
    let _ = (
        mode.max_exits,
        mode.trace,
        mode.live,
        mode.keep_memory,
        mode.burst,
        mode.checkpoints,
        mode.leaks,
        mode.ns_per_exit,
        mode.unit,
        mode.pace,
        mode.stall_seconds,
        mode.cpu,
        mode.index,
    );
    Err(format!(
        "{NO_KVM}\n  The guest would be {what}.\n  On this machine `cargo test` checks the \
         monitor's logic against a scripted CPU, and scripts/qemu-rig/run.sh runs the real \
         thing inside an emulated x86-64 Linux."
    ))
}
