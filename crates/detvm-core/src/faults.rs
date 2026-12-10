//! Faults: what the monitor breaks on purpose, and when.
//!
//! A fault is one line: a moment of the guest's time, and what breaks then.
//!
//! ```text
//! at 120ms power cut
//! at 50ms net drop 10% for 200ms
//! at 80ms net partition 0,1 for 300ms
//! at 90ms disk 0 errors 5% for 50ms
//! at 100ms clock jump 10s
//! at 110ms kill 0
//! ```
//!
//! A list of such lines is a **schedule**, and it is part of a run's input, next to its
//! seeds: the same guest with the same seeds and the same schedule is the same run.
//!
//! **A fault happens at a time of the guest's clock**, and never "when the monitor gets
//! to it". The board keeps each one as an event in its queue, like a timer's tick. On a
//! host that stops a guest at an exact count of its work, that is one exact instruction.
//!
//! What a fault does is written where it is done: packets in the switch (`detvm-net`),
//! requests in the disk, the power cut and the orders to the guest's agent on the board
//! (`detvm-devices`), the clock in the run loop. This module is the list, its text, and
//! the way to draw one from a seed ([`Menu`]).

use std::fmt;

use crate::seed::{Seed, Stream};

/// What the seed's row of numbers for drawing a schedule is named. Changing it changes
/// every campaign that draws faults.
const PURPOSE: &str = "detvm 2026: the faults of a run, drawn from a menu";

/// How long the power stays off when a line does not say.
pub const POWER_OFF_NS: u64 = 10_000_000;

/// One fault: when, and what.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fault {
    /// The guest's time at which it begins, in nanoseconds.
    pub at_ns: u64,
    /// What breaks.
    pub what: What,
}

/// What a fault breaks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum What {
    /// The machine loses its power. Its memory is gone, each disk keeps what a real disk
    /// would be sure to keep and some of the rest, and after `off_ns` the machine boots
    /// again.
    PowerCut {
        /// How long the power stays off.
        off_ns: u64,
    },
    /// The switch mistreats frames for a while.
    Net {
        /// How.
        fault: NetFault,
        /// For how long.
        for_ns: u64,
    },
    /// A disk mistreats requests for a while.
    Disk {
        /// Which disk, counted from 0.
        disk: usize,
        /// How.
        fault: DiskFault,
        /// For how long.
        for_ns: u64,
    },
    /// The guest's clock runs at another rate for a while: `ns` nanoseconds for every
    /// `per` nanoseconds it would have run.
    ClockRate {
        /// The rate's top.
        ns: u64,
        /// The rate's bottom.
        per: u64,
        /// For how long, on the clock as it runs then.
        for_ns: u64,
    },
    /// The guest's clock jumps forward.
    ClockJump {
        /// By how much.
        ns: u64,
    },
    /// The agent kills a node's processes, and starts the node again when the plan says
    /// it stays up.
    Kill {
        /// Which node, counted from 0 in the order of the plan's lines.
        node: usize,
    },
    /// The agent stops a node's processes for a while.
    Pause {
        /// Which node.
        node: usize,
        /// For how long.
        for_ns: u64,
    },
    /// The agent limits how much memory a node's processes may use.
    Memory {
        /// Which node.
        node: usize,
        /// The limit, in bytes.
        bytes: u64,
    },
}

/// A way the switch mistreats frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetFault {
    /// So many of a hundred copies are lost.
    Drop {
        /// How many of a hundred.
        percent: u8,
    },
    /// So many of a hundred copies arrive twice.
    Duplicate {
        /// How many of a hundred.
        percent: u8,
    },
    /// So many of a hundred copies are held back, and may be overtaken.
    Reorder {
        /// How many of a hundred.
        percent: u8,
    },
    /// Every copy takes this much longer.
    Delay {
        /// The extra time.
        ns: u64,
    },
    /// The ports of `side`, one bit for each, cannot reach the others, nor the others
    /// them.
    Partition {
        /// The ports on one side: bit `k` is port `k`.
        side: u64,
    },
}

/// A way a disk mistreats requests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskFault {
    /// So many of a hundred reads and writes fail.
    Errors {
        /// How many of a hundred.
        percent: u8,
    },
    /// Every request takes so many times as long.
    Slow {
        /// How many times.
        times: u64,
    },
    /// The disk takes no write: it is full. Reads go on.
    Full,
}

