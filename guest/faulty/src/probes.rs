//! The probes: small programs that do one simple thing, measure it, and say what they
//! saw. Each one shows a kind of fault from the inside of the guest.
//!
//! - [`echo`] and [`net`]: numbered datagrams to another node and back. Lost answers,
//!   answers that come twice, answers out of order and slow answers are counted.
//! - [`disk`]: writes, reads and flushes on a disk, past the kernel's cache. The ones
//!   that fail are counted, and the slowest is timed.
//! - [`torn`]: one block of a disk written over and over, each time whole. After a power
//!   cut the probe reads the block and says whether it is whole, or the first sectors of
//!   one write on top of another.
//! - [`clock`]: the same computation timed again and again, by the guest's clock. A clock
//!   that runs fast or jumps makes the computation look slow.
//! - [`hog`]: a program that holds memory, for a limit to be put on.
//!
//! Every probe writes one line to the console that starts with `FAULTY:` and holds its
//! numbers.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::hint::black_box;
use std::io;
use std::net::UdpSocket;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::time::{Duration, Instant};

use detvm_guest_dst::Dst;

use crate::now;

/// The UDP port of [`echo`].
pub const ECHO_PORT: u16 = 7001;
/// The size of a disk's sector, in bytes: what a disk writes whole or not at all.
pub const SECTOR: usize = 512;
/// The size of the blocks [`disk`] writes.
const BLOCK: usize = 4096;
/// Memory is handed to the kernel for a disk request at addresses that are multiples of
/// this.
const ALIGN: usize = 4096;

/// The date on the guest's clock: the monitor's too, from the board's calendar chip at
/// boot and the virtual clock since.
#[allow(clippy::disallowed_methods)]
fn date() -> std::time::SystemTime {
    std::time::SystemTime::now()
}

fn micros(time: Duration) -> u64 {
    u64::try_from(time.as_micros()).unwrap_or(u64::MAX)
}

/// The flag that opens a disk past the kernel's cache, so that every read and write is
/// a request to the disk, and an error of the disk's is the call's error.
#[cfg(target_os = "linux")]
const DIRECT: i32 = libc::O_DIRECT;
/// Elsewhere there is no such disk to open: the program builds, and is for a guest.
#[cfg(not(target_os = "linux"))]
const DIRECT: i32 = 0;

/// Memory for one disk request: `len` bytes that begin at a multiple of [`ALIGN`].
struct Aligned {
    bytes: Vec<u8>,
    start: usize,
    len: usize,
}

impl Aligned {
    fn new(len: usize) -> Self {
        let bytes = vec![0; len + ALIGN];
        let start = bytes.as_ptr().align_offset(ALIGN);
        Self { bytes, start, len }
    }

    fn get(&self) -> &[u8] {
        &self.bytes[self.start..self.start + self.len]
    }

    fn get_mut(&mut self) -> &mut [u8] {
        &mut self.bytes[self.start..self.start + self.len]
    }
}

fn open_direct(device: &str) -> io::Result<File> {
    OpenOptions::new().read(true).write(true).custom_flags(DIRECT).open(device)
}

/// Sends every datagram it gets back to where it came from. Never returns.
pub fn echo(port: u16) -> io::Result<()> {
    let socket = UdpSocket::bind(("0.0.0.0", port))?;
    let mut datagram = [0; 64];
    loop {
        if let Ok((len, from)) = socket.recv_from(&mut datagram) {
            // An answer that cannot be sent is a lost answer, which the probe counts.
            let _ = socket.send_to(&datagram[..len], from);
        }
    }
}

/// What [`net`] saw.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NetSeen {
    /// Datagrams sent.
    pub sent: u64,
    /// Datagrams that could not be sent: the kernel knew no way to the other node.
    pub unsent: u64,
    /// Datagrams with at least one answer.
    pub answered: u64,
    /// Datagrams with more than one answer.
    pub twice: u64,
    /// Answers that came after the answer to a later datagram.
    pub out_of_order: u64,
    /// The longest time from a datagram to its first answer, in microseconds.
    pub slowest_us: u64,
}

/// The books [`net`] keeps while it runs.
#[derive(Default)]
struct NetBooks {
    seen: NetSeen,
    /// How many answers each datagram has had.
    answers: BTreeMap<u64, u64>,
    /// The highest number that has been answered.
    highest: Option<u64>,
}

impl NetBooks {
    /// An answer to datagram `number` came, `after` its sending.
    fn answer(&mut self, number: u64, after: Duration) {
        let answers = self.answers.entry(number).or_insert(0);
        *answers += 1;
        match *answers {
            1 => {
                self.seen.answered += 1;
                self.seen.slowest_us = self.seen.slowest_us.max(micros(after));
                if self.highest.is_some_and(|highest| number < highest) {
                    self.seen.out_of_order += 1;
                }
                self.highest = self.highest.max(Some(number));
            }
            2 => self.seen.twice += 1,
            _ => {}
        }
    }
}

