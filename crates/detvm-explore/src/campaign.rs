//! A campaign: many runs of one guest, planned in generations from a tree of snapshots.
//!
//! The campaign boots the guest once, lets it come to where the test begins, and takes a
//! snapshot there: the root of the tree. Every run after that is a branch of some node of
//! the tree with three seeds of its own. A run in which the guest says something that no
//! run before said leaves a snapshot at that place, and the snapshot becomes a node: a
//! state that was not easy to reach, and that later runs go on from.
//!
//! **A campaign is planned in generations.** A generation is a list of runs: which node
//! each begins at, and with which seeds. The list is made from the campaign's seed and
//! from what earlier generations found, before any of its runs starts. The workers then
//! run it, in whatever order they get to it. When all of it is done, the results are taken
//! in the order of the list. So nothing in a campaign follows from which worker was fast:
//! the same seed gives the same campaign, with one worker and with eight.
//!
//! The first generation is one run, the **plain run**: the first machine's own seeds, from
//! the root to the end. What it says is what the test says when nothing unusual happens,
//! and none of that counts as new later.
//!
//! **The tree keeps the earliest place for each thing.** A node made late in a test has
//! little of the test left for its runs to go wrong in. So a run in which the guest says
//! a known thing at an earlier time than the tree has it leaves a snapshot too, and the
//! node that was the earliest place until then gives its snapshot up.
//!
//! **Which node a run begins at** is drawn by weight ([`Search::Weighted`]). A node weighs
//! more the deeper it is in the tree, which is how many times something new had to be
//! said to get there, and less with every run that began at it.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;

use detvm_core::twin::{Hash, short};
use detvm_core::{Seed, Seeds, Stream};

use crate::command::{Command, Error, Known, Reply, Until, Why};
use crate::engine::{Engine, Point};
use crate::recipe::{Ending, Path, Step};
use crate::run::{Outcome, Task, Verdict, drive, feature};
use crate::worker::Worker;

/// What the campaign's seed is asked for. Changing it changes every campaign.
const PURPOSE: &str = "detvm explore: which node a run begins at, and its three seeds";

/// Where the tree begins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Root {
    /// At the first instruction: every run is the whole boot again.
    Boot,
    /// Where the guest says that its set-up is complete.
    SetupComplete,
}

/// How a campaign chooses where its runs begin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Search {
    /// Every run begins at the root. No tree: this is what a tree has to beat.
    Seeds,
    /// A run begins at any node, each as likely as any other.
    Tree,
    /// A run begins at a node drawn by weight: see the module's text.
    Weighted,
}

/// In which order a campaign takes the results of a generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    /// The order of the plan.
    Plan,
    /// The order in which the workers finished. **A planted leak:** which worker was fast
    /// then decides which run gets which number and which run's snapshot becomes a node,
    /// and two campaigns with one seed are no longer the same campaign.
    Arrival,
}

/// What a campaign is given.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    /// The campaign's seed: what its plan is drawn from.
    pub seed: Seed,
    /// The CPUs to run guests on. One worker each.
    pub cpus: Vec<usize>,
    /// How many runs a generation has.
    pub width: usize,
    /// The most runs in all, the plain run counted in.
    pub runs: u64,
    /// How much of the guest's time one run may take, from the node it begins at.
    pub budget_ns: u64,
    /// How much of the guest's time the first machine may take to get to the root.
    pub boot_budget_ns: u64,
    /// Where the tree begins.
    pub root: Root,
    /// How the campaign chooses where its runs begin.
    pub search: Search,
    /// How many bytes of the host's memory the tree's snapshots may hold, the root not
    /// counted. Beyond that the node that weighs least loses its snapshot.
    pub memory: u64,
    /// Whether the campaign ends with the generation in which a run failed.
    pub stop_at_failure: bool,
    /// In which order the results of a generation are taken.
    pub order: Order,
    /// Whether a run gets a fourth seed, for the faults the monitor plants in it
    /// (milestone M9). Without it that seed is 0 in every run, and the campaign draws
    /// what it drew before there were faults.
    pub faults: bool,
}