impl What {
    /// For how long the fault lasts, when it is one that ends.
    #[must_use]
    pub fn for_ns(&self) -> Option<u64> {
        match self {
            Self::Net { for_ns, .. }
            | Self::Disk { for_ns, .. }
            | Self::ClockRate { for_ns, .. }
            | Self::Pause { for_ns, .. } => Some(*for_ns),
            Self::PowerCut { .. }
            | Self::ClockJump { .. }
            | Self::Kill { .. }
            | Self::Memory { .. } => None,
        }
    }

    /// Whether the fault is carried out by the agent in the guest, which then has to ask
    /// the monitor for its orders.
    #[must_use]
    pub fn is_an_order(&self) -> bool {
        matches!(self, Self::Kill { .. } | Self::Pause { .. } | Self::Memory { .. })
    }
}

/// A length of time as a line writes it: the largest unit that leaves a whole number.
struct Time(u64);

impl fmt::Display for Time {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ns = self.0;
        for (unit, name) in [(1_000_000_000, "s"), (1_000_000, "ms"), (1_000, "us")] {
            if ns != 0 && ns.is_multiple_of(unit) {
                return write!(f, "{}{name}", ns / unit);
            }
        }
        write!(f, "{ns}ns")
    }
}

/// The ports of one side of a partition, as a line writes them: `0,2`.
struct Ports(u64);

impl fmt::Display for Ports {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut first = true;
        for port in (0..64).filter(|port| self.0 >> port & 1 == 1) {
            write!(f, "{}{port}", if first { "" } else { "," })?;
            first = false;
        }
        Ok(())
    }
}

impl fmt::Display for NetFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Drop { percent } => write!(f, "drop {percent}%"),
            Self::Duplicate { percent } => write!(f, "duplicate {percent}%"),
            Self::Reorder { percent } => write!(f, "reorder {percent}%"),
            Self::Delay { ns } => write!(f, "delay {}", Time(ns)),
            Self::Partition { side } => write!(f, "partition {}", Ports(side)),
        }
    }
}

impl fmt::Display for DiskFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Errors { percent } => write!(f, "errors {percent}%"),
            Self::Slow { times } => write!(f, "slow {times}"),
            Self::Full => f.write_str("full"),
        }
    }
}

impl fmt::Display for What {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PowerCut { off_ns } => write!(f, "power cut for {}", Time(*off_ns)),
            Self::Net { fault, for_ns } => write!(f, "net {fault} for {}", Time(*for_ns)),
            Self::Disk { disk, fault, for_ns } => {
                write!(f, "disk {disk} {fault} for {}", Time(*for_ns))
            }
            Self::ClockRate { ns, per, for_ns } => {
                write!(f, "clock rate {ns}/{per} for {}", Time(*for_ns))
            }
            Self::ClockJump { ns } => write!(f, "clock jump {}", Time(*ns)),
            Self::Kill { node } => write!(f, "kill {node}"),
            Self::Pause { node, for_ns } => write!(f, "pause {node} for {}", Time(*for_ns)),
            Self::Memory { node, bytes } => write!(f, "memory {node} {bytes}"),
        }
    }
}

impl fmt::Display for Fault {
    /// The line that [`Fault::parse`] reads back as the same fault.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "at {} {}", Time(self.at_ns), self.what)
    }
}

/// A length of time: a number and `ns`, `us`, `ms` or `s`. A bare number is nanoseconds.
fn time(text: &str) -> Result<u64, String> {
    let digits = text.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    if digits.is_empty() {
        return Err(format!("`{text}` is no length of time, such as 120ms"));
    }
    let unit = match &text[digits.len()..] {
        "" | "ns" => 1,
        "us" => 1_000,
        "ms" => 1_000_000,
        "s" => 1_000_000_000,
        other => return Err(format!("`{other}` is no unit of time: ns, us, ms or s")),
    };
    digits
        .parse::<u64>()
        .ok()
        .and_then(|number| number.checked_mul(unit))
        .ok_or_else(|| format!("`{text}` is no length of time, such as 120ms"))
}

/// A share: a number from 0 to 100 and `%`.
fn percent(text: &str) -> Result<u8, String> {
    text.strip_suffix('%')
        .and_then(|number| number.parse::<u8>().ok())
        .filter(|percent| *percent <= 100)
        .ok_or_else(|| format!("`{text}` is no share, such as 10%"))
}

