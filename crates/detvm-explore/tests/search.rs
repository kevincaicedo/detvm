//! Milestone M8: the campaign, on machines made of arithmetic.
//!
//! A toy machine is the same on every system and needs no KVM, so what these tests find
//! is the orchestrator's own doing: its plan, its tree, its order. The same campaign on
//! real machines is tried by `scripts/explore.sh`.

use std::sync::Arc;

use detvm_core::{Seed, Seeds};
use detvm_explore::toy::{Broke, PROPERTY, Toy};
use detvm_explore::{
    Astray, Error, Failure, Options, Order, Report, Root, Search, Stuck, Verdict, Why, Worker,
    explore, replay,
};

/// A guest with a bug six levels deep. A run from the boot gets a level further in one
/// burst of a hundred and fifty, and has sixty bursts: three runs in a million get to the
/// sixth level from the root.
fn guest() -> Toy {
    Toy { rare: 150, deep: 6, ..Toy::new(60) }
}

fn options(seed: u64, workers: usize) -> Options {
    Options { width: 16, runs: 2_000, ..Options::new(Seed(seed), (0..workers).collect()) }
}

fn campaign(guest: &Toy, options: Options) -> Report {
    explore(Arc::new(guest.clone()), options).expect("a campaign on toy machines")
}

/// Done-when 2, on toy machines: the same seed is the same campaign, with one worker and
/// with eight, and another seed is another campaign.
#[test]
fn a_campaign_follows_from_its_seed_and_not_from_its_workers() {
    // Runs that take the host different lengths of time, so that eight workers do not
    // finish a plan in its order.
    let guest = Toy { slow: 200, ..guest() };
    let few =
        |seed, workers| Options { runs: 200, stop_at_failure: false, ..options(seed, workers) };
    let one = campaign(&guest, few(7, 1));
    for workers in [1, 2, 8] {
        for _ in 0..3 {
            let again = campaign(&guest, few(7, workers));
            assert!(again == one, "the same seed with {workers} workers is another campaign");
        }
    }
    assert_eq!(one.runs.len(), 200);
    assert!(one.nodes.len() > 1, "no run left a node, so the campaign shows little");
    assert_eq!(format!("{}", campaign(&guest, few(7, 8))), format!("{one}"), "the report's text");

    let other = campaign(&guest, few(8, 8));
    assert!(other != one, "another seed gave the same campaign");
    // The plain run is the first machine's, whatever the campaign's seed.
    assert_eq!(other.runs[0], one.runs[0]);
    assert_eq!(one.runs[0].seeds, None);
}

/// Done-when 6, on toy machines. The planted leak: a campaign that takes the results of a
/// generation in the order they arrive is not the same campaign twice.
#[test]
fn planted_leak_results_taken_in_the_order_they_arrive() {
    let guest = Toy { slow: 200, ..guest() };
    let few = |order, workers| Options {
        runs: 200,
        stop_at_failure: false,
        order,
        ..options(7, workers)
    };
    let right = campaign(&guest, few(Order::Plan, 1));
    // With one worker the runs arrive in the plan's order, and the leak cannot show.
    assert!(campaign(&guest, few(Order::Arrival, 1)) == right);
    let differing = (0..5).filter(|_| campaign(&guest, few(Order::Arrival, 8)) != right).count();
    assert!(differing > 0, "five leaking campaigns on eight workers were all the right one");
}

/// The planted leak of a machine that is used again: it keeps something of the run it did
/// before. Which run that was depends on which worker took which run of a generation, so
/// the campaign is no longer the same on one worker and on eight.
#[test]
fn planted_leak_a_used_machine_keeps_something_of_its_last_run() {
    let few =
        |seed, workers| Options { runs: 200, stop_at_failure: false, ..options(seed, workers) };
    // Without the leak, machines are used again all the same, and nothing shows.
    let right = campaign(&guest(), few(7, 1));
    assert!(campaign(&guest(), few(7, 8)) == right);

    let leaking = Toy { stale: true, slow: 200, ..guest() };
    let alone = campaign(&leaking, few(7, 1));
    assert!(alone != right, "the leak changed nothing, so the check below shows nothing");
    let differing = (0..5).filter(|_| campaign(&leaking, few(7, 8)) != alone).count();
    assert!(differing > 0, "five leaking campaigns on eight workers were the one on one worker");
}

