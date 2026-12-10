//! `detvm explore`: a campaign on real machines (milestone M8), and the replay of one of
//! its runs from a recipe.
//!
//! The search itself is the crate `detvm-explore`, which knows nothing of kernels and
//! disks. This file gives it the guest: how the first machine is made from the options of
//! the command line, and what a recipe has to say about that machine so that `detvm replay`
//! can make it again.

use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use detvm_core::twin::short;
use detvm_core::{Menu, Recording, Seed, Seeds, VirtualClock};
use detvm_explore::kvm::{Forget, Guest as Campaigned, OnKvm, Started};
use detvm_explore::{
    Astray, Campaign, Ending, Options as Plan, Order, Path as Way, Point, Report, Step, Stuck,
    Worker,
};
use detvm_kvm::{Error, Machine, Setup, StallGuard};

use crate::{
    DIFFERENT, GUEST_FAILED, Guest, Kind, Options, RunMode, guest_cores, host_on, kvm_error,
    on_kvm, saved,
};

/// The line that makes a record a recipe, and the version of its layout.
const RECIPE: &str = "detvm explore 1";

/// A guest of the command line as a campaign's guest.
struct Kernel {
    guest: Guest,
    mode: RunMode,
    /// Whether every run ends with a read of all of memory, against the hash that was
    /// kept page by page. A replay does. A campaign's runs do not: it would cost each of
    /// them the time to hash everything the guest's memory holds.
    checks_memory: bool,
    /// What each run's own faults are drawn from, when the campaign draws any.
    menu: Option<Menu>,
}

impl Campaigned for Kernel {
    fn start(&self, cpu: usize) -> Result<Started, Error> {
        let (machine, board) = on_kvm::start(&self.guest, self.mode, cpu)?;
        let clock = VirtualClock::on_work(self.mode.pace, self.mode.ns_per_exit);
        Ok(Started { machine, board, clock })
    }

    fn setup(&self) -> Result<Setup, Error> {
        Ok(on_kvm::setup_of(self.mode))
    }

    fn recording(&self) -> Recording {
        on_kvm::recording_of(self.mode)
    }

    fn guard(&self, machine: &Machine) -> Result<Option<StallGuard>, Error> {
        on_kvm::guard(machine, self.mode)
    }

    fn checks_memory(&self) -> bool {
        self.checks_memory
    }

    fn menu(&self) -> Option<&Menu> {
        self.menu.as_ref()
    }

    fn power_cuts(&self) -> bool {
        self.guest.has_power_cut() || self.menu.as_ref().is_some_and(Menu::has_power_cuts)
    }
}

/// How a campaign's machines run: as a twin's, with nothing kept along the way. A run of
/// a campaign is known by where it ended, and a failing one is run again from its recipe
/// by whoever wants to see more of it.
fn mode_of(options: &Options, guest: &Guest, burst: u64) -> RunMode {
    let mut mode = options.mode(guest, 0, Kind::Twin);
    mode.burst = burst;
    mode.trace = false;
    mode.checkpoints = false;
    mode.keep_memory = false;
    mode
}

/// The time on the host's clock. For people only: how long a campaign took reaches no
/// guest and decides nothing in it.
#[allow(clippy::disallowed_methods)]
fn now() -> Instant {
    Instant::now()
}

fn stuck(stuck: &Stuck<Error>) -> String {
    match stuck {
        Stuck::Worker(detvm_explore::Error::Engine(error)) => kvm_error(error),
        other => other.to_string(),
    }
}

