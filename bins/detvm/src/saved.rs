//! A run written to files, and what is needed to run it again and compare.
//!
//! `--out DIR` writes five files for every run: `run-N.record`, `run-N.trace`,
//! `run-N.console`, `run-N.checkpoints` and `run-N.journals`. The first is the run's record:
//! which machine made it, what was run and how, and how it ended. `detvm replay DIR` reads it
//! back, runs the same guest the same way, and compares.
//!
//! **A record names the host's CPU model and its microcode, and a replay on another is
//! refused.** A guest's work is counted by a hardware counter. Whether that count is exact
//! was measured on one model with one microcode, and on no other (experiment E1). Two CPUs
//! that differ in either may also answer the guest differently in places the fixed CPU
//! cannot cover. So a record is evidence about one kind of machine, and a replay elsewhere
//! that came out different would say nothing about the monitor.

use detvm_core::RunRecord;
use detvm_core::twin::PartHash;

/// The first line of every record: what the file is, and which version of its layout.
pub const FORMAT: &str = "detvm run record 1";

/// The CPU a run was made on, as far as a record names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Host {
    /// Maker, family, model, stepping and name, in one line.
    pub cpu: String,
    /// The microcode revision, in hex, or `unknown`.
    pub microcode: String,
    /// The kind of core: `fast`, `small` or `only`.
    pub core: String,
}

/// Why a run recorded on `recorded` must not be replayed on `here`, or `None` when it may.
#[must_use]
pub fn refusal(recorded: &Host, here: &Host) -> Option<String> {
    let differs = if recorded.cpu != here.cpu {
        "another CPU model"
    } else if recorded.microcode != here.microcode {
        "the same CPU model with another microcode"
    } else if recorded.core != here.core {
        "another kind of core of the same CPU"
    } else {
        return None;
    };
    Some(format!(
        "this record cannot be replayed here: it was made on {differs}.\n  \
         recorded on: {}, microcode {}, a core of the {} kind\n  \
         this one is: {}, microcode {}, a core of the {} kind\n  \
         Whether a count of guest work is exact is known for the CPU it was measured on, and \
         for no other. A replay here that differed would say nothing about the run.",
        recorded.cpu, recorded.microcode, recorded.core, here.cpu, here.microcode, here.core
    ))
}

/// A record's lines: names and values, in the order they were written.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Header {
    lines: Vec<(String, String)>,
}

impl Header {
    /// A record with only its first line.
    #[must_use]
    pub fn new() -> Self {
        let mut header = Self::default();
        header.set("format", FORMAT);
        header
    }

    /// Adds a line, or replaces the one with the same name.
    pub fn set(&mut self, name: &str, value: impl Into<String>) {
        // A value is one line. Nothing detvm records has a line break in it, and a kernel
        // command line that somehow did would otherwise forge the lines after it.
        let value = value.into().replace(['\n', '\r'], " ");
        match self.lines.iter_mut().find(|(known, _)| known == name) {
            Some(line) => line.1 = value,
            None => self.lines.push((name.to_owned(), value)),
        }
    }

    /// The value of the line called `name`.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&str> {
        self.lines.iter().find(|(known, _)| known == name).map(|(_, value)| value.as_str())
    }

    /// The value of the line called `name`, or an error that says which line is missing.
    pub fn need(&self, name: &str) -> Result<&str, String> {
        self.get(name).ok_or_else(|| format!("the record has no `{name}` line"))
    }

    /// A line that holds a number.
    pub fn number(&self, name: &str) -> Result<u64, String> {
        let value = self.need(name)?;
        value.parse().map_err(|_| format!("the record's `{name}` is not a number: `{value}`"))
    }

    /// A line that holds `yes` or `no`.
    pub fn flag(&self, name: &str) -> Result<bool, String> {
        match self.need(name)? {
            "yes" => Ok(true),
            "no" => Ok(false),
            other => Err(format!("the record's `{name}` is neither yes nor no: `{other}`")),
        }
    }

    /// The CPU the record was made on.
    pub fn host(&self) -> Result<Host, String> {
        Ok(Host {
            cpu: self.need("host cpu")?.to_owned(),
            microcode: self.need("host microcode")?.to_owned(),
            core: self.need("host core")?.to_owned(),
        })
    }

    /// The record as text: one `name: value` line each.
    #[must_use]
    pub fn to_text(&self) -> String {
        self.lines.iter().map(|(name, value)| format!("{name}: {value}\n")).collect()
    }

    /// Reads a record back.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut lines = Vec::new();
        for line in text.lines().filter(|line| !line.is_empty()) {
            let (name, value) = line
                .split_once(": ")
                .or_else(|| line.strip_suffix(':').map(|name| (name, "")))
                .ok_or_else(|| format!("not a line of a record: `{line}`"))?;
            lines.push((name.to_owned(), value.to_owned()));
        }
        let header = Self { lines };
        match header.get("format") {
            Some(FORMAT) => Ok(header),
            Some(other) => Err(format!("this is `{other}`, and this detvm reads `{FORMAT}`")),
            None => Err("this is not a detvm run record".to_owned()),
        }
    }
}