/// Sends numbered datagrams to an [`echo`] and counts what comes back: `rounds` rounds,
/// `burst` datagrams at once in each, a round every `every_us` microseconds.
pub fn net(to: &str, rounds: u64, burst: u64, every_us: u64) -> io::Result<()> {
    let socket = UdpSocket::bind("0.0.0.0:0")?;
    let mut datagram = [0u8; 64];
    let started = now();
    let stamp = |number: u64| {
        let mut bytes = [0u8; 16];
        bytes[..8].copy_from_slice(&number.to_le_bytes());
        bytes[8..].copy_from_slice(&micros(started.elapsed()).to_le_bytes());
        bytes
    };

    // First the echo has to be there: it is another node, and starts when it starts.
    // Number 0 is asked until it is answered, and is not counted.
    socket.set_read_timeout(Some(Duration::from_millis(1)))?;
    let mut tries = 0;
    loop {
        let _ = socket.send_to(&stamp(0), to);
        if socket.recv_from(&mut datagram).is_ok() {
            break;
        }
        tries += 1;
        if tries > 30_000 {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "no echo answered"));
        }
    }

    let mut books = NetBooks::default();
    let every = Duration::from_micros(every_us.max(1));
    let mut take = |socket: &UdpSocket, books: &mut NetBooks, until: Instant| {
        loop {
            let left = until.saturating_duration_since(now());
            if left.is_zero() || socket.set_read_timeout(Some(left)).is_err() {
                return;
            }
            let Ok((len, _)) = socket.recv_from(&mut datagram) else { return };
            if len == 16 {
                let number = u64::from_le_bytes(datagram[..8].try_into().unwrap_or_default());
                let sent_us = u64::from_le_bytes(datagram[8..16].try_into().unwrap_or_default());
                if number > 0 {
                    let after = micros(started.elapsed()).saturating_sub(sent_us);
                    books.answer(number, Duration::from_micros(after));
                }
            }
        }
    };
    let mut number = 0;
    for round in 0..rounds {
        for _ in 0..burst {
            number += 1;
            books.seen.sent += 1;
            if socket.send_to(&stamp(number), to).is_err() {
                books.seen.unsent += 1;
            }
        }
        let until = started + every * u32::try_from(round + 1).unwrap_or(u32::MAX);
        take(&socket, &mut books, until);
    }
    // Answers that were held up get a while longer.
    take(&socket, &mut books, now() + Duration::from_millis(50));

    let seen = books.seen;
    println!(
        "FAULTY: net: {} datagrams sent ({} could not be), {} answered, {} answered twice, \
         {} answers out of order, slowest answer after {} us",
        seen.sent, seen.unsent, seen.answered, seen.twice, seen.out_of_order, seen.slowest_us
    );
    Ok(())
}

/// Writes blocks to a disk, reads them back and flushes, past the kernel's cache, and
/// counts what fails: `ops` blocks, one every `every_us` microseconds.
pub fn disk(device: &str, ops: u64, every_us: u64) -> io::Result<()> {
    let file = open_direct(device)?;
    let mut block = Aligned::new(BLOCK);
    let mut back = Aligned::new(BLOCK);
    let (mut write_failed, mut read_failed, mut flush_failed, mut wrong) = (0u64, 0u64, 0u64, 0u64);
    let (mut flushes, mut slowest_us) = (0u64, 0u64);
    for op in 0..ops {
        let offset = (op % 256) * BLOCK as u64;
        for (at, byte) in block.get_mut().iter_mut().enumerate() {
            *byte = (op as usize).wrapping_mul(31).wrapping_add(at) as u8;
        }
        let started = now();
        let written = file.write_all_at(block.get(), offset).is_ok();
        slowest_us = slowest_us.max(micros(started.elapsed()));
        write_failed += u64::from(!written);
        match file.read_exact_at(back.get_mut(), offset) {
            // A block whose write failed may hold anything.
            Ok(()) => wrong += u64::from(written && back.get() != block.get()),
            Err(_) => read_failed += 1,
        }
        if op % 16 == 15 {
            flushes += 1;
            flush_failed += u64::from(file.sync_data().is_err());
        }
        std::thread::sleep(Duration::from_micros(every_us));
    }
    println!(
        "FAULTY: disk: {ops} writes of which {write_failed} failed, {ops} reads of which \
         {read_failed} failed and {wrong} gave other bytes than were written, {flushes} \
         flushes of which {flush_failed} failed, slowest write {slowest_us} us"
    );
    Ok(())
}

