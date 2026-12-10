//! The DST port: the guest's channel to the monitor.
//!
//! A test inside the guest has things to say to whoever runs it: "everything is set up",
//! "this must never happen and just did", "the test is over and this is how it went". It
//! says them here, through three I/O ports. The guest starts every exchange, at an
//! instruction of its own, so the channel is as deterministic as the guest.
//!
//! | Port | Write | Read |
//! |---|---|---|
//! | [`DATA`] | One more byte of the message | The next byte of the reply |
//! | [`COMMAND`] | A command, which takes the message gathered so far | [`MAGIC`]: "there is a DST port here" |
//! | [`REPLY_LEN`] | — | How many bytes of reply are waiting |
//!
//! Port I/O needs privilege, so programs reach the port through the guest module `dst.ko`
//! (`guest/dst-kmod`), which offers it as the file `/dev/dst`.
//!
//! The monitor keeps a journal of everything said. It is part of a run's record: two runs
//! with the same seed say the same things at the same times.
//!
//! **Since milestone M9 the channel also carries what faults need.**
//!
//! - *Orders.* A fault that only the guest can carry out, such as killing a node's
//!   processes, waits here from the moment it is due until the guest's agent asks for its
//!   orders ([`command::ORDERS`]). The guest asks, at an instruction of its own, so an
//!   order reaches it as deterministically as everything else does.
//! - *What outlasts a power cut.* A test has to know afterwards what it was told before
//!   the power went: which writes a database acknowledged. The guest's memory is gone
//!   then, and so is anything it did not get onto a disk. So a program can leave a few
//!   bytes with the monitor ([`command::KEEP`]) and ask for them back
//!   ([`command::KEPT`]). They stand for the notebook of a client on another machine,
//!   one that did not lose its power.
//! - *How many power cuts there have been* ([`command::BOOTS`]), so that a program can
//!   tell its first start from a start after a cut.
//!
//! A question that changes nothing leaves no line in the journal: asking for orders when
//! there are none, for kept bytes, for the number of power cuts. Bytes that are kept leave
//! none either. They are a note from a program to itself, and a test that counts writes
//! keeps a new number for every one of them: a search that takes each new line of the
//! journal for a new state would take every write for one. The bytes are in the state
//! hash, so two runs that keep other bytes still differ.

use std::collections::{BTreeMap, VecDeque};

use detvm_core::{Log, Seed, StateBytes, Stream};

/// The first of the three ports.
pub const BASE: u16 = 0xd50;
/// Out: one more byte of the message. In: the next byte of the reply.
pub const DATA: u16 = BASE;
/// Out: a command. In: [`MAGIC`].
pub const COMMAND: u16 = BASE + 1;
/// In: how many bytes of reply are waiting.
pub const REPLY_LEN: u16 = BASE + 2;
/// The last port of the range. Nothing is behind it: the range is four ports wide because
/// that is what a driver reserves.
pub const LAST: u16 = BASE + 3;
/// What [`COMMAND`] reads as. A port that nothing answers reads as `0xff`.
pub const MAGIC: u8 = 0xd5;
/// The longest message. What is written beyond it is dropped, and the journal says so.
pub const MESSAGE_MAX: usize = 4096;

/// The commands.
pub mod command {
    /// The system under test is up. From here on the run is the test.
    pub const SETUP_COMPLETE: u8 = 2;
    /// The message is a line for the run's log.
    pub const LOG: u8 = 3;
    /// A property that must hold did, this time. The message is its name.
    pub const ASSERT_PASSED: u8 = 4;
    /// A property that must hold did not. The message is its name.
    pub const ASSERT_FAILED: u8 = 5;
    /// The run is over. The message is one byte, the exit code. Without one it is 0.
    pub const EXIT: u8 = 6;
    /// Eight random bytes, from the run's seed, as the reply.
    pub const RANDOM: u8 = 7;
    /// The next order of a fault that is due, as the reply: a line of text such as
    /// `kill 0`. No reply when none is due.
    pub const ORDERS: u8 = 8;
    /// Keep bytes that outlast a power cut. The message is a slot's number, one byte
    /// below [`super::SLOTS`], and then at most [`super::KEPT_MAX`] bytes, which take the
    /// place of what the slot held.
    pub const KEEP: u8 = 9;
    /// The bytes a slot holds, as the reply. The message is the slot's number.
    pub const KEPT: u8 = 10;
    /// How many times the machine has lost its power, as the reply: eight bytes, lowest
    /// first.
    pub const BOOTS: u8 = 11;
}

