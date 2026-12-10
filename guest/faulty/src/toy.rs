//! The toy database: a server that keeps a list of numbered writes in one file, and the
//! client that tests it.
//!
//! **The server** listens on a TCP port and takes lines. `PUT n` appends write number
//! `n` to its file, as a record of sixteen bytes, and answers `OK n`. `LAST` answers with
//! the number of the last write the file holds. When it starts, the server reads the
//! file, keeps the records at its beginning that are whole and in order, and cuts off
//! whatever follows them: a record that a power cut left half written.
//!
//! **Its promise** is the one every database makes: a write that was acknowledged is
//! still there, whatever happens next. A file's bytes are safe from a power cut only
//! after `fsync`, so the order of two lines decides whether the promise holds:
//!
//! - [`Sync::Before`]: write, `fsync`, then answer. This server keeps its promise.
//! - [`Sync::After`]: write, answer, then `fsync`. This one is **the bug**. Between the
//!   answer and the end of the `fsync` the client has an acknowledgement for bytes that
//!   are in the kernel's memory, or in the disk's own cache, and nowhere else. A power
//!   cut in that window loses them. Nothing else ever shows the difference: the two
//!   servers answer the same to every request, and the buggy one is a little faster.
//!
//! **The client** sends `PUT 1`, `PUT 2` and so on, one at a time, and leaves the number
//! of each acknowledged write with the monitor, which is the notebook of a client on
//! another machine: it outlasts a power cut of this one. Whenever it connects, the first
//! time and after every loss of the connection or the power, it asks `LAST` and checks
//! the promise: the file must hold every write it has an acknowledgement for. Then it
//! goes on from where the file ends, until the file holds all the writes it was asked
//! to make.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::time::Duration;

use detvm_guest_dst::Dst;

/// The server's TCP port.
pub const PORT: u16 = 7000;
/// How many bytes one write takes in the file.
pub const RECORD: usize = 16;
/// The second half of a record is its number with these bits turned over, so that a
/// record of zeroes, or of half another record, is not taken for a write.
const MARK: u64 = 0x6465_7476_6d5f_6d39;
/// The property the client checks, as the monitor's journal names it.
pub const PROPERTY: &str = "every write the server acknowledged is in its file";
/// The slot of the monitor's the client keeps the last acknowledged write's number in.
const SLOT: u8 = 0;
/// How long the client keeps trying to reach the server, and how long it waits for one
/// answer before it takes the connection for lost.
const PATIENCE: Duration = Duration::from_secs(30);
/// How long the client sleeps between two tries to connect.
const TRY_EVERY: Duration = Duration::from_millis(1);

/// When the server makes a write durable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sync {
    /// Before it answers: the promise holds.
    Before,
    /// After it answers: the bug.
    After,
}

/// Write number `number` as the file holds it.
#[must_use]
pub fn record(number: u64) -> [u8; RECORD] {
    let mut record = [0; RECORD];
    record[..8].copy_from_slice(&number.to_le_bytes());
    record[8..].copy_from_slice(&(number ^ MARK).to_le_bytes());
    record
}

/// How many writes a file's bytes begin with: records that are whole, and numbered 1, 2,
/// 3 and so on. Whatever comes after the last such record does not count.
#[must_use]
pub fn sound_records(bytes: &[u8]) -> u64 {
    let mut sound = 0;
    for found in bytes.chunks_exact(RECORD) {
        if found != record(sound + 1) {
            break;
        }
        sound += 1;
    }
    sound
}

/// Serves one connection until its other end closes it. `last` is the number of the
/// last write in `file`.
fn serve(stream: TcpStream, file: &mut File, last: &mut u64, sync: Sync) -> io::Result<()> {
    // An answer is one short line, and the client waits for it: it must not sit in the
    // kernel until there is more to send.
    stream.set_nodelay(true)?;
    let mut lines = BufReader::new(stream.try_clone()?);
    let mut answers = stream;
    let mut line = String::new();
    loop {
        line.clear();
        if lines.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let mut words = line.split_whitespace();
        match (words.next(), words.next().and_then(|number| number.parse::<u64>().ok())) {
            (Some("LAST"), _) => answers.write_all(format!("LAST {last}\n").as_bytes())?,
            (Some("PUT"), Some(number)) if number == *last + 1 => {
                let acknowledged = format!("OK {number}\n");
                file.write_all(&record(number)).map_err(gives_up)?;
                match sync {
                    Sync::Before => {
                        file.sync_data().map_err(gives_up)?;
                        answers.write_all(acknowledged.as_bytes())?;
                    }
                    Sync::After => {
                        answers.write_all(acknowledged.as_bytes())?;
                        file.sync_data().map_err(gives_up)?;
                    }
                }
                *last = number;
            }
            // Not the next write: the client has lost count, and asks LAST to find it.
            _ => answers.write_all(format!("ERR {}\n", *last + 1).as_bytes())?,
        }
    }
}

/// A server whose file cannot be written gives up for good, as a database does: after a
/// failed `fsync` nothing the kernel says about the file can be trusted.
fn gives_up(error: io::Error) -> io::Error {
    println!("FAULTY: the server's file could not be written, and the server gives up: {error}");
    std::process::exit(i32::from(crate::BROKEN))
}