impl Options {
    /// A weighted search of at most a thousand runs, 32 to a generation, each of at most
    /// ten seconds of the guest's time, that ends when a run has failed. The tree may
    /// hold 4 GiB.
    #[must_use]
    pub fn new(seed: Seed, cpus: Vec<usize>) -> Self {
        Self {
            seed,
            cpus,
            width: 32,
            runs: 1_000,
            budget_ns: 10_000_000_000,
            boot_budget_ns: 60_000_000_000,
            root: Root::SetupComplete,
            search: Search::Weighted,
            memory: 4 << 30,
            stop_at_failure: true,
            order: Order::Plan,
            faults: false,
        }
    }
}

/// Why a campaign could not go on. None of these is a finding about the guest.
#[derive(Debug)]
pub enum Stuck<E> {
    /// The options name no CPU, or a generation of no runs.
    NothingToRun,
    /// The system could not start a thread.
    Thread(io::Error),
    /// A worker could not do what it was asked.
    Worker(Error<E>),
    /// The first machine did not get to where the tree begins.
    NoRoot(Why),
}

impl<E: fmt::Display> fmt::Display for Stuck<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NothingToRun => f.write_str("a campaign needs a CPU, and a run to a generation"),
            Self::Thread(error) => write!(f, "could not start a thread: {error}"),
            Self::Worker(error) => write!(f, "{error}"),
            Self::NoRoot(Why::Ended(stop)) => {
                write!(f, "the guest never said that its set-up was complete: {stop}")
            }
            Self::NoRoot(_) => f.write_str(
                "the guest did not say that its set-up was complete within the time it was given",
            ),
        }
    }
}

impl<E: fmt::Debug + fmt::Display> std::error::Error for Stuck<E> {}

impl<E> From<Error<E>> for Stuck<E> {
    fn from(error: Error<E>) -> Self {
        Self::Worker(error)
    }
}

/// One node of the tree, as the report has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeLine {
    /// The node the run began at that left this one. The root has none.
    pub parent: Option<usize>,
    /// The run that left it.
    pub run: Option<u64>,
    /// That run's seeds.
    pub seeds: Option<Seeds>,
    /// Where the machine stood when the snapshot was taken.
    pub point: Point,
    /// How many things the guest had said by then.
    pub lines: u64,
    /// What the guest had just said that no run before had, or none at a place as early:
    /// why this is a node.
    pub news: Vec<String>,
    /// Of how many of those things this node is still the earliest place.
    pub stands_for: u64,
    /// How many runs were planned to begin at it.
    pub tried: u64,
    /// How many of the runs that began at it showed something new.
    pub found: u64,
    /// How many bytes its snapshot holds.
    pub size: u64,
    /// Whether it still has its snapshot. A node that lost it stays in the tree as a step
    /// of the paths that go through it, and no run begins at it any more.
    pub kept: bool,
    /// How many nodes lie between it and the root, itself counted.
    pub depth: u64,
}

impl NodeLine {
    /// How much the node weighs when a run's beginning is drawn: more the deeper it is,
    /// less with every run that began at it.
    #[must_use]
    pub fn weight(&self) -> u64 {
        ((1 + self.depth).saturating_mul(1 << 20) / (1 + self.tried)).max(1)
    }
}

/// One run, as the report has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunLine {
    /// The generation it was planned in.
    pub generation: u64,
    /// The node it began at.
    pub from: usize,
    /// Its seeds. The plain run has none: it ran with the first machine's.
    pub seeds: Option<Seeds>,
    /// How it went.
    pub verdict: Verdict,
    /// Where it ended.
    pub end: Point,
    /// What stands for its end.
    pub fingerprint: Hash,
    /// What the guest said in it that the campaign did not know when it planned the run.
    pub news: Vec<String>,
    /// The nodes it left.
    pub nodes: Vec<usize>,
}