/// `detvm explore`.
pub fn explore(options: &Options) -> Result<ExitCode, String> {
    if options.leaks.host_time {
        return Err("a campaign's runs begin at snapshots, a snapshot holds the guest's clock, \
                    and --leak host-time puts the host's in it: the two do not go together"
            .to_owned());
    }
    options.no_snapshot_leak("explore")?;
    let asked = options.explore;
    let guest = options.guest()?;
    let mode = mode_of(options, &guest, asked.burst);
    let cpus = match &options.cpus {
        Some(cpus) => cpus.clone(),
        None => guest_cores()?,
    };
    if mode.preempt.is_none() {
        eprintln!(
            "detvm: note: without --preempt a run's third seed does nothing. The runs of this \
             campaign differ in what the guest takes for random and in how long its devices \
             take, and not in where its threads are switched."
        );
    }

    // What a recipe says of the machine, written down before the guest moves into the
    // engine.
    let mut machine = crate::machine_lines(options, &guest, Kind::Twin);
    let host = host_on(cpus[0])?;
    machine.set("host cpu", host.cpu.as_str());
    machine.set("host microcode", host.microcode.as_str());
    machine.set("host core", host.core.as_str());
    machine.set("checkpoint every", asked.burst.to_string());

    let plan = Plan {
        seed: Seed(asked.seed),
        cpus: cpus.clone(),
        width: usize::try_from(asked.width).map_err(|_| "--generation is too large".to_owned())?,
        runs: asked.runs,
        budget_ns: asked.budget_ms.saturating_mul(1_000_000),
        boot_budget_ns: asked.boot_ms.saturating_mul(1_000_000),
        root: asked.root,
        search: asked.search,
        memory: asked.tree_mib.saturating_mul(1 << 20),
        stop_at_failure: !asked.keep_going,
        order: if options.leaks.arrival_order { Order::Arrival } else { Order::Plan },
        faults: options.menu().is_some(),
    };
    if let Some(menu) = options.menu() {
        let many = match menu.most {
            1 => "one fault".to_owned(),
            most => format!("1 to {most} faults"),
        };
        eprintln!(
            "detvm: each run gets a fourth seed, which draws what the monitor breaks in it: \
             {many} of the kinds {}, within {} ms of the run's start.",
            menu.kinds_text(),
            menu.window_ns / 1_000_000,
        );
    }
    let stale = if options.leaks.stale_machine { Forget::Timer } else { Forget::Nothing };
    let kernel = Kernel { guest, mode, checks_memory: false, menu: options.menu() };
    let power_cuts = kernel.power_cuts();
    let engine = Arc::new(OnKvm::new(kernel).keeping(stale));

    let started = now();
    let mut campaign = Campaign::start(Arc::clone(&engine), plan).map_err(|error| stuck(&error))?;
    let rooted = started.elapsed();
    let root = campaign.report().nodes[0].clone();
    eprintln!(
        "detvm: the root: {} ms of the guest's time after its boot, {} exits. Its snapshot \
         holds {} MiB. Getting there took {} ms. {} workers, on CPUs {}.",
        root.point.now_ns / 1_000_000,
        root.point.exits,
        root.size >> 20,
        rooted.as_millis(),
        cpus.len(),
        cpus.iter().map(usize::to_string).collect::<Vec<_>>().join(","),
    );
    while !campaign.over() {
        campaign.generation().map_err(|error| stuck(&error))?;
        let report = campaign.report();
        if report.generations.is_multiple_of(16) {
            eprintln!(
                "detvm: after {} generations: {} runs, {} nodes, {} new things seen",
                report.generations,
                report.runs.len(),
                report.nodes.len(),
                report.seen.len(),
            );
        }
    }
    let took = started.elapsed();
    let report = campaign.into_report();

    print!("{}", report.summary());
    for (said, run) in &report.seen {
        println!("new in run {run}: {said}");
    }
    if let Some(dir) = &options.out {
        let dir = Path::new(dir);
        let write = |name: &str, text: &str| {
            let path = dir.join(name);
            std::fs::write(&path, text)
                .map_err(|error| format!("writing `{}` failed: {error}", path.display()))
        };
        std::fs::create_dir_all(dir)
            .map_err(|error| format!("making `{}` failed: {error}", dir.display()))?;
        write("campaign.report", &report.to_string())?;
        for &run in &report.failures {
            let name = format!("run-{run}.recipe");
            write(&name, &recipe(&machine, &report, run)?)?;
            println!("the recipe of run {run} is `{}`", dir.join(name).display());
        }
    }

    // For people: how fast that was. None of it is in the report.
    let guest_ns: u64 = report
        .runs
        .iter()
        .map(|run| run.end.now_ns.saturating_sub(report.nodes[run.from].point.now_ns))
        .sum();
    let seconds = took.as_secs_f64().max(1e-9);
    // The guest's time counts what it slept through, which costs the host nothing, so
    // it flatters a campaign whose guests wait a lot. The guest's work is what the host
    // had to execute. A machine that loses its power counts its work from the boot
    // again, so a campaign with power cuts has no such sum.
    let worked = match (options.unit(), power_cuts) {
        (Some(unit), false) => {
            let work: u64 = report
                .runs
                .iter()
                .map(|run| run.end.work.saturating_sub(report.nodes[run.from].point.work))
                .sum();
            format!(" and {:.0} million of its {}", work as f64 / 1e6 / seconds, unit.name())
        }
        _ => String::new(),
    };
    eprintln!(
        "detvm: {} runs in {:.1} s on {} cores: {:.0} runs a minute, {:.2} s of the guest's \
         time{worked} for one of ours. A state hash was taken at the end of each run, and \
         none on the way.",
        report.runs.len(),
        seconds,
        cpus.len(),
        report.runs.len() as f64 * 60.0 / seconds,
        guest_ns as f64 / 1e9 / seconds,
    );
    Ok(if report.failures.is_empty() { ExitCode::SUCCESS } else { ExitCode::from(GUEST_FAILED) })
}

