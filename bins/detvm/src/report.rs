//! What `detvm twin` prints when two runs differ.
//!
//! The verdict is one line. This is everything after it: where the traces part, which pieces
//! of state differ, which lines of the console differ. It is what a person reads to find
//! out *why* the runs differ, and what milestone write-ups quote.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use detvm_core::twin::{CheckpointComparison, LineChange, compare_checkpoints, line_diff};
use detvm_core::{Difference, RunRecord, StatePart, Trace};

/// The most console lines listed. A boot that went a different way can differ in hundreds.
const MAX_CONSOLE_LINES: usize = 40;

/// Describes how `second`, which is run number `index`, differs from `first`, which is run 1.
///
/// `context` is how many trace events to show before and after the first differing one.
pub fn differences(first: &RunRecord, second: &RunRecord, index: u64, context: usize) -> String {
    let mut out = String::new();
    let parted = traces(&mut out, first, second, index, context);
    states(&mut out, first, second, parted);
    console(&mut out, first, second, index);
    end(&mut out, first, second);
    out
}

/// The trace section. Returns the position where the traces part, if they do.
fn traces(
    out: &mut String,
    first: &RunRecord,
    second: &RunRecord,
    index: u64,
    context: usize,
) -> Option<usize> {
    let _ = writeln!(out, "\nThe traces");
    let Some(Difference::Trace { index: at, .. }) =
        detvm_core::twin::trace_difference(first, second)
    else {
        let _ = writeln!(out, "  The same {} events in both runs.", first.trace.len());
        return None;
    };
    let _ = writeln!(
        out,
        "The runs agree for their first {at} events, of {} and {}.",
        first.trace.len(),
        second.trace.len()
    );
    let _ = writeln!(out, "  Around the first difference, event {at}:");
    let before = at.saturating_sub(context);
    for (position, event) in first.trace.events().iter().enumerate().take(at).skip(before) {
        let _ = writeln!(out, "    both   {position:>7}  {event}");
    }
    for (name, trace) in
        [("run 1".to_owned(), &first.trace), (format!("run {index}"), &second.trace)]
    {
        let events = trace.events();
        if at >= events.len() {
            let _ = writeln!(out, "    {name:<6} {at:>7}  (the trace had ended)");
        }
        for (position, event) in events.iter().enumerate().skip(at).take(context + 1) {
            let mark = if position == at { ">" } else { " " };
            let _ = writeln!(out, "    {name:<6}{mark}{position:>7}  {event}");
        }
    }
    // The same exit at the same place, after another amount of work: the guest did the same
    // thing, and the count of its work differs. That is a counter that is not exact, or one
    // that counts more than the guest.
    if let (Some(mine), Some(theirs)) =
        (first.trace.events().get(at), second.trace.events().get(at))
        && mine.rip == theirs.rip
        && mine.kind == theirs.kind
    {
        let _ = writeln!(
            out,
            "  The same exit in both runs, after different amounts of work: w={} and w={}, {} \
             apart.",
            mine.work,
            theirs.work,
            mine.work.abs_diff(theirs.work)
        );
    }
    let _ = writeln!(out, "  Events by kind, run 1 and run {index}:");
    let (mine, theirs) = (kinds(&first.trace), kinds(&second.trace));
    let names: Vec<&str> = mine.keys().chain(theirs.keys()).copied().collect::<Vec<_>>();
    let mut seen: Vec<&str> = Vec::new();
    for name in names {
        if seen.contains(&name) {
            continue;
        }
        seen.push(name);
        let (a, b) = (mine.get(name).copied().unwrap_or(0), theirs.get(name).copied().unwrap_or(0));
        let _ =
            writeln!(out, "    {name:<17} {a:>9} {b:>9}{}", if a == b { "" } else { "   differ" });
    }
    Some(at)
}

/// How many events of each kind a trace holds.
fn kinds(trace: &Trace) -> BTreeMap<&'static str, u64> {
    let mut counts = BTreeMap::new();
    for event in trace.events() {
        *counts.entry(event.kind.name()).or_default() += 1;
    }
    counts
}

