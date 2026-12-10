//! The disk: a virtio block device.
//!
//! A request is one chain: a header that says what to do and at which sector, the data,
//! and one byte for the device's verdict. The device has one queue.
//!
//! **What happens when.** The work on the disk's content is done the moment the guest
//! announces the request, in the order the requests arrive: a write is on the disk then,
//! and a read gets what the disk holds then. The *answer* reaches the guest later, as an
//! event of the board at a time worked out here: when the disk is free, plus how long
//! this request takes. That time comes from the run's seed, so it is the same in every run
//! with that seed and another with another. The disk serves one request at a time, in
//! order, like a queue at a counter.
//!
//! Nothing here waits for anything real. The file behind the disk was read before the run,
//! and what the run writes stays in memory ([`Disk`]).
//!
//! **A flush is done when its answer is.** A write is in the disk's cache from the moment
//! it is taken ([`crate::disk`]). A flush is about the writes that were taken before it,
//! and those are durable at the moment the flush's answer reaches the guest, not before:
//! until then the disk is still at it, and a power cut may find any of them missing.
//!
//! **Faults** (milestone M9). While a fault is on, a share of the reads and writes fail,
//! or every write does, or every request takes several times as long: see
//! [`Block::set_fault`]. A request that fails does nothing to the disk's content, and the
//! guest gets the device's one word for it, an I/O error. Which requests fail comes from
//! the run's seed, from a row of numbers of its own that nothing draws from while no
//! fault is on.
//!
//! **A power cut** ([`Block::power_cut`]) gives every write that is not durable its fate
//! from that same row. The write the disk was working on, the oldest one it had not
//! answered, may be torn. The device comes back as it is at power-on.

use std::collections::VecDeque;

use detvm_core::faults::DiskFault;
use detvm_core::memory::Memory;
use detvm_core::{Seed, StateBytes, Stream};

use super::Transport;
use super::queue::{Broken, Chain};
use crate::disk::{Cut, Disk, Fate, SECTOR};

/// virtio's number for a block device.
const DEVICE_ID: u32 = 2;
/// Feature: the device says how many buffers a request may have.
const SEG_MAX: u64 = 1 << 2;
/// Feature: the device has a command that makes everything written so far durable. A
/// kernel sends it for `fsync`.
const FLUSH: u64 = 1 << 9;
/// The most data buffers one request may have.
const SEGMENTS: u32 = 126;

/// Request types (specification, section 5.2.6).
mod request {
    pub const READ: u32 = 0;
    pub const WRITE: u32 = 1;
    pub const FLUSH: u32 = 4;
    pub const GET_ID: u32 = 8;
}

/// The device's verdicts.
mod verdict {
    pub const OK: u8 = 0;
    pub const ERROR: u8 = 1;
    pub const UNSUPPORTED: u8 = 2;
}

/// A request's header: type, a reserved word, and the sector.
const HEADER_LEN: usize = 16;
/// The length of the name a disk gives itself.
const ID_LEN: usize = 20;

/// How long a read or a write takes, in nanoseconds: at least the first number, and less
/// than the two together. Which, the seed decides.
pub const TRANSFER_NS: (u64, u64) = (20_000, 80_000);
/// How long making the disk's content durable takes: the same two numbers for a flush.
pub const FLUSH_NS: (u64, u64) = (100_000, 900_000);
/// How long a request takes that touches no data, such as asking the disk for its name.
const OTHER_NS: u64 = 1_000;

/// What a request did to the disk, as far as its answer and a power cut care.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Did {
    /// Nothing that lasts: a read, a request that failed, a question.
    Nothing,
    /// A write, which is in the disk's cache under this number.
    Wrote(u64),
    /// A flush of every write below this mark: see [`Disk::mark`].
    Flushed(u64),
}

/// An answer on its way to the guest.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Answer {
    /// Its number among this disk's requests.
    serial: u64,
    /// The request it answers.
    chain: Chain,
    /// What goes into the buffers the device may write: the data, then the verdict.
    bytes: Vec<u8>,
    /// What the request did.
    did: Did,
}

/// The faults that are on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Faults {
    /// How many of a hundred reads and writes fail.
    errors: u8,
    /// How many times as long every request takes. Zero and one are both "as long as
    /// ever".
    slow: u64,
    /// Whether every write fails.
    full: bool,
}

/// How many requests of each kind a disk has served.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Served {
    /// Reads.
    pub reads: u64,
    /// Writes.
    pub writes: u64,
    /// Flushes.
    pub flushes: u64,
    /// Requests the device answered with an error or did not know.
    pub refused: u64,
    /// Of those, the reads and writes that failed because a fault was on.
    pub faulted: u64,
    /// Bytes read.
    pub bytes_read: u64,
    /// Bytes written.
    pub bytes_written: u64,
}

/// A request the device has taken: when its answer is due, and the number to complete it
/// by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Due {
    /// The request's number: hand it to [`Block::complete`].
    pub serial: u64,
    /// The virtual time its answer reaches the guest.
    pub at_ns: u64,
}