/// Everything a campaign did and found. Two campaigns that were the same campaign have
/// equal reports: nothing in a report is a time of the host's, or a CPU's number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    /// The campaign's seed.
    pub seed: Seed,
    /// How it chose where its runs began.
    pub search: Search,
    /// How many generations were run.
    pub generations: u64,
    /// The tree. A node's number is its place in this list, and the root is node 0.
    pub nodes: Vec<NodeLine>,
    /// Every run. A run's number is its place in this list, and the plain run is run 0.
    pub runs: Vec<RunLine>,
    /// What the guest said that was new, each thing with the number of the run that
    /// first showed it.
    pub seen: Vec<(String, u64)>,
    /// The numbers of the runs that failed.
    pub failures: Vec<u64>,
}

impl Report {
    /// The path from the boot to the end of run `run`: what a replay needs. `None` when
    /// there is no such run.
    #[must_use]
    pub fn path(&self, run: u64) -> Option<Path> {
        let line = self.runs.get(usize::try_from(run).ok()?)?;
        let mut steps = Vec::new();
        let mut node = self.nodes.get(line.from)?;
        let lines = node.lines;
        while let Some(parent) = node.parent {
            steps.push(Step { seeds: node.seeds, to: node.point });
            node = self.nodes.get(parent)?;
        }
        steps.reverse();
        Some(Path { root: node.point, steps, last: line.seeds, lines, end: line.end })
    }

    /// What run `run` came to: what a replay of its path has to come to again. `None`
    /// when there is no such run.
    #[must_use]
    pub fn ending(&self, run: u64) -> Option<Ending> {
        let line = self.runs.get(usize::try_from(run).ok()?)?;
        Some(Ending { verdict: line.verdict.clone(), end: line.end, fingerprint: line.fingerprint })
    }

    /// The first lines of the report: how much was done and what was found.
    #[must_use]
    pub fn summary(&self) -> String {
        let dropped = self.nodes.iter().filter(|node| !node.kept).count();
        let mut text = format!(
            "{} runs in {} generations. {} nodes in the tree, {} of them without their \
             snapshot. {} new things seen. {} runs failed.\n",
            self.runs.len(),
            self.generations,
            self.nodes.len(),
            dropped,
            self.seen.len(),
            self.failures.len(),
        );
        for &run in &self.failures {
            if let Some(line) = self.runs.get(usize::try_from(run).unwrap_or(usize::MAX)) {
                text.push_str(&format!("run {run} {}\n", line.verdict));
            }
        }
        text
    }
}

/// Seeds as a report writes them.
fn written(seeds: Option<Seeds>) -> String {
    match seeds {
        None => "the first machine's seeds".to_owned(),
        Some(Seeds { seed, timing, preempt, faults: Seed(0) }) => {
            format!("seeds {:#018x} {:#018x} {:#018x}", seed.0, timing.0, preempt.0)
        }
        Some(Seeds { seed, timing, preempt, faults }) => format!(
            "seeds {:#018x} {:#018x} {:#018x} {:#018x}",
            seed.0, timing.0, preempt.0, faults.0
        ),
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "campaign seed {:#x}, search {:?}", self.seed.0, self.search)?;
        f.write_str(&self.summary())?;
        for (number, node) in self.nodes.iter().enumerate() {
            write!(f, "node {number}: ")?;
            match (node.parent, node.run) {
                (Some(parent), Some(run)) => {
                    write!(f, "left by run {run}, which began at node {parent}, ")?;
                }
                _ => f.write_str("the root, ")?,
            }
            write!(f, "at {}. ", node.point)?;
            write!(f, "{} runs began here, {} showed something new", node.tried, node.found)?;
            if !node.kept {
                f.write_str(", snapshot dropped")?;
            }
            for said in &node.news {
                write!(f, "\n    {said}")?;
            }
            writeln!(f)?;
        }
        for (number, run) in self.runs.iter().enumerate() {
            writeln!(
                f,
                "run {number}: generation {}, node {}, {}: {} at {}, fingerprint {}",
                run.generation,
                run.from,
                written(run.seeds),
                run.verdict,
                run.end,
                short(&run.fingerprint),
            )?;
        }
        for (said, run) in &self.seen {
            writeln!(f, "first in run {run}: {said}")?;
        }
        Ok(())
    }
}

/// What the runs of a plan came to, each with its place in the plan, in the order the
/// workers finished them.
type Arrived<E> = Vec<(usize, Outcome<E>)>;