/// The BLAKE3 hash of `bytes`, in hex.
#[must_use]
pub fn hash_hex(bytes: &[u8]) -> String {
    hex(&PartHash::of("", bytes).hash)
}

/// Bytes in hex.
#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// What a run leaves in files besides its record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evidence {
    /// Every exit and injected interrupt, one per line, with W in front.
    pub trace: String,
    /// What the guest sent to the serial port.
    pub console: Vec<u8>,
    /// The state hashes, one line per checkpoint and one for the end.
    pub checkpoints: String,
    /// The lists the board kept, one after the other, each under a line with its name:
    /// what the guest told the monitor, every packet through the switch.
    pub journals: String,
}

impl Evidence {
    /// The evidence of a finished run.
    #[must_use]
    pub fn of(record: &RunRecord) -> Self {
        let mut checkpoints = String::new();
        for (number, checkpoint) in record.checkpoints.iter().enumerate() {
            checkpoints.push_str(&format!("{number:>6} {checkpoint}\n"));
        }
        checkpoints.push_str(&format!("   end {}\n", record.end));
        let mut journals = String::new();
        for journal in &record.journals {
            journals.push_str(&format!("== {}\n", journal.name));
            for line in &journal.lines {
                journals.push_str(line);
                journals.push('\n');
            }
        }
        Self {
            trace: record.trace.to_string(),
            console: record.console.clone(),
            checkpoints,
            journals,
        }
    }