/// One disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    /// The device's registers and its one queue.
    pub transport: Transport,
    /// What is on the disk.
    pub disk: Disk,
    /// Which of the machine's disks this is, counting from zero.
    index: usize,
    /// Where each request's duration comes from.
    durations: Stream,
    /// The virtual time at which the disk is done with everything it has taken.
    free_at_ns: u64,
    /// The answers still to be delivered, oldest first.
    waiting: VecDeque<Answer>,
    /// The number the next request gets.
    next_serial: u64,
    served: Served,
    /// The faults that are on.
    faults: Faults,
    /// Where the fates come from: which requests fail under a fault, and what a power
    /// cut keeps.
    fates: Stream,
}

impl Block {
    /// The row of durations of disk `index` under `seed`. Each disk has its own, so adding
    /// a disk changes no other's.
    fn durations(index: usize, seed: Seed) -> Stream {
        Stream::new(seed, &format!("detvm 2026: how long the requests of disk {index} take"))
    }

    /// The row of fates of disk `index` under `seed`: see [`Block::fates`].
    fn fates(index: usize, seed: Seed) -> Stream {
        Stream::new(seed, &format!("detvm 2026: the fates of disk {index} under a fault"))
    }

    /// From here on the requests take as long as `seed` says, from its first draw, and
    /// faults fall as it says. For a branch of a run.
    pub fn reseed(&mut self, seed: Seed) {
        self.durations = Self::durations(self.index, seed);
        self.fates = Self::fates(self.index, seed);
    }

    /// Disk number `index` of a machine, holding `disk`. How long its requests take is
    /// drawn from `seed`.
    #[must_use]
    pub fn new(index: usize, disk: Disk, seed: Seed) -> Self {
        Self {
            transport: Transport::new(DEVICE_ID, SEG_MAX | FLUSH, 1),
            disk,
            index,
            durations: Self::durations(index, seed),
            free_at_ns: 0,
            waiting: VecDeque::new(),
            next_serial: 0,
            served: Served::default(),
            faults: Faults::default(),
            fates: Self::fates(index, seed),
        }
    }

    /// Turns a fault on. A second fault of the same kind takes the place of the first.
    pub fn set_fault(&mut self, fault: DiskFault) {
        match fault {
            DiskFault::Errors { percent } => self.faults.errors = percent.min(100),
            DiskFault::Slow { times } => self.faults.slow = times,
            DiskFault::Full => self.faults.full = true,
        }
    }

    /// Turns a kind of fault off: the kind `fault` is of.
    pub fn clear_fault(&mut self, fault: DiskFault) {
        match fault {
            DiskFault::Errors { .. } => self.faults.errors = 0,
            DiskFault::Slow { .. } => self.faults.slow = 0,
            DiskFault::Full => self.faults.full = false,
        }
    }

    /// The power is gone. Every write that was not durable gets its fate, and the device
    /// is what it is at power-on: no driver, no request under way. What it counted, the
    /// faults that are on and the rows it draws from go on.
    ///
    /// The fates, from the disk's row of them. One number first decides how the cut goes
    /// for the cache as a whole: one time in four nothing of it survives, one time in
    /// four all of it does, and otherwise each write survives or not by a number of its
    /// own. The write the disk was working on is on its own in every case: it is the
    /// oldest request without an answer, when that is a write. It is lost, whole, or
    /// torn after some of its sectors, each as likely as the others.
    pub fn power_cut(&mut self) -> Cut {
        let working_on = match self.waiting.front().map(|answer| answer.did) {
            Some(Did::Wrote(number)) => Some(number),
            _ => None,
        };
        let fates = &mut self.fates;
        let whole = fates.below(4);
        let cut = self.disk.power_cut(|write| {
            if Some(write.number) == working_on {
                return match fates.below(3) {
                    0 => Fate::Lost,
                    1 => Fate::Kept,
                    // A write of one sector cannot be torn: a sector is written or not.
                    _ if write.sectors < 2 => Fate::Lost,
                    _ => Fate::Torn { sectors: 1 + fates.below(write.sectors - 1) },
                };
            }
            match whole {
                0 => Fate::Lost,
                1 => Fate::Kept,
                _ if fates.below(2) == 0 => Fate::Lost,
                _ => Fate::Kept,
            }
        });
        self.transport = Transport::new(DEVICE_ID, SEG_MAX | FLUSH, 1);
        self.waiting.clear();
        self.free_at_ns = 0;
        cut
    }

    /// How many requests of each kind the disk has served.
    #[must_use]
    pub fn served(&self) -> Served {
        self.served
    }

    /// The device's own configuration, read byte by byte from `offset`: the disk's size in
    /// sectors, then the most bytes and the most buffers of one request.
    pub fn config(&self, offset: u64, data: &mut [u8]) {
        let mut config = [0u8; 16];
        config[..8].copy_from_slice(&(self.disk.len() / SECTOR).to_le_bytes());
        // Bytes 8 to 11: the most bytes in one buffer. Zero: no such limit is announced.
        config[12..].copy_from_slice(&SEGMENTS.to_le_bytes());
        for (at, byte) in (offset..).zip(data.iter_mut()) {
            *byte = usize::try_from(at).ok().and_then(|at| config.get(at)).copied().unwrap_or(0);
        }
    }