/// One run of a plan: where it begins and with which seeds.
struct Planned {
    node: usize,
    seeds: Option<Seeds>,
}

/// A campaign that has its root and has not ended.
pub struct Campaign<E: Engine> {
    engine: Arc<E>,
    workers: Vec<Worker<E>>,
    options: Options,
    stream: Stream,
    /// The sealed snapshot of every node that has one, by the node's number.
    sealed: Vec<Option<Arc<E::Sealed>>>,
    /// Everything the guest has said in any run so far that a search steers by, each
    /// thing with the time before which it is worth hearing again.
    known: Known,
    /// The node that is the earliest place where each thing was said.
    stands: BTreeMap<String, usize>,
    report: Report,
}

impl<E: Engine> Campaign<E> {
    /// Starts the workers, boots the guest on the first, and takes the root's snapshot.
    ///
    /// # Errors
    ///
    /// Fails when the options leave nothing to run, when a worker fails, and when the
    /// guest does not get to where the tree is to begin.
    pub fn start(engine: Arc<E>, options: Options) -> Result<Self, Stuck<E::Error>> {
        if options.cpus.is_empty() || options.width == 0 {
            return Err(Stuck::NothingToRun);
        }
        let workers = options
            .cpus
            .iter()
            .map(|&cpu| Worker::start(Arc::clone(&engine), cpu))
            .collect::<io::Result<Vec<_>>>()
            .map_err(Stuck::Thread)?;
        let first = &workers[0];

        let machine = first.boot()?;
        if options.root == Root::SetupComplete {
            let run = Command::Run {
                machine,
                until: Until::SetupComplete,
                at_most_ns: Some(options.boot_budget_ns),
            };
            let Reply::Ran(ran) = first.ask(run)? else { return Err(Error::Confused.into()) };
            if ran.why != Why::Reached {
                return Err(Stuck::NoRoot(ran.why));
            }
        }
        let (snapshot, point) = first.snapshot(machine)?;
        let (_, seen, _) = first.look(machine)?;
        // What the guest said on the way to the root is known to every run.
        let known = first.said(machine, 0)?;
        // It was said before the tree begins, so no node can be an earlier place for it.
        let known = known
            .into_iter()
            .filter(|line| feature(line).is_some())
            .map(|line| (line, 0))
            .collect();
        let sealed = first.seal(&snapshot)?;
        first.close(machine)?;

        let root = NodeLine {
            parent: None,
            run: None,
            seeds: None,
            point,
            lines: seen.lines,
            news: Vec::new(),
            stands_for: 0,
            tried: 0,
            found: 0,
            size: engine.size(&sealed),
            kept: true,
            depth: 0,
        };
        let report = Report {
            seed: options.seed,
            search: options.search,
            generations: 0,
            nodes: vec![root],
            runs: Vec::new(),
            seen: Vec::new(),
            failures: Vec::new(),
        };
        let stream = Stream::new(options.seed, PURPOSE);
        Ok(Self {
            engine,
            workers,
            options,
            stream,
            sealed: vec![Some(sealed)],
            known,
            stands: BTreeMap::new(),
            report,
        })
    }

    /// What the campaign has done so far.
    #[must_use]
    pub fn report(&self) -> &Report {
        &self.report
    }

    /// Whether the campaign is over: its runs are used up, or a run failed and that ends
    /// it.
    #[must_use]
    pub fn over(&self) -> bool {
        self.report.runs.len() as u64 >= self.options.runs
            || (self.options.stop_at_failure && !self.report.failures.is_empty())
    }

