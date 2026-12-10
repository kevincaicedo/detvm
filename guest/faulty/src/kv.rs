//! A test of a real database's promise about power cuts: a client that speaks the Redis
//! protocol, for a server that says an acknowledged write is durable.
//!
//! The client sets key 1, key 2 and so on, one at a time, and leaves the number of each
//! acknowledged write with the monitor, as [`crate::toy`]'s client does. Whenever it
//! finds the server again, after a loss of the connection, a kill or a power cut, it
//! reads every key it has an acknowledgement for and checks the value. Then it goes on
//! with the next key.
//!
//! With `--namespace NAME` the client first asks an InfinityDB server for a durable
//! namespace of that name, whose writes are synced before they are acknowledged
//! (`INF.NS CREATE NAME MODE durable FSYNC always`), and works in it. Without it the
//! commands are plain Redis.

use std::io::{self, BufRead, BufReader, Write};
use std::net::TcpStream;
use std::time::Duration;

use detvm_guest_dst::Dst;

/// The property the client checks, as the monitor's journal names it.
pub const PROPERTY: &str = "every write the database acknowledged can be read back";
/// The slot of the monitor's the client keeps the last acknowledged write's number in.
const SLOT: u8 = 1;
/// How long the client keeps trying to reach the server, and how long it waits for one
/// answer before it takes the connection for lost.
const PATIENCE: Duration = Duration::from_secs(30);
/// How long the client sleeps before it tries again.
const TRY_EVERY: Duration = Duration::from_millis(1);

/// One answer of the server's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    /// A line that says it went well: `+OK`.
    Fine(String),
    /// A line that says it did not: `-ERR ...`.
    Refused(String),
    /// A number.
    Number(i64),
    /// Bytes, or nothing: the key is not there.
    Bytes(Option<Vec<u8>>),
    /// A list, of so many answers. The client asks for none, and does not read them.
    List(i64),
}

impl std::fmt::Display for Reply {
    /// The answer in words, for a line on the console.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Fine(line) => write!(f, "`+{line}`"),
            Self::Refused(line) => write!(f, "the refusal `{line}`"),
            Self::Number(number) => write!(f, "the number {number}"),
            Self::Bytes(None) => write!(f, "that there is no such key"),
            Self::Bytes(Some(bytes)) => write!(f, "`{}`", String::from_utf8_lossy(bytes)),
            Self::List(len) => write!(f, "a list of {len}"),
        }
    }
}

/// A command as the protocol writes it: how many words, then each with its length.
#[must_use]
pub fn command(words: &[&[u8]]) -> Vec<u8> {
    let mut bytes = format!("*{}\r\n", words.len()).into_bytes();
    for word in words {
        bytes.extend_from_slice(format!("${}\r\n", word.len()).as_bytes());
        bytes.extend_from_slice(word);
        bytes.extend_from_slice(b"\r\n");
    }
    bytes
}

/// Reads one answer.
///
/// # Errors
///
/// Fails when the connection does, and when what comes is no answer of the protocol.
pub fn read_reply(from: &mut impl BufRead) -> io::Result<Reply> {
    let wrong = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_owned());
    let mut line = String::new();
    if from.read_line(&mut line)? == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let line = line.trim_end_matches(['\r', '\n']);
    let (kind, rest) = line.split_at(line.len().min(1));
    let number = || rest.parse::<i64>().map_err(|_| wrong("a length that is no number"));
    match kind {
        "+" => Ok(Reply::Fine(rest.to_owned())),
        "-" => Ok(Reply::Refused(rest.to_owned())),
        ":" => Ok(Reply::Number(number()?)),
        "*" => Ok(Reply::List(number()?)),
        "$" => match usize::try_from(number()?) {
            Err(_) => Ok(Reply::Bytes(None)),
            Ok(len) => {
                let mut bytes = vec![0; len + 2];
                from.read_exact(&mut bytes)?;
                bytes.truncate(len);
                Ok(Reply::Bytes(Some(bytes)))
            }
        },
        _ => Err(wrong("an answer of no kind the client knows")),
    }
}