/// A place, as a recipe writes it: the guest's time, its work, its exits, and how much of
/// the time the clock skipped.
fn place(point: Point) -> String {
    format!("{} {} {} {}", point.now_ns, point.work, point.exits, point.idle_ns)
}

fn seeds(seeds: Option<Seeds>) -> String {
    match seeds {
        None => "none".to_owned(),
        // A run of a campaign that draws no faults has three seeds, as before there
        // were faults.
        Some(Seeds { seed, timing, preempt, faults: Seed(0) }) => {
            format!("{} {} {}", seed.0, timing.0, preempt.0)
        }
        Some(Seeds { seed, timing, preempt, faults }) => {
            format!("{} {} {} {}", seed.0, timing.0, preempt.0, faults.0)
        }
    }
}

/// The recipe of run `run`: the machine, the way from its boot to the run's end, and what
/// the run came to.
fn recipe(machine: &saved::Header, report: &Report, run: u64) -> Result<String, String> {
    let missing = || format!("the campaign has no run {run}");
    let way = report.path(run).ok_or_else(missing)?;
    let ending = report.ending(run).ok_or_else(missing)?;
    let mut lines = machine.clone();
    lines.set("recipe", RECIPE);
    lines.set("campaign seed", report.seed.0.to_string());
    lines.set("campaign run", run.to_string());
    lines.set("root", place(way.root));
    lines.set("steps", way.steps.len().to_string());
    for (index, step) in way.steps.iter().enumerate() {
        lines.set(&format!("step {} seeds", index + 1), seeds(step.seeds));
        lines.set(&format!("step {} to", index + 1), place(step.to));
    }
    lines.set("last seeds", seeds(way.last));
    lines.set("said before", way.lines.to_string());
    lines.set("end", place(ending.end));
    lines.set("verdict", ending.verdict.to_string());
    lines.set("end fingerprint", saved::hex(&ending.fingerprint));
    Ok(lines.to_text())
}

/// Reads a recipe's way back.
fn way_of(recipe: &saved::Header) -> Result<Way, String> {
    let numbers = |name: &str| -> Result<Vec<u64>, String> {
        recipe
            .need(name)?
            .split(' ')
            .map(|number| {
                number.parse().map_err(|_| format!("the recipe's `{name}` is not numbers"))
            })
            .collect()
    };
    let place = |name: &str| -> Result<Point, String> {
        match numbers(name)?.as_slice() {
            &[now_ns, work, exits, idle_ns] => Ok(Point { now_ns, work, exits, idle_ns }),
            _ => Err(format!("the recipe's `{name}` is not a place: four numbers")),
        }
    };
    let seeds = |name: &str| -> Result<Option<Seeds>, String> {
        if recipe.need(name)? == "none" {
            return Ok(None);
        }
        // Three seeds, or four: a campaign that draws no faults writes no fourth one.
        match *numbers(name)?.as_slice() {
            [seed, timing, preempt] => Ok(Some(Seeds {
                seed: Seed(seed),
                timing: Seed(timing),
                preempt: Seed(preempt),
                faults: Seed(0),
            })),
            [seed, timing, preempt, faults] => Ok(Some(Seeds {
                seed: Seed(seed),
                timing: Seed(timing),
                preempt: Seed(preempt),
                faults: Seed(faults),
            })),
            _ => Err(format!("the recipe's `{name}` is not three seeds, or four")),
        }
    };
    let mut steps = Vec::new();
    for index in 1..=recipe.number("steps")? {
        steps.push(Step {
            seeds: seeds(&format!("step {index} seeds"))?,
            to: place(&format!("step {index} to"))?,
        });
    }
    Ok(Way {
        root: place("root")?,
        steps,
        last: seeds("last seeds")?,
        lines: recipe.number("said before")?,
        end: place("end")?,
    })
}

