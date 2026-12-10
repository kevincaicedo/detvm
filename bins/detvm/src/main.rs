//! The `detvm` command.
//!
//! It runs two kinds of guest: flat ones, which are a few bytes of machine code with nothing
//! around them, and a Linux kernel.

#![forbid(unsafe_code)]

mod devices;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod explore;
mod report;
mod saved;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod snapshots;

use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;

use detvm_boot::cpuid::{self, Leak};
use detvm_core::clock::NS_PER_EXIT;
use detvm_core::faults::{self, DiskFault, Kind as FaultKind, What};
use detvm_core::guest::CountWork;
use detvm_core::guest::{self, Devices, Mode};
use detvm_core::twin::short;
use detvm_core::{
    Fault, Menu, Pace, Preempt, RunRecord, Seed, Stop, WorkUnit, first_difference, msr,
};
use detvm_devices::Disk;
use detvm_devices::disk::{BadDisk, SECTOR};
use detvm_explore::{Root, Search};

const USAGE: &str = "\
detvm, a deterministic virtual machine monitor (milestone M9)

Usage:
  detvm run <guest> [--trace] [--max-exits N] [--long] [--pc]
      Run a flat guest once. Its serial output goes to standard output.

  detvm boot --kernel <vmlinux> [--initrd <cpio>] [--cmdline <text>] [--mem-mib N]
             [--seed N] [--disk IMAGE]... [--net N] [--entropy] [--trace]
             [--max-exits N]
      Boot a Linux kernel. Its console goes to standard output as it is written. The
      run ends when the kernel halts for good, or when a program in the guest ends it
      with an exit code through the DST port (/dev/dst in the guest).

  detvm twin <guest> [--runs N] [--max-exits N]
  detvm twin --kernel <vmlinux> [--initrd <cpio>] ... [--runs N]
      Run the guest N times (default 2), each time on another core, and compare each
      run with the first: every exit and injected interrupt, a hash of the machine's
      state every so many exits, the registers, the serial output, what the guest told
      the monitor, every packet through the switch, what is on each disk at the end,
      and all of memory. When two runs differ, show where.

  detvm rewind <guest> | --kernel <vmlinux> ... [--every-ms N] [--ahead-ms N]
               [--from-ms N] [--times N]
      Snapshots, put back in place. Run the guest once, untouched. Then run it again
      on another core, and every N milliseconds of its time (--every-ms, default 10,
      from --from-ms on, at most --times times): take a snapshot, let the guest run
      ahead (--ahead-ms, default as far as --every-ms), put the snapshot back, and let
      it run the same stretch again. Both times through the stretch must give the same
      exits and the same state hashes. At the end the whole second run must be the
      first one, hash for hash. Prints for every snapshot how many pages it copied and
      how long that took, and the same for every restore. A snapshot is taken between
      two bursts of --checkpoint-every exits, so --every-ms 0 is one at every burst.
      Exit status 1 when a stretch or the run differs.

  detvm branch <guest> | --kernel <vmlinux> ... [--at-ms N] [--branches N] [--for-ms N]
      Snapshots, as the start of many machines. Run the guest to --at-ms of its time
      (default: until it tells the monitor that its set-up is complete), take a
      snapshot there and seal its memory in a file. Then start N machines from it at
      once (default 8), each on a core of its own and with seeds of its own (the
      run's seeds plus 1, 2, ...), and run each to its end, or for --for-ms of the
      guest's time. Then run each branch again, alone, on another core: it must be
      the branch it was among the others. One more branch keeps the first machine's
      seeds, and must be the first machine from the snapshot on. Exit status 1 when
      one of them differs.

  For both, a flat guest gets the devices of a PC, as with --pc.

  detvm explore --kernel <vmlinux> ... [--campaign-seed N] [--most-runs N]
                [--generation N] [--budget-ms N] [--search weighted|tree|seeds]
                [--root setup|boot] [--tree-mib N] [--burst N] [--keep-going]
                [--fault-kinds LIST] [--cpu LIST] [--out DIR]
      A campaign: many runs of one guest, in search of one that fails. Boot the guest
      once, to where it tells the monitor that its set-up is complete (--root boot:
      not at all), and take a snapshot there: the root of a tree. Every run after
      that is a branch of a node of the tree with three seeds of its own: what the
      guest takes for random, how long its devices take, and where --preempt switches
      its threads. Where a run's guest says something through the DST port that no
      run before said, the run leaves a snapshot, which becomes a node that later
      runs begin at. A run fails when an assertion of the guest's does not hold, when
      the test ends with an exit code other than 0, and when it has not ended after
      --budget-ms of the guest's time (default 10000).
      The runs are planned --generation at a time (default 32) from --campaign-seed
      (default 0), run on every core of `detvm cores` at once (or of --cpu), and
      their results are taken in the order of the plan: the same seed gives the same
      campaign on one core and on eight. The campaign ends with the generation in
      which a run failed (--keep-going: not before --most-runs, default 1000).
      --search says where runs begin: at a node drawn by weight (the default), at any
      node alike (tree), or always at the root (seeds: no tree, the search a tree has
      to beat). --tree-mib is the memory the tree's snapshots may hold (default
      4096). --burst is how many exits lie between two places where a machine can be
      stopped and saved (default 4).
      With --fault-kinds every run has a fourth seed, which draws what breaks in it:
      see the faults below. A campaign without it is the campaign it was before
      there were faults.
      With --out, writes DIR/campaign.report, and DIR/run-N.recipe for every run
      that failed. Exit status 4 when a run failed.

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

  detvm stops [<loop>] [--stops N] [--gap N] [--margin N] [--cpu LIST] [--keep N]
      Experiment E2: does a stop land at the count of work it was asked for, and how
      late does the counter's interrupt arrive? Stop a guest that goes round <loop> for
      ever N times (default 100000), at counts a seed draws, --gap units of work apart
      on average (default 100000). At every stop compare the guest's registers with
      the ones the loop's listing gives for that count. <loop> is one of the spin-*
      guests of `detvm guests`. Without it, every one of them in turn. --margin is how
      far before a count the counter's interrupt is asked for (default 512). Exit
      status 0 when every stop was exact, 1 when one was not. `scripts/e2.sh` runs the
      whole experiment.

  detvm step <guest> [--max-steps N] [--long]
      Run a flat guest one instruction at a time, and print the count of work and the
      registers after each (at most N steps, default 64).

  detvm replay <dir> [--run N] [--cpu LIST] [--out DIR]
      Run a recorded run again and compare. <dir> is a directory that --out wrote, and
      N the number of the run in it (default 1). The record says what was run and how,
      and on which CPU model with which microcode. On another model, another microcode
      or another kind of core the replay is refused.

  detvm replay <file.recipe> [--cpu LIST] [--out DIR]
      Run one run of a campaign again, from the boot: <file.recipe> is a recipe that
      `detvm explore --out` wrote. It names the guest's files by their hashes, the
      machine, and the way from the boot to the run's end: with which seeds, as far
      as which exit. The replay must end where the run ended, with the same verdict
      and the same hash of the machine's state. With --out, writes the run's serial
      output to DIR/replay.console. Exit status 1 when it is another run.

  detvm cpu [--host]
      Describe the CPU every guest gets: its CPUID table and what each model-specific
      register answers. With --host, print the table KVM offers on this machine.

  detvm cores
      List the CPUs detvm runs guests on when --cpu is not given.

  detvm host
      Say what this machine can do for a guest: whether its KVM has the two parts of
      the detvm patch, which let the monitor supply the guest's time-stamp counter and
      run a guest one instruction at a time, whether it can count a guest's work and
      what experiment E1 found about that count on this CPU, whether it can therefore
      stop a guest at an exact count, and whether its CPU can make RDRAND fault.

  detvm guests
      List the built-in flat guests.

  detvm image <guest>
      Write a built-in guest's raw bytes to standard output.

<guest> is the name of a built-in guest, or the path of a file holding raw machine
code: 16-bit code loaded at 0x1000, or with --long 64-bit code loaded at 0x100000.
With --pc the code finds the devices of a PC around it, a timer among them.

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
  --events exact|exits  Where the guest gets what it does not cause itself: a timer's
                        interrupt, a point of --preempt, the end of --max-work.
                        `exact` (the default whenever W is counted): at the count of
                        work it is due at. The monitor stops the guest there, at the
                        same instruction in every run. `exits`: at the guest's first
                        exit after that, as in milestone M4. A guest that never exits
                        then never gets it.
  --preempt N           Seeded preemption: at points of the guest's work that the seed
                        draws, N units apart on average, the guest's timer fires at
                        once. A kernel then switches threads at places no run without
                        this seed reaches.
  --preempt-seed N      The seed the points of --preempt are drawn from, when it is not
                        to be the run's seed.
  --max-work N          End the run when the guest has done N units of work: with
                        --events exact at exactly that count, otherwise at its first
                        exit after it. Default where W is counted: 100,000,000,000 for
                        a flat guest, a hundred times that for a kernel.
  --append WORDS        For a kernel: more words for the end of its command line.
  --stall-seconds N     Give up on a guest that executes for N seconds of real time
                        without one return to the monitor (default 60). 0 waits for
                        ever.

Devices for a kernel. Each is a virtio device, which the kernel finds through words
that detvm adds to its command line. Disks come first, then network cards, then the
entropy device, eight devices at most:
  --disk IMAGE          A disk that starts with the content of the file IMAGE. The file
                        is never written to: what the guest writes stays in memory.
                        `blank:N` is a disk of N MiB of zeroes. Can be given more than
                        once: the first is /dev/vda in the guest, the next /dev/vdb.
                        A request is answered after a time that the seed draws.
  --net N               N network cards, eth0 to eth<N-1> in the guest, all on one
                        switch inside the monitor. A frame arrives at the other cards
                        after a time that the seed draws. Nothing outside the monitor
                        is on that network.
  --entropy             A source of random bytes for the kernel, drawn from the seed.
  --device-seed N       The seed of how long disks and the network take, when it is
                        not to be the run's seed. Other values give other latencies
                        and another order of packets for the same guest and seed.
  --disk-out DIR        Write each disk's content at the end of run N to
                        DIR/run-N.disk-K.img, an image a later run can start from.
  --dirty-every-ms N    Experiment E5: count the pages of memory written to in every
                        N milliseconds of the guest's time, and print the counts at
                        the end. The guest cannot tell, but runs slower.