/// What the tree is for: the campaign gets to a bug that lies six rare steps deep, and
/// runs with other seeds from the root do not.
#[test]
fn the_tree_finds_a_bug_that_seeds_from_the_root_do_not() {
    let guest = guest();
    let broken = Verdict::Failed(Failure::Assertion(PROPERTY.to_owned()));
    for seed in 1..=8 {
        let tree = campaign(&guest, options(seed, 4));
        // The campaign ends with the generation in which a run failed. More than one of
        // its runs may have.
        assert!(!tree.failures.is_empty(), "campaign {seed} found no failure:\n{}", tree.summary());
        let generation = tree.runs[tree.failures[0] as usize].generation;
        assert_eq!(generation + 1, tree.generations);
        let failed = &tree.runs[tree.failures[0] as usize];
        assert_eq!(failed.verdict, broken);
        assert!(failed.from != 0, "campaign {seed} failed in a run from the root");

        let flat = campaign(&guest, Options { search: Search::Seeds, ..options(seed, 4) });
        assert_eq!(flat.failures, [], "campaign {seed}: seeds alone found it");
        assert_eq!((flat.runs.len(), flat.nodes.len()), (2_000, 1));
    }
}

/// The tree keeps the earliest place for each thing the guest said: a node that a later
/// run made earlier in the test gives its snapshot up, and stays in the tree as a step of
/// the paths through it.
#[test]
fn a_node_gives_way_to_an_earlier_place_for_the_same_thing() {
    let report = campaign(&guest(), Options { runs: 600, stop_at_failure: false, ..options(4, 4) });
    let mut given_way = 0;
    for (number, node) in report.nodes.iter().enumerate().skip(1) {
        // Every thing a node was made for has a later node that was made for it too, at an
        // earlier time, or this node is still the earliest place for it.
        let earlier = node
            .news
            .iter()
            .filter(|said| {
                report.nodes[number + 1..].iter().any(|later| {
                    later.news.contains(said) && later.point.now_ns < node.point.now_ns
                })
            })
            .count() as u64;
        assert_eq!(node.stands_for, node.news.len() as u64 - earlier, "node {number}");
        assert_eq!(node.kept, node.stands_for > 0, "node {number}");
        given_way += u64::from(!node.kept);
    }
    assert!(given_way > 0, "no node gave way, so the campaign shows little");
    // What was said for the first time is in the report once, however many nodes it has.
    let mut seen: Vec<&String> = report.seen.iter().map(|(said, _)| said).collect();
    let all = seen.len();
    seen.sort_unstable();
    seen.dedup();
    assert_eq!(seen.len(), all);
}

/// Done-when 4, on toy machines: the path of a failing run, taken from the boot again,
/// is that run. And a path with one seed changed is not.
#[test]
fn the_path_of_a_failing_run_replays_from_the_boot() {
    let guest = Arc::new(guest());
    let report = campaign(&guest, options(3, 4));
    let run = report.failures[0];
    let path = report.path(run).expect("the run has a path");
    let ending = report.ending(run).expect("the run has an end");
    assert!(!path.steps.is_empty(), "a bug six levels deep was found from the root");
    assert_eq!(ending.verdict, Verdict::Failed(Failure::Assertion(PROPERTY.to_owned())));

    let worker = Worker::start(Arc::clone(&guest), 9).expect("a thread");
    for _ in 0..3 {
        let replayed = replay(&*guest, &worker, &path).expect("the path can be followed").0;
        assert_eq!(replayed, ending, "the replay is another run");
    }
    // The other runs of the campaign replay too: the ones that passed as well.
    for run in (0..report.runs.len() as u64).step_by(7) {
        let path = report.path(run).expect("the run has a path");
        let replayed = replay(&*guest, &worker, &path).expect("the path can be followed").0;
        assert_eq!(Some(replayed), report.ending(run), "run {run} replays as another run");
    }

    // Other seeds in the last step: the machine goes elsewhere, or ends otherwise.
    let mut other = path.clone();
    other.last = Some(Seeds { seed: Seed(1), timing: Seed(2), preempt: Seed(3), faults: Seed(0) });
    let elsewhere = replay(&*guest, &worker, &other).ok().map(|(ending, _)| ending);
    assert_ne!(elsewhere, Some(ending));
    // A step that ends at a place the machine never is.
    let mut other = path.clone();
    other.steps[0].to.work += 1;
    let astray = replay(&*guest, &worker, &other).map(|(ending, _)| ending);
    assert!(matches!(astray, Err(Astray::Elsewhere { step: 1, .. })), "{astray:?}");
    assert_eq!(report.path(report.runs.len() as u64), None);
    assert_eq!(report.ending(report.runs.len() as u64), None);
}

/// A tree that may hold little memory drops snapshots, lightest first, and never the
/// root's. The campaign is still the same campaign twice.
#[test]
fn a_tree_over_its_budget_of_memory_drops_snapshots_and_not_the_root() {
    let guest = Toy { slow: 100, ..guest() };
    let tight = |workers| Options {
        runs: 300,
        memory: 3_000,
        stop_at_failure: false,
        ..options(5, workers)
    };
    let report = campaign(&guest, tight(1));
    assert!(report == campaign(&guest, tight(8)));

    // A node gives its snapshot up when a later one is an earlier place for all it was
    // made for. The budget takes snapshots from nodes that still stand for something.
    let dropped = report.nodes.iter().filter(|node| !node.kept && node.stands_for > 0).count();
    assert!(dropped > 0, "nothing was dropped: the budget was not tight");
    assert!(report.nodes[0].kept);
    let held: u64 = report.nodes[1..].iter().filter(|node| node.kept).map(|node| node.size).sum();
    assert!(held <= 3_000, "the tree holds {held} bytes");
    // No run began at a node after it lost its snapshot: a run's node was made before it.
    for run in &report.runs {
        assert!(run.from < report.nodes.len());
    }
    // With all the memory it wants, the same campaign drops nothing for lack of room.
    let roomy = campaign(&guest, Options { memory: u64::MAX, ..tight(8) });
    assert!(roomy.nodes[1..].iter().all(|node| node.kept == (node.stands_for > 0)));
}

