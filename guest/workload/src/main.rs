//! A seeded client for a Redis server: it writes, reads back, and checks every answer.
//!
//! ```text
//! workload --server 10.0.0.1:6379 --seed N [--ops N] [--connections N] [--verify]
//! ```
//!
//! The client opens several connections and uses them at the same time, one thread each.
//! Every connection draws its own row of commands from the seed and keeps a **model**: what
//! the database must hold if every command so far did what Redis says it does. Each reply
//! is compared with the model's. The keys of one connection are its own, so its model is
//! exact whatever the other connections do, and whatever order the server gets to them in.
//!
//! One key is shared by all: a counter that every connection adds to now and then. Nobody
//! can say which value a connection gets back, because that depends on who came first. But
//! each connection must see it grow, and at the end it must be the number of additions.
//! That key is where the order of packets shows.
//!
//! With `--verify` the client sends no write. It works out what the same seed would have
//! written, and reads all of it back. Run against a server that was started again on the
//! disk an earlier run left behind, it checks that what was acknowledged then is there now.
//!
//! It reports what it found through `/dev/dst` when the guest has one, prints a summary,
//! and exits with 0 when every check held and 1 when one did not.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Write};
use std::net::TcpStream;
use std::process::ExitCode;
use std::time::Duration;

use detvm_guest_dst::Dst;

/// How many string keys each connection has.
const STRING_KEYS: u64 = 32;
/// How many counters each connection has.
const COUNTER_KEYS: u64 = 4;
/// The key every connection adds to.
const SHARED: &str = "shared:counter";
/// How long a connection waits for the server, to connect and for each reply.
const PATIENCE: Duration = Duration::from_secs(60);

/// What the command line asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Options {
    server: String,
    seed: u64,
    /// Commands per connection.
    ops: u64,
    connections: u64,
    verify: bool,
}

impl Options {
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut options =
            Self { server: String::new(), seed: 0, ops: 400, connections: 4, verify: false };
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let mut number = |name: &str| -> Result<u64, String> {
                let value = args.next().ok_or_else(|| format!("{name} needs a number"))?;
                value.parse().map_err(|_| format!("{name} needs a number, got `{value}`"))
            };
            match arg.as_str() {
                "--seed" => options.seed = number("--seed")?,
                "--ops" => options.ops = number("--ops")?,
                "--connections" => options.connections = number("--connections")?,
                "--verify" => options.verify = true,
                "--server" => {
                    options.server = args.next().ok_or("--server needs an address")?.clone();
                }
                other => return Err(format!("unknown argument `{other}`")),
            }
        }
        if options.server.is_empty() {
            return Err("--server is needed: the address and port of the Redis server".to_owned());
        }
        if options.connections == 0 || options.connections > 64 {
            return Err("--connections takes 1 to 64".to_owned());
        }
        Ok(options)
    }
}

/// A row of numbers that a seed decides (splitmix64). Small, and written out here so that
/// the same seed gives the same commands for as long as this file does not change.
#[derive(Clone, Debug)]
struct Row(u64);

impl Row {
    /// The row for connection `connection` of a client with seed `seed`.
    fn new(seed: u64, connection: u64) -> Self {
        let mut row = Self(seed ^ connection.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        // A few steps, so that seeds next to each other do not start alike.
        for _ in 0..4 {
            row.next();
        }
        row
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A number below `bound`. A touch uneven for huge bounds, which none here is.
    fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound.max(1)
    }

    /// Text of `len` letters and digits.
    fn text(&mut self, len: u64) -> Vec<u8> {
        const LETTERS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
        (0..len).map(|_| LETTERS[self.below(LETTERS.len() as u64) as usize]).collect()
    }
}

/// What a reply must be.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Expect {
    /// `+OK`.
    Ok,
    /// A string, or none.
    Text(Option<Vec<u8>>),
    /// This number.
    Number(i64),
    /// A number greater than the last one this connection saw for the shared counter.
    Grown,
}

/// A reply, as the server sent it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Reply {
    Ok(String),
    Text(Option<Vec<u8>>),
    Number(i64),
    Error(String),
}

/// One connection's row of commands, and the model of what they leave in the database.
#[derive(Clone, Debug)]
struct Script {
    connection: u64,
    row: Row,
    /// The string keys this connection has set and not deleted.
    strings: BTreeMap<String, Vec<u8>>,
    /// Its counters.
    counters: BTreeMap<String, i64>,
    /// How many times it has added to the shared counter.
    shared: u64,
}