Faults for a kernel: what the monitor breaks on purpose, and when. A fault is one
line, `at TIME WHAT`, and happens at that time of the guest's clock, so the same
guest with the same seeds and the same faults is the same run. A TIME is a number
with ns, us, ms or s. Each fault is in the run's journal of what the monitor broke,
which is printed at the end and compared by twin:
  --fault LINE          One fault. Can be given more than once.
  --faults FILE         A file with a fault on each line. Empty lines and what
                        follows a # are left out.
      at T power cut [for TIME]        The machine loses its power. Its memory is
                        gone. Each disk keeps what was flushed, and of the writes
                        after that what the seed draws: all, none or some, and of
                        the one the disk had not answered perhaps the first sectors
                        only. After TIME (default 10ms) the guest boots again, with
                        the clock where the cut left it and that time more.
      at T net drop N% for TIME        The switch loses N of 100 frames.
      at T net duplicate N% for TIME   It delivers N of 100 frames twice.
      at T net reorder N% for TIME     It holds N of 100 back, and later ones pass.
      at T net delay TIME for TIME     Every frame takes that much longer.
      at T net partition 0,2 for TIME  Nothing passes between cards 0 and 2 and
                        the other cards.
      at T disk K errors N% for TIME   Disk K fails N of 100 reads and writes.
      at T disk K slow N for TIME      It takes N times as long for each request.
      at T disk K full for TIME        It fails every write. Reads go on.
      at T clock rate A/B for TIME     The guest's clock runs A ns for every B.
      at T clock jump TIME             The guest's clock jumps forward.
      at T kill N                      The guest's agent kills the processes of node
                        N of its plan, as kill -9 does, and starts the node again.
      at T pause N for TIME            The agent stops them, and lets them go on.
      at T memory N SIZE               The agent limits the memory they may hold,
                        to a number of bytes or of K, M or G. A node that needs
                        more is ended by the guest's kernel.
                        The last three are orders to the agent of guest/agent, which
                        asks for them every millisecond of a test. A test is never
                        killed, stopped or limited.
  For explore, faults drawn for each run in place of a list. A run's fourth seed
  draws them, and its recipe replays them:
  --fault-kinds LIST    The kinds to draw from, with commas between: power-cut,
                        net-drop, net-duplicate, net-reorder, net-delay,
                        net-partition, disk-errors, disk-slow, disk-full, clock-rate,
                        clock-jump, kill, pause, memory. Or `all`, which like
                        every net- and disk- kind needs --net and --disk.
  --faults-most N       From 1 to N faults in a run (default 3).
  --fault-window-ms N   Each begins within N milliseconds of the guest's time from
                        where the run begins (default: the budget).
  --fault-nodes N       kill, pause and memory are for nodes 0 to N-1 (default 1).

Options that break determinism on purpose, to show that the checks catch it. --leak
can be given more than once:
  --leak rdrand         Put the RDRAND instruction back in the CPU's description.
  --leak host-cpuid     Describe the host's CPU to the guest, not the fixed one.
  --leak host-tsc       Let the guest read the host's time-stamp counter, as stock KVM
                        does. The only way to run on a host without the detvm patch.
  --leak host-time      Add the host's clock to the guest's clock.
  --leak host-work      Let the counter of guest work run in the host too.
  --leak no-step        Stop the guest where the counter's interrupt leaves it, short
                        of the count it was asked to stop at, and call that the count.
  --leak disk-host-time Answer each disk request later by a time read from the host's
                        clock.
  --leak net-thread     Carry frames from the switch to the cards on a second thread,
                        which hands each one over when the host gets to it.
  --leak snapshot-timer For rewind: put every snapshot back without its timer chip,
                        which keeps the count it has got to.
  --leak snapshot-registers
                        For rewind: put every snapshot back without the CPU's general
                        registers.
  --leak snapshot-device-pages
                        For rewind: put back only the pages of memory that KVM lists
                        as written, which leaves out the ones only a device wrote.
  --leak arrival-order  For explore: take the results of a generation in the order
                        the workers finish, and not in the order of the plan.
  --leak stale-machine  For explore: a machine that is used for another run keeps its
                        timer chip as the run before left it.
  --leak fault-host-time
                        Begin each fault of --fault and --faults a little after its
                        time, by a number read from the host's clock.
  --no-rng-seed         Boot the kernel without a seed for its random numbers.

Exit status: 0 the guest ran and halted, or ended the run with exit code 0. 1 twin
runs differ (or a replay is not its record, or a round of `count` or a stop of `stops`
was not exact, or a snapshot put back or branched did not give the same run). 2 detvm could not run the guest, refused to, or gave up on it. 3 the
guest ended in another way (reset, fault, exit limit, work limit). 4 the guest ended
the run with another exit code, or one of its assertions failed.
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

/// The word on a kernel's command line that tells the guest's agent to ask the monitor
/// for orders, every so often: see `guest/agent`.
const ORDERS_WORD: &str = "detvm.orders=1";

/// Exits a flat guest may cause before a run is cut short.
const FLAT_MAX_EXITS: u64 = 1_000_000;
/// The same for a kernel, which causes an exit for every byte it prints and more.
const LINUX_MAX_EXITS: u64 = 100_000_000;
/// Work a flat guest may do before a run is cut short, in the units W counts: a hundred
/// thousand million, which a spinning guest gets through in well under a minute.
const FLAT_MAX_WORK: u64 = 100_000_000_000;
/// The same for a kernel: a hundred times that, twenty minutes and more of computing with
/// no pause.
const LINUX_MAX_WORK: u64 = 10_000_000_000_000;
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
/// The exit status when the guest ended the run itself and reported a failure: an exit
/// code other than 0, or an assertion that did not hold.
const GUEST_FAILED: u8 = 4;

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
        "stops" => stops(&Options::parse(rest)?),
        "step" => step(&Options::parse(rest)?),
        "replay" => replay(&Options::parse(rest)?),
        "rewind" => rewind(&Options::parse(rest)?),
        "branch" => branch(&Options::parse(rest)?),
        "explore" => explore_command(&Options::parse(rest)?),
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
                println!("{:<11} {}", guest.name, guest.about);
            }
            for spin in detvm_core::spins::ALL {
                println!("{:<11} {} (a loop of experiment E2)", spin.name, spin.about);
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
    /// Where the guest gets what it does not cause itself, when the user said.
    events: Option<Events>,
    /// Seeded preemption: the mean gap between two points, in units of work.
    preempt: Option<u64>,
    /// The seed of the points, when it is not the run's.
    preempt_seed: Option<u64>,
    /// More words for the kernel's command line.
    append: Option<String>,
    /// The disks of a kernel's machine, as given: the path of an image, or `blank:N`.
    disks: Vec<String>,
    /// How many network cards it has.
    cards: u64,
    /// Whether it has an entropy device.
    entropy: bool,
    /// The seed of what takes time in the devices, when it is not the run's seed.
    device_seed: Option<u64>,
    /// Where to write each disk's content at the end of a run.
    disk_out: Option<String>,
    /// For `boot`: count the pages written to every so many milliseconds of the guest's
    /// time (experiment E5).
    dirty_every_ms: Option<u64>,
    /// Give a flat guest from a file the devices of a PC.
    pc: bool,
    /// For `stops` and `step`: the experiment's own numbers.
    stops: StopOptions,
    /// The most work the guest may do.
    max_work: Option<u64>,
    stall_seconds: u64,
    out: Option<String>,
    checkpoint_every: u64,
    context: usize,
    host: bool,
    /// For `count`: the experiment's own numbers.
    count: CountOptions,
    /// For `replay`: which run of the directory.
    run: u64,
    /// For `rewind` and `branch`.
    snap: SnapOptions,
    /// For `explore`.
    explore: ExploreOptions,
    /// The faults planted in the run, in the order they were given (milestone M9).
    faults: Vec<Fault>,
    /// For `explore`: the kinds of fault a run's own schedule is drawn from.
    fault_kinds: Vec<FaultKind>,
}

/// The options of `explore`: the campaign's own, beside those of its guest's machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ExploreOptions {
    /// The campaign's seed.
    seed: u64,
    /// The most runs.
    runs: u64,
    /// How many runs a generation has.
    width: u64,
    /// How much of the guest's time one run may take, in milliseconds.
    budget_ms: u64,
    /// How much of the guest's time the first machine may take to get to the root.
    boot_ms: u64,
    /// How the campaign chooses where its runs begin.
    search: Search,
    /// Where the tree begins.
    root: Root,
    /// How much memory the tree's snapshots may hold, in MiB.
    tree_mib: u64,
    /// Go on after a run has failed.
    keep_going: bool,
    /// How many exits pass between two places where a machine can be stopped and saved.
    burst: u64,
    /// The most faults a run's schedule holds.
    faults_most: u64,
    /// Within how much of the guest's time from a run's start its faults begin, in
    /// milliseconds. Without it, within the run's budget.
    fault_window_ms: Option<u64>,
    /// How many nodes the guest's agent runs: what `kill`, `pause` and `memory` can name.
    fault_nodes: u64,
}

/// The options of the snapshot commands, `rewind` and `branch`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SnapOptions {
    /// `rewind`: how far apart the snapshots are, in milliseconds of the guest's time.
    every_ms: u64,
    /// `rewind`: how far the guest runs ahead of a snapshot before it is put back. `None`:
    /// as far as to the next snapshot.
    ahead_ms: Option<u64>,
    /// `rewind`: the guest's time of the first snapshot.
    from_ms: u64,
    /// `rewind`: the most snapshots to take.
    times: Option<u64>,
    /// `branch`: the guest's time of the snapshot. `None`: when the guest says that its
    /// set-up is complete.
    at_ms: Option<u64>,
    /// `branch`: how many branches.
    branches: u64,
    /// `branch`: how long each branch runs. `None`: to the end of the run.
    for_ms: Option<u64>,
}

/// What moves the guest's clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClockKind {
    /// The guest's work, and its exits.
    Work,
    /// Its exits alone.
    Exits,
}

/// Where the guest gets what it does not cause itself: a timer's interrupt, a point of
/// seeded preemption, the end of its budget of work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Events {
    /// At the exact W it is due at. The monitor stops the guest there.
    Exact,
    /// At the guest's first exit after it is due, as in milestone M4.
    Exits,
}

impl Events {
    fn name(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::Exits => "exits",
        }
    }

    fn by_name(name: &str) -> Option<Self> {
        [Self::Exact, Self::Exits].into_iter().find(|events| events.name() == name)
    }
}