/// The three ways to choose where a run begins, and the two places a tree can begin at.
#[test]
fn a_search_begins_its_runs_where_it_was_told_to() {
    let guest = guest();
    let few = |search, root| Options {
        runs: 120,
        stop_at_failure: false,
        search,
        root,
        ..options(11, 2)
    };
    let flat = campaign(&guest, few(Search::Seeds, Root::SetupComplete));
    assert!(flat.runs.iter().all(|run| run.from == 0 && run.nodes.is_empty()));
    assert_eq!(flat.nodes[0].tried, 120);
    // What the runs said that was new is in the report all the same.
    assert!(!flat.seen.is_empty());

    for search in [Search::Tree, Search::Weighted] {
        let tree = campaign(&guest, few(search, Root::SetupComplete));
        assert!(tree.runs.iter().any(|run| run.from != 0), "{search:?} never left the root");
        // A node's runs come after the run that left it, and its place is after its
        // parent's.
        for (number, node) in tree.nodes.iter().enumerate().skip(1) {
            let (parent, by) = (node.parent.expect("a parent"), node.run.expect("a run"));
            assert!(parent < number && node.point.exits > tree.nodes[parent].point.exits);
            assert_eq!(tree.runs[by as usize].from, parent);
            assert!(tree.runs[by as usize].nodes.contains(&number));
            assert!(!node.news.is_empty());
        }
        let tried: u64 = tree.nodes.iter().map(|node| node.tried).sum();
        assert_eq!(tried, 120);
    }

    // The root where the guest says its set-up is complete, or at the boot.
    assert!(flat.nodes[0].point.exits > 0);
    let boot = campaign(&guest, few(Search::Weighted, Root::Boot));
    assert_eq!(boot.nodes[0].point.exits, 0);
    assert_eq!(boot.runs.len(), 120);
}

/// What stops a campaign that cannot go on, and what it says.
#[test]
fn a_campaign_that_cannot_go_on_says_why() {
    // No CPU, or no run to a generation.
    let none = explore(Arc::new(guest()), Options::new(Seed(1), Vec::new()));
    assert!(matches!(none, Err(Stuck::NothingToRun)));
    let none = explore(Arc::new(guest()), Options { width: 0, ..options(1, 1) });
    assert!(matches!(none, Err(Stuck::NothingToRun)));

    // A guest whose run is over before it says that its set-up is complete.
    let short = explore(Arc::new(Toy::new(2)), options(1, 1));
    assert!(matches!(short, Err(Stuck::NoRoot(Why::Ended(_)))), "{:?}", short.err());
    // The same guest from its boot is a campaign.
    let boot =
        explore(Arc::new(Toy::new(2)), Options { root: Root::Boot, runs: 5, ..options(1, 1) });
    assert_eq!(boot.expect("a campaign").runs.len(), 5);

    // An engine that fails in a run fails the campaign, and is not a finding.
    let breaks = Toy { breaks_in: Some(30), ..guest() };
    let broke = explore(Arc::new(breaks), options(1, 4));
    assert!(matches!(broke, Err(Stuck::Worker(Error::Engine(Broke { burst: 30 })))));
}

/// A run that does not end within its budget of the guest's time has failed, and its
/// path still replays: to the place where it was cut off.
#[test]
fn a_run_that_takes_too_long_has_failed() {
    let guest = Arc::new(Toy::new(60));
    // Twenty milliseconds of the guest's time: a toy's burst is one, and the test is 57.
    let tight =
        Options { budget_ns: 20_000_000, runs: 10, stop_at_failure: false, ..options(2, 2) };
    let report = campaign(&guest, tight);
    assert_eq!(report.failures.len(), 10);
    for run in &report.runs {
        assert_eq!(run.verdict, Verdict::Failed(Failure::OutOfTime));
        let took = run.end.now_ns - report.nodes[run.from].point.now_ns;
        assert!((20_000_000..26_000_000).contains(&took), "the run took {took} ns");
    }
    let worker = Worker::start(Arc::clone(&guest), 0).expect("a thread");
    let path = report.path(4).expect("the run has a path");
    let replayed = replay(&*guest, &worker, &path).expect("the path can be followed").0;
    assert_eq!(Some(replayed), report.ending(4));
}