impl Script {
    fn new(seed: u64, connection: u64) -> Self {
        Self {
            connection,
            row: Row::new(seed, connection),
            strings: BTreeMap::new(),
            counters: BTreeMap::new(),
            shared: 0,
        }
    }

    fn string_key(&mut self) -> String {
        format!("c{}:s{}", self.connection, self.row.below(STRING_KEYS))
    }

    /// A value: mostly short, sometimes long enough to need more than one packet.
    fn value(&mut self) -> Vec<u8> {
        let len = match self.row.below(100) {
            0..80 => 1 + self.row.below(64),
            80..98 => 65 + self.row.below(448),
            _ => 513 + self.row.below(3488),
        };
        self.row.text(len)
    }

    /// The next command, as its words, and what the reply must be. The model is brought
    /// up to date as if the command had done what it should.
    fn next(&mut self) -> (Vec<Vec<u8>>, Expect) {
        let words = |words: &[&[u8]]| words.iter().map(|word| word.to_vec()).collect();
        match self.row.below(100) {
            0..40 => {
                let (key, value) = (self.string_key(), self.value());
                self.strings.insert(key.clone(), value.clone());
                (words(&[b"SET", key.as_bytes(), &value]), Expect::Ok)
            }
            40..70 => {
                let key = self.string_key();
                let held = self.strings.get(&key).cloned();
                (words(&[b"GET", key.as_bytes()]), Expect::Text(held))
            }
            70..80 => {
                let key = self.string_key();
                let was_there = self.strings.remove(&key).is_some();
                (words(&[b"DEL", key.as_bytes()]), Expect::Number(i64::from(was_there)))
            }
            80..90 => {
                let key = format!("c{}:n{}", self.connection, self.row.below(COUNTER_KEYS));
                let counter = self.counters.entry(key.clone()).or_insert(0);
                *counter += 1;
                (words(&[b"INCR", key.as_bytes()]), Expect::Number(*counter))
            }
            90..95 => {
                let key = self.string_key();
                let more = self.row.below(32) + 1;
                let suffix = self.row.text(more);
                let held = self.strings.entry(key.clone()).or_default();
                held.extend_from_slice(&suffix);
                let len = held.len() as i64;
                (words(&[b"APPEND", key.as_bytes(), &suffix]), Expect::Number(len))
            }
            _ => {
                self.shared += 1;
                (words(&[b"INCR", SHARED.as_bytes()]), Expect::Grown)
            }
        }
    }
}

/// A connection to the server that speaks its protocol: a command is a list of words, each
/// sent with its length in front.
struct Connection {
    reader: BufReader<TcpStream>,
}

impl Connection {
    /// Connects, trying again until the server is there or patience runs out.
    fn open(server: &str) -> io::Result<Self> {
        let mut waited = Duration::ZERO;
        let step = Duration::from_millis(20);
        let stream = loop {
            match TcpStream::connect(server) {
                Ok(stream) => break stream,
                Err(error) if waited >= PATIENCE => return Err(error),
                Err(_) => {
                    std::thread::sleep(step);
                    waited += step;
                }
            }
        };
        // A command goes out when it is written, not when the kernel has gathered more.
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(PATIENCE))?;
        stream.set_write_timeout(Some(PATIENCE))?;
        Ok(Self { reader: BufReader::new(stream) })
    }

    fn ask(&mut self, words: &[Vec<u8>]) -> io::Result<Reply> {
        let mut message = format!("*{}\r\n", words.len()).into_bytes();
        for word in words {
            message.extend_from_slice(format!("${}\r\n", word.len()).as_bytes());
            message.extend_from_slice(word);
            message.extend_from_slice(b"\r\n");
        }
        self.reader.get_mut().write_all(&message)?;
        self.reply()
    }

    fn line(&mut self) -> io::Result<String> {
        let mut line = String::new();
        if self.reader.read_line(&mut line)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the server closed the connection",
            ));
        }
        Ok(line.trim_end_matches(['\r', '\n']).to_owned())
    }

    fn reply(&mut self) -> io::Result<Reply> {
        let bad =
            |line: &str| io::Error::new(io::ErrorKind::InvalidData, format!("no reply: `{line}`"));
        let line = self.line()?;
        let rest = line.get(1..).unwrap_or_default();
        match line.as_bytes().first() {
            Some(b'+') => Ok(Reply::Ok(rest.to_owned())),
            Some(b'-') => Ok(Reply::Error(rest.to_owned())),
            Some(b':') => rest.parse().map(Reply::Number).map_err(|_| bad(&line)),
            Some(b'$') => {
                let len: i64 = rest.parse().map_err(|_| bad(&line))?;
                let Ok(len) = usize::try_from(len) else { return Ok(Reply::Text(None)) };
                let mut text = vec![0; len + 2];
                io::Read::read_exact(&mut self.reader, &mut text)?;
                text.truncate(len);
                Ok(Reply::Text(Some(text)))
            }
            _ => Err(bad(&line)),
        }
    }
}