/// How many slots there are for bytes that outlast a power cut.
pub const SLOTS: u8 = 16;
/// The most bytes one slot holds. A reply is at most 64 bytes long, as the guest's
/// module reads it.
pub const KEPT_MAX: usize = 56;

/// What the guest's random numbers are derived for.
const PURPOSE: &str = "detvm 2026: random numbers the guest's programs ask the monitor for";

/// How often one assertion held and how often it did not.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Verdicts {
    /// Times it held.
    pub passed: u64,
    /// Times it did not.
    pub failed: u64,
}

/// The monitor's end of the channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dst {
    /// The message the guest is writing.
    message: Vec<u8>,
    /// Whether the guest wrote more than a message can hold.
    overflowed: bool,
    /// The reply the guest has not read yet.
    reply: VecDeque<u8>,
    random: Stream,
    /// The virtual time the guest said its set-up was complete.
    setup_complete_ns: Option<u64>,
    exit_code: Option<u8>,
    /// It grows with the run, so it is a list whose copies share their lines.
    journal: Log<String>,
    assertions: BTreeMap<String, Verdicts>,
    /// The orders that are due and that the guest has not asked for yet, oldest first.
    orders: VecDeque<String>,
    /// What the guest left with the monitor, by slot.
    kept: BTreeMap<u8, Vec<u8>>,
    /// How many times the machine has lost its power.
    power_cuts: u64,
}

impl Dst {
    /// From here on the random numbers are those of `seed`, from its first. For a branch of
    /// a run, which goes its own way from a snapshot.
    pub fn reseed(&mut self, seed: Seed) {
        self.random = Stream::new(seed, PURPOSE);
    }

    /// A channel whose random numbers come from `seed`.
    #[must_use]
    pub fn new(seed: Seed) -> Self {
        Self {
            message: Vec::new(),
            overflowed: false,
            reply: VecDeque::new(),
            random: Stream::new(seed, PURPOSE),
            setup_complete_ns: None,
            exit_code: None,
            journal: Log::new(),
            assertions: BTreeMap::new(),
            orders: VecDeque::new(),
            kept: BTreeMap::new(),
            power_cuts: 0,
        }
    }

    /// An order of a fault is due: it waits until the guest asks for its orders.
    pub fn order(&mut self, order: String) {
        self.orders.push_back(order);
    }

    /// How many orders are waiting for the guest to ask.
    #[must_use]
    pub fn orders_waiting(&self) -> usize {
        self.orders.len()
    }

    /// How many times the machine has lost its power.
    #[must_use]
    pub fn power_cuts(&self) -> u64 {
        self.power_cuts
    }

    /// What the guest left in slot `slot`.
    #[must_use]
    pub fn kept(&self, slot: u8) -> &[u8] {
        self.kept.get(&slot).map_or(&[], Vec::as_slice)
    }

    /// The machine lost its power at virtual time `now_ns`. What the guest was in the
    /// middle of saying is gone, and so are the orders nobody asked for: whoever they
    /// were for is no more. The journal, the assertions, what was kept and the row of
    /// random numbers go on, and the journal gets a line.
    pub fn power_cut(&mut self, now_ns: u64) {
        self.message.clear();
        self.overflowed = false;
        self.reply.clear();
        self.orders.clear();
        self.power_cuts += 1;
        self.journal.push(format!("t={now_ns} power cut {}", self.power_cuts));
    }