/// The server. Never returns unless something fails.
pub fn server(port: u16, path: &str, sync: Sync) -> io::Result<()> {
    let mut file = OpenOptions::new().read(true).append(true).create(true).open(path)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let mut last = sound_records(&bytes);
    let sound = last * RECORD as u64;
    if bytes.len() as u64 != sound {
        println!("FAULTY: the server's file ends in bytes that are no write, and they are cut off");
        file.set_len(sound)?;
    }
    // The file's own entry in its directory has to be as durable as its bytes.
    file.sync_all()?;
    if let Some(dir) = Path::new(path).parent() {
        File::open(dir)?.sync_all()?;
    }

    let listener = TcpListener::bind(("0.0.0.0", port))?;
    // A connection that cannot be taken, or that breaks, is the client's to make again.
    for stream in listener.incoming().flatten() {
        let _ = serve(stream, &mut file, &mut last, sync);
    }
    Ok(())
}

/// Connects to the server, trying again for as long as [`PATIENCE`]: after a kill or a
/// power cut the server takes a while to be back.
fn connect(server: &str) -> io::Result<TcpStream> {
    let mut waited = Duration::ZERO;
    loop {
        match TcpStream::connect(server) {
            Ok(stream) => {
                stream.set_nodelay(true)?;
                stream.set_read_timeout(Some(PATIENCE))?;
                return Ok(stream);
            }
            Err(error) if waited >= PATIENCE => return Err(error),
            Err(_) => {
                std::thread::sleep(TRY_EVERY);
                waited += TRY_EVERY;
            }
        }
    }
}

/// Sends one line and reads the answer: its word and its number.
fn ask(
    stream: &mut TcpStream,
    lines: &mut BufReader<TcpStream>,
    request: &str,
) -> io::Result<(String, u64)> {
    stream.write_all(request.as_bytes())?;
    let mut line = String::new();
    if lines.read_line(&mut line)? == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let mut words = line.split_whitespace();
    let word = words.next().unwrap_or_default().to_owned();
    let number = words
        .next()
        .and_then(|number| number.parse().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "an answer with no number"))?;
    Ok((word, number))
}

/// The client. Returns the test's exit code: 0 when the server's file holds `ops` writes
/// and never lacked one that was acknowledged, 1 when it did.
pub fn client(server: &str, ops: u64) -> io::Result<u8> {
    let mut dst = Dst::open()?;
    let boots = dst.boots()?;
    let kept = dst.kept(SLOT)?;
    let mut acknowledged = <[u8; 8]>::try_from(kept.as_slice()).map_or(0, u64::from_le_bytes);
    let mut connections = 0u64;
    let mut slowest = Duration::ZERO;

    let last = 'connected: loop {
        let mut stream = connect(server)?;
        let mut lines = BufReader::new(stream.try_clone()?);
        connections += 1;
        let Ok((_, last)) = ask(&mut stream, &mut lines, "LAST\n") else { continue };

        // The promise, checked every time the client finds the server again.
        let held = last >= acknowledged;
        dst.assert(held, PROPERTY)?;
        if !held {
            println!(
                "FAULTY: the server acknowledged write {acknowledged}, and its file ends at \
                 write {last} (boot {boots}, connection {connections})"
            );
            return Ok(1);
        }

        for number in last + 1..=ops {
            let asked = crate::now();
            let answer = ask(&mut stream, &mut lines, &format!("PUT {number}\n"));
            slowest = slowest.max(asked.elapsed());
            match answer {
                Ok((word, answered)) if word == "OK" && answered == number => {
                    acknowledged = acknowledged.max(number);
                    dst.keep(SLOT, &acknowledged.to_le_bytes())?;
                }
                // The connection is gone, or the server counts otherwise: find it again.
                _ => continue 'connected,
            }
        }
        match ask(&mut stream, &mut lines, "LAST\n") {
            Ok((_, last)) => break last,
            Err(_) => continue,
        }
    };

    let complete = last >= ops;
    dst.assert(complete, "the server's file holds every write at the end")?;
    println!(
        "FAULTY: client: the file holds {last} of {ops} writes, {acknowledged} were \
         acknowledged, over {connections} connection(s), in boot {boots}. The slowest \
         answer came after {} us",
        slowest.as_micros()
    );
    Ok(u8::from(!complete))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file_of(numbers: &[u64]) -> Vec<u8> {
        numbers.iter().flat_map(|number| record(*number)).collect()
    }

    #[test]
    fn a_file_holds_the_writes_it_begins_with_in_order() {
        assert_eq!(sound_records(&[]), 0);
        assert_eq!(sound_records(&file_of(&[1, 2, 3])), 3);
        // A gap, a repeat and a wrong start end the count.
        assert_eq!(sound_records(&file_of(&[1, 2, 4])), 2);
        assert_eq!(sound_records(&file_of(&[1, 1, 2])), 1);
        assert_eq!(sound_records(&file_of(&[2, 3])), 0);
    }

    #[test]
    fn a_record_that_a_power_cut_left_half_written_is_no_write() {
        let mut bytes = file_of(&[1, 2, 3]);
        // The last record lost its second half, then all but one byte.
        bytes.truncate(2 * RECORD + 8);
        assert_eq!(sound_records(&bytes), 2);
        bytes.truncate(2 * RECORD + 1);
        assert_eq!(sound_records(&bytes), 2);
        // Zeroes where a record should be: a file that grew before its bytes arrived.
        let mut bytes = file_of(&[1, 2]);
        bytes.extend_from_slice(&[0; RECORD]);
        assert_eq!(sound_records(&bytes), 2);
        // The number alone, with the wrong second half.
        let mut bytes = file_of(&[1]);
        bytes.extend_from_slice(&2u64.to_le_bytes());
        bytes.extend_from_slice(&2u64.to_le_bytes());
        assert_eq!(sound_records(&bytes), 1);
    }
}