    /// Plans one generation, runs it, and takes its results. Does nothing when the
    /// campaign is over.
    ///
    /// # Errors
    ///
    /// Fails when a worker fails.
    pub fn generation(&mut self) -> Result<(), Stuck<E::Error>> {
        if self.over() {
            return Ok(());
        }
        let generation = self.report.generations;
        let left = self.options.runs - self.report.runs.len() as u64;
        let count = usize::try_from(left).unwrap_or(usize::MAX).min(self.options.width);
        // The first generation is the plain run alone.
        let plan: Vec<Planned> = if generation == 0 {
            self.report.nodes[0].tried += 1;
            vec![Planned { node: 0, seeds: None }]
        } else {
            (0..count).map(|_| self.plan_one()).collect()
        };

        let known = Arc::new(self.known.clone());
        let keep = generation > 0 && self.options.search != Search::Seeds;
        let mut tasks = Vec::with_capacity(plan.len());
        for planned in &plan {
            let node = &self.report.nodes[planned.node];
            // A run is planned only at a node that has its snapshot.
            let Some(from) = &self.sealed[planned.node] else {
                return Err(Error::Confused.into());
            };
            tasks.push(Task {
                from: Arc::clone(from),
                at: node.point,
                lines: node.lines,
                seeds: planned.seeds,
                budget_ns: self.options.budget_ns,
                known: Arc::clone(&known),
                keep,
            });
        }

        let mut arrived = self.run_all(&tasks)?;
        drop(tasks);
        if self.options.order == Order::Plan {
            arrived.sort_by_key(|(index, _)| *index);
        }
        for (index, outcome) in arrived {
            self.take(generation, &plan[index], outcome)?;
        }
        self.report.generations += 1;
        Ok(())
    }

    /// Runs generations until the campaign is over, and gives its report.
    ///
    /// # Errors
    ///
    /// Fails when a worker fails.
    pub fn finish(mut self) -> Result<Report, Stuck<E::Error>> {
        while !self.over() {
            self.generation()?;
        }
        Ok(self.report)
    }

    /// Ends the campaign where it stands, and gives its report.
    #[must_use]
    pub fn into_report(self) -> Report {
        self.report
    }

    /// Draws one run of a plan: the node it begins at, then its three seeds.
    fn plan_one(&mut self) -> Planned {
        let kept = |report: &Report| -> Vec<usize> {
            (0..report.nodes.len()).filter(|&node| report.nodes[node].kept).collect()
        };
        let node = match self.options.search {
            Search::Seeds => 0,
            Search::Tree => {
                let kept = kept(&self.report);
                kept[self.stream.below(kept.len() as u64) as usize]
            }
            Search::Weighted => {
                let kept = kept(&self.report);
                let weight = |node: &usize| self.report.nodes[*node].weight();
                let total: u64 = kept.iter().map(weight).sum();
                let mut at = self.stream.below(total);
                let mut drawn = 0;
                for node in kept {
                    let weight = self.report.nodes[node].weight();
                    if at < weight {
                        drawn = node;
                        break;
                    }
                    at -= weight;
                }
                drawn
            }
        };
        self.report.nodes[node].tried += 1;
        let mut seed = || Seed(self.stream.next_u64());
        let (seed, timing, preempt) = (seed(), seed(), seed());
        // The fourth seed is drawn only by a campaign that plants faults, so that one
        // that does not is the campaign it always was.
        let faults = if self.options.faults { Seed(self.stream.next_u64()) } else { Seed(0) };
        Planned { node, seeds: Some(Seeds { seed, timing, preempt, faults }) }
    }

