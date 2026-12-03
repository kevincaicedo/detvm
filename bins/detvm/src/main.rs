//! The `detvm` command.
//!
//! It runs two kinds of guest: flat ones, which are a few bytes of machine code with nothing
//! around them, and a Linux kernel.

#![forbid(unsafe_code)]

mod report;

use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;

use detvm_boot::cpuid::{self, Leak};
use detvm_core::clock::NS_PER_EXIT;
use detvm_core::guest::{self, Mode};
use detvm_core::twin::short;
use detvm_core::{RunRecord, Seed, Stop, first_difference, msr};

const USAGE: &str = "\
detvm, a deterministic virtual machine monitor (milestone M3)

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

  detvm cpu [--host]
      Describe the CPU every guest gets: its CPUID table and what each model-specific
      register answers. With --host, print the table KVM offers on this machine.

  detvm cores
      List the CPUs detvm runs guests on when --cpu is not given.

  detvm host
      Say what this machine can do for a guest: whether its KVM has the detvm patch,
      which lets the monitor supply the guest's time-stamp counter, and whether its
      CPU can make RDRAND fault.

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
  --out DIR             Write each run's trace, console and state hashes to files in DIR.
  --trace               Print every exit and every injected interrupt to standard error.
  --checkpoint-every N  For twin: hash the machine's state every N exits (default 100).
  --context N           For twin: show N events before and after the first difference
                        (default 3).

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
  --no-rng-seed         Boot the kernel without a seed for its random numbers.

Exit status: 0 the guest ran and halted, 1 twin runs differ, 2 detvm could not run
the guest or gave up on it, 3 the guest ended in another way (reset, fault, exit limit).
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
    stall_seconds: u64,
    out: Option<String>,
    checkpoint_every: u64,
    context: usize,
    host: bool,
}

impl Options {
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut options = Self {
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
            stall_seconds: DEFAULT_STALL_SECONDS,
            out: None,
            checkpoint_every: DEFAULT_CHECKPOINT_EVERY,
            context: 3,
            host: false,
        };
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--trace" => options.trace = true,
                "--long" => options.long = true,
                "--host" => options.host = true,
                "--no-rng-seed" => options.rng_seed = false,
                "--runs" => options.runs = number(arg, args.next())?,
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
        Ok(options)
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
}

impl Leaks {
    /// Adds the leak called `name`.
    fn plant(&mut self, name: &str) -> Result<(), String> {
        match name {
            "host-tsc" => self.host_tsc = true,
            "host-time" => self.host_time = true,
            _ => {
                let leak = Leak::by_name(name).ok_or_else(|| {
                    format!(
                        "--leak takes `rdrand`, `host-cpuid`, `host-tsc` or `host-time`, got \
                         `{name}`"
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
    save(options, 1, record)?;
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
    save(options, 1, record)?;
    eprintln!(
        "detvm: the guest ended: {} (on CPU {}, after {} exits)",
        record.stop, ran.cpu, record.exits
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
    save(options, 1, &first.record)?;

    let mut cpus = vec![first.cpu];
    for index in 2..=options.runs {
        let slot = usize::try_from(index - 1).map_err(|_| "--runs is too large".to_owned())?;
        let again = run_guest(&guest, options.mode(&guest, slot, Kind::Twin))?;
        eprintln!("detvm: run {index} on CPU {}: {}", again.cpu, summary(&again.record));
        save(options, index, &again.record)?;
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

/// Writes one run's evidence to files in the directory `--out` names, if it was given.
fn save(options: &Options, index: u64, record: &RunRecord) -> Result<(), String> {
    let Some(dir) = &options.out else { return Ok(()) };
    let dir = Path::new(dir);
    std::fs::create_dir_all(dir)
        .map_err(|error| format!("creating `{}` failed: {error}", dir.display()))?;
    let mut checkpoints = String::new();
    for (number, checkpoint) in record.checkpoints.iter().enumerate() {
        checkpoints.push_str(&format!("{number:>6} {checkpoint}\n"));
    }
    checkpoints.push_str(&format!("   end {}\n", record.end));
    let files: [(&str, Vec<u8>); 3] = [
        ("trace", record.trace.to_string().into_bytes()),
        ("console", record.console.clone()),
        ("checkpoints", checkpoints.into_bytes()),
    ];
    for (kind, bytes) in files {
        let path = dir.join(format!("run-{index}.{kind}"));
        std::fs::write(&path, bytes)
            .map_err(|error| format!("writing `{}` failed: {error}", path.display()))?;
    }
    Ok(())
}

fn summary(record: &RunRecord) -> String {
    format!(
        "{} after {} exits, rip={:#x}, {} bytes of serial output, fingerprint {}",
        record.stop,
        record.exits,
        record.regs.rip,
        record.console.len(),
        short(&record.fingerprint()),
    )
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

/// What `detvm host` prints. The first word of each line is fixed, for scripts.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn host_text() -> Result<String, String> {
    let kvm = detvm_kvm::Kvm::open().map_err(|error| kvm_error(&error))?;
    let patched = kvm.has_counter_exit().map_err(|error| kvm_error(&error))?;
    let intel = kvm
        .supported_cpuid()
        .map(|table| cpuid::is_intel(&table))
        .map_err(|error| kvm_error(&error))?;
    let cores: Vec<String> = guest_cores()?.iter().map(usize::to_string).collect();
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
    Ok(format!("{counter}\n{random}\ncores: {}\n", cores.join(" ")))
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

    use detvm_core::{Board, Clock, Recording, VirtualClock, msr};
    use detvm_devices::PcBoard;
    use detvm_kvm::{
        Counter, Error, HostReport, LeakyClock, LinuxBoot, Machine, Setup, StallGuard,
    };

    use super::{Guest, Ran, RunMode, write_stdout};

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

        fn exit_taken(&mut self) {
            match self {
                Self::Virtual(clock) => clock.exit_taken(),
                Self::Leaky(clock) => clock.exit_taken(),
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

    pub fn run_guest(guest: &Guest, mode: RunMode) -> Result<Ran, Error> {
        // Pin first: the host's own description of the CPU is read on the core the thread is
        // on, and guest memory should be touched from there too.
        let cpu = choose_cpu(mode)?;
        detvm_kvm::pin_to_cpu(cpu)?;

        let how = Recording {
            max_exits: mode.max_exits,
            burst: mode.burst,
            trace: mode.trace,
            checkpoints: mode.checkpoints,
        };
        let setup = Setup {
            leak: mode.leaks.cpu,
            counter: if mode.leaks.host_tsc { Counter::Host } else { Counter::Virtual },
        };
        let virtual_clock = VirtualClock::with_step(mode.ns_per_exit);
        let mut clock = if mode.leaks.host_time {
            RunClock::Leaky(LeakyClock::around(virtual_clock))
        } else {
            RunClock::Virtual(virtual_clock)
        };
        // How long the run takes is measured for the person at the terminal. It reaches no
        // guest and decides nothing.
        #[allow(clippy::disallowed_methods)]
        let started = Instant::now();
        let record = match guest {
            Guest::Flat { image, mode: cpu_mode } => {
                let mut machine = detvm_kvm::flat_machine(image, *cpu_mode, setup)?;
                note_host(&machine.host, cpu);
                let _guard = guard(&machine, mode)?;
                detvm_kvm::record_flat_on(&mut machine, how, &mut clock)?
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
                boot_linux(machine, how, mode, &mut clock)?
            }
        };
        Ok(Ran { record, cpu, clock_ns: clock.now_ns(), real: started.elapsed() })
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