/// One sector of write number `generation`: the number and the sector's place in the
/// block, over and over.
#[must_use]
pub fn sector(generation: u64, place: u64) -> [u8; SECTOR] {
    let mut sector = [0; SECTOR];
    for pair in sector.chunks_exact_mut(16) {
        pair[..8].copy_from_slice(&generation.to_le_bytes());
        pair[8..].copy_from_slice(&place.to_le_bytes());
    }
    sector
}

/// What a block holds, read back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    /// Every sector is of the same write. 0 is a block that was never written.
    Whole(u64),
    /// The first `sectors` sectors are of write `newer`, and the rest of write `older`:
    /// a write that the disk had begun and did not finish.
    Torn {
        /// How many sectors the unfinished write got to.
        sectors: usize,
        /// The unfinished write.
        newer: u64,
        /// The write underneath.
        older: u64,
    },
    /// Anything else, in words. No disk should do this.
    Wrong(String),
}

/// Reads what a block holds from its bytes.
#[must_use]
pub fn block_of(bytes: &[u8]) -> Block {
    let mut generations = Vec::new();
    for (place, found) in bytes.chunks_exact(SECTOR).enumerate() {
        if found.iter().all(|byte| *byte == 0) {
            generations.push(0);
            continue;
        }
        let generation = u64::from_le_bytes(found[..8].try_into().unwrap_or_default());
        if found != sector(generation, place as u64) {
            return Block::Wrong(format!("sector {place} is not one write's sector, whole"));
        }
        generations.push(generation);
    }
    let Some(&first) = generations.first() else { return Block::Wrong("no sector".to_owned()) };
    let sectors = generations.iter().take_while(|generation| **generation == first).count();
    match generations.get(sectors) {
        None => Block::Whole(first),
        Some(&older) if generations[sectors..].iter().all(|generation| *generation == older) => {
            if first > older {
                Block::Torn { sectors, newer: first, older }
            } else {
                Block::Wrong(format!(
                    "the first {sectors} sectors are of write {first}, and the rest of the \
                     later write {older}"
                ))
            }
        }
        Some(_) => Block::Wrong("the sectors are of more than two writes".to_owned()),
    }
}

/// Writes one block of `sectors` sectors over and over, each time whole and with the
/// next number, until the power is cut, or `writes` times. In the boot after a power cut
/// it reads the block and says what it holds. Returns the exit code.
pub fn torn(device: &str, sectors: u64, writes: u64) -> io::Result<u8> {
    let mut dst = Dst::open()?;
    let file = open_direct(device)?;
    let sectors = usize::try_from(sectors.max(2)).unwrap_or(2);
    let mut block = Aligned::new(sectors * SECTOR);

    if dst.boots()? > 0 {
        file.read_exact_at(block.get_mut(), 0)?;
        let found = block_of(block.get());
        let sound = !matches!(found, Block::Wrong(_));
        dst.assert(sound, "a block after a power cut is one write, or one write begun on another")?;
        match found {
            Block::Whole(generation) => {
                dst.log("after the power cut the block is whole")?;
                println!("FAULTY: torn: whole: all {sectors} sectors are of write {generation}");
            }
            Block::Torn { sectors: first, newer, older } => {
                dst.log("after the power cut the block is torn: a write that was begun, on top of an older one")?;
                println!(
                    "FAULTY: torn: TORN: the first {first} of {sectors} sectors are of write \
                     {newer}, and the rest of write {older}"
                );
            }
            Block::Wrong(why) => println!("FAULTY: torn: WRONG: {why}"),
        }
        return Ok(u8::from(!sound));
    }

    for generation in 1..=writes {
        for (place, found) in block.get_mut().chunks_exact_mut(SECTOR).enumerate() {
            found.copy_from_slice(&sector(generation, place as u64));
        }
        // No flush, ever: whether the disk still has a write in its cache, or under way,
        // when the power goes is what this probe is about.
        file.write_all_at(block.get(), 0)?;
    }
    println!("FAULTY: torn: {writes} writes, and the power was never cut");
    Ok(0)
}