/// What `detvm stops` and `detvm step` were asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StopOptions {
    stops: u64,
    gap: u64,
    /// How far before a count the counter's interrupt is asked for. `None`: detvm's own.
    margin: Option<u64>,
    max_steps: u64,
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
            events: None,
            preempt: None,
            preempt_seed: None,
            append: None,
            disks: Vec::new(),
            cards: 0,
            entropy: false,
            device_seed: None,
            disk_out: None,
            dirty_every_ms: None,
            pc: false,
            stops: StopOptions { stops: 100_000, gap: 100_000, margin: None, max_steps: 64 },
            max_work: None,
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
            snap: SnapOptions {
                every_ms: 10,
                ahead_ms: None,
                from_ms: 0,
                times: None,
                at_ms: None,
                branches: 8,
                for_ms: None,
            },
            explore: ExploreOptions {
                seed: 0,
                runs: 1_000,
                width: 32,
                budget_ms: 10_000,
                boot_ms: 60_000,
                search: Search::Weighted,
                root: Root::SetupComplete,
                tree_mib: 4_096,
                keep_going: false,
                burst: 4,
                faults_most: 3,
                fault_window_ms: None,
                fault_nodes: 1,
            },
            faults: Vec::new(),
            fault_kinds: Vec::new(),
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
                "--events" => {
                    let name = text(arg, args.next())?;
                    options.events = Some(Events::by_name(&name).ok_or_else(|| {
                        format!("--events takes `exact` or `exits`, got `{name}`")
                    })?);
                }
                "--preempt" => options.preempt = Some(number(arg, args.next())?),
                "--preempt-seed" => options.preempt_seed = Some(number(arg, args.next())?),
                "--append" => options.append = Some(text(arg, args.next())?),
                "--disk" => options.disks.push(text(arg, args.next())?),
                "--net" => options.cards = number(arg, args.next())?,
                "--entropy" => options.entropy = true,
                "--device-seed" => options.device_seed = Some(number(arg, args.next())?),
                "--disk-out" => options.disk_out = Some(text(arg, args.next())?),
                "--dirty-every-ms" => options.dirty_every_ms = Some(number(arg, args.next())?),
                "--pc" => options.pc = true,
                "--stops" => options.stops.stops = number(arg, args.next())?,
                "--gap" => options.stops.gap = number(arg, args.next())?,
                "--margin" => options.stops.margin = Some(number(arg, args.next())?),
                "--max-steps" => options.stops.max_steps = number(arg, args.next())?,
                "--max-work" => options.max_work = Some(number(arg, args.next())?),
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
                "--every-ms" => options.snap.every_ms = number(arg, args.next())?,
                "--ahead-ms" => options.snap.ahead_ms = Some(number(arg, args.next())?),
                "--from-ms" => options.snap.from_ms = number(arg, args.next())?,
                "--times" => options.snap.times = Some(number(arg, args.next())?),
                "--at-ms" => options.snap.at_ms = Some(number(arg, args.next())?),
                "--branches" => options.snap.branches = number(arg, args.next())?,
                "--for-ms" => options.snap.for_ms = Some(number(arg, args.next())?),
                "--campaign-seed" => options.explore.seed = number(arg, args.next())?,
                "--most-runs" => options.explore.runs = number(arg, args.next())?,
                "--generation" => options.explore.width = number(arg, args.next())?,
                "--budget-ms" => options.explore.budget_ms = number(arg, args.next())?,
                "--boot-ms" => options.explore.boot_ms = number(arg, args.next())?,
                "--tree-mib" => options.explore.tree_mib = number(arg, args.next())?,
                "--burst" => options.explore.burst = number(arg, args.next())?,
                "--keep-going" => options.explore.keep_going = true,
                "--fault" => {
                    let line = text(arg, args.next())?;
                    let fault = Fault::parse(&line).map_err(|why| format!("--fault: {why}"))?;
                    options.faults.push(fault);
                }
                "--faults" => {
                    let path = text(arg, args.next())?;
                    let lines = std::fs::read_to_string(&path)
                        .map_err(|error| format!("reading `{path}` failed: {error}"))?;
                    let schedule =
                        faults::parse(&lines).map_err(|why| format!("`{path}`: {why}"))?;
                    options.faults.extend(schedule);
                }
                "--fault-kinds" => {
                    options.fault_kinds = Menu::kinds(&text(arg, args.next())?)
                        .map_err(|why| format!("--fault-kinds: {why}"))?;
                }
                "--faults-most" => options.explore.faults_most = number(arg, args.next())?,
                "--fault-window-ms" => {
                    options.explore.fault_window_ms = Some(number(arg, args.next())?);
                }
                "--fault-nodes" => options.explore.fault_nodes = number(arg, args.next())?,
                "--search" => {
                    options.explore.search = match text(arg, args.next())?.as_str() {
                        "seeds" => Search::Seeds,
                        "tree" => Search::Tree,
                        "weighted" => Search::Weighted,
                        other => {
                            return Err(format!(
                                "--search takes `seeds`, `tree` or `weighted`, got `{other}`"
                            ));
                        }
                    };
                }
                "--root" => {
                    options.explore.root = match text(arg, args.next())?.as_str() {
                        "boot" => Root::Boot,
                        "setup" => Root::SetupComplete,
                        other => {
                            return Err(format!("--root takes `boot` or `setup`, got `{other}`"));
                        }
                    };
                }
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
        if options.snap.branches == 0 {
            return Err("--branches needs at least 1".to_owned());
        }
        let explore = options.explore;
        if explore.runs == 0 || explore.width == 0 || explore.burst == 0 || explore.budget_ms == 0 {
            return Err(
                "--most-runs, --generation, --burst and --budget-ms need at least 1".to_owned()
            );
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
        options.check_events()?;
        options.check_devices()?;
        options.check_faults()?;
        Ok(options)
    }

    /// Whether a power cut can happen in a run: one that was planted, or one that a
    /// campaign can draw.
    fn has_power_cuts(&self) -> bool {
        self.faults.iter().any(|fault| matches!(fault.what, What::PowerCut { .. }))
            || self.fault_kinds.contains(&FaultKind::PowerCut)
    }

    /// Whether a fault of a run can be an order to the guest's agent: to kill a node, to
    /// pause one, to take memory from one.
    fn has_orders(&self) -> bool {
        self.faults.iter().any(|fault| fault.what.is_an_order())
            || self.fault_kinds.iter().any(|kind| kind.is_an_order())
    }

    /// What a campaign draws each run's schedule from, when it draws any.
    fn menu(&self) -> Option<Menu> {
        if self.fault_kinds.is_empty() {
            return None;
        }
        let asked = self.explore;
        Some(Menu {
            kinds: self.fault_kinds.clone(),
            most: asked.faults_most,
            window_ns: asked.fault_window_ms.unwrap_or(asked.budget_ms).saturating_mul(1_000_000),
            ports: usize::try_from(self.cards).unwrap_or(usize::MAX),
            disks: self.disks.len(),
            nodes: usize::try_from(asked.fault_nodes).unwrap_or(usize::MAX),
        })
    }

    /// Refuses the faults that cannot happen to the machine the options describe.
    fn check_faults(&self) -> Result<(), String> {
        if self.leaks.fault_time && self.faults.is_empty() {
            return Err("--leak fault-host-time begins the faults of --fault and --faults \
                        late, and none was given"
                .to_owned());
        }
        if self.faults.is_empty() && self.fault_kinds.is_empty() {
            return Ok(());
        }
        if self.kernel.is_none() && self.guest.is_some() {
            return Err("--fault, --faults and --fault-kinds break the machine of a kernel: \
                        a flat guest has no disk, no network and no agent"
                .to_owned());
        }
        let disks = self.disks.len();
        for fault in &self.faults {
            match fault.what {
                What::Net { .. } if self.cards == 0 => {
                    return Err(format!(
                        "`{fault}` is a fault of the network, and no --net was given"
                    ));
                }
                What::Disk { disk, .. } if disk >= disks => {
                    return Err(format!(
                        "`{fault}` is a fault of disk {disk}, and the machine has {disks} \
                         disk(s): give --disk"
                    ));
                }
                What::Disk { fault: DiskFault::Slow { times: 0 }, .. } => {
                    return Err(format!("`{fault}`: a disk cannot be 0 times as slow"));
                }
                _ => {}
            }
        }
        for kind in &self.fault_kinds {
            let name = kind.name();
            if name.starts_with("net-") && self.cards == 0 {
                return Err(format!(
                    "--fault-kinds has `{name}`, a fault of the network, and no --net was given"
                ));
            }
            if name.starts_with("disk-") && disks == 0 {
                return Err(format!(
                    "--fault-kinds has `{name}`, a fault of a disk, and no --disk was given"
                ));
            }
        }
        if self.explore.faults_most == 0 || self.explore.fault_nodes == 0 {
            return Err("--faults-most and --fault-nodes need at least 1".to_owned());
        }
        if self.explore.fault_window_ms == Some(0) {
            return Err("--fault-window-ms needs at least 1".to_owned());
        }
        if self.has_power_cuts() {
            if self.leaks.host_time {
                return Err("after a power cut the machine is the one from before its first \
                            instruction, with the clock of the run, and --leak host-time \
                            puts the host's clock in it: the two do not go together"
                    .to_owned());
            }
            if self.dirty_every_ms.is_some() {
                return Err("a machine that can lose its power keeps note of the pages its \
                            guest writes to, to put them back, and --dirty-every-ms counts \
                            the same notes: the two do not go together"
                    .to_owned());
            }
        }
        Ok(())
    }

    /// How many virtio devices the options ask for.
    fn device_count(&self) -> u64 {
        self.disks.len() as u64 + self.cards + u64::from(self.entropy)
    }

    /// Refuses the combinations of options about devices that cannot mean anything.
    fn check_devices(&self) -> Result<(), String> {
        let most = detvm_devices::virtio::MAX_DEVICES as u64;
        if self.device_count() > most {
            return Err(format!(
                "{} devices were asked for (--disk, --net, --entropy), and a machine holds at \
                 most {most}: each needs an interrupt line of its own",
                self.device_count()
            ));
        }
        if self.device_count() > 0 && self.kernel.is_none() && self.guest.is_some() {
            return Err("--disk, --net and --entropy are devices for a kernel: a flat guest \
                        has no driver for them"
                .to_owned());
        }
        if self.device_seed.is_some() && self.disks.is_empty() && self.cards == 0 {
            return Err("--device-seed is the seed of how long disks and the network take, \
                        and neither --disk nor --net was given"
                .to_owned());
        }
        if self.disk_out.is_some() && self.disks.is_empty() {
            return Err("--disk-out writes the disks' content, and no --disk was given".to_owned());
        }
        if self.leaks.disk_time && self.disks.is_empty() {
            return Err("--leak disk-host-time slows a disk by the host's clock, and no --disk \
                        was given"
                .to_owned());
        }
        if self.leaks.net_thread && self.cards == 0 {
            return Err("--leak net-thread carries frames between network cards on a second \
                        thread, and no --net was given"
                .to_owned());
        }
        if self.dirty_every_ms == Some(0) {
            return Err("--dirty-every-ms needs at least 1".to_owned());
        }
        Ok(())
    }

    /// Refuses the combinations of options about stops that cannot mean anything.
    fn check_events(&self) -> Result<(), String> {
        let needs_work = |what: &str| {
            format!(
                "{what} needs a count of guest work: the guest is stopped at a count. Give \
                 --work with --clock exits"
            )
        };
        if self.unit().is_none() {
            if self.events == Some(Events::Exact) {
                return Err(needs_work("--events exact"));
            }
            if self.preempt.is_some() {
                return Err(needs_work("--preempt"));
            }
            if self.leaks.no_step {
                return Err(needs_work("--leak no-step"));
            }
        }
        if self.events() == Events::Exits {
            if self.preempt.is_some() {
                return Err("--preempt stops the guest between two of its exits, and --events \
                            exits never does"
                    .to_owned());
            }
            if self.leaks.no_step {
                return Err("--leak no-step breaks the stop at an exact count, and --events \
                            exits makes none"
                    .to_owned());
            }
        }
        if self.leaks.host_work && self.events() == Events::Exact {
            return Err("--leak host-work puts the host's work into the count, and a stop at \
                        an exact count needs a count the host cannot move. Leave --events \
                        out: with this leak a guest gets what is due to it at its exits"
                .to_owned());
        }
        if self.preempt == Some(0) {
            return Err("--preempt needs at least 1: the mean gap between two points, in \
                        units of work"
                .to_owned());
        }
        if self.preempt_seed.is_some() && self.preempt.is_none() {
            return Err("--preempt-seed is the seed of --preempt's points, and --preempt \
                        was not given"
                .to_owned());
        }
        Ok(())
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
        // Records from before milestone M5 have none of the three: every run was made with
        // events at exits, no preemption and no budget of work.
        options.events = Some(match record.get("events") {
            None => Events::Exits,
            Some(name) => {
                Events::by_name(name).ok_or_else(|| format!("the record's events are `{name}`"))?
            }
        });
        let optional = |name: &str| match record.get(name) {
            None | Some("none") => Ok(None),
            Some(_) => record.number(name).map(Some),
        };
        options.preempt = optional("preempt")?;
        options.preempt_seed = optional("preempt seed")?;
        options.max_work = optional("max work")?;

        if let Some(kernel) = record.get("kernel") {
            options.kernel = Some(kernel.to_owned());
            options.initrd =
                record.get("initrd").filter(|path| !path.is_empty()).map(str::to_owned);
            options.cmdline = record.need("cmdline")?.to_owned();
            // Before milestone M6 a record's command line had the appended words in it.
            options.append =
                record.get("append").filter(|words| !words.is_empty()).map(str::to_owned);
            options.mem_mib = record.number("memory mib")?;
            options.rng_seed = record.flag("rng seed")?;
            // Records from before milestone M6 have none of these: no machine had a device
            // beyond the board's own.
            if let Some(disks) = record.get("disks") {
                options.disks =
                    disks.split(' ').filter(|disk| !disk.is_empty()).map(str::to_owned).collect();
            }
            options.cards = optional("cards")?.unwrap_or(0);
            options.entropy = record.get("entropy") == Some("yes");
            options.device_seed = optional("device seed")?;
            // Records from before milestone M9 have none of these: nothing was broken
            // on purpose.
            for line in record.get("faults").unwrap_or_default().split("; ") {
                if !line.is_empty() {
                    let fault =
                        Fault::parse(line).map_err(|why| format!("the record's faults: {why}"))?;
                    options.faults.push(fault);
                }
            }
            if let Some(kinds) = record.get("fault kinds").filter(|kinds| !kinds.is_empty()) {
                options.fault_kinds = Menu::kinds(kinds)
                    .map_err(|why| format!("the record's kinds of fault: {why}"))?;
                options.explore.faults_most = record.number("faults most")?;
                options.explore.fault_window_ms = Some(record.number("fault window ms")?);
                options.explore.fault_nodes = record.number("fault nodes")?;
            }
        } else {
            options.guest = Some(record.need("guest")?.to_owned());
            options.long = record.flag("long mode")?;
            options.pc = record.get("devices") == Some("pc");
        }
        options.seed = record.number("seed")?;
        for leak in record.need("leaks")?.split(' ').filter(|name| *name != "none") {
            options.leaks.plant(leak)?;
        }
        options.max_exits = Some(record.number("max exits")?);
        options.checkpoint_every = record.number("checkpoint every")?;
        options.check_events()?;
        options.check_devices()?;
        options.check_faults()?;
        Ok((options, kind))
    }

    /// Refuses a leak that only `rewind` can plant: in any other command it would be
    /// named in the run's record and do nothing.
    fn no_snapshot_leak(&self, command: &str) -> Result<(), String> {
        match self.leaks.snapshot {
            Some(leak) => Err(format!(
                "--leak {} is about putting a snapshot back: `{command}` takes none. Use \
                 `detvm rewind`.",
                leak.name()
            )),
            None => Ok(()),
        }
    }

    /// Where the guest of a run with these options gets what it does not cause itself: as
    /// the user said, or at the exact W whenever W is counted. With the planted leak that
    /// puts the host's work in the count, at exits: a stop at a count that the host
    /// changes would land nowhere in particular, and the leak is about the count.
    fn events(&self) -> Events {
        let exact = self.unit().is_some() && !self.leaks.host_work;
        self.events.unwrap_or(if exact { Events::Exact } else { Events::Exits })
    }

    /// The most work the guest of a run with these options may do: as the user said, or
    /// the guest's own budget whenever W is counted. A run that counts nothing has none.
    fn work_budget(&self, guest: &Guest) -> Option<u64> {
        self.max_work.or_else(|| self.unit().map(|_| guest.default_max_work()))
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
            let devices = if self.pc { Devices::Pc } else { guest.devices };
            return Ok(Guest::Flat { image: guest.image(), mode: guest.mode, devices });
        }
        let image = std::fs::read(name).map_err(|error| {
            format!("`{name}` is not a built-in guest, and reading it as a file failed: {error}")
        })?;
        Ok(Guest::Flat {
            image,
            mode: if self.long { Mode::Long } else { Mode::Real },
            devices: if self.pc { Devices::Pc } else { Devices::First },
        })
    }

    /// The kernel's command line: the one given or the default, the words to append, and
    /// one word for each virtio device, which says where the kernel finds it.
    fn kernel_cmdline(&self) -> String {
        let mut cmdline = self.cmdline.clone();
        let devices = usize::try_from(self.device_count()).unwrap_or(usize::MAX);
        // The agent asks the monitor for orders only when it is told that some may come:
        // asking takes the guest's time, and a run without such faults is to be the run
        // it was before there were any.
        let orders = self.has_orders().then(|| ORDERS_WORD.to_owned());
        let words =
            [self.append.clone(), orders, Some(detvm_devices::virtio::kernel_words(devices))];
        for words in words.into_iter().flatten().filter(|words| !words.is_empty()) {
            cmdline.push(' ');
            cmdline.push_str(&words);
        }
        cmdline
    }

    /// One disk as the options give it: the content of an image file, or `blank:N` for N
    /// mebibytes of zeroes.
    fn disk(given: &str) -> Result<DiskSource, String> {
        if let Some(size) = given.strip_prefix("blank:") {
            let bytes = size
                .parse::<u64>()
                .ok()
                .filter(|mib| *mib > 0)
                .and_then(|mib| mib.checked_mul(1 << 20))
                .ok_or_else(|| format!("--disk blank:N needs a size in MiB, got `{size}`"))?;
            return Ok(DiskSource::Blank(bytes));
        }
        let image = std::fs::read(given)
            .map_err(|error| format!("reading the disk image `{given}` failed: {error}"))?;
        // The checks the disk itself makes, here where the file's name is still known.
        let len = image.len() as u64;
        let bad = if len == 0 {
            Some(BadDisk::Empty)
        } else if !len.is_multiple_of(SECTOR) {
            Some(BadDisk::NotSectors(len))
        } else {
            None
        };
        match bad {
            Some(why) => Err(format!("`{given}` cannot be a disk: {why}")),
            None => Ok(DiskSource::Image(image)),
        }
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
            cmdline: self.kernel_cmdline(),
            ram_len,
            rng_seed: self.rng_seed.then(|| Seed(self.seed).bytes_for(RNG_SEED_PURPOSE)),
            disks: self.disks.iter().map(|given| Self::disk(given)).collect::<Result<_, _>>()?,
            cards: usize::try_from(self.cards).map_err(|_| "--net is too large".to_owned())?,
            entropy: self.entropy,
            faults: self.faults.clone(),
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
            events: self.events(),
            preempt: self.preempt.map(|mean_gap| Preempt {
                seed: Seed(self.preempt_seed.unwrap_or(self.seed)),
                mean_gap,
            }),
            max_work: self.work_budget(guest),
            stall_seconds: self.stall_seconds,
            cpu: self.cpus.as_ref().map(|cpus| cpus[index % cpus.len()]),
            index,
            seed: self.seed,
            device_seed: self.device_seed.unwrap_or(self.seed),
            keep_disks: self.disk_out.is_some(),
            dirty_every_ns: self
                .dirty_every_ms
                .filter(|_| kind == Kind::Boot)
                .map(|ms| ms.saturating_mul(1_000_000)),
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
    /// A stop at a count of work is made where the counter's interrupt leaves the guest,
    /// without stepping to the count.
    no_step: bool,
    /// Every disk request takes longer by a number read from the host's clock.
    disk_time: bool,
    /// Frames between network cards travel through a second thread, and arrive when the
    /// host gets round to it.
    net_thread: bool,
    /// A restore leaves one piece of the snapshot out.
    snapshot: Option<SnapshotLeak>,
    /// A campaign takes the results of a generation in the order they arrive.
    arrival_order: bool,
    /// A campaign's machine keeps its timer chip from the run it did before.
    stale_machine: bool,
    /// A planted fault begins later than its time, by a number read from the host's clock.
    fault_time: bool,
}