fn number<T: std::str::FromStr>(text: &str, what: &str) -> Result<T, String> {
    text.parse().map_err(|_| format!("`{text}` is no {what}"))
}

/// An amount of memory: a number of bytes, or one with `K`, `M` or `G` after it.
fn bytes(text: &str) -> Result<u64, String> {
    let digits = text.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    if digits.is_empty() {
        return Err(format!("`{text}` is no amount of memory, such as 8M"));
    }
    let unit: u64 = match &text[digits.len()..] {
        "" => 1,
        "K" => 1 << 10,
        "M" => 1 << 20,
        "G" => 1 << 30,
        other => return Err(format!("`{other}` is no unit of memory: K, M or G")),
    };
    digits
        .parse::<u64>()
        .ok()
        .and_then(|number| number.checked_mul(unit))
        .ok_or_else(|| format!("`{text}` is no amount of memory, such as 8M"))
}

/// The ports of one side of a partition: `0,2`.
fn ports(text: &str) -> Result<u64, String> {
    let mut side = 0u64;
    for port in text.split(',') {
        let port: u32 = number(port, "port of the switch")?;
        if port >= 64 {
            return Err(format!("port {port}: a switch has fewer than 64 ports"));
        }
        side |= 1 << port;
    }
    Ok(side)
}

impl Fault {
    /// Reads one line: `at TIME WHAT [for TIME]`. See the top of this module for what
    /// `WHAT` can be.
    ///
    /// # Errors
    ///
    /// Fails with what is wrong with the line.
    pub fn parse(line: &str) -> Result<Self, String> {
        let wrong = |why: String| format!("`{}` is no fault: {why}", line.trim());
        let mut words: Vec<&str> = line.split_whitespace().collect();
        if words.first() != Some(&"at") || words.len() < 3 {
            return Err(wrong(
                "a fault is `at TIME WHAT`, such as `at 120ms power cut`".to_owned(),
            ));
        }
        let at_ns = time(words[1]).map_err(wrong)?;
        // `for TIME` is the line's last two words when it has them.
        let mut for_ns = None;
        if words.len() >= 5 && words[words.len() - 2] == "for" {
            for_ns = Some(time(words[words.len() - 1]).map_err(wrong)?);
            words.truncate(words.len() - 2);
        }
        let lasting = |what: &str| {
            for_ns.ok_or_else(|| wrong(format!("{what} lasts for a time: add `for TIME`")))
        };
        let once = |what: What| match for_ns {
            Some(_) => Err(wrong("this fault happens at once, and takes no `for TIME`".to_owned())),
            None => Ok(what),
        };
        let what = match &words[2..] {
            ["power", "cut"] => What::PowerCut { off_ns: for_ns.unwrap_or(POWER_OFF_NS) },
            ["net", kind, amount] => {
                let fault = match *kind {
                    "drop" => NetFault::Drop { percent: percent(amount).map_err(wrong)? },
                    "duplicate" => NetFault::Duplicate { percent: percent(amount).map_err(wrong)? },
                    "reorder" => NetFault::Reorder { percent: percent(amount).map_err(wrong)? },
                    "delay" => NetFault::Delay { ns: time(amount).map_err(wrong)? },
                    "partition" => NetFault::Partition { side: ports(amount).map_err(wrong)? },
                    other => {
                        return Err(wrong(format!(
                            "`{other}` is nothing the switch does: drop, duplicate, reorder, \
                             delay or partition"
                        )));
                    }
                };
                What::Net { fault, for_ns: lasting("a fault of the switch")? }
            }
            ["disk", disk, rest @ ..] => {
                let disk = number(disk, "number of a disk").map_err(wrong)?;
                let fault = match rest {
                    ["errors", share] => {
                        DiskFault::Errors { percent: percent(share).map_err(wrong)? }
                    }
                    ["slow", times] => DiskFault::Slow {
                        times: number::<u64>(times, "number of times").map_err(wrong)?.max(1),
                    },
                    ["full"] => DiskFault::Full,
                    _ => {
                        return Err(wrong(
                            "a disk's fault is `errors N%`, `slow N` or `full`".to_owned(),
                        ));
                    }
                };
                What::Disk { disk, fault, for_ns: lasting("a fault of a disk")? }
            }
            ["clock", "rate", rate] => {
                let parts = rate.split_once('/').ok_or_else(|| {
                    wrong(format!("`{rate}` is no rate, such as 2/1 for twice as fast"))
                })?;
                let ns: u64 = number(parts.0, "rate").map_err(wrong)?;
                let per: u64 = number(parts.1, "rate").map_err(wrong)?;
                if ns == 0 || per == 0 {
                    return Err(wrong("a clock's rate has no zero in it".to_owned()));
                }
                What::ClockRate { ns, per, for_ns: lasting("another rate of the clock")? }
            }
            ["clock", "jump", by] => once(What::ClockJump { ns: time(by).map_err(wrong)? })?,
            ["kill", node] => {
                once(What::Kill { node: number(node, "number of a node").map_err(wrong)? })?
            }
            ["pause", node] => What::Pause {
                node: number(node, "number of a node").map_err(wrong)?,
                for_ns: lasting("a pause")?,
            },
            ["memory", node, limit] => once(What::Memory {
                node: number(node, "number of a node").map_err(wrong)?,
                bytes: bytes(limit).map_err(wrong)?,
            })?,
            _ => {
                return Err(wrong(
                    "what breaks is one of `power cut`, `net ...`, `disk K ...`, `clock rate \
                     N/D`, `clock jump TIME`, `kill K`, `pause K` or `memory K SIZE`"
                        .to_owned(),
                ));
            }
        };
        Ok(Self { at_ns, what })
    }
}