/// The key of write `number`.
fn key(number: u64) -> String {
    format!("write:{number}")
}

/// The value of write `number`: sixty-four bytes that no other write has.
fn value(number: u64) -> String {
    format!("{:x<64}", format!("value-of-write-{number}-"))
}

/// A connection to the server.
struct Server {
    stream: TcpStream,
    answers: BufReader<TcpStream>,
}

/// Whether a refusal only says that the server is not ready yet: it is reading its data
/// after a start, or busy. Asking again later is the answer to that.
fn not_ready(refusal: &str) -> bool {
    refusal.starts_with("LOADING") || refusal.starts_with("BUSY") || refusal.starts_with("TRYAGAIN")
}

impl Server {
    /// Connects, trying again for as long as [`PATIENCE`].
    fn connect(server: &str) -> io::Result<Self> {
        let mut waited = Duration::ZERO;
        loop {
            match TcpStream::connect(server) {
                Ok(stream) => {
                    stream.set_nodelay(true)?;
                    stream.set_read_timeout(Some(PATIENCE))?;
                    let answers = BufReader::new(stream.try_clone()?);
                    return Ok(Self { stream, answers });
                }
                Err(error) if waited >= PATIENCE => return Err(error),
                Err(_) => {
                    std::thread::sleep(TRY_EVERY);
                    waited += TRY_EVERY;
                }
            }
        }
    }

    /// Sends one command and reads its answer. A server that is not ready yet is asked
    /// again, for as long as [`PATIENCE`].
    fn ask(&mut self, words: &[&str]) -> io::Result<Reply> {
        let words: Vec<&[u8]> = words.iter().map(|word| word.as_bytes()).collect();
        let mut waited = Duration::ZERO;
        loop {
            self.stream.write_all(&command(&words))?;
            match read_reply(&mut self.answers)? {
                Reply::Refused(why) if not_ready(&why) && waited < PATIENCE => {
                    std::thread::sleep(TRY_EVERY);
                    waited += TRY_EVERY;
                }
                reply => return Ok(reply),
            }
        }
    }
}

/// What the client found when it looked for the writes it has acknowledgements for.
enum Found {
    /// All of them.
    All,
    /// Not this one: what the server answered when asked for it.
    Not(u64, Reply),
}

/// Reads every write up to `acknowledged` back.
fn look(server: &mut Server, acknowledged: u64) -> io::Result<Found> {
    for number in 1..=acknowledged {
        let reply = server.ask(&["GET", &key(number)])?;
        if reply != Reply::Bytes(Some(value(number).into_bytes())) {
            return Ok(Found::Not(number, reply));
        }
    }
    Ok(Found::All)
}