/// The state-hash section.
fn states(out: &mut String, first: &RunRecord, second: &RunRecord, parted: Option<usize>) {
    let _ = writeln!(out, "\nThe state hashes");
    let compared = compare_checkpoints(first, second);
    if compared.is_empty() {
        let _ = writeln!(out, "  The runs have no checkpoint in common: they were too short.");
        return;
    }
    // Only checkpoints taken while the traces still agreed compare like with like. After
    // that, "after N exits" is a different moment in each run.
    let early: Vec<&CheckpointComparison> = compared
        .iter()
        .filter(|checkpoint| parted.is_none_or(|at| checkpoint.events <= at))
        .collect();
    let _ = writeln!(
        out,
        "  {} checkpoints in common, {} of them taken while the traces still agreed.",
        compared.len(),
        early.len()
    );
    let differing: Vec<&&CheckpointComparison> =
        early.iter().filter(|checkpoint| !checkpoint.differing.is_empty()).collect();
    let Some(earliest) = differing.first() else {
        if !early.is_empty() {
            let _ = writeln!(out, "  Every piece of state is the same at all of those.");
        }
        return;
    };
    let _ = writeln!(
        out,
        "  The state differs at {} of those, first at checkpoint {} (after {} exits).",
        differing.len(),
        earliest.checkpoint,
        earliest.exits
    );
    let mut ever: Vec<&str> = Vec::new();
    for checkpoint in &differing {
        for part in &checkpoint.differing {
            if !ever.contains(part) {
                ever.push(part);
            }
        }
    }
    let never: Vec<&str> = first
        .checkpoints
        .first()
        .map(|checkpoint| checkpoint.parts.iter().map(|part| part.name).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .filter(|name| !ever.contains(name))
        .collect();
    let _ = writeln!(out, "  Pieces that differ at one or more of them: {}.", ever.join(", "));
    if !never.is_empty() {
        let _ = writeln!(out, "  Pieces that are the same at all of them: {}.", never.join(", "));
    }
}

/// A console line without the time stamp a Linux kernel puts in front: `[    1.234567] `.
/// The stamp is the time, which is the one thing two boots may not agree on yet.
fn without_stamp(line: &str) -> &str {
    let Some((stamp, text)) = line.strip_prefix('[').and_then(|rest| rest.split_once(']')) else {
        return line;
    };
    let digits = stamp.trim_start();
    let is_stamp = stamp.len() <= 16
        && digits.contains('.')
        && digits.chars().all(|c| c.is_ascii_digit() || c == '.');
    if is_stamp { text.strip_prefix(' ').unwrap_or(text) } else { line }
}

/// The console section.
fn console(out: &mut String, first: &RunRecord, second: &RunRecord, index: u64) {
    let _ = writeln!(out, "\nThe serial output");
    if first.console == second.console {
        let _ = writeln!(out, "  The same {} bytes in both runs.", first.console.len());
        return;
    }
    let (a, b) =
        (String::from_utf8_lossy(&first.console), String::from_utf8_lossy(&second.console));
    let stamped = a.lines().chain(b.lines()).any(|line| without_stamp(line) != line);
    let (a, b): (Vec<&str>, Vec<&str>) =
        (a.lines().map(without_stamp).collect(), b.lines().map(without_stamp).collect());
    let _ = writeln!(
        out,
        "  {} and {} bytes, {} and {} lines.",
        first.console.len(),
        second.console.len(),
        a.len(),
        b.len()
    );
    if stamped {
        let _ = writeln!(
            out,
            "  The kernel's time stamps, such as [    0.123456], are left out of the comparison \
             below."
        );
    }
    let Some(changes) = line_diff(&a, &b) else {
        let _ = writeln!(out, "  The two outputs are too long and too different to list.");
        return;
    };
    if changes.is_empty() {
        let _ = writeln!(out, "  Apart from those stamps, every line is the same.");
        return;
    }

    // A line that both runs have, in different places, shows up once on each side. Pair those
    // up: a line that moved says "the order of two events changed", which is another thing
    // than a line only one run printed.
    let mut only_first: Vec<&str> = Vec::new();
    let mut only_second: Vec<&str> = Vec::new();
    for change in &changes {
        match change {
            LineChange::OnlyFirst(line) => only_first.push(line),
            LineChange::OnlySecond(line) => only_second.push(line),
        }
    }
    let mut moved: Vec<&str> = Vec::new();
    only_first.retain(|line| match only_second.iter().position(|other| other == line) {
        Some(position) => {
            only_second.remove(position);
            moved.push(line);
            false
        }
        None => true,
    });

    if !moved.is_empty() {
        let _ = writeln!(out, "  {} lines are in both runs, at different places:", moved.len());
        for line in moved.iter().take(MAX_CONSOLE_LINES) {
            let _ = writeln!(out, "    moved: {line}");
        }
    }
    let alone = only_first.len() + only_second.len();
    if alone == 0 {
        let _ = writeln!(out, "  No line is in one run only.");
        return;
    }
    let _ = writeln!(out, "  {alone} lines are in one run only:");
    let lines = only_first
        .iter()
        .map(|line| ("run 1".to_owned(), line))
        .chain(only_second.iter().map(|line| (format!("run {index}"), line)));
    for (run, line) in lines.take(MAX_CONSOLE_LINES) {
        let _ = writeln!(out, "    {run} only: {line}");
    }
    if alone > MAX_CONSOLE_LINES {
        let _ = writeln!(out, "    ... and {} more.", alone - MAX_CONSOLE_LINES);
    }
}

/// The end-of-run section.
fn end(out: &mut String, first: &RunRecord, second: &RunRecord) {
    let _ = writeln!(out, "\nAt the end");
    if first.stop == second.stop {
        let _ = writeln!(out, "  Both runs ended the same way: {}.", first.stop);
    } else {
        let _ = writeln!(out, "  Run 1 ended: {}. The other ended: {}.", first.stop, second.stop);
    }
    let _ = writeln!(out, "  Exits: {} and {}.", first.exits, second.exits);

    let parts = first.end.differing_parts(&second.end);
    let memory_differs = first.memory != second.memory;
    if parts.is_empty() && !memory_differs {
        let _ = writeln!(out, "  Every piece of state is the same.");
        return;
    }
    let _ = writeln!(out, "  Pieces of state that differ, and what differs in them:");
    for name in parts.iter().filter(|name| **name != MEMORY) {
        let fields = match (piece(first, name), piece(second, name)) {
            (Some(a), Some(b)) => a.differing_fields(b),
            _ => Vec::new(),
        };
        if fields.is_empty() {
            let _ = writeln!(out, "    {name}");
            continue;
        }
        let shown = fields.len().min(MAX_FIELDS);
        let more = match fields.len() - shown {
            0 => String::new(),
            more => format!(", and {more} more"),
        };
        let _ = writeln!(out, "    {name}: {}{more}", fields[..shown].join(", "));
    }
    if memory_differs {
        let pages = first
            .memory
            .chunks(4096)
            .zip(second.memory.chunks(4096))
            .filter(|(a, b)| a != b)
            .count();
        let total = first.memory.len().max(second.memory.len()).div_ceil(4096);
        let _ = writeln!(out, "    {MEMORY}: {pages} of {total} pages of 4 KiB");
    }
}

/// The name of the piece of state that stands for all of guest memory. It is counted in
/// pages, from the memory itself.
const MEMORY: &str = "memory";

/// The most field names shown for one piece of state.
const MAX_FIELDS: usize = 12;

/// The piece of a run's end state called `name`.
fn piece<'a>(record: &'a RunRecord, name: &str) -> Option<&'a StatePart> {
    record.end_state.iter().find(|part| part.name == name)
}

