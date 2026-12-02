//! The `detvm` command.
//!
//! It runs two kinds of guest: flat ones, which are a few bytes of machine code with nothing
//! around them, and a Linux kernel.

#![forbid(unsafe_code)]

use std::io::{self, Write};
use std::process::ExitCode;

use detvm_core::guest::{self, Mode};
use detvm_core::{Difference, RunRecord, Stop, first_difference};

const USAGE: &str = "\
detvm, a deterministic virtual machine monitor (milestone M1)

Usage:
  detvm run <guest> [--trace] [--max-exits N] [--long]
      Run a flat guest once. Its serial output goes to standard output.

  detvm boot --kernel <vmlinux> [--initrd <cpio>] [--cmdline <text>] [--mem-mib N]
             [--trace] [--max-exits N]
      Boot a Linux kernel. Its console goes to standard output as it is written.

  detvm twin <guest> [--runs N] [--max-exits N]
  detvm twin --kernel <vmlinux> [--initrd <cpio>] ... [--runs N]
      Run the guest N times (default 2) and compare each run with the first:
      every exit and injected interrupt, the registers, the serial output and all
      of memory.

  detvm guests
      List the built-in flat guests.

  detvm image <guest>
      Write a built-in guest's raw bytes to standard output.

<guest> is the name of a built-in guest, or the path of a file holding raw machine
code: 16-bit code loaded at 0x1000, or with --long 64-bit code loaded at 0x100000.

--trace prints every exit and every injected interrupt to standard error.

Exit status: 0 the guest ran and halted, 1 twin runs differ, 2 detvm could not run
the guest, 3 the guest ended in another way (reset, fault, exit limit).
";

/// The command line a kernel gets when none is given.
///
/// - `console=ttyS0`: messages go to the serial port.
/// - `earlyprintk=serial,ttyS0`: so do the ones from before the console driver is up.
/// - `noapic`: use the old interrupt controller. The CPU reports no local one either.
/// - `tsc=unstable`: do not keep time by the CPU's time-stamp counter. Until M3 that counter
///   is the host's, and its speed is not something to build the guest's clock on. Time then
///   advances with the timer tick alone.
/// - `random.trust_cpu=off`: do not credit the CPU's random-number instruction.
/// - `panic=-1`: after a panic, reset at once, which ends the run.
const DEFAULT_CMDLINE: &str =
    "console=ttyS0 earlyprintk=serial,ttyS0 noapic tsc=unstable random.trust_cpu=off panic=-1";

/// Exits a flat guest may cause before a run is cut short.
const FLAT_MAX_EXITS: u64 = 1_000_000;
/// The same for a kernel, which causes an exit for every byte it prints and more.
const LINUX_MAX_EXITS: u64 = 100_000_000;
/// Guest memory for a kernel, in MiB.
const DEFAULT_MEM_MIB: u64 = 128;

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
        };
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--trace" => options.trace = true,
                "--long" => options.long = true,
                "--runs" => options.runs = number(arg, args.next())?,
                "--max-exits" => options.max_exits = Some(number(arg, args.next())?),
                "--mem-mib" => options.mem_mib = number(arg, args.next())?,
                "--kernel" => options.kernel = Some(text(arg, args.next())?),
                "--initrd" => options.initrd = Some(text(arg, args.next())?),
                "--cmdline" => options.cmdline = text(arg, args.next())?,
                flag if flag.starts_with("--") => return Err(format!("unknown option `{flag}`")),
                name if options.guest.is_none() => options.guest = Some(name.to_owned()),
                extra => return Err(format!("unexpected argument `{extra}`")),
            }
        }
        if options.runs < 2 {
            return Err("--runs needs at least 2: a twin check compares runs".to_owned());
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
        })
    }
}

fn number(flag: &str, value: Option<&String>) -> Result<u64, String> {
    let value = value.ok_or_else(|| format!("{flag} needs a number"))?;
    value.parse().map_err(|_| format!("{flag} needs a number, got `{value}`"))
}