    /// The exit code the guest ended the run with, once it has.
    #[must_use]
    pub fn exit_code(&self) -> Option<u8> {
        self.exit_code
    }

    /// The virtual time at which the guest said its set-up was complete, once it has.
    #[must_use]
    pub fn setup_complete_ns(&self) -> Option<u64> {
        self.setup_complete_ns
    }

    /// Everything the guest said, one line each, in order.
    #[must_use]
    pub fn journal(&self) -> &Log<String> {
        &self.journal
    }

    /// Every assertion the guest reported, by name, with how often it held and did not.
    #[must_use]
    pub fn assertions(&self) -> &BTreeMap<String, Verdicts> {
        &self.assertions
    }

    /// The guest reads one of the three ports.
    pub fn read(&mut self, port: u16) -> u8 {
        match port {
            DATA => self.reply.pop_front().unwrap_or(0),
            COMMAND => MAGIC,
            REPLY_LEN => self.reply.len().min(255) as u8,
            _ => 0xff,
        }
    }

    /// The guest writes `value` to one of the three ports at virtual time `now_ns`.
    pub fn write(&mut self, port: u16, value: u8, now_ns: u64) {
        match port {
            DATA => {
                if self.message.len() < MESSAGE_MAX {
                    self.message.push(value);
                } else {
                    self.overflowed = true;
                }
            }
            COMMAND => self.command(value, now_ns),
            _ => {}
        }
    }

    fn command(&mut self, command: u8, now_ns: u64) {
        let message = std::mem::take(&mut self.message);
        let cut = if std::mem::take(&mut self.overflowed) { " (cut short)" } else { "" };
        // A new command's reply replaces whatever the guest left unread.
        self.reply.clear();
        // The questions first: they change nothing, and leave no line.
        match command {
            command::ORDERS if self.orders.is_empty() => return,
            command::KEPT => {
                let slot = message.first().copied().unwrap_or(0);
                self.reply.extend(self.kept(slot).to_vec());
                return;
            }
            command::BOOTS => {
                self.reply.extend(self.power_cuts.to_le_bytes());
                return;
            }
            command::KEEP => {
                if let Some((&slot, bytes)) = message.split_first()
                    && slot < SLOTS
                    && bytes.len() <= KEPT_MAX
                {
                    self.kept.insert(slot, bytes.to_vec());
                    return;
                }
            }
            _ => {}
        }
        let said = match command {
            command::SETUP_COMPLETE => {
                self.setup_complete_ns.get_or_insert(now_ns);
                "setup complete".to_owned()
            }
            command::LOG => format!("log {}{cut}", text(&message)),
            command::ASSERT_PASSED | command::ASSERT_FAILED => {
                let name = text(&message);
                let verdicts = self.assertions.entry(name.clone()).or_default();
                if command == command::ASSERT_PASSED {
                    verdicts.passed += 1;
                    format!("assertion held: {name}{cut}")
                } else {
                    verdicts.failed += 1;
                    format!("assertion FAILED: {name}{cut}")
                }
            }
            command::EXIT => {
                let code = message.first().copied().unwrap_or(0);
                // The first exit ends the run. The guest does not get to say it twice.
                self.exit_code.get_or_insert(code);
                format!("exit {code}")
            }
            command::RANDOM => {
                let number = self.random.next_u64();
                self.reply.extend(number.to_le_bytes());
                format!("random {number:#018x}")
            }
            command::ORDERS => {
                let order = self.orders.pop_front().unwrap_or_default();
                self.reply.extend(order.bytes().take(63));
                format!("order taken: {order}")
            }
            // Only a request that was refused gets here: see above.
            command::KEEP => format!(
                "nothing kept: {} bytes are no slot below {SLOTS} and at most {KEPT_MAX} bytes",
                message.len()
            ),
            other => format!("unknown command {other:#04x} with {} bytes", message.len()),
        };
        self.journal.push(format!("t={now_ns} {said}"));
    }