    /// The driver put requests on the queue at virtual time `now_ns`. Each is carried out
    /// on the disk's content now, and its answer is due at the time returned for it.
    /// `delay_ns` is asked once per request for nanoseconds to add: zero, unless a leak is
    /// planted.
    pub fn notify(
        &mut self,
        memory: &dyn Memory,
        now_ns: u64,
        delay_ns: &mut dyn FnMut() -> u64,
    ) -> Vec<Due> {
        let mut due = Vec::new();
        loop {
            match self.transport.queues[0].take(memory) {
                Ok(Some(chain)) => match self.carry_out(&chain, memory) {
                    Ok((bytes, takes_ns, did)) => {
                        let serial = self.next_serial;
                        self.next_serial += 1;
                        let start_ns = self.free_at_ns.max(now_ns);
                        let takes_ns = takes_ns.saturating_mul(self.faults.slow.max(1));
                        self.free_at_ns = start_ns + takes_ns + delay_ns();
                        self.waiting.push_back(Answer { serial, chain, bytes, did });
                        due.push(Due { serial, at_ns: self.free_at_ns });
                    }
                    Err(_) => {
                        self.transport.fail();
                        break;
                    }
                },
                Ok(None) => break,
                Err(_) => {
                    self.transport.fail();
                    break;
                }
            }
        }
        due
    }

    /// Whether a read or a write fails because of a fault that is on. Nothing is drawn
    /// while no fault is, so a run without faults is the run it always was.
    fn fails(&mut self, write: bool) -> bool {
        let errors = u64::from(self.faults.errors);
        let failed = (write && self.faults.full) || (errors > 0 && self.fates.below(100) < errors);
        if failed {
            self.served.faulted += 1;
        }
        failed
    }

    /// Does what one request asks, on the disk's content. Returns what to write into the
    /// guest's buffers when the answer is delivered, how long the request takes, and what
    /// it did.
    fn carry_out(
        &mut self,
        chain: &Chain,
        memory: &dyn Memory,
    ) -> Result<(Vec<u8>, u64, Did), Broken> {
        let out = chain.read(memory)?;
        // The verdict needs a byte to go into.
        let room = chain.writable_len().checked_sub(1).ok_or(Broken::BadLayout)?;
        if out.len() < HEADER_LEN {
            return Err(Broken::BadLayout);
        }
        let number = |range: std::ops::Range<usize>| {
            let mut bytes = [0; 8];
            bytes[..range.len()].copy_from_slice(&out[range]);
            u64::from_le_bytes(bytes)
        };
        let kind = number(0..4) as u32;
        let offset = number(8..16).checked_mul(SECTOR);

        let transfer = |durations: &mut Stream| TRANSFER_NS.0 + durations.below(TRANSFER_NS.1);
        let mut data = vec![0; room];
        let mut did = Did::Nothing;
        let (verdict, takes_ns) = match kind {
            request::READ => {
                let ok = !self.fails(false)
                    && room.is_multiple_of(SECTOR as usize)
                    && offset.is_some_and(|offset| self.disk.read(offset, &mut data));
                if ok {
                    self.served.reads += 1;
                    self.served.bytes_read += room as u64;
                }
                (if ok { verdict::OK } else { verdict::ERROR }, transfer(&mut self.durations))
            }
            request::WRITE => {
                let bytes = &out[HEADER_LEN..];
                let number = self.disk.mark();
                let ok = !self.fails(true)
                    && bytes.len().is_multiple_of(SECTOR as usize)
                    && offset.is_some_and(|offset| self.disk.write(offset, bytes));
                if ok {
                    self.served.writes += 1;
                    self.served.bytes_written += bytes.len() as u64;
                    did = Did::Wrote(number);
                }
                (if ok { verdict::OK } else { verdict::ERROR }, transfer(&mut self.durations))
            }
            request::FLUSH => {
                // The writes taken so far are the flush's. They are durable when its
                // answer is delivered: see `complete`.
                self.served.flushes += 1;
                did = Did::Flushed(self.disk.mark());
                (verdict::OK, FLUSH_NS.0 + self.durations.below(FLUSH_NS.1))
            }
            request::GET_ID => {
                let name = format!("detvm-disk-{}", self.index);
                let len = name.len().min(ID_LEN).min(room);
                data[..len].copy_from_slice(&name.as_bytes()[..len]);
                (verdict::OK, OTHER_NS)
            }
            _ => (verdict::UNSUPPORTED, OTHER_NS),
        };
        if verdict != verdict::OK {
            self.served.refused += 1;
        }
        data.push(verdict);
        Ok((data, takes_ns, did))
    }

    /// The answer to request `serial` is due: write it into the guest's buffers and hand
    /// the chain back. Nothing happens when the request is no longer waiting, which is the
    /// case after the driver reset the device.
    pub fn complete(&mut self, serial: u64, memory: &dyn Memory) {
        if self.waiting.front().is_none_or(|answer| answer.serial != serial) {
            return;
        }
        let Some(answer) = self.waiting.pop_front() else { return };
        // The flush is done: what was written before it was taken is durable from here.
        if let Did::Flushed(mark) = answer.did {
            self.disk.made_durable(mark);
        }
        let delivered = answer
            .chain
            .write(memory, &answer.bytes)
            .and_then(|()| {
                let written = answer.bytes.len() as u32;
                self.transport.queues[0].give_back(memory, answer.chain.head, written)
            })
            .is_ok();
        if !delivered {
            self.transport.fail();
        } else if self.transport.queues[0].wants_interrupt(memory) {
            self.transport.interrupt();
        }
    }