#[cfg(test)]
mod tests {
    use detvm_core::twin::{Checkpoint, PartHash};
    use detvm_core::{ExitKind, Regs, StateBytes, Stop, TraceEvent};

    use super::*;

    fn out(byte: u8) -> TraceEvent {
        TraceEvent {
            work: 0,
            rip: 0x100b,
            kind: ExitKind::PortOut { port: 0x3f8, size: 1, data: vec![byte] },
        }
    }

    fn checkpoint(exits: u64, events: usize, parts: &[(&'static str, &[u8])]) -> Checkpoint {
        Checkpoint {
            exits,
            events,
            work: 0,
            parts: parts.iter().map(|(name, bytes)| PartHash::of(name, bytes)).collect(),
        }
    }

    /// A run that printed `text`, one byte per exit, then halted, with a checkpoint after
    /// every two exits whose "clock" piece holds `clock`.
    fn run(text: &[u8], clock: &[u8]) -> RunRecord {
        let mut trace = Trace::new();
        let mut checkpoints = Vec::new();
        for (position, byte) in text.iter().enumerate() {
            trace.push(out(*byte));
            if position % 2 == 1 {
                let exits = position as u64 + 1;
                let printed = &text[..=position];
                checkpoints.push(checkpoint(
                    exits,
                    position + 1,
                    &[("cpu", printed), ("clock", clock)],
                ));
            }
        }
        trace.push(TraceEvent { work: 0, rip: 0x100f, kind: ExitKind::Hlt });
        RunRecord {
            stop: Stop::Halted,
            exits: text.len() as u64 + 1,
            work: 0,
            end: checkpoint(text.len() as u64 + 1, trace.len(), &[("cpu", text), ("clock", clock)]),
            end_state: vec![
                StateBytes::new()
                    .name("how much it printed")
                    .u64(text.len() as u64)
                    .name("what it printed")
                    .raw(text)
                    .part("cpu"),
                StatePart::new("clock", clock.to_vec()),
            ],
            trace,
            checkpoints,
            regs: Regs::default(),
            console: text.to_vec(),
            journals: Vec::new(),
            memory: vec![0; 8192],
        }
    }

    #[test]
    fn a_kernel_time_stamp_is_taken_off_and_other_brackets_are_not() {
        assert_eq!(without_stamp("[    0.123456] Linux version"), "Linux version");
        assert_eq!(without_stamp("[12345.678901] late"), "late");
        assert_eq!(without_stamp("[    0.000000]"), "");
        assert_eq!(without_stamp("[mem 0x0-0xfff] usable"), "[mem 0x0-0xfff] usable");
        assert_eq!(without_stamp("[ 5] not a stamp"), "[ 5] not a stamp");
        assert_eq!(without_stamp("plain"), "plain");
    }

    #[test]
    fn the_report_shows_the_events_around_the_first_difference() {
        let (a, b) = (run(b"abcdXf", b"t"), run(b"abcdYf", b"t"));
        let text = differences(&a, &b, 2, 2);
        assert!(text.contains("The runs agree for their first 4 events, of 7 and 7."), "{text}");
        // Two shared events before, then each run's own from the difference on.
        assert!(
            text.contains("    both         2  w=0 rip=0x100b out port=0x3f8 size=1 data=63"),
            "{text}"
        );
        assert!(
            text.contains("    both         3  w=0 rip=0x100b out port=0x3f8 size=1 data=64"),
            "{text}"
        );
        assert!(
            text.contains("    run 1 >      4  w=0 rip=0x100b out port=0x3f8 size=1 data=58"),
            "{text}"
        );
        assert!(
            text.contains("    run 2 >      4  w=0 rip=0x100b out port=0x3f8 size=1 data=59"),
            "{text}"
        );
        assert!(!text.contains("data=62\n"), "an event outside the context was shown: {text}");
        // Both runs made the same number of each kind of event.
        assert!(text.contains("    out                       6         6\n"), "{text}");
    }

    #[test]
    fn only_checkpoints_from_before_the_traces_part_are_judged() {
        // The traces part at event 4. Checkpoints after 2 and 4 exits count, the one after
        // 6 does not, although its "cpu" piece differs.
        let (a, b) = (run(b"abcdXf", b"t"), run(b"abcdYf", b"t"));
        let text = differences(&a, &b, 2, 1);
        assert!(
            text.contains(
                "3 checkpoints in common, 2 of them taken while the traces still agreed."
            ),
            "{text}"
        );
        assert!(text.contains("Every piece of state is the same at all of those."), "{text}");
    }

    #[test]
    fn a_piece_of_state_that_differs_early_is_named() {
        let (a, b) = (run(b"abcdXf", b"noon"), run(b"abcdYf", b"dusk"));
        let text = differences(&a, &b, 2, 1);
        assert!(
            text.contains(
                "The state differs at 2 of those, first at checkpoint 0 (after 2 exits)."
            ),
            "{text}"
        );
        assert!(text.contains("Pieces that differ at one or more of them: clock."), "{text}");
        assert!(text.contains("Pieces that are the same at all of them: cpu."), "{text}");
        assert!(text.contains("    cpu: what it printed\n    clock\n"), "{text}");
    }

    #[test]
    fn console_lines_are_compared_without_their_stamps() {
        let mut a = run(b"ab", b"t");
        let mut b = run(b"ab", b"t");
        a.console = b"[    0.100000] one\r\n[    0.200000] ticks: 7\r\ndone\r\n".to_vec();
        b.console = b"[    0.100001] one\r\n[    0.300000] ticks: 9\r\ndone\r\n".to_vec();
        let text = differences(&a, &b, 3, 1);
        assert!(text.contains("  2 lines are in one run only:\n"), "{text}");
        assert!(text.contains("    run 1 only: ticks: 7\n"), "{text}");
        assert!(text.contains("    run 3 only: ticks: 9\n"), "{text}");
        assert!(!text.contains("only: one"), "{text}");
        assert!(!text.contains("moved:"), "{text}");

        // Stamps alone are not a difference worth a line.
        b.console = b"[    0.100001] one\r\n[    0.300000] ticks: 7\r\ndone\r\n".to_vec();
        let text = differences(&a, &b, 3, 1);
        assert!(text.contains("Apart from those stamps, every line is the same."), "{text}");
    }

    #[test]
    fn a_line_in_another_place_is_reported_as_moved() {
        let mut a = run(b"ab", b"t");
        let mut b = run(b"ab", b"t");
        a.console = b"[    0.1] first\r\n[    0.2] second\r\n[    0.3] third\r\n".to_vec();
        b.console = b"[    0.1] second\r\n[    0.2] third\r\n[    0.3] first\r\n".to_vec();
        let text = differences(&a, &b, 2, 1);
        assert!(text.contains("  1 lines are in both runs, at different places:\n"), "{text}");
        assert!(text.contains("    moved: first\n"), "{text}");
        assert!(text.contains("  No line is in one run only."), "{text}");
    }

    #[test]
    fn memory_is_counted_in_pages() {
        let (a, mut b) = (run(b"ab", b"t"), run(b"ab", b"t"));
        b.memory[5000] = 1;
        let text = differences(&a, &b, 2, 1);
        assert!(text.contains("    memory: 1 of 2 pages of 4 KiB\n"), "{text}");
        assert!(text.contains("The same 3 events in both runs."), "{text}");
    }

    #[test]
    fn the_end_names_the_fields_that_differ() {
        // Same length, another last letter: the text differs, and its length does not.
        let text = differences(&run(b"abcd", b"t"), &run(b"abcx", b"u"), 2, 1);
        assert!(
            text.contains("  Pieces of state that differ, and what differs in them:\n"),
            "{text}"
        );
        assert!(text.contains("    cpu: what it printed\n"), "{text}");
        // A piece with no named fields is listed by its name alone.
        assert!(text.contains("    clock\n"), "{text}");

        let same = differences(&run(b"abcd", b"t"), &run(b"abcd", b"t"), 2, 1);
        assert!(same.contains("  Every piece of state is the same."), "{same}");
    }
}