/// Times one computation, `spin` steps long, again and again for `for_ms` milliseconds
/// of the guest's clock, and says how long the computation took by that clock.
pub fn clock(for_ms: u64, spin: u64) {
    let started = now();
    let wall = date();
    let mut took: Vec<u64> = Vec::new();
    while started.elapsed() < Duration::from_millis(for_ms) {
        let before = now();
        let mut sum = 0u64;
        for step in 0..spin {
            sum = black_box(sum.wrapping_mul(31).wrapping_add(step));
        }
        black_box(sum);
        took.push(micros(before.elapsed()));
    }
    took.sort_unstable();
    let at = |percent: usize| took.get((took.len().saturating_sub(1)) * percent / 100).copied();
    let wall_ms = wall.elapsed().map_or(0, |elapsed| elapsed.as_millis());
    println!(
        "FAULTY: clock: {} computations of {spin} steps. By the guest's clock one took {} us \
         at least, {} us in the middle and {} us at most. The clock moved {} ms, and the date \
         {wall_ms} ms",
        took.len(),
        at(0).unwrap_or(0),
        at(50).unwrap_or(0),
        at(100).unwrap_or(0),
        started.elapsed().as_millis(),
    );
}

/// Holds `mib` MiB of memory and keeps writing to all of it. Never returns: it runs
/// until it is ended.
///
/// The memory is asked for a MiB at a time and written to at once, so that a machine
/// with less than `mib` to give runs out of memory in the middle, and does not refuse
/// the whole of it at the start.
pub fn hog(mib: u64) -> ! {
    let mut memory: Vec<Vec<u8>> = Vec::new();
    for _ in 0..mib {
        let mut piece = vec![0u8; 1 << 20];
        for page in piece.chunks_mut(4096) {
            page[0] = 1;
        }
        memory.push(piece);
    }
    println!("FAULTY: hog: holding {mib} MiB");
    let mut pass = 1u8;
    loop {
        pass = pass.wrapping_add(1);
        for page in memory.iter_mut().flat_map(|piece| piece.chunks_mut(4096)) {
            page[0] = pass;
        }
        black_box(&memory);
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(generations: &[u64]) -> Vec<u8> {
        generations
            .iter()
            .enumerate()
            .flat_map(|(place, generation)| match generation {
                0 => [0; SECTOR],
                _ => sector(*generation, place as u64),
            })
            .collect()
    }

    #[test]
    fn a_block_of_one_write_is_whole_and_so_is_one_never_written() {
        assert_eq!(block_of(&block(&[7, 7, 7, 7])), Block::Whole(7));
        assert_eq!(block_of(&block(&[0, 0, 0, 0])), Block::Whole(0));
    }

    #[test]
    fn the_first_sectors_of_a_later_write_on_an_older_one_is_a_torn_block() {
        assert_eq!(
            block_of(&block(&[9, 9, 9, 8, 8, 8, 8, 8])),
            Block::Torn { sectors: 3, newer: 9, older: 8 }
        );
        // On a block that was never written, too.
        assert_eq!(block_of(&block(&[1, 0, 0, 0])), Block::Torn { sectors: 1, newer: 1, older: 0 });
        // The writes underneath need not be the one before: later ones may be lost whole.
        assert_eq!(block_of(&block(&[9, 9, 4, 4])), Block::Torn { sectors: 2, newer: 9, older: 4 });
    }

    #[test]
    fn what_no_disk_should_do_is_called_wrong() {
        // An older write's sectors first.
        assert!(matches!(block_of(&block(&[8, 8, 9, 9])), Block::Wrong(_)));
        // Three writes in one block.
        assert!(matches!(block_of(&block(&[9, 8, 7, 7])), Block::Wrong(_)));
        // A sector in the wrong place.
        let mut bytes = block(&[5, 5, 5, 5]);
        let moved = sector(5, 3);
        bytes[SECTOR..2 * SECTOR].copy_from_slice(&moved);
        assert!(matches!(block_of(&bytes), Block::Wrong(_)));
        // A sector that is half of one write and half of another.
        let mut bytes = block(&[5, 5, 5, 5]);
        bytes[SECTOR..SECTOR + 256].copy_from_slice(&sector(6, 1)[..256]);
        assert!(matches!(block_of(&bytes), Block::Wrong(_)));
    }

    #[test]
    fn answers_are_counted_once_twice_and_out_of_order() {
        let mut books = NetBooks::default();
        let ms = Duration::from_millis;
        books.answer(1, ms(1));
        books.answer(3, ms(2));
        books.answer(2, ms(9));
        books.answer(3, ms(4));
        books.answer(3, ms(5));
        books.answer(4, ms(1));
        let seen = books.seen;
        assert_eq!((seen.answered, seen.twice, seen.out_of_order), (4, 1, 1));
        assert_eq!(seen.slowest_us, 9_000);
    }

    #[test]
    fn memory_for_a_disk_request_begins_at_a_multiple_of_its_alignment() {
        for len in [512, 4096, 32 * 1024] {
            let mut memory = Aligned::new(len);
            assert_eq!(memory.get().as_ptr() as usize % ALIGN, 0);
            assert_eq!(memory.get_mut().len(), len);
        }
    }
}