    /// The driver reset the device: the requests it had not been answered for are
    /// forgotten. What they did to the disk's content stays done.
    pub fn reset(&mut self) {
        self.waiting.clear();
    }

    /// How many answers are on their way.
    #[must_use]
    pub fn waiting(&self) -> usize {
        self.waiting.len()
    }

    /// The device's state for the state hash.
    #[must_use]
    pub fn state(&self) -> StateBytes {
        let mut bytes = self.disk.state(self.transport.state());
        bytes = bytes
            .name("free at")
            .u64(self.free_at_ns)
            .name("requests taken")
            .u64(self.next_serial)
            .name("answers waiting")
            .u64(self.waiting.len() as u64);
        for (index, word) in self.durations.state().into_iter().enumerate() {
            bytes = bytes.name(format!("duration generator word {index}")).u64(word);
        }
        bytes = bytes
            .name("faults: errors, slow, full")
            .u64(u64::from(self.faults.errors))
            .u64(self.faults.slow)
            .u64(u64::from(self.faults.full));
        for (index, word) in self.fates.state().into_iter().enumerate() {
            bytes = bytes.name(format!("fate generator word {index}")).u64(word);
        }
        for answer in &self.waiting {
            let (did, number) = match answer.did {
                Did::Nothing => (0, 0),
                Did::Wrote(number) => (1, number),
                Did::Flushed(mark) => (2, mark),
            };
            bytes = bytes
                .name(format!("answer to request {}", answer.serial))
                .u64(answer.serial)
                .u64(u64::from(answer.chain.head))
                .u64(did)
                .u64(number)
                .bytes(&answer.bytes);
        }
        bytes
    }
}

#[cfg(test)]
mod tests {
    use detvm_core::VecMemory;

    use super::super::queue::driver::Driver;
    use super::super::{NOTIFY, Wrote, bring_up};
    use super::*;

    const DISK_LEN: u64 = 64 * 1024;

    fn started(seed: u64) -> (Block, Driver, VecMemory) {
        let memory = VecMemory::new(0x40000);
        let driver = Driver::new(0x1000, 16);
        let disk = Disk::blank(DISK_LEN).expect("a whole number of sectors");
        let mut device = Block::new(0, disk, Seed(seed));
        bring_up(&mut device.transport, &[driver]);
        (device, driver, memory)
    }

    fn header(kind: u32, sector: u64) -> Vec<u8> {
        let mut header = vec![0; HEADER_LEN];
        header[..4].copy_from_slice(&kind.to_le_bytes());
        header[8..].copy_from_slice(&sector.to_le_bytes());
        header
    }

    fn notify(device: &mut Block, memory: &VecMemory, now_ns: u64) -> Vec<Due> {
        assert_eq!(device.transport.write(NOTIFY, 0), Wrote::Notify(0));
        device.notify(memory, now_ns, &mut || 0)
    }

    /// Reads the bytes at the addresses a request's writable buffers were given.
    fn buffer(memory: &VecMemory, addr: u64, len: usize) -> Vec<u8> {
        let mut bytes = vec![0; len];
        assert!(memory.read(addr, &mut bytes));
        bytes
    }

    #[test]
    fn a_write_and_a_read_of_it_each_get_their_answer_at_their_own_time() {
        let (mut device, mut driver, memory) = started(1);
        let data = [0x5a; 1024];
        let (write, status) = driver.offer(&memory, &[&header(request::WRITE, 3), &data], &[1]);
        let due = notify(&mut device, &memory, 1_000_000);
        assert_eq!(due.len(), 1);
        // The write is on the disk at once.
        let mut on_disk = [0; 1024];
        assert!(device.disk.read(3 * 512, &mut on_disk));
        assert_eq!(on_disk, data);
        // The guest has no answer yet: nothing handed back, no interrupt, the verdict's
        // byte untouched.
        assert!(driver.handed_back(&memory).is_empty());
        assert!(!device.transport.interrupting());
        assert_eq!(device.waiting(), 1);
        let took = due[0].at_ns - 1_000_000;
        assert!((TRANSFER_NS.0..TRANSFER_NS.0 + TRANSFER_NS.1).contains(&took), "{took}");

        device.complete(due[0].serial, &memory);
        assert_eq!(driver.handed_back(&memory), [(write, 1)]);
        assert_eq!(buffer(&memory, status[0], 1), [verdict::OK]);
        assert!(device.transport.interrupting());

        let (read, buffers) = driver.offer(&memory, &[&header(request::READ, 3)], &[1024, 1]);
        let due = notify(&mut device, &memory, 2_000_000);
        // The data is not in the guest's buffer before the answer is delivered.
        assert_eq!(buffer(&memory, buffers[0], 1024), [0; 1024]);
        device.complete(due[0].serial, &memory);
        assert_eq!(driver.handed_back(&memory), [(read, 1025)]);
        assert_eq!(buffer(&memory, buffers[0], 1024), data);
        assert_eq!(buffer(&memory, buffers[1], 1), [verdict::OK]);

        let served = device.served();
        assert_eq!((served.reads, served.writes), (1, 1));
        assert_eq!((served.bytes_read, served.bytes_written), (1024, 1024));
    }