    /// Where `now` first differs from this, the recorded run, in words. `None` when the
    /// four are the same, which leaves only what the fingerprint covers beyond them:
    /// memory.
    #[must_use]
    pub fn first_difference(&self, now: &Self) -> Option<String> {
        let lines = |name: &str, recorded: &str, now: &str| {
            let (mut a, mut b) = (recorded.lines(), now.lines());
            let mut number = 0;
            loop {
                match (a.next(), b.next()) {
                    (None, None) => return None,
                    (x, y) if x == y => number += 1,
                    (x, y) => {
                        const ENDED: &str = "(nothing: it had ended)";
                        return Some(format!(
                            "{name}, line {number}:\n  recorded: {}\n  now:      {}",
                            x.unwrap_or(ENDED).trim_start(),
                            y.unwrap_or(ENDED).trim_start()
                        ));
                    }
                }
            }
        };
        if let Some(difference) = lines("the trace", &self.trace, &now.trace) {
            return Some(difference);
        }
        if let Some(difference) = lines("the state hashes", &self.checkpoints, &now.checkpoints) {
            return Some(difference);
        }
        let shared = self.console.iter().zip(&now.console).take_while(|(a, b)| a == b).count();
        if shared < self.console.len().max(now.console.len()) {
            return Some(format!("the serial output, from byte {shared}"));
        }
        if let Some(difference) = lines("the board's lists", &self.journals, &now.journals) {
            return Some(difference);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn box_cpu() -> Host {
        Host {
            cpu:
                "GenuineIntel family 6 model 183 stepping 1 (13th Gen Intel(R) Core(TM) i7-13700KF)"
                    .to_owned(),
            microcode: "0x133".to_owned(),
            core: "fast".to_owned(),
        }
    }

    #[test]
    fn a_replay_on_the_same_cpu_is_allowed() {
        assert_eq!(refusal(&box_cpu(), &box_cpu()), None);
    }

    #[test]
    fn a_replay_on_another_model_microcode_or_kind_of_core_is_refused() {
        let recorded = box_cpu();

        let other_model = Host { cpu: recorded.cpu.replace("183", "151"), ..recorded.clone() };
        let why = refusal(&recorded, &other_model).expect("another model is refused");
        assert!(why.contains("another CPU model"), "{why}");

        let other_microcode = Host { microcode: "0x134".to_owned(), ..recorded.clone() };
        let why = refusal(&recorded, &other_microcode).expect("another microcode is refused");
        assert!(why.contains("another microcode"), "{why}");
        assert!(why.contains("0x133") && why.contains("0x134"), "{why}");

        let small = Host { core: "small".to_owned(), ..recorded.clone() };
        let why = refusal(&recorded, &small).expect("another kind of core is refused");
        assert!(why.contains("another kind of core"), "{why}");

        // A host that does not say its microcode is not the one that said 0x133.
        let unknown = Host { microcode: "unknown".to_owned(), ..recorded.clone() };
        assert!(refusal(&recorded, &unknown).is_some());
    }

    #[test]
    fn a_record_is_read_back_as_it_was_written() {
        let mut header = Header::new();
        header.set("host cpu", "a CPU: with a colon");
        header.set("cmdline", "console=ttyS0 panic=-1");
        header.set("initrd", "");
        header.set("exits", "26336");
        header.set("rng seed", "yes");
        let text = header.to_text();
        assert!(text.starts_with("format: detvm run record 1\n"), "{text}");

        let back = Header::parse(&text).expect("a record");
        assert_eq!(back, header);
        assert_eq!(back.get("host cpu"), Some("a CPU: with a colon"));
        assert_eq!(back.get("initrd"), Some(""));
        assert_eq!(back.number("exits"), Ok(26336));
        assert_eq!(back.flag("rng seed"), Ok(true));
        assert!(back.need("seed").is_err());
        assert!(back.number("cmdline").is_err());
    }

    #[test]
    fn a_value_cannot_forge_a_line() {
        let mut header = Header::new();
        header.set("cmdline", "quiet\nhost microcode: 0x999");
        let back = Header::parse(&header.to_text()).expect("a record");
        assert_eq!(back.get("host microcode"), None);
        assert_eq!(back.get("cmdline"), Some("quiet host microcode: 0x999"));

        // Setting a line twice keeps one.
        header.set("cmdline", "quiet");
        assert_eq!(header.to_text().matches("cmdline").count(), 1);
    }

    #[test]
    fn a_file_that_is_not_a_record_is_refused() {
        assert!(Header::parse("").is_err());
        assert!(Header::parse("hello\n").is_err());
        assert!(Header::parse("format: detvm run record 2\n").is_err());
    }

    fn evidence(trace: &str, console: &[u8], checkpoints: &str) -> Evidence {
        Evidence {
            trace: trace.to_owned(),
            console: console.to_vec(),
            checkpoints: checkpoints.to_owned(),
            journals: "== packets through the switch\nt=5 packet 0 arrives at port 1\n".to_owned(),
        }
    }

    #[test]
    fn the_first_difference_of_a_replay_is_named_by_file_and_line() {
        let recorded = evidence("     0 w=5 a\n     1 w=9 b\n", b"ab", "   end x\n");
        assert_eq!(recorded.first_difference(&recorded.clone()), None);

        let other_work = evidence("     0 w=5 a\n     1 w=10 b\n", b"ab", "   end x\n");
        let why = recorded.first_difference(&other_work).expect("W differs");
        assert!(why.starts_with("the trace, line 1:"), "{why}");
        assert!(why.contains("recorded: 1 w=9 b") && why.contains("now:      1 w=10 b"), "{why}");

        let shorter = evidence("     0 w=5 a\n", b"ab", "   end x\n");
        let why = recorded.first_difference(&shorter).expect("the trace is shorter");
        assert!(why.contains("(nothing: it had ended)"), "{why}");

        let other_state = evidence("     0 w=5 a\n     1 w=9 b\n", b"ab", "   end y\n");
        let why = recorded.first_difference(&other_state).expect("the state differs");
        assert!(why.starts_with("the state hashes, line 0:"), "{why}");

        let other_console = evidence("     0 w=5 a\n     1 w=9 b\n", b"ac", "   end x\n");
        assert_eq!(
            recorded.first_difference(&other_console).as_deref(),
            Some("the serial output, from byte 1")
        );

        // The board's lists come last: a packet that arrived at another time.
        let mut other_packets = recorded.clone();
        other_packets.journals = other_packets.journals.replace("t=5", "t=6");
        let why = recorded.first_difference(&other_packets).expect("a packet differs");
        assert!(why.starts_with("the board's lists, line 1:"), "{why}");
        assert!(why.contains("t=5 packet 0") && why.contains("t=6 packet 0"), "{why}");
    }

    #[test]
    fn the_boards_lists_are_saved_one_after_the_other_under_their_names() {
        use detvm_core::twin::{Checkpoint, RunRecord};
        use detvm_core::{Journal, Regs, Stop, Trace};
        let record = RunRecord {
            stop: Stop::Halted,
            exits: 0,
            work: 0,
            trace: Trace::new(),
            checkpoints: Vec::new(),
            end: Checkpoint { exits: 0, events: 0, work: 0, parts: Vec::new() },
            end_state: Vec::new(),
            regs: Regs::default(),
            console: Vec::new(),
            journals: vec![
                Journal { name: "first", lines: vec!["a".to_owned(), "b".to_owned()] },
                Journal { name: "second", lines: Vec::new() },
            ],
            memory: Vec::new(),
        };
        assert_eq!(Evidence::of(&record).journals, "== first\na\nb\n== second\n");
    }

    #[test]
    fn hashes_are_hex() {
        // The first test vector of BLAKE3: the hash of nothing.
        assert!(hash_hex(b"").starts_with("af1349b9f5f9a1a6"));
        assert_eq!(hex(&[0x00, 0xab, 0x10]), "00ab10");
    }
}
