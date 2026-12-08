//! How many runs each kind of search needs to get to a bug planted in a toy guest.
//!
//! ```text
//! cargo run --release -p detvm-explore --example toy_search -- CAMPAIGNS RARE DEEP RUNS
//! ```
//!
//! Runs `CAMPAIGNS` campaigns of each kind, with campaign seeds 1, 2 and so on, on a toy
//! guest of sixty bursts that gets a level deeper in one burst of `RARE` and fails at the
//! level `DEEP`. A campaign ends when a run fails, or after `RUNS` runs. Toy machines are
//! arithmetic, so the numbers are the same on every system: they say how the search does
//! on this shape of bug, and nothing about any real guest.

use std::sync::Arc;

use detvm_core::Seed;
use detvm_explore::toy::Toy;
use detvm_explore::{Options, Search, explore};

fn main() {
    let args: Vec<u64> = std::env::args().skip(1).filter_map(|arg| arg.parse().ok()).collect();
    let &[campaigns, rare, deep, runs] = args.as_slice() else {
        eprintln!("usage: toy_search CAMPAIGNS RARE DEEP RUNS");
        std::process::exit(2);
    };
    let guest = Arc::new(Toy { rare, deep, ..Toy::new(60) });
    for search in [Search::Weighted, Search::Tree, Search::Seeds] {
        let mut took: Vec<u64> = Vec::new();
        for seed in 1..=campaigns {
            let options =
                Options { width: 16, runs, search, ..Options::new(Seed(seed), vec![0, 1, 2, 3]) };
            let report = explore(Arc::clone(&guest), options).expect("a campaign on toy machines");
            took.extend(report.failures.first().map(|run| run + 1));
        }
        took.sort_unstable();
        let median = took.get(took.len() / 2).copied().unwrap_or(0);
        let mean = took.iter().sum::<u64>().checked_div(took.len() as u64).unwrap_or(0);
        println!(
            "{search:?}: found in {} of {campaigns} campaigns. Runs to it: median {median}, \
             mean {mean}, most {}",
            took.len(),
            took.last().copied().unwrap_or(0),
        );
    }
}