    #[test]
    fn the_disk_serves_one_request_at_a_time_in_the_order_they_came() {
        let (mut device, mut driver, memory) = started(2);
        // Three requests announced with one notify, at the same moment.
        for sector in 0..3 {
            driver.offer(&memory, &[&header(request::READ, sector)], &[512, 1]);
        }
        let due = notify(&mut device, &memory, 500);
        assert_eq!(due.iter().map(|due| due.serial).collect::<Vec<_>>(), [0, 1, 2]);
        // Each starts when the one before it is done.
        assert!(due[0].at_ns >= 500 + TRANSFER_NS.0);
        assert!(due[1].at_ns >= due[0].at_ns + TRANSFER_NS.0);
        assert!(due[2].at_ns >= due[1].at_ns + TRANSFER_NS.0);

        // A request that arrives while the disk is busy waits for it. One that arrives
        // long after starts at once.
        driver.offer(&memory, &[&header(request::READ, 0)], &[512, 1]);
        let busy = notify(&mut device, &memory, 600);
        assert!(busy[0].at_ns >= due[2].at_ns + TRANSFER_NS.0);
        for request in due.iter().chain(&busy) {
            device.complete(request.serial, &memory);
        }
        driver.offer(&memory, &[&header(request::READ, 0)], &[512, 1]);
        let idle = notify(&mut device, &memory, 1_000_000_000);
        let took = idle[0].at_ns - 1_000_000_000;
        assert!(took < TRANSFER_NS.0 + TRANSFER_NS.1);
    }

    #[test]
    fn the_same_seed_gives_the_same_durations_and_another_seed_others() {
        let durations = |seed: u64| -> Vec<u64> {
            let (mut device, mut driver, memory) = started(seed);
            (0..8)
                .map(|round| {
                    driver.offer(&memory, &[&header(request::READ, 0)], &[512, 1]);
                    let now_ns = 1_000_000_000 * (round + 1);
                    let due = notify(&mut device, &memory, now_ns);
                    device.complete(due[0].serial, &memory);
                    due[0].at_ns - now_ns
                })
                .collect()
        };
        assert_eq!(durations(11), durations(11));
        assert_ne!(durations(11), durations(12));
        // Not all the same: the seed draws each one.
        let drawn = durations(11);
        assert!(drawn.iter().any(|duration| *duration != drawn[0]));
    }

    #[test]
    fn a_flush_takes_longer_and_writes_nothing() {
        let (mut device, mut driver, memory) = started(3);
        let (flush, status) = driver.offer(&memory, &[&header(request::FLUSH, 0)], &[1]);
        let due = notify(&mut device, &memory, 0);
        assert!(due[0].at_ns >= FLUSH_NS.0);
        device.complete(due[0].serial, &memory);
        assert_eq!(driver.handed_back(&memory), [(flush, 1)]);
        assert_eq!(buffer(&memory, status[0], 1), [verdict::OK]);
        assert_eq!(device.served().flushes, 1);
        assert_eq!(device.disk.writes(), 0);
    }

    /// One write of `data` at `sector`, announced at `now_ns`. Returns when its answer is
    /// due and where its verdict goes.
    fn write(
        device: &mut Block,
        driver: &mut Driver,
        memory: &VecMemory,
        sector: u64,
        data: &[u8],
        now_ns: u64,
    ) -> (Due, u64) {
        let (_, status) = driver.offer(memory, &[&header(request::WRITE, sector), data], &[1]);
        (notify(device, memory, now_ns)[0], status[0])
    }

    /// What the first byte of `sector` is on the device's disk.
    fn on_disk(device: &Block, sector: u64) -> u8 {
        let mut byte = [0];
        assert!(device.disk.read(sector * SECTOR, &mut byte));
        byte[0]
    }