/// Reads a schedule: one fault a line. Empty lines and what follows a `#` are skipped.
///
/// # Errors
///
/// Fails with the number of the line that is wrong and what is wrong with it.
pub fn parse(text: &str) -> Result<Vec<Fault>, String> {
    let mut faults = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        faults.push(Fault::parse(line).map_err(|why| format!("line {}: {why}", index + 1))?);
    }
    Ok(faults)
}

/// A kind of fault, for a [`Menu`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// [`What::PowerCut`].
    PowerCut,
    /// [`NetFault::Drop`].
    NetDrop,
    /// [`NetFault::Duplicate`].
    NetDuplicate,
    /// [`NetFault::Reorder`].
    NetReorder,
    /// [`NetFault::Delay`].
    NetDelay,
    /// [`NetFault::Partition`].
    NetPartition,
    /// [`DiskFault::Errors`].
    DiskErrors,
    /// [`DiskFault::Slow`].
    DiskSlow,
    /// [`DiskFault::Full`].
    DiskFull,
    /// [`What::ClockRate`].
    ClockRate,
    /// [`What::ClockJump`].
    ClockJump,
    /// [`What::Kill`].
    Kill,
    /// [`What::Pause`].
    Pause,
    /// [`What::Memory`].
    Memory,
}

impl Kind {
    /// Every kind, in the order of their names in a message.
    pub const ALL: [Self; 14] = [
        Self::PowerCut,
        Self::NetDrop,
        Self::NetDuplicate,
        Self::NetReorder,
        Self::NetDelay,
        Self::NetPartition,
        Self::DiskErrors,
        Self::DiskSlow,
        Self::DiskFull,
        Self::ClockRate,
        Self::ClockJump,
        Self::Kill,
        Self::Pause,
        Self::Memory,
    ];

    /// The kind's name, as a menu's text has it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::PowerCut => "power-cut",
            Self::NetDrop => "net-drop",
            Self::NetDuplicate => "net-duplicate",
            Self::NetReorder => "net-reorder",
            Self::NetDelay => "net-delay",
            Self::NetPartition => "net-partition",
            Self::DiskErrors => "disk-errors",
            Self::DiskSlow => "disk-slow",
            Self::DiskFull => "disk-full",
            Self::ClockRate => "clock-rate",
            Self::ClockJump => "clock-jump",
            Self::Kill => "kill",
            Self::Pause => "pause",
            Self::Memory => "memory",
        }
    }

    /// The kind called `name`.
    #[must_use]
    pub fn by_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }

    /// Whether a fault of this kind is carried out by the agent in the guest.
    #[must_use]
    pub fn is_an_order(self) -> bool {
        matches!(self, Self::Kill | Self::Pause | Self::Memory)
    }
}

