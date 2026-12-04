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
}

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
        }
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
    }
}