    /// The flush is what makes a write durable, and only once its answer is delivered.
    /// Three writes: one before a flush, one after the flush was taken, one after it
    /// was done. Over many seeds, a power cut after the flush's answer never loses the
    /// first, and a power cut before it sometimes does.
    #[test]
    fn a_flush_is_done_when_its_answer_is_and_then_holds_against_a_power_cut() {
        let (mut lost_before, mut lost_after, mut lost_later) = (0, 0, 0);
        for seed in 0..200 {
            for answered in [false, true] {
                let (mut device, mut driver, memory) = started(seed);
                let (first, _) = write(&mut device, &mut driver, &memory, 0, &[0xa1; 512], 0);
                device.complete(first.serial, &memory);
                driver.offer(&memory, &[&header(request::FLUSH, 0)], &[1]);
                let flush = notify(&mut device, &memory, first.at_ns)[0];
                // Taken while the flush is under way: not the flush's to make durable.
                let (second, _) =
                    write(&mut device, &mut driver, &memory, 1, &[0xa2; 512], first.at_ns);
                assert_eq!(device.disk.unflushed(), 2);
                if answered {
                    device.complete(flush.serial, &memory);
                    assert_eq!(device.disk.unflushed(), 1, "seed {seed}");
                    device.complete(second.serial, &memory);
                }
                let cut = device.power_cut();
                assert_eq!(cut.unflushed, if answered { 1 } else { 2 }, "seed {seed}");
                let (first, second) = (on_disk(&device, 0), on_disk(&device, 1));
                assert!(first == 0xa1 || first == 0, "seed {seed}");
                assert!(second == 0xa2 || second == 0, "seed {seed}");
                match (answered, first == 0) {
                    (true, true) => lost_after += 1,
                    (false, true) => lost_before += 1,
                    _ => {}
                }
                lost_later += u64::from(answered && second == 0);
            }
        }
        assert_eq!(lost_after, 0, "a write was lost that a finished flush had made durable");
        assert!(lost_before > 20, "a flush that was not done held in {} of 200", 200 - lost_before);
        assert!(lost_later > 20, "a write after the flush was never lost");
    }

    /// Only the write the disk was working on can be torn: the oldest one it had not
    /// answered. Over many seeds it is lost, kept and torn, and no other write ever is.
    #[test]
    fn a_power_cut_tears_only_the_write_the_disk_was_working_on() {
        let (mut torn, mut kept, mut lost) = (0, 0, 0);
        for seed in 0..300 {
            let (mut device, mut driver, memory) = started(seed);
            let (first, _) = write(&mut device, &mut driver, &memory, 0, &[0xb1; 4096], 0);
            device.complete(first.serial, &memory);
            // Two more, taken and not answered. The disk is at the first of them.
            write(&mut device, &mut driver, &memory, 8, &[0xb2; 4096], first.at_ns);
            write(&mut device, &mut driver, &memory, 16, &[0xb3; 4096], first.at_ns);
            assert_eq!(device.waiting(), 2);

            let cut = device.power_cut();
            assert_eq!(cut.unflushed, 3, "seed {seed}");
            let sectors: Vec<u8> = (8..16).map(|sector| on_disk(&device, sector)).collect();
            let made = sectors.iter().filter(|byte| **byte == 0xb2).count() as u64;
            // New sectors first, old ones after: a write goes onto the disk front to back.
            assert!(sectors.iter().skip(made as usize).all(|byte| *byte == 0), "seed {seed}");
            match cut.torn {
                Some((number, sectors_made, of)) => {
                    assert_eq!((number, of), (1, 8), "seed {seed}: another write was torn");
                    assert_eq!(sectors_made, made, "seed {seed}");
                    assert!((1..8).contains(&made), "seed {seed}");
                    torn += 1;
                }
                None if made == 8 => kept += 1,
                None => {
                    assert_eq!(made, 0, "seed {seed}: a torn write that the report left out");
                    lost += 1;
                }
            }
            // The two others are whole or not there.
            for first_sector in [0, 16] {
                let block: Vec<u8> = (first_sector..first_sector + 8)
                    .map(|sector| on_disk(&device, sector))
                    .collect();
                assert!(block.iter().all(|byte| *byte == block[0]), "seed {seed}");
            }
            // The device is what it is at power-on, and counts on from where it was.
            assert_eq!(device.transport, Transport::new(DEVICE_ID, SEG_MAX | FLUSH, 1));
            assert_eq!((device.waiting(), device.served().writes), (0, 3));
        }
        assert!(torn > 50 && kept > 50 && lost > 50, "torn {torn}, kept {kept}, lost {lost}");
    }

    /// One time in four a power cut loses the whole cache, and one time in four none of
    /// it: the two ends matter most, and a coin for each write would almost never get to
    /// either with many writes in the cache.
    #[test]
    fn a_power_cut_takes_all_of_the_cache_or_none_about_as_often_as_some() {
        let (mut all, mut none, mut some) = (0, 0, 0);
        for seed in 0..400 {
            let (mut device, mut driver, memory) = started(seed);
            for sector in 0..12 {
                let (due, _) = write(&mut device, &mut driver, &memory, sector, &[0xc1; 512], 0);
                device.complete(due.serial, &memory);
            }
            let cut = device.power_cut();
            assert_eq!((cut.unflushed, cut.torn), (12, None), "seed {seed}");
            match cut.kept {
                0 => none += 1,
                12 => all += 1,
                _ => some += 1,
            }
        }
        assert!(all > 60 && none > 60 && some > 120, "all {all}, none {none}, some {some}");
    }

    #[test]
    fn the_same_seed_cuts_the_same_way_and_another_seed_another() {
        let cuts = |seed: u64| -> Vec<Cut> {
            (0..20)
                .map(|round| {
                    let (mut device, mut driver, memory) = started(seed);
                    for sector in 0..=round {
                        write(&mut device, &mut driver, &memory, 8 * sector, &[1; 4096], 0);
                    }
                    device.power_cut()
                })
                .collect()
        };
        assert_eq!(cuts(21), cuts(21));
        assert_ne!(cuts(21), cuts(22));
    }