/// What one connection found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Found {
    commands: u64,
    /// Replies that were not what the model expects.
    wrong: u64,
    /// Times the shared counter did not grow.
    not_grown: u64,
    /// The first thing that went wrong, in words.
    first: Option<String>,
    /// A hash over every reply that the seed decides: all but the shared counter's.
    digest: u64,
    /// How many times this connection added to the shared counter.
    shared: u64,
    /// How many keys its model holds at the end.
    keys: u64,
}

impl Found {
    fn note(&mut self, what: String) {
        self.first.get_or_insert(what);
    }
}

/// Adds bytes to a running hash (FNV-1a).
fn digest(mut hash: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

const DIGEST_START: u64 = 0xcbf2_9ce4_8422_2325;

/// A reply as bytes for the hash, and as a few words for a person.
fn show(reply: &Reply) -> String {
    match reply {
        Reply::Ok(text) => format!("+{text}"),
        Reply::Error(text) => format!("error `{text}`"),
        Reply::Number(number) => format!("the number {number}"),
        Reply::Text(None) => "nothing".to_owned(),
        Reply::Text(Some(text)) => {
            format!(
                "{} bytes starting `{}`",
                text.len(),
                String::from_utf8_lossy(&text[..text.len().min(16)])
            )
        }
    }
}

/// Runs one connection's commands against the server and checks every reply.
fn run_connection(options: &Options, connection: u64) -> io::Result<Found> {
    let mut script = Script::new(options.seed, connection);
    let mut server = Connection::open(&options.server)?;
    let mut found = Found { digest: DIGEST_START, ..Found::default() };
    let mut last_shared = 0;
    for _ in 0..options.ops {
        let (words, expect) = script.next();
        let reply = server.ask(&words)?;
        found.commands += 1;
        let command = String::from_utf8_lossy(&words[0]).into_owned();
        let key = String::from_utf8_lossy(&words[1]).into_owned();
        let held = match (&expect, &reply) {
            (Expect::Ok, Reply::Ok(text)) => text == "OK",
            (Expect::Text(expected), Reply::Text(got)) => expected == got,
            (Expect::Number(expected), Reply::Number(got)) => expected == got,
            (Expect::Grown, Reply::Number(got)) => {
                if *got <= last_shared {
                    found.not_grown += 1;
                    found.note(format!(
                        "connection {connection}: the shared counter went from {last_shared} to {got}"
                    ));
                }
                last_shared = *got;
                true
            }
            _ => false,
        };
        if !held {
            found.wrong += 1;
            found.note(format!(
                "connection {connection}: {command} {key} answered {}, and the model expects {expect:?}",
                show(&reply)
            ));
        }
        if expect != Expect::Grown {
            found.digest = digest(found.digest, show(&reply).as_bytes());
            if let Reply::Text(Some(text)) = &reply {
                found.digest = digest(found.digest, text);
            }
        }
    }
    found.shared = script.shared;
    found.keys = (script.strings.len() + script.counters.len()) as u64;
    Ok(found)
}

/// Works out what one connection's commands leave behind, and reads all of it back.
fn verify_connection(options: &Options, connection: u64) -> io::Result<Found> {
    let mut script = Script::new(options.seed, connection);
    for _ in 0..options.ops {
        script.next();
    }
    let mut server = Connection::open(&options.server)?;
    let mut found = Found { digest: DIGEST_START, ..Found::default() };
    let expected: Vec<(String, Vec<u8>)> = script
        .strings
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .chain(
            script
                .counters
                .iter()
                .map(|(key, count)| (key.clone(), count.to_string().into_bytes())),
        )
        .collect();
    for (key, value) in expected {
        let reply = server.ask(&[b"GET".to_vec(), key.clone().into_bytes()])?;
        found.commands += 1;
        if reply != Reply::Text(Some(value.clone())) {
            found.wrong += 1;
            found.note(format!(
                "connection {connection}: {key} reads {}, and {} bytes were written",
                show(&reply),
                value.len()
            ));
        }
        found.digest = digest(found.digest, &value);
    }
    found.shared = script.shared;
    found.keys = (script.strings.len() + script.counters.len()) as u64;
    Ok(found)
}

/// The checks on the database as a whole, once every connection is done. Returns what
/// failed, in words.
fn check_the_whole(options: &Options, shared: u64, keys: u64) -> io::Result<Vec<String>> {
    let mut failures = Vec::new();
    let mut server = Connection::open(&options.server)?;
    let counter = server.ask(&[b"GET".to_vec(), SHARED.as_bytes().to_vec()])?;
    let expected = (shared > 0).then(|| shared.to_string().into_bytes());
    if counter != Reply::Text(expected) {
        failures
            .push(format!("the shared counter reads {} after {shared} additions", show(&counter)));
    }
    let size = server.ask(&[b"DBSIZE".to_vec()])?;
    let expected = keys + u64::from(shared > 0);
    if size != Reply::Number(expected as i64) {
        failures.push(format!(
            "the database holds {} keys, and the model {expected}",
            show(&size).trim_start_matches("the number ")
        ));
    }
    Ok(failures)
}

fn run(options: &Options) -> io::Result<bool> {
    let one = if options.verify { verify_connection } else { run_connection };
    let results: Vec<io::Result<Found>> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..options.connections)
            .map(|connection| scope.spawn(move || one(options, connection)))
            .collect();
        threads
            .into_iter()
            .map(|thread| {
                thread
                    .join()
                    .unwrap_or_else(|_| Err(io::Error::other("a connection's thread panicked")))
            })
            .collect()
    });
    let mut found = Vec::new();
    for result in results {
        found.push(result?);
    }

    let sum = |pick: fn(&Found) -> u64| -> u64 { found.iter().map(pick).sum() };
    let (commands, wrong, not_grown) =
        (sum(|f| f.commands), sum(|f| f.wrong), sum(|f| f.not_grown));
    let (shared, keys) = (sum(|f| f.shared), sum(|f| f.keys));
    let whole = check_the_whole(options, shared, keys)?;
    // The connections' hashes, put together in the order of their numbers.
    let all = found.iter().fold(DIGEST_START, |hash, f| digest(hash, &f.digest.to_le_bytes()));

    let mut dst = Dst::open().ok();
    let mut report = |held: bool, name: &str| {
        if let Some(dst) = &mut dst {
            let _ = dst.assert(held, name);
        }
    };
    if options.verify {
        report(wrong == 0, "after a restart every key reads as it was written");
    } else {
        report(wrong == 0, "every reply is the one the model expects");
        report(not_grown == 0, "the shared counter only grows");
    }
    report(
        whole.is_empty(),
        "at the end the database holds the model: its keys and the shared counter",
    );

    for failure in found.iter().filter_map(|f| f.first.as_ref()).chain(&whole) {
        println!("DETVM-WORKLOAD: FAILED: {failure}");
    }
    println!(
        "DETVM-WORKLOAD: seed {}, {} connections, {} {}: {} wrong replies, {} keys in the model, \
         the shared counter at {shared}, replies' hash {all:016x}",
        options.seed,
        options.connections,
        commands,
        if options.verify { "keys read back" } else { "commands" },
        wrong + not_grown,
        keys,
    );
    Ok(wrong == 0 && not_grown == 0 && whole.is_empty())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let options = match Options::parse(&args) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("workload: {message}");
            return ExitCode::from(2);
        }
    };
    match run(&options) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(error) => {
            println!("DETVM-WORKLOAD: FAILED: {error}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(args: &[&str]) -> Result<Options, String> {
        Options::parse(&args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn the_command_line_is_read_and_what_cannot_work_is_refused() {
        let parsed =
            options(&["--server", "10.0.0.1:6379", "--seed", "7", "--ops", "9", "--verify"]);
        assert_eq!(
            parsed,
            Ok(Options {
                server: "10.0.0.1:6379".to_owned(),
                seed: 7,
                ops: 9,
                connections: 4,
                verify: true
            })
        );
        assert!(options(&["--seed", "7"]).expect_err("no server").contains("--server"));
        assert!(options(&["--server", "x", "--ops", "many"]).is_err());
        assert!(options(&["--server", "x", "--connections", "0"]).is_err());
        assert!(options(&["--server", "x", "--fast"]).is_err());
    }

    /// Runs a script's commands against a tiny model of Redis itself, and returns how many
    /// replies were not what the script expects.
    fn against_a_perfect_server(seed: u64, connection: u64, ops: u64) -> (u64, Script) {
        let mut script = Script::new(seed, connection);
        let mut server: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
        let mut wrong = 0;
        for _ in 0..ops {
            let (words, expect) = script.next();
            let key = words[1].clone();
            let reply = match words[0].as_slice() {
                b"SET" => {
                    server.insert(key, words[2].clone());
                    Reply::Ok("OK".to_owned())
                }
                b"GET" => Reply::Text(server.get(&key).cloned()),
                b"DEL" => Reply::Number(i64::from(server.remove(&key).is_some())),
                b"APPEND" => {
                    let held = server.entry(key).or_default();
                    held.extend_from_slice(&words[2]);
                    Reply::Number(held.len() as i64)
                }
                b"INCR" => {
                    let held = server.entry(key).or_insert_with(|| b"0".to_vec());
                    let number: i64 = String::from_utf8_lossy(held).parse().expect("a number");
                    *held = (number + 1).to_string().into_bytes();
                    Reply::Number(number + 1)
                }
                other => panic!("a command the script should not send: {other:?}"),
            };
            let held = match (&expect, &reply) {
                (Expect::Ok, Reply::Ok(_)) | (Expect::Grown, Reply::Number(_)) => true,
                (Expect::Text(expected), Reply::Text(got)) => expected == got,
                (Expect::Number(expected), Reply::Number(got)) => expected == got,
                _ => false,
            };
            wrong += u64::from(!held);
        }
        // What the model holds is what the server holds, but for the shared counter.
        let mut left = server.clone();
        left.remove(SHARED.as_bytes());
        assert_eq!(left.len(), script.strings.len() + script.counters.len());
        for (key, value) in &script.strings {
            assert_eq!(left.get(key.as_bytes()), Some(value));
        }
        (wrong, script)
    }

    #[test]
    fn the_model_agrees_with_a_server_that_does_what_redis_says() {
        for seed in 0..20 {
            let (wrong, script) = against_a_perfect_server(seed, seed % 4, 2_000);
            assert_eq!(wrong, 0, "seed {seed}");
            // Every kind of command came up, and keys were both made and deleted.
            assert!(script.shared > 0 && !script.counters.is_empty() && !script.strings.is_empty());
        }
    }

    #[test]
    fn the_same_seed_gives_the_same_commands_and_another_seed_or_connection_others() {
        let commands = |seed: u64, connection: u64| -> Vec<Vec<Vec<u8>>> {
            let mut script = Script::new(seed, connection);
            (0..50).map(|_| script.next().0).collect()
        };
        assert_eq!(commands(1, 0), commands(1, 0));
        assert_ne!(commands(1, 0), commands(2, 0));
        assert_ne!(commands(1, 0), commands(1, 1));
        // A connection's keys are its own.
        for command in commands(1, 3) {
            let key = String::from_utf8_lossy(&command[1]).into_owned();
            assert!(key.starts_with("c3:") || key == SHARED, "{key}");
        }
    }

    #[test]
    fn values_are_mostly_short_and_sometimes_longer_than_a_packet() {
        let mut script = Script::new(5, 0);
        let lengths: Vec<usize> = (0..2_000).map(|_| script.value().len()).collect();
        assert!(lengths.iter().all(|len| (1..=4000).contains(len)));
        assert!(lengths.iter().filter(|len| **len <= 64).count() > 1_400);
        assert!(lengths.iter().any(|len| *len > 1500), "some values span packets");
    }

    #[test]
    fn the_hash_follows_every_byte() {
        assert_ne!(digest(DIGEST_START, b"abc"), digest(DIGEST_START, b"abd"));
        assert_ne!(digest(DIGEST_START, b"ab"), digest(DIGEST_START, b"abc"));
        assert_eq!(digest(digest(DIGEST_START, b"a"), b"bc"), digest(DIGEST_START, b"abc"));
    }
}