/// What a schedule may be drawn from: which kinds of fault, how many, and within how long.
///
/// A campaign has one menu, and draws a schedule from it for each of its runs, with a seed
/// of the run's own ([`crate::Seeds::faults`]). The same menu and seed give the same
/// schedule, so a run's fourth seed says what was broken in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Menu {
    /// The kinds a fault may be of. Each fault is one of them, every one as likely as any
    /// other.
    pub kinds: Vec<Kind>,
    /// The most faults a schedule has. It has at least one.
    pub most: u64,
    /// Every fault begins less than this long after the schedule's start.
    pub window_ns: u64,
    /// How many ports the machine's switch has: a partition needs two.
    pub ports: usize,
    /// How many disks the machine has.
    pub disks: usize,
    /// How many of the plan's nodes a fault may hit: the first so many.
    pub nodes: usize,
}

impl Menu {
    /// The menu's kinds as text: their names with commas between.
    #[must_use]
    pub fn kinds_text(&self) -> String {
        self.kinds.iter().map(|kind| kind.name()).collect::<Vec<_>>().join(",")
    }

    /// Reads the kinds of a menu: names with commas between, or `all`.
    ///
    /// # Errors
    ///
    /// Fails with the name that is no kind.
    pub fn kinds(text: &str) -> Result<Vec<Kind>, String> {
        if text == "all" {
            return Ok(Kind::ALL.to_vec());
        }
        text.split(',')
            .map(|name| {
                Kind::by_name(name).ok_or_else(|| {
                    let all: Vec<&str> = Kind::ALL.iter().map(|kind| kind.name()).collect();
                    format!("`{name}` is no kind of fault: {}, or all", all.join(", "))
                })
            })
            .collect()
    }

    /// Whether a schedule from this menu can hold a fault that the agent carries out.
    #[must_use]
    pub fn has_orders(&self) -> bool {
        self.kinds.iter().any(|kind| kind.is_an_order())
    }

    /// Whether a schedule from this menu can hold a power cut.
    #[must_use]
    pub fn has_power_cuts(&self) -> bool {
        self.kinds.contains(&Kind::PowerCut)
    }