/// A piece of state that a restore leaves out on purpose: for `rewind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SnapshotLeak {
    /// The timer chip.
    Timer,
    /// The CPU's general registers.
    Registers,
    /// The pages of memory that only a device wrote.
    DevicePages,
}

impl SnapshotLeak {
    const ALL: [Self; 3] = [Self::Timer, Self::Registers, Self::DevicePages];

    fn name(self) -> &'static str {
        match self {
            Self::Timer => "snapshot-timer",
            Self::Registers => "snapshot-registers",
            Self::DevicePages => "snapshot-device-pages",
        }
    }
}

impl Leaks {
    /// The planted leaks by name, with spaces between, or `none`.
    fn names(&self) -> String {
        let mut names: Vec<&str> = Vec::new();
        names.extend(self.cpu.map(Leak::name));
        names.extend(self.host_tsc.then_some("host-tsc"));
        names.extend(self.host_time.then_some("host-time"));
        names.extend(self.host_work.then_some("host-work"));
        names.extend(self.no_step.then_some("no-step"));
        names.extend(self.disk_time.then_some("disk-host-time"));
        names.extend(self.net_thread.then_some("net-thread"));
        names.extend(self.snapshot.map(SnapshotLeak::name));
        names.extend(self.arrival_order.then_some("arrival-order"));
        names.extend(self.stale_machine.then_some("stale-machine"));
        names.extend(self.fault_time.then_some("fault-host-time"));
        if names.is_empty() { "none".to_owned() } else { names.join(" ") }
    }