    /// Hands the runs of a plan to the workers and gathers what they come to, in the
    /// order they finish. Each worker has a thread that takes the next run of the plan
    /// and drives it.
    fn run_all(&self, tasks: &[Task<E>]) -> Result<Arrived<E>, Stuck<E::Error>> {
        let next = AtomicUsize::new(0);
        let failed = AtomicBool::new(false);
        let (results, arriving) = mpsc::channel();
        let engine = &*self.engine;

        std::thread::scope(|scope| {
            for worker in &self.workers {
                let results = results.clone();
                let (next, failed) = (&next, &failed);
                let driver = move || {
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        if index >= tasks.len() || failed.load(Ordering::Relaxed) {
                            break;
                        }
                        let outcome = drive(engine, worker, &tasks[index]);
                        if outcome.is_err() {
                            failed.store(true, Ordering::Relaxed);
                        }
                        if results.send((index, outcome)).is_err() {
                            break;
                        }
                    }
                };
                let name = format!("detvm driver, CPU {}", worker.cpu());
                if let Err(error) =
                    std::thread::Builder::new().name(name).spawn_scoped(scope, driver)
                {
                    failed.store(true, Ordering::Relaxed);
                    return Err(Stuck::Thread(error));
                }
            }
            drop(results);

            let mut arrived = Vec::with_capacity(tasks.len());
            for (index, outcome) in arriving {
                arrived.push((index, outcome?));
            }
            Ok(arrived)
        })
    }

    /// Takes one run's result into the report and the tree.
    fn take(
        &mut self,
        generation: u64,
        planned: &Planned,
        outcome: Outcome<E>,
    ) -> Result<(), Stuck<E::Error>> {
        let run = self.report.runs.len() as u64;
        let from = planned.node;

        let mut left = Vec::new();
        let mut showed_something = false;
        for candidate in outcome.candidates {
            // News when the run was planned is not news any more if an earlier run of the
            // plan said it too, at a place as early.
            let at = candidate.point.now_ns;
            let news: Vec<String> = candidate
                .news
                .into_iter()
                .filter(|said| self.known.get(said).is_none_or(|&before| at < before))
                .collect();
            if news.is_empty() {
                continue;
            }
            let sealed = self.workers[0].seal(&candidate.snapshot)?;
            let node = self.report.nodes.len();
            // A later run has to be earlier by an eighth of the way from the root to be
            // worth another snapshot.
            let root = self.report.nodes[0].point.now_ns;
            let before = root + at.saturating_sub(root) / 8 * 7;
            for said in &news {
                if self.known.insert(said.clone(), before).is_none() {
                    self.report.seen.push((said.clone(), run));
                    showed_something = true;
                }
                // The node that was the earliest place for it is that no more. One that
                // is the earliest place for nothing gives up its snapshot.
                if let Some(old) = self.stands.insert(said.clone(), node) {
                    self.report.nodes[old].stands_for -= 1;
                    if self.report.nodes[old].stands_for == 0 {
                        self.report.nodes[old].kept = false;
                        self.sealed[old] = None;
                    }
                }
            }
            left.push(node);
            self.report.nodes.push(NodeLine {
                parent: Some(from),
                run: Some(run),
                seeds: planned.seeds,
                point: candidate.point,
                lines: candidate.lines,
                stands_for: news.len() as u64,
                news,
                tried: 0,
                found: 0,
                size: self.engine.size(&sealed),
                kept: true,
                depth: self.report.nodes[from].depth + 1,
            });
            self.sealed.push(Some(sealed));
        }
        // What the run said that left no node: the plain run's lines, a search without a
        // tree, the last words of a run.
        for said in &outcome.news {
            if !self.known.contains_key(said) {
                self.known.insert(said.clone(), 0);
                self.report.seen.push((said.clone(), run));
                showed_something = true;
            }
        }
        if showed_something && generation > 0 {
            self.report.nodes[from].found += 1;
        }
        if outcome.verdict != Verdict::Passed {
            self.report.failures.push(run);
        }
        self.report.runs.push(RunLine {
            generation,
            from,
            seeds: planned.seeds,
            verdict: outcome.verdict,
            end: outcome.end,
            fingerprint: outcome.fingerprint,
            news: outcome.news,
            nodes: left,
        });
        self.shed();
        Ok(())
    }

    /// Keeps the tree's snapshots within their budget of memory: while they hold more,
    /// the node that weighs least loses its snapshot, the oldest first among equals. The
    /// root keeps its own.
    fn shed(&mut self) {
        loop {
            let nodes = &self.report.nodes;
            let kept = || (1..nodes.len()).filter(|&node| nodes[node].kept);
            let held: u64 = kept().map(|node| nodes[node].size).sum();
            if held <= self.options.memory {
                return;
            }
            let Some(lightest) = kept().min_by_key(|&node| (nodes[node].weight(), node)) else {
                return;
            };
            self.sealed[lightest] = None;
            self.report.nodes[lightest].kept = false;
        }
    }
}

/// Runs a campaign from its start to its end.
///
/// # Errors
///
/// As [`Campaign::start`] and [`Campaign::generation`].
pub fn explore<E: Engine>(engine: Arc<E>, options: Options) -> Result<Report, Stuck<E::Error>> {
    Campaign::start(engine, options)?.finish()
}