    /// The channel's state for the state hash.
    #[must_use]
    pub fn state(&self) -> StateBytes {
        let mut bytes = StateBytes::new()
            .name("message being written")
            .bytes(&self.message)
            .name("message cut short")
            .bool(self.overflowed)
            .name("reply not read yet")
            .bytes(&self.reply.iter().copied().collect::<Vec<u8>>())
            .name("set-up complete at")
            .option(self.setup_complete_ns)
            .name("exit code")
            .option(self.exit_code.map(u64::from))
            .name("journal lines")
            .u64(self.journal.len() as u64);
        for (index, word) in self.random.state().into_iter().enumerate() {
            bytes = bytes.name(format!("random generator word {index}")).u64(word);
        }
        for (name, verdicts) in &self.assertions {
            bytes = bytes
                .name(format!("assertion {name}"))
                .bytes(name.as_bytes())
                .u64(verdicts.passed)
                .u64(verdicts.failed);
        }
        // What milestone M9 added is left out of a channel that has none of it, so that
        // such a channel's state is the bytes it always was.
        if self.power_cuts > 0 {
            bytes = bytes.name("power cuts").u64(self.power_cuts);
        }
        for order in &self.orders {
            bytes = bytes.name("order waiting").bytes(order.as_bytes());
        }
        for (slot, kept) in &self.kept {
            bytes = bytes.name(format!("kept in slot {slot}")).u64(u64::from(*slot)).bytes(kept);
        }
        bytes
    }
}