    /// Adds the leak called `name`.
    fn plant(&mut self, name: &str) -> Result<(), String> {
        match name {
            "host-tsc" => self.host_tsc = true,
            "host-time" => self.host_time = true,
            "host-work" => self.host_work = true,
            "no-step" => self.no_step = true,
            "disk-host-time" => self.disk_time = true,
            "net-thread" => self.net_thread = true,
            "arrival-order" => self.arrival_order = true,
            "stale-machine" => self.stale_machine = true,
            "fault-host-time" => self.fault_time = true,
            _ if SnapshotLeak::ALL.iter().any(|leak| leak.name() == name) => {
                let leak = SnapshotLeak::ALL.into_iter().find(|leak| leak.name() == name);
                if self.snapshot.is_some_and(|planted| Some(planted) != leak) {
                    return Err(
                        "a restore can leave out one piece of the snapshot, not two".to_owned()
                    );
                }
                self.snapshot = leak;
            }
            _ => {
                let leak = Leak::by_name(name).ok_or_else(|| {
                    format!(
                        "--leak takes `rdrand`, `host-cpuid`, `host-tsc`, `host-time`, \
                         `host-work`, `no-step`, `disk-host-time`, `net-thread`, \
                         `snapshot-timer`, `snapshot-registers`, `snapshot-device-pages`, \
                         `arrival-order`, `stale-machine` or `fault-host-time`, got `{name}`"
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
    /// Raw machine code, and the devices it finds around it.
    Flat { image: Vec<u8>, mode: Mode, devices: Devices },
    /// A Linux kernel, given as the contents of its `vmlinux` file.
    Linux {
        kernel: Vec<u8>,
        initrd: Option<Vec<u8>>,
        cmdline: String,
        ram_len: usize,
        rng_seed: Option<[u8; 32]>,
        /// What each disk holds before the run.
        disks: Vec<DiskSource>,
        /// How many network cards.
        cards: usize,
        /// Whether there is an entropy device.
        entropy: bool,
        /// The faults planted in the machine before its first instruction.
        faults: Vec<Fault>,
    },
}

/// What a disk holds before a run. Every run of a command starts from this again.
enum DiskSource {
    /// Zeroes, this many bytes.
    Blank(u64),
    /// The content of an image file.
    Image(Vec<u8>),
}

impl DiskSource {
    /// A fresh disk with this content.
    fn disk(&self) -> Result<Disk, String> {
        match self {
            Self::Blank(bytes) => Disk::blank(*bytes),
            Self::Image(image) => Disk::from_image(image.clone()),
        }
        .map_err(|error| error.to_string())
    }

    /// What a record says the disk started as: the hash of its image, or `blank`.
    fn hash(&self) -> String {
        match self {
            Self::Blank(_) => "blank".to_owned(),
            Self::Image(image) => saved::hash_hex(image),
        }
    }
}

impl Guest {
    /// The faults planted in the machine.
    fn faults(&self) -> &[Fault] {
        match self {
            Self::Flat { .. } => &[],
            Self::Linux { faults, .. } => faults,
        }
    }

    /// Whether one of the planted faults is a power cut.
    fn has_power_cut(&self) -> bool {
        self.faults().iter().any(|fault| matches!(fault.what, What::PowerCut { .. }))
    }

    fn default_max_exits(&self) -> u64 {
        match self {
            Self::Flat { .. } => FLAT_MAX_EXITS,
            Self::Linux { .. } => LINUX_MAX_EXITS,
        }
    }

    fn default_max_work(&self) -> u64 {
        match self {
            Self::Flat { .. } => FLAT_MAX_WORK,
            Self::Linux { .. } => LINUX_MAX_WORK,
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
    /// Where the guest gets what it does not cause itself.
    events: Events,
    /// Seeded preemption, when the run has it.
    preempt: Option<Preempt>,
    /// The most work the guest may do.
    max_work: Option<u64>,
    /// How long a guest may execute without an exit before detvm gives up, in seconds of
    /// real time. Zero waits for ever.
    stall_seconds: u64,
    /// The CPU to run on, when the user chose.
    cpu: Option<usize>,
    /// Which run of the command this is, counting from zero. Without a chosen CPU, run k
    /// goes to the k-th core.
    index: usize,
    /// The run's seed: what the entropy device gives and what the guest's programs get
    /// when they ask the monitor for random numbers.
    seed: u64,
    /// The seed of how long disk requests and frames take.
    device_seed: u64,
    /// Keep each disk's whole content at the end, to write it to a file.
    keep_disks: bool,
    /// Count the pages written to every so many nanoseconds of the guest's time.
    dirty_every_ns: Option<u64>,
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
    /// What the run's stops at exact counts of work came to, on a machine that makes them.
    stops: Option<StopNumbers>,
    /// What the machine's devices did, for a kernel's machine.
    devices: Option<devices::Report>,
}

/// What a run's stops at exact counts of work came to. For people: it reaches no guest and
/// is in no record's fingerprint.
#[derive(Clone, Debug, PartialEq, Eq)]
struct StopNumbers {
    stops: u64,
    /// Single steps in all, and the most one stop took.
    steps: u64,
    most_steps: u64,
    /// The largest skid of the counter's interrupt, and how many interrupts there were.
    largest_skid: u64,
    alarms: u64,
    /// How far before a count the counter's interrupt was asked for.
    margin: u64,
    /// How often each skid occurred, sixteen values to a group.
    skids: String,
}

impl std::fmt::Display for StopNumbers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = |number: u64, one: &str, many: &str| {
            if number == 1 { format!("1 {one}") } else { format!("{number} {many}") }
        };
        write!(
            f,
            "{} at an exact count of work, {} in all (at most {} for one stop). The counter's \
             interrupt came {}, at most {} units of work late, with {} allowed for",
            count(self.stops, "stop", "stops"),
            count(self.steps, "single step", "single steps"),
            self.most_steps,
            if self.alarms == 1 { "once".to_owned() } else { format!("{} times", self.alarms) },
            self.largest_skid,
            self.margin
        )
    }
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
    options.no_snapshot_leak("run")?;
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
    note_stops(&ran);
    Ok(match record.stop {
        // A flat guest that pokes at missing memory did what it was written to do.
        Stop::Halted | Stop::UnmappedMmio { .. } => ExitCode::SUCCESS,
        _ => ExitCode::from(GUEST_ENDED_BADLY),
    })
}

fn boot(options: &Options) -> Result<ExitCode, String> {
    options.no_snapshot_leak("boot")?;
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
    let real = ran.real.as_secs_f64();
    eprintln!(
        "detvm: the guest's clock reads {}. The run took {real:.2} s of real time: {:.2} \
         seconds of the guest's for one of ours.",
        seconds(ran.clock_ns),
        ran.clock_ns as f64 / 1e9 / real.max(1e-9)
    );
    note_stops(&ran);
    let failed_assertions = ran.devices.as_ref().map_or(0, devices::Report::failed_assertions);
    if let Some(devices) = &ran.devices {
        eprint!("{}", devices.lines());
    }
    save_disks(options, 1, &ran)?;
    Ok(match record.stop {
        Stop::Halted | Stop::Exited { code: 0 } if failed_assertions == 0 => ExitCode::SUCCESS,
        Stop::Halted | Stop::Exited { .. } => ExitCode::from(GUEST_FAILED),
        _ => ExitCode::from(GUEST_ENDED_BADLY),
    })
}

fn twin(options: &Options) -> Result<ExitCode, String> {
    options.no_snapshot_leak("twin")?;
    let guest = options.guest()?;
    let first = run_guest(&guest, options.mode(&guest, 0, Kind::Twin))?;
    eprintln!("detvm: run 1 on CPU {}: {}", first.cpu, summary(&first.record));
    save(options, &guest, Kind::Twin, 1, &first)?;
    save_disks(options, 1, &first)?;

    let mut cpus = vec![first.cpu];
    for index in 2..=options.runs {
        let slot = usize::try_from(index - 1).map_err(|_| "--runs is too large".to_owned())?;
        let again = run_guest(&guest, options.mode(&guest, slot, Kind::Twin))?;
        eprintln!("detvm: run {index} on CPU {}: {}", again.cpu, summary(&again.record));
        save(options, &guest, Kind::Twin, index, &again)?;
        save_disks(options, index, &again)?;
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

/// Says what a run's stops at exact counts of work came to, if it made any.
fn note_stops(ran: &Ran) {
    if let Some(stops) = ran.stops.as_ref().filter(|stops| stops.stops > 0) {
        // A second of the guest's time, in nanoseconds.
        let per_second = u128::from(stops.stops) * 1_000_000_000 / u128::from(ran.clock_ns.max(1));
        eprintln!("detvm: {stops}. That is {per_second} stops for a second of the guest's time.");
        eprintln!("detvm: skid by sixteens: {}", stops.skids);
    }
}

/// What a run was, as its record says it: the machine that made it, what was run and how,
/// and how it ended.
fn record_of(options: &Options, guest: &Guest, kind: Kind, ran: &Ran) -> saved::Header {
    let mut record = machine_lines(options, guest, kind);
    record.set("host cpu", ran.host.cpu.as_str());
    record.set("host microcode", ran.host.microcode.as_str());
    record.set("host core", ran.host.core.as_str());
    record.set("ran on cpu", ran.cpu.to_string());
    record.set("work counter", ran.work_counter.as_str());

    record.set("stop", ran.record.stop.to_string());
    record.set("exits", ran.record.exits.to_string());
    record.set("work at end", ran.record.work.to_string());
    record.set("clock at end ns", ran.clock_ns.to_string());
    record.set("fingerprint", saved::hex(&ran.record.fingerprint()));
    record
}

/// What a record says of the guest and of the machine it ran in: everything a later run
/// needs to make the same machine again. The host's CPU and the run's end are added by
/// whoever knows them.
fn machine_lines(options: &Options, guest: &Guest, kind: Kind) -> saved::Header {
    let yes_no = |flag: bool| if flag { "yes" } else { "no" };
    let mut record = saved::Header::new();
    record.set("command", kind.name());
    let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    record.set("host kernel", kernel.trim());

    record.set("counter", if options.leaks.host_tsc { "host" } else { "virtual" });
    record.set("clock", if options.clock == ClockKind::Work { "work" } else { "exits" });
    record.set("work", options.unit().map_or("none", WorkUnit::name));
    record.set("pace", options.clock_pace().to_string());
    record.set("ns per exit", options.ns_per_exit.to_string());
    let or_none = |number: Option<u64>| number.map_or_else(|| "none".to_owned(), |n| n.to_string());
    record.set("events", options.events().name());
    record.set("preempt", or_none(options.preempt));
    record.set("preempt seed", or_none(options.preempt_seed));
    record.set("max work", or_none(options.work_budget(guest)));

    match guest {
        Guest::Flat { image, mode, devices } => {
            record.set("guest", options.guest.as_deref().unwrap_or_default());
            record.set("long mode", yes_no(*mode == Mode::Long));
            record.set("devices", if *devices == Devices::Pc { "pc" } else { "first" });
            record.set("image hash", saved::hash_hex(image));
        }
        Guest::Linux { kernel, initrd, rng_seed, disks, cards, entropy, .. } => {
            record.set("kernel", options.kernel.as_deref().unwrap_or_default());
            record.set("kernel hash", saved::hash_hex(kernel));
            record.set("initrd", options.initrd.as_deref().unwrap_or_default());
            record.set("initrd hash", initrd.as_deref().map(saved::hash_hex).unwrap_or_default());
            // The command line as it was given. A replay adds the words for --append and
            // for the devices again, from the lines below.
            record.set("cmdline", options.cmdline.as_str());
            record.set("append", options.append.as_deref().unwrap_or_default());
            record.set("memory mib", options.mem_mib.to_string());
            record.set("rng seed", yes_no(rng_seed.is_some()));
            record.set("disks", options.disks.join(" "));
            let hashes: Vec<String> = disks.iter().map(DiskSource::hash).collect();
            record.set("disk hashes", hashes.join(" "));
            record.set("cards", cards.to_string());
            record.set("entropy", yes_no(*entropy));
            record.set("device seed", or_none(options.device_seed));
            // What was broken on purpose is part of what was run. A record of a run
            // with nothing broken has no such line, as before there were faults.
            if !options.faults.is_empty() {
                let lines: Vec<String> = options.faults.iter().map(Fault::to_string).collect();
                record.set("faults", lines.join("; "));
            }
            if let Some(menu) = options.menu() {
                record.set("fault kinds", menu.kinds_text());
                record.set("faults most", menu.most.to_string());
                record.set("fault window ms", (menu.window_ns / 1_000_000).to_string());
                record.set("fault nodes", menu.nodes.to_string());
            }
        }
    }
    record.set("seed", options.seed.to_string());
    record.set("leaks", options.leaks.names());
    record.set("max exits", options.max_exits.unwrap_or(guest.default_max_exits()).to_string());
    record.set("checkpoint every", options.checkpoint_every.to_string());
    record
}

/// Refuses a guest that is not, byte for byte, the one a record was made with. A file of
/// the same name is not enough.
fn same_guest(recorded: &saved::Header, guest: &Guest) -> Result<(), String> {
    let hashes: Vec<(&str, String)> = match guest {
        Guest::Flat { image, .. } => vec![("image hash", saved::hash_hex(image))],
        Guest::Linux { kernel, initrd, disks, .. } => {
            let mut hashes = vec![
                ("kernel hash", saved::hash_hex(kernel)),
                ("initrd hash", initrd.as_deref().map(saved::hash_hex).unwrap_or_default()),
            ];
            if !disks.is_empty() {
                let disks: Vec<String> = disks.iter().map(DiskSource::hash).collect();
                hashes.push(("disk hashes", disks.join(" ")));
            }
            hashes
        }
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
    Ok(())
}

/// Writes one run to files in the directory `--out` names, if it was given: its record and
/// its evidence.
fn save(options: &Options, guest: &Guest, kind: Kind, index: u64, ran: &Ran) -> Result<(), String> {
    let Some(dir) = &options.out else { return Ok(()) };
    let dir = Path::new(dir);
    std::fs::create_dir_all(dir)
        .map_err(|error| format!("creating `{}` failed: {error}", dir.display()))?;
    let evidence = saved::Evidence::of(&ran.record);
    let files: [(&str, Vec<u8>); 5] = [
        ("record", record_of(options, guest, kind, ran).to_text().into_bytes()),
        ("trace", evidence.trace.into_bytes()),
        ("console", evidence.console),
        ("checkpoints", evidence.checkpoints.into_bytes()),
        ("journals", evidence.journals.into_bytes()),
    ];
    for (kind, bytes) in files {
        let path = dir.join(format!("run-{index}.{kind}"));
        std::fs::write(&path, bytes)
            .map_err(|error| format!("writing `{}` failed: {error}", path.display()))?;
    }
    Ok(())
}

/// Writes each disk's whole content at the end of run `index` to a file in the directory
/// `--disk-out` names, if it was given: `run-N.disk-K.img`, an image a later run can start
/// from.
fn save_disks(options: &Options, index: u64, ran: &Ran) -> Result<(), String> {
    let (Some(dir), Some(devices)) = (&options.disk_out, &ran.devices) else { return Ok(()) };
    let dir = Path::new(dir);
    std::fs::create_dir_all(dir)
        .map_err(|error| format!("creating `{}` failed: {error}", dir.display()))?;
    for (number, disk) in devices.disks.iter().enumerate() {
        let Some(image) = &disk.image else { continue };
        let path = dir.join(format!("run-{index}.disk-{number}.img"));
        std::fs::write(&path, image)
            .map_err(|error| format!("writing `{}` failed: {error}", path.display()))?;
        eprintln!("detvm: disk {number} of run {index} is in {}", path.display());
    }
    Ok(())
}

/// `detvm replay`: run a recorded run again, on the same kind of CPU, and compare.
fn replay(own: &Options) -> Result<ExitCode, String> {
    let dir = own.guest.as_deref().ok_or(
        "which record? Give the directory that --out wrote, or a recipe that `detvm explore` \
         wrote.",
    )?;
    // A file is a recipe: the way to one run of a campaign.
    if Path::new(dir).is_file() {
        return replay_recipe(own, Path::new(dir));
    }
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
    same_guest(&recorded, &guest)?;

    // A record is written by a run with --out, and such a run keeps its trace, which its
    // fingerprint covers. So the replay keeps it too, with or without an --out of its own:
    // a boot replayed without one used to differ from its record in every line of the trace.
    let mut mode = options.mode(&guest, 0, kind);
    mode.trace = true;
    let ran = run_guest(&guest, mode)?;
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
        // A record from before milestone M6 has no such file: its board kept no lists.
        journals: text("journals").unwrap_or_default(),
    };
    let difference =
        then.first_difference(&saved::Evidence::of(&ran.record)).unwrap_or_else(|| {
            "nothing in the trace, the state hashes, the serial output or the board's lists. \
             What is left is what only the fingerprint covers: the guest's memory"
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
        detvm_kvm::Error::Counter(detvm_progress::Error::Lost { .. }) => format!(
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
        detvm_kvm::Error::NoStepExit => format!(
            "{error}\n  `--events exits` runs the guest without such stops, as before milestone \
             M5: what the guest does not cause itself then reaches it at its next exit. `detvm \
             host` says what this machine can do."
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

/// `detvm rewind`: a run with snapshots and restores in it, against the run without.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn rewind(options: &Options) -> Result<ExitCode, String> {
    snapshots::rewind(options)
}

/// `detvm branch`: many machines from one snapshot, at once.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn branch(options: &Options) -> Result<ExitCode, String> {
    snapshots::branch(options)
}

/// `detvm explore`: a campaign of many runs from one tree of snapshots.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn explore_command(options: &Options) -> Result<ExitCode, String> {
    explore::explore(options)
}

/// `detvm replay` of a recipe: one run of a campaign, from the boot again.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn replay_recipe(own: &Options, file: &Path) -> Result<ExitCode, String> {
    explore::replay(own, file)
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

/// `detvm stops`: experiment E2.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn stops(options: &Options) -> Result<ExitCode, String> {
    use detvm_core::spins;

    let asked = options.stops;
    let loops: Vec<spins::Spin> = match options.guest.as_deref() {
        None | Some("all") => spins::ALL.to_vec(),
        Some(name) => vec![spins::by_name(name).ok_or_else(|| {
            let names: Vec<&str> = spins::ALL.iter().map(|spin| spin.name).collect();
            format!("`{name}` is not a loop of experiment E2. They are: {}", names.join(", "))
        })?],
    };
    let margin = asked.margin.unwrap_or(detvm_progress::MARGIN);
    println!(
        "stops: {} stops in each loop, at counts of work {} apart on average (seed {}). The \
         counter's interrupt is asked for {} before each count{}",
        grouped(asked.stops),
        grouped(asked.gap),
        options.seed,
        grouped(margin),
        if options.leaks.no_step {
            ", and the guest is left where the interrupt found it (--leak no-step)"
        } else {
            ""
        },
    );

    let mut exact = true;
    let mut all = detvm_progress::StopStats::default();
    for spin in loops {
        let reports = on_kvm::stops(options, spin, margin).map_err(|error| kvm_error(&error))?;
        for run in &reports {
            let report = &run.report;
            let stats = &report.stats;
            let name = format!("CPU {}: {}", report.cpu.number, spin.name);
            all.add(stats);
            exact &= report.wrong == 0 && report.missed.is_none() && report.stops == asked.stops;
            // The alarm counts what W counts. If the two differ, one of them is not
            // exact, and a stop that lands on a wrong count is no stop at the count. The
            // planted leak moves W by itself, and is not exact for that reason already.
            exact &= report.alarm_counted == report.work;
            println!(
                "{name}: {} stops, {} wrong, {}",
                grouped(report.stops),
                grouped(report.wrong),
                match report.missed {
                    None => "none missed".to_owned(),
                    Some((target, at)) => format!(
                        "and then one MISSED: asked for at w={target}, and the guest came back \
                         at w={at}, {} past it. The run ended there",
                        at.saturating_sub(target)
                    ),
                }
            );
            for wrong in &report.first_wrong {
                println!(
                    "{name}:   stop {} at w={}: {}",
                    wrong.number,
                    wrong.target,
                    wrong.differences.join("; ")
                );
            }
            let skid = &stats.skid;
            println!(
                "{name}: the counter's interrupt came {} times. Units of work past its mark: \
                 least {}, half at most {}, 999 in 1000 at most {}, most {}",
                grouped(skid.total()),
                skid.smallest().unwrap_or(0),
                skid.at_most(500),
                skid.at_most(999),
                skid.largest(),
            );
            println!("{name}: skid by sixteens: {}", by_sixteens(skid));
            println!(
                "{name}: single steps for one stop: mean {}, most {}. One step added at most \
                 {} to the count{}",
                stats.steps.mean(),
                stats.steps.largest(),
                stats.largest_step,
                if stats.early > 0 {
                    format!(". {} returns from the guest were for another signal", stats.early)
                } else {
                    String::new()
                },
            );
            println!(
                "{name}: w={} at the end. The alarm's own counter counted {}{}",
                grouped(report.work),
                if report.alarm_counted == report.work {
                    "the same".to_owned()
                } else {
                    format!("{}, which is NOT the same", grouped(report.alarm_counted))
                },
                if report.rereads == 1 {
                    ". 1 read of the counter was made twice: the kernel's two times for it \
                     disagreed at the first read and agreed at the second"
                        .to_owned()
                } else if report.rereads > 1 {
                    format!(
                        ". {} reads of the counter were made twice: each time the kernel's \
                         two times for it disagreed at the first read and agreed at the second",
                        grouped(report.rereads)
                    )
                } else {
                    String::new()
                },
            );
            let (with, without) = (run.real.as_secs_f64(), run.plain.as_secs_f64());
            let per_stop = (with - without).max(0.0) * 1e6 / (report.stops.max(1) as f64);
            println!(
                "{name}: {with:.3} s with the stops, {without:.3} s for the same work with \
                 one: {per_stop:.1} µs a stop, {:.2} µs a single step. Signals {}, \
                 system-management interrupts {}.",
                per_stop / (stats.steps.mean().max(1) as f64),
                grouped(report.host.signals),
                report.smis.map_or_else(|| "not reported".to_owned(), grouped),
            );
        }
    }
    println!(
        "stops: {} stops in all. The counter's interrupt came at most {} units of work late, \
         and {} are allowed for. A stop took {} single steps on average, {} at most.",
        grouped(all.stops),
        all.skid.largest(),
        grouped(margin),
        all.steps.mean(),
        all.steps.largest(),
    );
    if exact {
        println!("exact: every stop landed on the count it was asked for");
        Ok(ExitCode::SUCCESS)
    } else {
        println!("NOT EXACT: at least one stop did not land on the count it was asked for");
        Ok(ExitCode::from(DIFFERENT))
    }
}

/// How often each skid occurred, sixteen values to a group.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn by_sixteens(spread: &detvm_progress::Spread) -> String {
    let mut groups: std::collections::BTreeMap<u64, u64> = std::collections::BTreeMap::new();
    for (value, count) in spread.occurred() {
        *groups.entry(value / 16).or_default() += count;
    }
    if groups.is_empty() {
        return "none".to_owned();
    }
    let groups: Vec<String> = groups
        .iter()
        .map(|(group, count)| format!("{}-{} {}", group * 16, group * 16 + 15, grouped(*count)))
        .collect();
    groups.join(", ")
}

/// `detvm step`: a flat guest, one instruction at a time.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn step(options: &Options) -> Result<ExitCode, String> {
    let guest = options.guest()?;
    let Guest::Flat { image, mode, .. } = &guest else {
        return Err("`step` is for flat guests.".to_owned());
    };
    for line in on_kvm::step(options, image, *mode).map_err(|error| kvm_error(&error))? {
        println!("{line}");
    }
    Ok(ExitCode::SUCCESS)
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
    let steps = kvm.has_step_exit().map_err(|error| kvm_error(&error))?;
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
    let step = if steps {
        "step: yes. This KVM has the second part of the detvm patch: it can run a guest one \
         instruction at a time, and the guest cannot tell."
    } else {
        "step: no. This KVM cannot run a guest one instruction at a time without the guest \
         noticing: the second part of the detvm patch is missing, or the CPU is not an Intel \
         one."
    };
    let stops = if steps && counts {
        "stops: exact. A guest is stopped at an exact count of its work, so what it does not \
         cause itself reaches it at the same instruction in every run."
    } else {
        "stops: exits. A guest cannot be stopped at an exact count of its work here, which \
         takes a count of that work and the step above. detvm runs a guest that counts its \
         work only with --events exits: what it does not cause itself reaches it at its \
         next exit."
    };
    let random = if intel {
        "rdrand: faults. This CPU is an Intel one, and can make RDRAND and RDSEED fault."
    } else {
        "rdrand: hidden. This CPU is not an Intel one: RDRAND and RDSEED are hidden from the \
         guest, and a guest that executes them anyway gets hardware randomness."
    };
    Ok(format!(
        "{counter}\n{work}\n{step}\n{stops}\n{random}\ncores: {}\ncpu: {}\nmicrocode: {}\n",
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

    use detvm_core::faults::What;
    use detvm_core::guest::Mode;
    use detvm_core::twin::PartHash;
    use detvm_core::{
        Board, Clock, ClockOrder, Exit, Fault, Recording, Seed, StatePart, Vcpu as _, VirtualClock,
        msr,
    };
    use detvm_devices::PcBoard;
    use detvm_kvm::{
        CountPlan, CountReport, Counter, Error, Gaps, HostReport, KvmVcpu, LeakyClock, LinuxBoot,
        Machine, Setup, StallGuard, Stepped, StopPlan, StopReport, Stops, Work,
    };
    use detvm_progress::{HostCpu, Scope};

    use super::{
        Devices, Events, Guest, Options, Ran, RunMode, StopNumbers, devices, saved, write_stdout,
    };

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

        fn work_reached(&mut self, work: u64) {
            match self {
                Self::Virtual(clock) => clock.work_reached(work),
                Self::Leaky(clock) => clock.work_reached(work),
            }
        }

        fn work_at(&self, deadline_ns: u64) -> Option<u64> {
            match self {
                Self::Virtual(clock) => clock.work_at(deadline_ns),
                Self::Leaky(clock) => clock.work_at(deadline_ns),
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

        fn obey(&mut self, order: ClockOrder) {
            match self {
                Self::Virtual(clock) => clock.obey(order),
                Self::Leaky(clock) => clock.obey(order),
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

        let how = recording_of(mode);
        let setup = setup_of(mode);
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
        let (record, work_counter, stops, devices) = match guest {
            Guest::Flat { image, mode: cpu_mode, devices } => {
                let mut machine = detvm_kvm::flat_machine(image, *cpu_mode, setup)?;
                note_host(&machine.host, cpu);
                let _guard = guard(&machine, mode)?;
                let work_counter = describe(&machine);
                let record = match devices {
                    Devices::First => detvm_kvm::record_flat_on(&mut machine, how, &mut clock)?,
                    Devices::Pc => {
                        let mut board = PcBoard::new();
                        let record = detvm_core::record(
                            &mut machine.vcpu,
                            &mut board,
                            &mut clock,
                            how,
                            |_| {},
                        )?;
                        detvm_kvm::with_memory(record, &machine.vcpu)?
                    }
                };
                note_second_tries(&machine.vcpu);
                (record, work_counter, stop_numbers(&machine.vcpu), None)
            }
            Guest::Linux {
                kernel,
                initrd,
                cmdline,
                ram_len,
                rng_seed,
                disks,
                cards,
                entropy,
                faults,
            } => {
                let boot = LinuxBoot {
                    kernel,
                    initrd: initrd.as_deref(),
                    cmdline,
                    ram_len: *ram_len,
                    rng_seed: rng_seed.as_ref(),
                    setup,
                };
                let mut machine = detvm_kvm::linux_machine(&boot)?;
                note_host(&machine.host, cpu);
                let _guard = guard(&machine, mode)?;
                let work_counter = describe(&machine);
                let wanted = devices_of(mode, disks, *cards, *entropy);
                let (record, devices) =
                    boot_linux(&mut machine, wanted, faults, how, mode, &mut clock)?;
                note_second_tries(&machine.vcpu);
                (record, work_counter, stop_numbers(&machine.vcpu), Some(devices))
            }
        };
        let (clock_ns, real) = (clock.now_ns(), started.elapsed());
        Ok(Ran { record, cpu, clock_ns, real, host, work_counter, stops, devices })
    }

    /// How a run of this mode is recorded.
    pub fn recording_of(mode: RunMode) -> Recording {
        Recording {
            max_exits: mode.max_exits,
            burst: mode.burst,
            trace: mode.trace,
            checkpoints: mode.checkpoints,
            max_work: mode.max_work,
            preempt: mode.preempt,
        }
    }

    /// The machine a run of this mode gets.
    pub fn setup_of(mode: RunMode) -> Setup {
        let scope = if mode.leaks.host_work { Scope::GuestAndHost } else { Scope::Guest };
        Setup {
            leak: mode.leaks.cpu,
            counter: if mode.leaks.host_tsc { Counter::Host } else { Counter::Virtual },
            work: mode.unit.map(|unit| Work { unit, scope }),
            stops: match (mode.events, mode.leaks.no_step) {
                (Events::Exits, _) => Stops::AtExits,
                (Events::Exact, false) => Stops::Exact,
                (Events::Exact, true) => Stops::AtAlarm,
            },
        }
    }

    /// The devices a kernel's machine gets in a run of this mode.
    fn devices_of(
        mode: RunMode,
        disks: &[super::DiskSource],
        cards: usize,
        entropy: bool,
    ) -> detvm_devices::Devices {
        detvm_devices::Devices {
            seed: Seed(mode.seed),
            timing: Seed(mode.device_seed),
            // The sizes were checked when the options were read.
            disks: disks.iter().filter_map(|disk| disk.disk().ok()).collect(),
            cards,
            entropy,
        }
    }

    /// A guest's machine and its board, made on the calling thread and not yet run: for
    /// the snapshot commands, which drive the run themselves. A flat guest gets the
    /// devices of a PC whatever it asked for.
    pub fn start(guest: &Guest, mode: RunMode, cpu: usize) -> Result<(Machine, PcBoard), Error> {
        let setup = setup_of(mode);
        let (machine, mut board) = match guest {
            Guest::Flat { image, mode: cpu_mode, .. } => {
                (detvm_kvm::flat_machine(image, *cpu_mode, setup)?, PcBoard::new())
            }
            Guest::Linux {
                kernel,
                initrd,
                cmdline,
                ram_len,
                rng_seed,
                disks,
                cards,
                entropy,
                faults,
            } => {
                let boot = LinuxBoot {
                    kernel,
                    initrd: initrd.as_deref(),
                    cmdline,
                    ram_len: *ram_len,
                    rng_seed: rng_seed.as_ref(),
                    setup,
                };
                let machine = detvm_kvm::linux_machine(&boot)?;
                let wanted = devices_of(mode, disks, *cards, *entropy);
                let mut board = PcBoard::with_devices(machine.vcpu.vm().shared_ram(), wanted);
                board.plant(&planted(faults, mode));
                (machine, board)
            }
        };
        note_host(&machine.host, cpu);
        if mode.leaks.disk_time {
            board.plant_disk_delay(Box::new(devices::leaks::host_disk_delay()));
        }
        if mode.leaks.net_thread {
            board.plant_packet_relay(Box::new(devices::leaks::ThreadRelay::start()));
        }
        Ok((machine, board))
    }

    /// The faults as they are planted in a run of this mode: at their times, unless the
    /// leak is planted that begins each one when the host's clock says.
    fn planted(faults: &[Fault], mode: RunMode) -> Vec<Fault> {
        let mut faults = faults.to_vec();
        if mode.leaks.fault_time {
            let mut delay = devices::leaks::host_fault_delay();
            for fault in &mut faults {
                fault.at_ns = fault.at_ns.saturating_add(delay());
            }
        }
        faults
    }

    /// Says so when instructions of the guest's needed a second try, which only the quirk
    /// of an emulated CPU asks for: see [`KvmVcpu::second_tries`].
    pub fn note_second_tries(vcpu: &KvmVcpu) {
        let tries = vcpu.second_tries();
        if tries > 0 {
            eprintln!(
                "detvm: {tries} time(s) this host's KVM refused an instruction of the guest's \
                 as one met in the middle of an event's delivery, and ran it at the second \
                 try. An emulated AMD CPU does that. The guest cannot tell."
            );
        }
    }

    /// What a CPU's stops at exact counts came to, if it makes any.
    fn stop_numbers(vcpu: &KvmVcpu) -> Option<StopNumbers> {
        let stats = vcpu.stop_stats()?;
        Some(StopNumbers {
            stops: stats.stops,
            steps: stats.steps.sum(),
            most_steps: stats.steps.largest(),
            largest_skid: stats.skid.largest(),
            alarms: stats.skid.total(),
            margin: vcpu.stop_margin().unwrap_or(0),
            skids: super::by_sixteens(&stats.skid),
        })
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

    /// One run of experiment E2, and how long it took.
    pub struct StopRun {
        pub report: StopReport,
        /// How long the run took, set-up included.
        pub real: Duration,
        /// How long the same work took with one stop, at its end.
        pub plain: Duration,
    }

    /// Experiment E2 for one loop on every CPU the options name, all at once.
    pub fn stops(
        options: &Options,
        spin: detvm_core::spins::Spin,
        margin: u64,
    ) -> Result<Vec<StopRun>, Error> {
        let cpus = match &options.cpus {
            Some(cpus) => cpus.clone(),
            None => vec![detvm_kvm::cores_for_guests()?[0]],
        };
        let plan = StopPlan {
            spin,
            stops: options.stops.stops,
            gaps: Gaps::Seeded { seed: detvm_core::Seed(options.seed), mean: options.stops.gap },
            margin,
            how: if options.leaks.no_step { Stops::AtAlarm } else { Stops::Exact },
            counter: if options.leaks.host_tsc { Counter::Host } else { Counter::Virtual },
            keep: options.count.keep,
        };
        std::thread::scope(|scope| {
            let threads: Vec<_> = cpus
                .iter()
                .map(|&cpu| {
                    scope.spawn(move || {
                        detvm_kvm::pin_to_cpu(cpu)?;
                        // An error ends the whole experiment, and the message that
                        // reports it does not know which of the guests it came from.
                        let said_where = |what: &str, error: Error| {
                            eprintln!("detvm: on CPU {cpu}, {what}: {error}");
                            error
                        };
                        // How long the runs take is measured for the person at the
                        // terminal. It reaches no guest and decides nothing.
                        #[allow(clippy::disallowed_methods)]
                        let started = Instant::now();
                        let report = detvm_kvm::stops(&plan)
                            .map_err(|error| said_where("in the run with the stops", error))?;
                        let real = started.elapsed();
                        // The same work with one stop: what the guest's own running, and
                        // setting the machine up, cost.
                        let again = StopPlan { stops: 1, gaps: Gaps::Each(report.work), ..plan };
                        #[allow(clippy::disallowed_methods)]
                        let started = Instant::now();
                        detvm_kvm::stops(&again).map_err(|error| {
                            said_where("in the run of the same work with one stop", error)
                        })?;
                        Ok(StopRun { report, real, plain: started.elapsed() })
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

    /// A flat guest, one instruction at a time: a line for each step.
    pub fn step(options: &Options, image: &[u8], cpu_mode: Mode) -> Result<Vec<String>, Error> {
        let cpu = match &options.cpus {
            Some(cpus) => cpus[0],
            None => detvm_kvm::cores_for_guests()?[0],
        };
        detvm_kvm::pin_to_cpu(cpu)?;
        let setup = Setup {
            counter: if options.leaks.host_tsc { Counter::Host } else { Counter::Virtual },
            work: options.unit().map(|unit| Work { unit, scope: Scope::Guest }),
            ..Setup::default()
        };
        let mut machine = detvm_kvm::flat_machine(image, cpu_mode, setup)?;
        let mut lines = Vec::new();
        let mut steps = 0;
        while steps < options.stops.max_steps {
            let (work, what) = match machine.vcpu.step()? {
                // The host interrupted the thread, and the guest did nothing.
                (_, Stepped::Nothing) => continue,
                (work, Stepped::Instruction) => (work, "one instruction".to_owned()),
                (work, Stepped::Exit(Exit::PortOut { port, data, .. })) => {
                    (work, format!("an exit: out port={port:#x} data={}", saved::hex(data)))
                }
                (work, Stepped::Exit(Exit::Hlt)) => (work, "an exit: hlt".to_owned()),
                (work, Stepped::Exit(other)) => (work, format!("an exit: {other:?}")),
            };
            steps += 1;
            let regs = machine.vcpu.regs()?;
            lines.push(format!(
                "step {steps:>3}: w={work} rip={:#x} rflags={:#x} rax={:#x} rbx={:#x} \
                 rcx={:#x} rdx={:#x} rsp={:#x}  {what}",
                regs.rip, regs.rflags, regs.rax, regs.rbx, regs.rcx, regs.rdx, regs.rsp
            ));
            if what == "an exit: hlt" || what.starts_with("an exit: ") && !what.contains("out ") {
                break;
            }
        }
        Ok(lines)
    }

    /// The guard against a guest that stops causing exits, unless the user switched it off.
    pub fn guard(machine: &Machine, mode: RunMode) -> Result<Option<StallGuard>, Error> {
        if mode.stall_seconds == 0 {
            return Ok(None);
        }
        machine.vcpu.guard_against_stall(Duration::from_secs(mode.stall_seconds)).map(Some)
    }

    /// The cores this process may run guests on, as they were before the first run pinned the
    /// thread to one of them. Asking again later would find only that one.
    static CORES: OnceLock<Vec<usize>> = OnceLock::new();

    /// The CPU for this run: the user's choice, or the core whose turn it is.
    pub fn choose_cpu(mode: RunMode) -> Result<usize, Error> {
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
        machine: &mut Machine,
        wanted: detvm_devices::Devices,
        faults: &[Fault],
        how: Recording,
        mode: RunMode,
        clock: &mut RunClock,
    ) -> Result<(detvm_core::RunRecord, devices::Report), Error> {
        let mut board = PcBoard::with_devices(machine.vcpu.vm().shared_ram(), wanted);
        board.plant(&planted(faults, mode));
        let power_cuts = faults.iter().any(|fault| matches!(fault.what, What::PowerCut { .. }));
        if mode.leaks.disk_time {
            board.plant_disk_delay(Box::new(devices::leaks::host_disk_delay()));
        }
        if mode.leaks.net_thread {
            board.plant_packet_relay(Box::new(devices::leaks::ThreadRelay::start()));
        }
        // Experiment E5: KVM keeps note of the pages the guest writes to, and they are
        // counted every so often.
        let dirty_log = match mode.dirty_every_ns {
            Some(every_ns) => {
                let log = machine.vcpu.vm().memory();
                // What loading the kernel wrote is not the guest's doing.
                log.count()?;
                Some((log, every_ns))
            }
            None => None,
        };
        let mut dirty: Vec<devices::DirtySample> = Vec::new();
        let mut dirty_error = None;
        let mut counted_at_ns = 0;

        // The guest runs in bursts. Between two bursts it is stopped, which is where the
        // console is copied out, and later where snapshots and commands will go.
        let mut printed = 0;
        let after_burst = |board: &PcBoard| {
            if mode.live {
                // A console that cannot be written to is no reason to stop the guest.
                let _ = write_stdout(&board.console()[printed..]);
                printed = board.console().len();
            }
            if let Some((log, every_ns)) = &dirty_log
                && board.now_ns() >= counted_at_ns + every_ns
            {
                match log.count() {
                    Ok(pages) => dirty.push(devices::DirtySample {
                        span_ns: board.now_ns() - counted_at_ns,
                        by_guest: pages.by_guest,
                        by_monitor: pages.by_monitor,
                        either: pages.either,
                    }),
                    Err(error) => dirty_error = Some(error),
                }
                counted_at_ns = board.now_ns();
            }
        };
        let record = match clock {
            // A machine that can lose its power is saved before its first instruction,
            // and comes back to that with what its disks kept.
            RunClock::Virtual(clock) if power_cuts => detvm_snap::record_through_power_cuts(
                &mut machine.vcpu,
                &mut board,
                clock,
                how,
                after_burst,
            )?,
            clock => detvm_core::record(&mut machine.vcpu, &mut board, clock, how, after_burst)?,
        };
        if let Some(error) = dirty_error {
            return Err(error);
        }

        if mode.live {
            note_what_the_guest_looked_for(&board);
        }
        let mut report = devices::Report::of(&board, mode.keep_disks);
        report.dirty = dirty;
        let mut record =
            if mode.keep_memory { detvm_kvm::with_memory(record, &machine.vcpu)? } else { record };
        add_disks(&mut record, &report);
        Ok((record, report))
    }

    /// What each disk holds at the end is part of the machine's state at the end, like its
    /// memory: one hash per disk, added to the record's last state hash.
    pub fn add_disks(record: &mut detvm_core::RunRecord, report: &devices::Report) {
        for (disk, name) in report.disks.iter().zip(DISK_IMAGES) {
            record.end.parts.push(PartHash { name, hash: disk.hash });
        }
    }

    /// The names of the pieces of end state that are the disks' whole content.
    const DISK_IMAGES: [&str; detvm_devices::virtio::MAX_DEVICES] = [
        "content of disk 0",
        "content of disk 1",
        "content of disk 2",
        "content of disk 3",
        "content of disk 4",
        "content of disk 5",
        "content of disk 6",
        "content of disk 7",
    ];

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
fn rewind(_options: &Options) -> Result<ExitCode, String> {
    Err(NO_KVM.to_owned())
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn branch(_options: &Options) -> Result<ExitCode, String> {
    Err(NO_KVM.to_owned())
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn explore_command(_options: &Options) -> Result<ExitCode, String> {
    Err(NO_KVM.to_owned())
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn replay_recipe(_own: &Options, _file: &Path) -> Result<ExitCode, String> {
    Err(NO_KVM.to_owned())
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn count(_options: &Options) -> Result<ExitCode, String> {
    Err(NO_KVM.to_owned())
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn stops(_options: &Options) -> Result<ExitCode, String> {
    Err(NO_KVM.to_owned())
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn step(_options: &Options) -> Result<ExitCode, String> {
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
        Guest::Flat { image, mode: Mode::Real, .. } => {
            format!(
                "a 16-bit flat guest of {} bytes, loaded at {:#x}",
                image.len(),
                guest::LOAD_ADDR
            )
        }
        Guest::Flat { image, mode: Mode::Long, .. } => {
            format!(
                "a 64-bit flat guest of {} bytes, loaded at {:#x}",
                image.len(),
                guest::LOAD_ADDR_64
            )
        }
        Guest::Linux {
            kernel, initrd, cmdline, ram_len, rng_seed, disks, cards, entropy, ..
        } => {
            // Every disk is looked at, as it would be for a run.
            let disk_bytes: u64 =
                disks.iter().filter_map(|disk| disk.disk().ok()).map(|disk| disk.len()).sum();
            format!(
                "a kernel of {} bytes with {} MiB of memory, an initramfs of {} bytes, {}, {} \
                 disk(s) of {disk_bytes} bytes in all, {cards} network card(s), {}, {} \
                 fault(s) to plant{}, and the command line `{cmdline}`",
                kernel.len(),
                ram_len >> 20,
                initrd.as_ref().map_or(0, Vec::len),
                if rng_seed.is_some() { "a random-number seed" } else { "no random-number seed" },
                disks.len(),
                if *entropy { "an entropy device" } else { "no entropy device" },
                guest.faults().len(),
                if guest.has_power_cut() { ", a power cut among them" } else { "" },
            )
        }
    };
    // What a run would have used, named here so that this machine's build knows it is used.
    let _ = devices::Report::of;
    let _ = (
        mode.seed,
        mode.device_seed,
        mode.keep_disks,
        mode.dirty_every_ns,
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
        mode.events,
        mode.preempt,
        mode.max_work,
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

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
mod tests {
    use super::kvm_error;

    /// A host that counts and cannot step refuses a run with exact stops. The refusal must
    /// name the option that runs the guest anyway: there is no quiet fallback.
    #[test]
    fn a_host_that_cannot_step_is_told_how_to_run_its_guest() {
        let message = kvm_error(&detvm_kvm::Error::NoStepExit);
        assert!(message.contains("one instruction at a time"), "{message}");
        assert!(message.contains("--events exits"), "{message}");
    }
}