fn text(flag: &str, value: Option<&String>) -> Result<String, String> {
    value.cloned().ok_or_else(|| format!("{flag} needs a value"))
}

/// Something detvm can run.
enum Guest {
    /// Raw machine code.
    Flat { image: Vec<u8>, mode: Mode },
    /// A Linux kernel, given as the contents of its `vmlinux` file.
    Linux { kernel: Vec<u8>, initrd: Option<Vec<u8>>, cmdline: String, ram_len: usize },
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
    /// Write console output to standard output as it appears.
    live: bool,
    /// Keep a copy of guest memory at the end, for comparing runs.
    keep_memory: bool,
}

fn image(options: &Options) -> Result<ExitCode, String> {
    let name = options.guest.as_deref().ok_or("which guest? Try `detvm guests`.")?;
    let guest = guest::by_name(name).ok_or_else(|| format!("`{name}` is not a built-in guest"))?;
    write_stdout(&guest.image())?;
    Ok(ExitCode::SUCCESS)
}

fn run(options: &Options) -> Result<ExitCode, String> {
    let guest = options.guest()?;
    if matches!(guest, Guest::Linux { .. }) {
        return Err("`run` is for flat guests. Use `detvm boot` for a kernel.".to_owned());
    }
    let mode = RunMode {
        max_exits: options.max_exits.unwrap_or(guest.default_max_exits()),
        trace: true,
        live: false,
        keep_memory: true,
    };
    let record = run_guest(&guest, mode)?;
    if options.trace {
        eprint!("{}", record.trace);
    }
    write_stdout(&record.console)?;
    eprintln!("detvm: {}", summary(&record));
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
    let mode = RunMode {
        max_exits: options.max_exits.unwrap_or(guest.default_max_exits()),
        trace: options.trace,
        live: true,
        keep_memory: false,
    };
    let record = run_guest(&guest, mode)?;
    if options.trace {
        eprint!("{}", record.trace);
    }
    eprintln!("detvm: the guest ended: {}", record.stop);
    Ok(match record.stop {
        Stop::Halted => ExitCode::SUCCESS,
        _ => ExitCode::from(GUEST_ENDED_BADLY),
    })
}

fn twin(options: &Options) -> Result<ExitCode, String> {
    let guest = options.guest()?;
    let mode = RunMode {
        max_exits: options.max_exits.unwrap_or(guest.default_max_exits()),
        trace: true,
        live: false,
        keep_memory: true,
    };
    let first = run_guest(&guest, mode)?;
    eprintln!("detvm: run 1: {}", summary(&first));
    for index in 2..=options.runs {
        let again = run_guest(&guest, mode)?;
        if let Some(difference) = first_difference(&first, &again) {
            eprintln!("detvm: run {index}: {}", summary(&again));
            println!("DIFFERENT: run {index} is not run 1. First difference: {difference}");
            if let Difference::Trace { index: agree, .. } = difference {
                println!(
                    "The runs agree for their first {agree} events, of {} and {}.",
                    first.trace.len(),
                    again.trace.len()
                );
            }
            return Ok(ExitCode::from(DIFFERENT));
        }
    }
    println!("identical: {} runs, fingerprint {:016x}", options.runs, first.fingerprint());
    Ok(ExitCode::SUCCESS)
}