/// A message as a line of text: whatever is not a printable character becomes a dot, so
/// that no guest can put a line break, or a terminal's control codes, into the journal.
fn text(message: &[u8]) -> String {
    String::from_utf8_lossy(message)
        .trim_end_matches(['\n', '\r', '\0'])
        .chars()
        .map(|c| if c.is_control() { '.' } else { c })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn say(dst: &mut Dst, command: u8, message: &[u8], now_ns: u64) {
        for &byte in message {
            dst.write(DATA, byte, now_ns);
        }
        dst.write(COMMAND, command, now_ns);
    }

    #[test]
    fn a_guest_finds_the_port_by_its_magic_number() {
        let mut dst = Dst::new(Seed(0));
        assert_eq!(dst.read(COMMAND), MAGIC);
        assert_eq!(dst.read(REPLY_LEN), 0);
        assert_eq!(dst.read(DATA), 0, "no reply is waiting");
        assert_eq!(dst.read(LAST), 0xff);
    }

    #[test]
    fn an_exit_carries_its_code_and_the_first_one_counts() {
        let mut dst = Dst::new(Seed(0));
        assert_eq!(dst.exit_code(), None);
        say(&mut dst, command::EXIT, &[3], 100);
        assert_eq!(dst.exit_code(), Some(3));
        say(&mut dst, command::EXIT, &[0], 200);
        assert_eq!(dst.exit_code(), Some(3));
        assert_eq!(dst.journal().to_vec(), ["t=100 exit 3", "t=200 exit 0"]);

        // With no message the code is zero.
        let mut dst = Dst::new(Seed(0));
        say(&mut dst, command::EXIT, &[], 0);
        assert_eq!(dst.exit_code(), Some(0));
    }

    #[test]
    fn set_up_is_complete_from_the_first_time_the_guest_says_so() {
        let mut dst = Dst::new(Seed(0));
        assert_eq!(dst.setup_complete_ns(), None);
        say(&mut dst, command::SETUP_COMPLETE, &[], 5_000);
        say(&mut dst, command::SETUP_COMPLETE, &[], 9_000);
        assert_eq!(dst.setup_complete_ns(), Some(5_000));
    }

    #[test]
    fn log_lines_and_assertions_go_to_the_journal_and_assertions_are_counted() {
        let mut dst = Dst::new(Seed(0));
        say(&mut dst, command::LOG, b"node server is up\n", 10);
        say(&mut dst, command::ASSERT_PASSED, b"a read sees the last write", 20);
        say(&mut dst, command::ASSERT_PASSED, b"a read sees the last write", 30);
        say(&mut dst, command::ASSERT_FAILED, b"a read sees the last write", 40);
        say(&mut dst, command::ASSERT_FAILED, b"the counter only grows", 50);
        assert_eq!(
            dst.journal().to_vec(),
            [
                "t=10 log node server is up",
                "t=20 assertion held: a read sees the last write",
                "t=30 assertion held: a read sees the last write",
                "t=40 assertion FAILED: a read sees the last write",
                "t=50 assertion FAILED: the counter only grows",
            ]
        );
        let verdicts: Vec<(&str, u64, u64)> = dst
            .assertions()
            .iter()
            .map(|(name, verdicts)| (name.as_str(), verdicts.passed, verdicts.failed))
            .collect();
        assert_eq!(
            verdicts,
            [("a read sees the last write", 2, 1), ("the counter only grows", 0, 1)]
        );
    }

    #[test]
    fn random_numbers_come_from_the_seed_as_eight_bytes_of_reply() {
        let numbers = |seed: u64| -> Vec<u64> {
            let mut dst = Dst::new(Seed(seed));
            (0..4)
                .map(|_| {
                    say(&mut dst, command::RANDOM, &[], 0);
                    assert_eq!(dst.read(REPLY_LEN), 8);
                    let mut bytes = [0; 8];
                    for byte in &mut bytes {
                        *byte = dst.read(DATA);
                    }
                    assert_eq!(dst.read(REPLY_LEN), 0);
                    u64::from_le_bytes(bytes)
                })
                .collect()
        };
        assert_eq!(numbers(1), numbers(1));
        assert_ne!(numbers(1), numbers(2));
        let row = numbers(1);
        assert!(row.windows(2).all(|pair| pair[0] != pair[1]));
    }

    #[test]
    fn a_channel_given_another_seed_goes_on_with_that_seeds_numbers() {
        let number = |dst: &mut Dst| -> u64 {
            say(dst, command::RANDOM, &[], 0);
            assert_eq!(dst.read(REPLY_LEN), 8);
            let mut bytes = [0; 8];
            for byte in &mut bytes {
                *byte = dst.read(DATA);
            }
            u64::from_le_bytes(bytes)
        };
        let mut dst = Dst::new(Seed(1));
        let first = number(&mut dst);
        // From here on, seed 2: its first number, and not the second of seed 1.
        let mut branch = dst.clone();
        branch.reseed(Seed(2));
        let (stayed, went) = (number(&mut dst), number(&mut branch));
        assert_ne!(stayed, went);
        assert_eq!(went, number(&mut Dst::new(Seed(2))));
        assert_ne!(first, stayed);
    }

    /// The reply that is waiting, read to its end.
    fn reply(dst: &mut Dst) -> Vec<u8> {
        (0..dst.read(REPLY_LEN)).map(|_| dst.read(DATA)).collect()
    }

    #[test]
    fn an_order_waits_until_the_guest_asks_and_is_handed_over_once() {
        let mut dst = Dst::new(Seed(0));
        // Nothing is due: no reply, and no line.
        say(&mut dst, command::ORDERS, &[], 10);
        assert!(reply(&mut dst).is_empty());
        assert!(dst.journal().is_empty());

        dst.order("kill 0".to_owned());
        dst.order("pause 1".to_owned());
        assert_eq!(dst.orders_waiting(), 2);
        say(&mut dst, command::ORDERS, &[], 20);
        assert_eq!(reply(&mut dst), b"kill 0");
        say(&mut dst, command::ORDERS, &[], 30);
        assert_eq!(reply(&mut dst), b"pause 1");
        say(&mut dst, command::ORDERS, &[], 40);
        assert!(reply(&mut dst).is_empty());
        assert_eq!(
            dst.journal().to_vec(),
            ["t=20 order taken: kill 0", "t=30 order taken: pause 1"]
        );
    }

    #[test]
    fn what_the_guest_keeps_outlasts_a_power_cut_and_what_it_was_saying_does_not() {
        let mut dst = Dst::new(Seed(0));
        say(&mut dst, command::KEEP, &[3, 0xaa, 0xbb], 10);
        say(&mut dst, command::KEEP, &[4], 11);
        say(&mut dst, command::BOOTS, &[], 12);
        assert_eq!(reply(&mut dst), 0u64.to_le_bytes());
        // Half a message, an unread reply and an order nobody asked for.
        dst.order("kill 0".to_owned());
        dst.write(DATA, b'h', 13);
        say(&mut dst, command::RANDOM, &[], 14);
        dst.write(DATA, b'x', 15);

        dst.power_cut(20);
        assert_eq!((dst.power_cuts(), dst.orders_waiting()), (1, 0));
        assert_eq!(dst.read(REPLY_LEN), 0);
        say(&mut dst, command::LOG, b"second boot", 30);
        say(&mut dst, command::KEPT, &[3], 31);
        assert_eq!(reply(&mut dst), [0xaa, 0xbb]);
        say(&mut dst, command::KEPT, &[4], 32);
        assert!(reply(&mut dst).is_empty(), "a slot that was given no bytes");
        say(&mut dst, command::KEPT, &[9], 33);
        assert!(reply(&mut dst).is_empty(), "a slot that was never used");
        say(&mut dst, command::BOOTS, &[], 34);
        assert_eq!(reply(&mut dst), 1u64.to_le_bytes());
        // A slot holds its last bytes.
        say(&mut dst, command::KEEP, &[3, 0xcc], 35);
        assert_eq!(dst.kept(3), [0xcc]);
        // Keeping and asking leave no line: the journal has the rest.
        let journal = dst.journal().to_vec();
        assert!(journal[0].starts_with("t=14 random "), "{journal:?}");
        assert_eq!(journal[1..], ["t=20 power cut 1", "t=30 log second boot"]);
    }

    #[test]
    fn what_is_no_slot_or_too_long_is_not_kept() {
        let mut dst = Dst::new(Seed(0));
        say(&mut dst, command::KEEP, &[SLOTS, 1], 0);
        say(&mut dst, command::KEEP, &[], 1);
        let mut long = vec![0];
        long.extend([7; KEPT_MAX + 1]);
        say(&mut dst, command::KEEP, &long, 2);
        assert!(dst.journal().iter().all(|line| line.contains(" nothing kept: ")));
        assert!((0..=SLOTS).all(|slot| dst.kept(slot).is_empty()));
        // The longest that fits, in the last slot.
        long.pop();
        long[0] = SLOTS - 1;
        say(&mut dst, command::KEEP, &long, 3);
        assert_eq!(dst.kept(SLOTS - 1), [7; KEPT_MAX]);
        say(&mut dst, command::KEPT, &[SLOTS - 1], 4);
        assert_eq!(reply(&mut dst), [7; KEPT_MAX]);
    }

    /// The guest's library speaks to this end of the channel, and has its own copy of
    /// the numbers: `guest/dst`. The two must be the same.
    #[test]
    fn the_guest_library_has_the_same_numbers() {
        use detvm_guest_dst::command as theirs;
        assert_eq!(
            [
                theirs::SETUP_COMPLETE,
                theirs::LOG,
                theirs::ASSERT_PASSED,
                theirs::ASSERT_FAILED,
                theirs::EXIT,
                theirs::RANDOM,
                theirs::ORDERS,
                theirs::KEEP,
                theirs::KEPT,
                theirs::BOOTS,
            ],
            [
                command::SETUP_COMPLETE,
                command::LOG,
                command::ASSERT_PASSED,
                command::ASSERT_FAILED,
                command::EXIT,
                command::RANDOM,
                command::ORDERS,
                command::KEEP,
                command::KEPT,
                command::BOOTS,
            ]
        );
        assert_eq!(detvm_guest_dst::MESSAGE_MAX, MESSAGE_MAX);
        assert_eq!(detvm_guest_dst::KEPT_MAX, KEPT_MAX);
        assert_eq!(detvm_guest_dst::SLOTS, SLOTS);
    }

    #[test]
    fn a_reply_nobody_read_does_not_leak_into_the_next() {
        let mut dst = Dst::new(Seed(1));
        say(&mut dst, command::RANDOM, &[], 0);
        // Two bytes of the first reply are read, six are left.
        let _ = (dst.read(DATA), dst.read(DATA));
        assert_eq!(dst.read(REPLY_LEN), 6);
        say(&mut dst, command::RANDOM, &[], 0);
        assert_eq!(dst.read(REPLY_LEN), 8, "the old six bytes are gone");
        say(&mut dst, command::LOG, b"x", 0);
        assert_eq!(dst.read(REPLY_LEN), 0, "a command with no reply leaves none");
    }

    #[test]
    fn a_message_that_is_too_long_is_cut_and_the_journal_says_so() {
        let mut dst = Dst::new(Seed(0));
        say(&mut dst, command::LOG, &vec![b'a'; MESSAGE_MAX + 100], 0);
        let line = &dst.journal()[0];
        assert!(line.ends_with("a (cut short)"), "{}", &line[line.len() - 20..]);
        assert_eq!(line.len(), "t=0 log ".len() + MESSAGE_MAX + " (cut short)".len());
        // The next message starts empty and is not marked.
        say(&mut dst, command::LOG, b"next", 1);
        assert_eq!(dst.journal()[1], "t=1 log next");
    }

    #[test]
    fn a_guest_cannot_put_line_breaks_or_control_codes_into_the_journal() {
        let mut dst = Dst::new(Seed(0));
        say(&mut dst, command::LOG, b"one\ntwo\x1b[31m\xff", 0);
        assert_eq!(dst.journal().to_vec(), ["t=0 log one.two.[31m\u{fffd}"]);
    }

    #[test]
    fn an_unknown_command_is_noted_and_takes_its_message_with_it() {
        let mut dst = Dst::new(Seed(0));
        say(&mut dst, 0x7e, b"abc", 4);
        assert_eq!(dst.journal().to_vec(), ["t=4 unknown command 0x7e with 3 bytes"]);
        say(&mut dst, command::LOG, b"clean", 5);
        assert_eq!(dst.journal()[1], "t=5 log clean");
    }

    #[test]
    fn the_state_follows_everything_the_guest_can_tell_apart() {
        let fresh = Dst::new(Seed(0)).state().finish();
        let state_after = |command: u8, message: &[u8]| {
            let mut dst = Dst::new(Seed(0));
            say(&mut dst, command, message, 0);
            dst.state().finish()
        };
        assert_ne!(state_after(command::RANDOM, &[]), fresh);
        assert_ne!(state_after(command::SETUP_COMPLETE, &[]), fresh);
        assert_ne!(
            state_after(command::ASSERT_PASSED, b"x"),
            state_after(command::ASSERT_FAILED, b"x")
        );
        // A message half written.
        let mut dst = Dst::new(Seed(0));
        dst.write(DATA, b'h', 0);
        assert_ne!(dst.state().finish(), fresh);
        // An order that waits, bytes that are kept, a power cut.
        let mut dst = Dst::new(Seed(0));
        dst.order("kill 0".to_owned());
        assert_ne!(dst.state().finish(), fresh);
        assert_ne!(state_after(command::KEEP, &[1, 2]), state_after(command::KEEP, &[2, 2]));
        assert_ne!(state_after(command::KEEP, &[1, 2]), state_after(command::KEEP, &[1, 3]));
        let mut dst = Dst::new(Seed(0));
        dst.power_cut(0);
        let once = dst.state().finish();
        dst.power_cut(0);
        assert_ne!(dst.state().finish(), once);
    }
}