    /// Done-when 1 of milestone M9, at the device: under a fault a request fails, the
    /// guest is told so, and nothing is done to the disk.
    #[test]
    fn under_a_fault_requests_fail_and_the_disk_is_left_alone() {
        let (mut device, mut driver, memory) = started(30);
        let (due, _) = write(&mut device, &mut driver, &memory, 0, &[0xd1; 512], 0);
        device.complete(due.serial, &memory);

        // Every read and every write fails.
        device.set_fault(DiskFault::Errors { percent: 100 });
        let (due, status) = write(&mut device, &mut driver, &memory, 0, &[0xd2; 512], 0);
        device.complete(due.serial, &memory);
        assert_eq!(buffer(&memory, status, 1), [verdict::ERROR]);
        assert_eq!((on_disk(&device, 0), device.disk.writes()), (0xd1, 1));
        let (_, buffers) = driver.offer(&memory, &[&header(request::READ, 0)], &[512, 1]);
        let due = notify(&mut device, &memory, 0);
        device.complete(due[0].serial, &memory);
        assert_eq!(buffer(&memory, buffers[1], 1), [verdict::ERROR]);
        assert_eq!(buffer(&memory, buffers[0], 512), [0; 512], "a failed read gave data");
        // A flush is neither, and goes through.
        let (_, status) = driver.offer(&memory, &[&header(request::FLUSH, 0)], &[1]);
        let due = notify(&mut device, &memory, 0);
        device.complete(due[0].serial, &memory);
        assert_eq!(buffer(&memory, status[0], 1), [verdict::OK]);

        // A full disk: writes fail, reads go on.
        device.clear_fault(DiskFault::Errors { percent: 0 });
        device.set_fault(DiskFault::Full);
        let (due, status) = write(&mut device, &mut driver, &memory, 0, &[0xd3; 512], 0);
        device.complete(due.serial, &memory);
        assert_eq!(buffer(&memory, status, 1), [verdict::ERROR]);
        let (_, buffers) = driver.offer(&memory, &[&header(request::READ, 0)], &[512, 1]);
        let due = notify(&mut device, &memory, 0);
        device.complete(due[0].serial, &memory);
        assert_eq!(buffer(&memory, buffers[1], 1), [verdict::OK]);
        assert_eq!(buffer(&memory, buffers[0], 512), [0xd1; 512]);

        // And without the fault the disk is a disk again.
        device.clear_fault(DiskFault::Full);
        let (due, status) = write(&mut device, &mut driver, &memory, 0, &[0xd4; 512], 0);
        device.complete(due.serial, &memory);
        assert_eq!(buffer(&memory, status, 1), [verdict::OK]);
        assert_eq!(on_disk(&device, 0), 0xd4);
        let served = device.served();
        assert_eq!((served.faulted, served.refused, served.writes), (3, 3, 2));
    }

    #[test]
    fn a_share_of_the_requests_fails_and_the_seed_says_which() {
        let verdicts = |seed: u64| -> Vec<u8> {
            let (mut device, mut driver, memory) = started(seed);
            device.set_fault(DiskFault::Errors { percent: 30 });
            (0..200)
                .map(|_| {
                    let (due, status) = write(&mut device, &mut driver, &memory, 0, &[1; 512], 0);
                    device.complete(due.serial, &memory);
                    buffer(&memory, status, 1)[0]
                })
                .collect()
        };
        let one = verdicts(31);
        let failed = one.iter().filter(|verdict| **verdict == verdict::ERROR).count();
        assert!((30..=90).contains(&failed), "{failed} of 200 failed at 30%");
        assert_eq!(verdicts(31), one);
        assert_ne!(verdicts(32), one);
    }

    #[test]
    fn a_slow_disk_takes_so_many_times_as_long_and_nothing_else_changes() {
        let (mut device, mut driver, memory) = started(33);
        let (mut slow, mut slow_driver, slow_memory) = started(33);
        slow.set_fault(DiskFault::Slow { times: 20 });
        for round in 0..6 {
            let now_ns = 1_000_000_000 * round;
            let (due, _) = write(&mut device, &mut driver, &memory, round, &[7; 512], now_ns);
            let (late, _) =
                write(&mut slow, &mut slow_driver, &slow_memory, round, &[7; 512], now_ns);
            assert_eq!(late.at_ns - now_ns, 20 * (due.at_ns - now_ns), "round {round}");
            device.complete(due.serial, &memory);
            slow.complete(late.serial, &slow_memory);
        }
        assert_eq!(slow.disk, device.disk);
        assert_eq!(slow.served(), device.served());
    }

    /// A run without faults draws nothing from the row of fates, so it is the run it was
    /// before there were faults: a fault that came and went without a request under it
    /// leaves no trace in the device's state.
    #[test]
    fn nothing_is_drawn_for_a_fault_that_no_request_met() {
        let run = |fault: bool| {
            let (mut device, mut driver, memory) = started(34);
            for round in 0..5 {
                if fault && round == 2 {
                    device.set_fault(DiskFault::Errors { percent: 50 });
                    device.clear_fault(DiskFault::Errors { percent: 50 });
                }
                let (due, _) = write(&mut device, &mut driver, &memory, round, &[3; 512], 0);
                device.complete(due.serial, &memory);
            }
            device.state().finish()
        };
        assert_eq!(run(true), run(false));
    }