fn summary(record: &RunRecord) -> String {
    format!(
        "{} after {} events, rip={:#x}, {} bytes of serial output, fingerprint {:016x}",
        record.stop,
        record.trace.len(),
        record.regs.rip,
        record.console.len(),
        record.fingerprint(),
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
fn run_guest(guest: &Guest, mode: RunMode) -> Result<RunRecord, String> {
    on_kvm::run_guest(guest, mode).map_err(|error| match &error {
        detvm_kvm::Error::Os { call: "open /dev/kvm", .. } => format!(
            "{error}\n  detvm needs KVM. Check that /dev/kvm exists (virtualization enabled in \
             the firmware, the kvm_intel or kvm_amd module loaded) and that this user may open \
             it (usually: membership of the `kvm` group)."
        ),
        _ => error.to_string(),
    })
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod on_kvm {
    use detvm_core::{RunRecord, Stop, Trace, Vcpu};
    use detvm_devices::PcBoard;
    use detvm_kvm::{Error, HostClock};

    use super::{Guest, Mode, RunMode, write_stdout};

    /// How many exits pass between two looks at the console. Output appears on the terminal
    /// at most this many exits late.
    const BURST: u64 = 64;

    pub fn run_guest(guest: &Guest, mode: RunMode) -> Result<RunRecord, Error> {
        match guest {
            Guest::Flat { image, mode: Mode::Real } => detvm_kvm::run_flat(image, mode.max_exits),
            Guest::Flat { image, mode: Mode::Long } => detvm_kvm::run_flat64(image, mode.max_exits),
            Guest::Linux { kernel, initrd, cmdline, ram_len } => {
                boot(kernel, initrd.as_deref(), cmdline, *ram_len, mode)
            }
        }
    }

    fn boot(
        kernel: &[u8],
        initrd: Option<&[u8]>,
        cmdline: &str,
        ram_len: usize,
        mode: RunMode,
    ) -> Result<RunRecord, Error> {
        let mut vcpu = detvm_kvm::linux_vcpu(kernel, initrd, cmdline, ram_len)?;
        let mut board = PcBoard::new();
        let mut clock = HostClock::start()?;
        let mut trace = if mode.trace { Trace::new() } else { Trace::off() };

        // The guest runs in bursts. Between two bursts it is stopped, which is where the
        // console is copied out, and later where snapshots and commands will go.
        let mut printed = 0;
        let mut exits_left = mode.max_exits;
        let stop = loop {
            let burst = BURST.min(exits_left);
            let stop = detvm_core::run(&mut vcpu, &mut board, &mut clock, &mut trace, burst)?;
            if mode.live {
                // A console that cannot be written to is no reason to stop the guest.
                let _ = write_stdout(&board.console()[printed..]);
                printed = board.console().len();
            }
            exits_left -= burst;
            if stop != Stop::ExitLimit || exits_left == 0 {
                break stop;
            }
        };

        if mode.live && !board.unanswered_ports().is_empty() {
            let ports: Vec<String> =
                board.unanswered_ports().iter().map(|port| format!("{port:#x}")).collect();
            eprintln!("detvm: ports the guest touched that no device answers: {}", ports.join(" "));
        }
        if mode.live && !board.unanswered_addresses().is_empty() {
            let addresses: Vec<String> =
                board.unanswered_addresses().iter().map(|addr| format!("{addr:#x}")).collect();
            eprintln!(
                "detvm: addresses outside memory the guest touched, which read as all ones: {}",
                addresses.join(" ")
            );
        }
        Ok(RunRecord {
            stop,
            trace,
            regs: vcpu.regs()?,
            console: board.console().to_vec(),
            memory: if mode.keep_memory { vcpu.vm().ram().to_vec() } else { Vec::new() },
        })
    }
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn run_guest(guest: &Guest, mode: RunMode) -> Result<RunRecord, String> {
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
        Guest::Linux { kernel, initrd, cmdline, ram_len } => format!(
            "a kernel of {} bytes with {} MiB of memory, an initramfs of {} bytes, and the \
             command line `{cmdline}`",
            kernel.len(),
            ram_len >> 20,
            initrd.as_ref().map_or(0, Vec::len),
        ),
    };
    let _ = (mode.max_exits, mode.trace, mode.live, mode.keep_memory);
    Err(format!(
        "this machine cannot run guests: detvm uses KVM, which exists only on Linux, and \
         supports x86-64 only.\n  The guest would be {what}.\n  On this machine `cargo test` \
         checks the monitor's logic against a scripted CPU, and scripts/qemu-rig/run.sh runs \
         the real thing inside an emulated x86-64 Linux."
    ))
}