/// `detvm replay FILE`, for a recipe that `detvm explore` wrote: boots the guest, takes
/// it along the recipe's way, and compares what the run comes to with what the recipe
/// says it came to in the campaign.
pub fn replay(own: &Options, file: &Path) -> Result<ExitCode, String> {
    let text = std::fs::read_to_string(file)
        .map_err(|error| format!("reading `{}` failed: {error}", file.display()))?;
    let recipe =
        saved::Header::parse(&text).map_err(|error| format!("`{}`: {error}", file.display()))?;
    match recipe.get("recipe") {
        Some(RECIPE) => {}
        Some(other) => {
            return Err(format!("this is a recipe of `{other}`, and this detvm reads `{RECIPE}`"));
        }
        None => return Err(format!("`{}` is a run's record and not a recipe", file.display())),
    }
    let (mut options, kind) = Options::from_record(&recipe)?;
    let cpu = match &own.cpus {
        Some(cpus) => cpus[0],
        None => guest_cores()?[0],
    };
    if let Some(why) = saved::refusal(&recipe.host()?, &host_on(cpu)?) {
        return Err(why);
    }
    options.stall_seconds = own.stall_seconds;
    let guest = options.guest()?;
    crate::same_guest(&recipe, &guest)?;
    let way = way_of(&recipe)?;
    let mode = mode_of(&options, &guest, options.checkpoint_every);
    debug_assert!(kind == Kind::Twin);

    let kernel = Kernel { guest, mode, checks_memory: true, menu: options.menu() };
    let engine = Arc::new(OnKvm::new(kernel));
    let worker = Worker::start(Arc::clone(&engine), cpu)
        .map_err(|error| format!("could not start a thread: {error}"))?;
    let (ending, record) = match detvm_explore::replay(&*engine, &worker, &way) {
        Ok(replayed) => replayed,
        Err(Astray::Worker(detvm_explore::Error::Engine(error))) => return Err(kvm_error(&error)),
        Err(astray @ Astray::Worker(_)) => return Err(astray.to_string()),
        Err(astray) => {
            println!("DIFFERENT: the replay left the recipe's way: {astray}");
            return Ok(ExitCode::from(DIFFERENT));
        }
    };
    // What the monitor broke in the run. The recipe holds the seed that drew the faults
    // and not the faults, so this is where a person reads when the power went.
    let broke = record.journals.iter().find(|journal| journal.name == detvm_devices::BROKE);
    if let Some(broke) = broke.filter(|broke| !broke.lines.is_empty()) {
        eprintln!("detvm: what the monitor broke in this run:");
        for line in &broke.lines {
            eprintln!("detvm:   {line}");
        }
    }
    if let Some(dir) = &own.out {
        let dir = Path::new(dir);
        std::fs::create_dir_all(dir)
            .map_err(|error| format!("making `{}` failed: {error}", dir.display()))?;
        let path = dir.join("replay.console");
        std::fs::write(&path, &record.console)
            .map_err(|error| format!("writing `{}` failed: {error}", path.display()))?;
    }

    let same =
        Ending { verdict: ending.verdict.clone(), end: way.end, fingerprint: ending.fingerprint }
            == ending
            && recipe.need("verdict")? == ending.verdict.to_string()
            && recipe.need("end fingerprint")? == saved::hex(&ending.fingerprint);
    if same {
        println!(
            "identical: the replay on CPU {cpu} is the campaign's run {}: {}, at {}, \
             fingerprint {}",
            recipe.need("campaign run")?,
            ending.verdict,
            ending.end,
            short(&ending.fingerprint),
        );
        return Ok(ExitCode::SUCCESS);
    }
    println!(
        "DIFFERENT: the replay is not the campaign's run.\n  the recipe: {}, at {}, \
         fingerprint {}\n  the replay: {}, at {}, fingerprint {}",
        recipe.need("verdict")?,
        way.end,
        recipe.need("end fingerprint")?,
        ending.verdict,
        ending.end,
        saved::hex(&ending.fingerprint),
    );
    Ok(ExitCode::from(DIFFERENT))
}