    #[test]
    fn requests_the_disk_cannot_serve_get_a_verdict_and_not_a_crash() {
        let (mut device, mut driver, memory) = started(4);
        let sectors = DISK_LEN / SECTOR;
        /// What the case is, the request's header, the data sent with it, how much room
        /// there is for an answer, and the verdict that must come back.
        type Case = (&'static str, Vec<u8>, Vec<u8>, u32, u8);
        let cases: [Case; 5] = [
            ("a read past the end", header(request::READ, sectors), vec![], 512, verdict::ERROR),
            (
                "a write past the end",
                header(request::WRITE, sectors),
                vec![1; 512],
                0,
                verdict::ERROR,
            ),
            ("a read of half a sector", header(request::READ, 0), vec![], 100, verdict::ERROR),
            (
                "a sector number that overflows",
                header(request::READ, u64::MAX),
                vec![],
                512,
                verdict::ERROR,
            ),
            ("a request of a kind nobody offered", header(99, 0), vec![], 0, verdict::UNSUPPORTED),
        ];
        for (what, header, data, room, expected) in cases {
            let readable: Vec<&[u8]> =
                if data.is_empty() { vec![&header] } else { vec![&header, &data] };
            let writable: Vec<u32> = if room == 0 { vec![1] } else { vec![room, 1] };
            let (_, buffers) = driver.offer(&memory, &readable, &writable);
            let due = notify(&mut device, &memory, 0);
            device.complete(due[0].serial, &memory);
            let status = buffers.last().expect("the verdict's buffer");
            assert_eq!(buffer(&memory, *status, 1), [expected], "{what}");
            assert!(!device.transport.failed(), "{what}");
        }
        assert_eq!(device.served().refused, 5);
        assert_eq!(device.disk.writes(), 0);
    }

    #[test]
    fn the_disk_names_itself() {
        let (mut device, mut driver, memory) = started(5);
        let (_, buffers) = driver.offer(&memory, &[&header(request::GET_ID, 0)], &[20, 1]);
        let due = notify(&mut device, &memory, 0);
        device.complete(due[0].serial, &memory);
        assert_eq!(&buffer(&memory, buffers[0], 12), b"detvm-disk-0");
        assert_eq!(buffer(&memory, buffers[1], 1), [verdict::OK]);
    }

    #[test]
    fn a_request_with_no_room_for_a_verdict_stops_the_device() {
        let (mut device, mut driver, memory) = started(6);
        driver.offer(&memory, &[&header(request::FLUSH, 0)], &[]);
        assert!(notify(&mut device, &memory, 0).is_empty());
        assert!(device.transport.failed());
    }

    #[test]
    fn the_size_is_in_the_configuration_in_sectors() {
        let (device, _, _) = started(7);
        let mut config = [0xff; 16];
        device.config(0, &mut config);
        assert_eq!(u64::from_le_bytes(config[..8].try_into().expect("8 bytes")), DISK_LEN / 512);
        assert_eq!(u32::from_le_bytes(config[12..].try_into().expect("4 bytes")), SEGMENTS);
        // Read in pieces, and past the end.
        let mut piece = [0xff; 4];
        device.config(14, &mut piece);
        assert_eq!(piece, [0, 0, 0, 0]);
    }

    #[test]
    fn a_reset_forgets_the_answers_and_a_stale_completion_does_nothing() {
        let (mut device, mut driver, memory) = started(8);
        driver.offer(&memory, &[&header(request::WRITE, 0), &[9; 512]], &[1]);
        let due = notify(&mut device, &memory, 0);
        device.reset();
        assert_eq!(device.waiting(), 0);
        device.complete(due[0].serial, &memory);
        assert!(driver.handed_back(&memory).is_empty());
        // The write itself happened.
        assert_eq!(device.disk.writes(), 1);
    }

    #[test]
    fn a_planted_delay_moves_the_answer() {
        let (mut device, mut driver, memory) = started(9);
        let (mut again, mut again_driver, again_memory) = started(9);
        driver.offer(&memory, &[&header(request::READ, 0)], &[512, 1]);
        again_driver.offer(&again_memory, &[&header(request::READ, 0)], &[512, 1]);
        let honest = notify(&mut device, &memory, 0);
        again.transport.write(NOTIFY, 0);
        let leaking = again.notify(&again_memory, 0, &mut || 12_345);
        assert_eq!(leaking[0].at_ns, honest[0].at_ns + 12_345);
    }

    #[test]
    fn the_state_holds_the_answers_on_their_way() {
        let (mut device, mut driver, memory) = started(10);
        let idle = device.state().finish();
        driver.offer(&memory, &[&header(request::READ, 0)], &[512, 1]);
        let due = notify(&mut device, &memory, 0);
        let busy = device.state().finish();
        assert_ne!(busy, idle);
        device.complete(due[0].serial, &memory);
        let done = device.state().finish();
        assert_ne!(done, busy);
        assert_ne!(done, idle, "the disk remembers when it is free and where its durations stand");
    }
}