/// The client. Returns the test's exit code: 0 when `ops` writes were acknowledged and
/// none was ever missing, 1 when one was.
pub fn client(server: &str, ops: u64, namespace: Option<&str>, fsync: &str) -> io::Result<u8> {
    let mut dst = Dst::open()?;
    let boots = dst.boots()?;
    let kept = dst.kept(SLOT)?;
    let mut acknowledged = <[u8; 8]>::try_from(kept.as_slice()).map_or(0, u64::from_le_bytes);
    let mut connections = 0u64;

    'connected: loop {
        let mut found = Server::connect(server)?;
        connections += 1;
        if let Some(name) = namespace {
            // The namespace is made once. A server that has it says so, and that is fine.
            match found.ask(&["INF.NS", "CREATE", name, "MODE", "durable", "FSYNC", fsync]) {
                Ok(Reply::Fine(_)) => {}
                Ok(Reply::Refused(why)) if why.to_lowercase().contains("exist") => {}
                Ok(other) => {
                    println!("FAULTY: kv: the server would not make the namespace: {other:?}");
                    return Ok(crate::BROKEN);
                }
                Err(_) => continue,
            }
            match found.ask(&["INF.NS", "USE", name]) {
                Ok(Reply::Fine(_)) => {}
                Ok(other) => {
                    println!("FAULTY: kv: the server would not use the namespace: {other:?}");
                    return Ok(crate::BROKEN);
                }
                Err(_) => continue,
            }
        }

        // The promise, checked every time the client finds the server again.
        let missing = match look(&mut found, acknowledged) {
            Ok(Found::All) => None,
            Ok(Found::Not(number, reply)) => Some((number, reply)),
            Err(_) => continue,
        };
        dst.assert(missing.is_none(), PROPERTY)?;
        if let Some((number, reply)) = missing {
            println!(
                "FAULTY: kv: the server acknowledged {acknowledged} writes, and asked for \
                 write {number} it answers {reply} (boot {boots}, connection {connections})"
            );
            return Ok(1);
        }

        for number in acknowledged + 1..=ops {
            match found.ask(&["SET", &key(number), &value(number)]) {
                Ok(Reply::Fine(_)) => {
                    acknowledged = number;
                    dst.keep(SLOT, &acknowledged.to_le_bytes())?;
                }
                Ok(other) => {
                    println!("FAULTY: kv: write {number} was refused: {other:?}");
                    return Ok(crate::BROKEN);
                }
                // The connection is gone: find the server again.
                Err(_) => continue 'connected,
            }
        }
        break;
    }
    println!(
        "FAULTY: kv: {acknowledged} of {ops} writes acknowledged and read back, over \
         {connections} connection(s), in boot {boots}"
    );
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_is_its_words_with_their_lengths() {
        assert_eq!(
            command(&[b"SET", b"write:1", b"v"]),
            b"*3\r\n$3\r\nSET\r\n$7\r\nwrite:1\r\n$1\r\nv\r\n"
        );
    }

    #[test]
    fn every_kind_of_answer_is_read() {
        let mut answers: &[u8] = b"+OK\r\n-ERR no\r\n:42\r\n$5\r\nhello\r\n$-1\r\n$0\r\n\r\n*2\r\n";
        let mut next = || read_reply(&mut answers).expect("an answer");
        assert_eq!(next(), Reply::Fine("OK".to_owned()));
        assert_eq!(next(), Reply::Refused("ERR no".to_owned()));
        assert_eq!(next(), Reply::Number(42));
        assert_eq!(next(), Reply::Bytes(Some(b"hello".to_vec())));
        assert_eq!(next(), Reply::Bytes(None));
        assert_eq!(Reply::Bytes(None).to_string(), "that there is no such key");
        assert_eq!(next(), Reply::Bytes(Some(Vec::new())));
        assert_eq!(next(), Reply::List(2));
        assert!(read_reply(&mut answers).is_err(), "the connection has ended");
    }

    #[test]
    fn bytes_may_hold_line_ends_and_a_short_answer_is_an_error() {
        let mut answers: &[u8] = b"$4\r\na\r\nb\r\n";
        assert_eq!(
            read_reply(&mut answers).expect("bytes"),
            Reply::Bytes(Some(b"a\r\nb".to_vec()))
        );
        let mut cut: &[u8] = b"$10\r\nshort\r\n";
        assert!(read_reply(&mut cut).is_err());
        let mut odd: &[u8] = b"?what\r\n";
        assert!(read_reply(&mut odd).is_err());
    }

    #[test]
    fn each_write_has_a_key_and_a_value_of_its_own() {
        assert_eq!(key(7), "write:7");
        assert_eq!(value(7).len(), 64);
        assert!(value(7).starts_with("value-of-write-7-x"));
        assert_ne!(value(7), value(70));
    }

    #[test]
    fn a_server_that_is_loading_is_not_ready_and_one_that_refuses_is() {
        assert!(not_ready("LOADING Redis is loading the dataset in memory"));
        assert!(!not_ready("ERR unknown command"));
    }
}