    /// The schedule of `seed` for a run that begins at `from_ns` of the guest's time: at
    /// least one fault and at most [`Menu::most`], earliest first. Empty for a menu with
    /// no kinds.
    #[must_use]
    pub fn draw(&self, seed: Seed, from_ns: u64) -> Vec<Fault> {
        if self.kinds.is_empty() || self.most == 0 {
            return Vec::new();
        }
        let mut stream = Stream::new(seed, PURPOSE);
        let window = self.window_ns.max(16);
        let count = 1 + stream.below(self.most);
        let mut faults: Vec<Fault> = (0..count)
            .map(|_| {
                let kind = self.kinds[stream.below(self.kinds.len() as u64) as usize];
                let at_ns = from_ns.saturating_add(stream.below(window));
                // A fault that lasts does so for a sixteenth of the window at least, and
                // for less than nine sixteenths.
                let for_ns = window / 16 + stream.below(window / 2);
                let share = |stream: &mut Stream, most: u64| (5 + stream.below(most - 4)) as u8;
                let node = stream.below(self.nodes.max(1) as u64) as usize;
                let disk = stream.below(self.disks.max(1) as u64) as usize;
                let what = match kind {
                    Kind::PowerCut => What::PowerCut { off_ns: POWER_OFF_NS },
                    Kind::NetDrop => {
                        let fault = NetFault::Drop { percent: share(&mut stream, 50) };
                        What::Net { fault, for_ns }
                    }
                    Kind::NetDuplicate => {
                        let fault = NetFault::Duplicate { percent: share(&mut stream, 50) };
                        What::Net { fault, for_ns }
                    }
                    Kind::NetReorder => {
                        let fault = NetFault::Reorder { percent: share(&mut stream, 50) };
                        What::Net { fault, for_ns }
                    }
                    Kind::NetDelay => {
                        let fault = NetFault::Delay { ns: 100_000 * (1 + stream.below(100)) };
                        What::Net { fault, for_ns }
                    }
                    Kind::NetPartition => {
                        // Any way to put the ports on two sides with a port on each. With
                        // one port there is no such way, and the port is cut off alone.
                        let ports = self.ports.clamp(1, 63) as u64;
                        let side = if ports < 2 { 1 } else { 1 + stream.below((1 << ports) - 2) };
                        What::Net { fault: NetFault::Partition { side }, for_ns }
                    }
                    Kind::DiskErrors => {
                        let fault = DiskFault::Errors { percent: share(&mut stream, 20) };
                        What::Disk { disk, fault, for_ns }
                    }
                    Kind::DiskSlow => {
                        let fault = DiskFault::Slow { times: 2 + stream.below(49) };
                        What::Disk { disk, fault, for_ns }
                    }
                    Kind::DiskFull => What::Disk { disk, fault: DiskFault::Full, for_ns },
                    Kind::ClockRate => {
                        let rates = [(1, 2), (2, 1), (1, 8), (8, 1)];
                        let (ns, per) = rates[stream.below(rates.len() as u64) as usize];
                        What::ClockRate { ns, per, for_ns }
                    }
                    Kind::ClockJump => {
                        // From a millisecond to a little over an hour, each power of two
                        // as likely as any other.
                        What::ClockJump { ns: 1_000_000 << stream.below(23) }
                    }
                    Kind::Kill => What::Kill { node },
                    Kind::Pause => What::Pause { node, for_ns },
                    Kind::Memory => What::Memory { node, bytes: (4 + stream.below(61)) << 20 },
                };
                Fault { at_ns, what }
            })
            .collect();
        faults.sort_by_key(|fault| fault.at_ns);
        faults
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fault(line: &str) -> Fault {
        Fault::parse(line).unwrap_or_else(|why| panic!("{why}"))
    }

    #[test]
    fn every_kind_of_line_is_read_and_written_back_as_the_same_fault() {
        let lines = [
            ("at 120ms power cut", "at 120ms power cut for 10ms"),
            ("at 1s power cut for 2s", "at 1s power cut for 2s"),
            ("at 50ms net drop 10% for 200ms", "at 50ms net drop 10% for 200ms"),
            ("at 50ms net duplicate 5% for 1ms", "at 50ms net duplicate 5% for 1ms"),
            ("at 50ms net reorder 20% for 1500us", "at 50ms net reorder 20% for 1500us"),
            ("at 0 net delay 5ms for 100ms", "at 0ns net delay 5ms for 100ms"),
            ("at 80ms net partition 0,2 for 300ms", "at 80ms net partition 0,2 for 300ms"),
            ("at 90ms disk 0 errors 5% for 50ms", "at 90ms disk 0 errors 5% for 50ms"),
            ("at 90ms disk 1 slow 20 for 50ms", "at 90ms disk 1 slow 20 for 50ms"),
            ("at 90ms disk 0 full for 100ms", "at 90ms disk 0 full for 100ms"),
            ("at 100ms clock rate 2/1 for 50ms", "at 100ms clock rate 2/1 for 50ms"),
            ("at 100ms clock jump 10s", "at 100ms clock jump 10s"),
            ("at 110000001 kill 0", "at 110000001ns kill 0"),
            ("at 110ms pause 1 for 50ms", "at 110ms pause 1 for 50ms"),
            ("at 110ms memory 0 8M", "at 110ms memory 0 8388608"),
        ];
        for (line, written) in lines {
            let read = fault(line);
            assert_eq!(read.to_string(), written, "`{line}`");
            assert_eq!(fault(written), read, "`{written}` read back");
        }
        assert_eq!(
            fault("at 80ms net partition 0,2 for 300ms").what,
            What::Net { fault: NetFault::Partition { side: 0b101 }, for_ns: 300_000_000 }
        );
        assert_eq!(fault("at 1us kill 3"), Fault { at_ns: 1_000, what: What::Kill { node: 3 } });
    }

    #[test]
    fn a_line_that_is_no_fault_is_refused_with_what_is_wrong() {
        let wrong = [
            ("power cut", "a fault is `at TIME WHAT`"),
            ("at soon power cut", "no length of time"),
            ("at 1ms net drop 10%", "add `for TIME`"),
            ("at 1ms net drop 110% for 1ms", "no share"),
            ("at 1ms net flood 10% for 1ms", "nothing the switch does"),
            ("at 1ms disk x full for 1ms", "no number of a disk"),
            ("at 1ms disk 0 broken for 1ms", "a disk's fault is"),
            ("at 1ms clock rate 0/1 for 1ms", "no zero"),
            ("at 1ms clock rate fast for 1ms", "no rate"),
            ("at 1ms kill 0 for 5ms", "takes no `for TIME`"),
            ("at 1ms pause 0", "add `for TIME`"),
            ("at 1ms memory 0 8X", "no unit of memory"),
            ("at 1ms earthquake", "what breaks is one of"),
            ("at 1h power cut", "no unit of time"),
        ];
        for (line, why) in wrong {
            let refused = Fault::parse(line).expect_err(line);
            assert!(refused.contains(why), "`{line}` was refused with `{refused}`");
        }
    }

    #[test]
    fn a_schedule_is_lines_with_comments_and_says_which_line_is_wrong() {
        let text = "# two faults\n\nat 5ms kill 0   # the server\nat 9ms power cut\n";
        let faults = parse(text).expect("a schedule");
        assert_eq!(faults.len(), 2);
        assert_eq!(faults[1].what, What::PowerCut { off_ns: POWER_OFF_NS });
        let refused = parse("at 5ms kill 0\nat 9ms nothing\n").expect_err("line 2 is wrong");
        assert!(refused.starts_with("line 2: "), "{refused}");
    }

    fn menu(kinds: Vec<Kind>) -> Menu {
        Menu { kinds, most: 4, window_ns: 200_000_000, ports: 3, disks: 2, nodes: 2 }
    }

    #[test]
    fn a_seed_draws_one_schedule_and_another_seed_another() {
        let menu = menu(Kind::ALL.to_vec());
        let one = menu.draw(Seed(7), 1_000_000_000);
        assert_eq!(menu.draw(Seed(7), 1_000_000_000), one);
        assert_ne!(menu.draw(Seed(8), 1_000_000_000), one);
        // The same faults, later, for a run that begins later.
        let later = menu.draw(Seed(7), 3_000_000_000);
        assert_eq!(later.len(), one.len());
        for (early, late) in one.iter().zip(&later) {
            assert_eq!((late.at_ns - early.at_ns, &late.what), (2_000_000_000, &early.what));
        }
    }

    #[test]
    fn what_is_drawn_is_on_the_menu_in_the_window_and_fits_the_machine() {
        let menu = menu(Kind::ALL.to_vec());
        let mut seen = std::collections::BTreeSet::new();
        for seed in 0..2_000 {
            let faults = menu.draw(Seed(seed), 50);
            assert!((1..=4).contains(&faults.len()), "seed {seed}");
            assert!(faults.windows(2).all(|pair| pair[0].at_ns <= pair[1].at_ns), "seed {seed}");
            for fault in faults {
                assert!((50..50 + menu.window_ns).contains(&fault.at_ns), "seed {seed}");
                // Every line a menu draws is a line a person could have written.
                assert_eq!(Fault::parse(&fault.to_string()).as_ref(), Ok(&fault));
                if let Some(for_ns) = fault.what.for_ns() {
                    assert!(for_ns >= menu.window_ns / 16 && for_ns < menu.window_ns, "{fault}");
                }
                match fault.what {
                    What::Net { fault: NetFault::Partition { side }, .. } => {
                        assert!(side != 0 && side < 0b111, "{side:#b} leaves a side empty");
                    }
                    What::Disk { disk, .. } => assert!(disk < 2),
                    What::Kill { node } | What::Pause { node, .. } | What::Memory { node, .. } => {
                        assert!(node < 2);
                    }
                    _ => {}
                }
                // The fault's first word, and the second where the first is the clock's.
                let text = fault.what.to_string();
                let words: Vec<&str> = text.split(' ').collect();
                let take = if words[0] == "clock" { 2 } else { 1 };
                seen.insert(words[..take].join(" "));
            }
        }
        // Power cut, net, disk, clock rate, clock jump, kill, pause, memory.
        assert_eq!(seen.len(), 8);

        let only = self::menu(vec![Kind::PowerCut]);
        for seed in 0..100 {
            let faults = only.draw(Seed(seed), 0);
            assert!(faults.iter().all(|fault| matches!(fault.what, What::PowerCut { .. })));
        }
        assert!(self::menu(Vec::new()).draw(Seed(1), 0).is_empty());
    }

    #[test]
    fn a_menu_is_named_by_its_kinds() {
        assert_eq!(Menu::kinds("all").expect("all"), Kind::ALL.to_vec());
        let kinds = Menu::kinds("power-cut,kill").expect("two kinds");
        assert_eq!(kinds, [Kind::PowerCut, Kind::Kill]);
        let menu = menu(kinds);
        assert_eq!(menu.kinds_text(), "power-cut,kill");
        assert!(menu.has_orders() && menu.has_power_cuts());
        assert!(Menu::kinds("power-cut,flood").expect_err("no kind").contains("`flood`"));
    }
}
