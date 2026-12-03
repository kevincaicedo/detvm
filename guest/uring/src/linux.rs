//! The rings, as Linux lays them out (`include/uapi/linux/io_uring.h`).

use std::fs::OpenOptions;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::process::ExitCode;
use std::sync::atomic::{AtomicU32, Ordering};

/// The size of one block: what the file is written in, and what direct I/O wants every
/// buffer and offset to be a multiple of.
const BLOCK: usize = 4096;

/// Where a ring's numbers are inside the memory the kernel shares: the submission side.
#[repr(C)]
#[derive(Default)]
struct SubmitOffsets {
    head: u32,
    tail: u32,
    ring_mask: u32,
    ring_entries: u32,
    flags: u32,
    dropped: u32,
    array: u32,
    reserved: u32,
    user_addr: u64,
}

/// The same for the completion side.
#[repr(C)]
#[derive(Default)]
struct CompleteOffsets {
    head: u32,
    tail: u32,
    ring_mask: u32,
    ring_entries: u32,
    overflow: u32,
    entries: u32,
    flags: u32,
    reserved: u32,
    user_addr: u64,
}

/// What `io_uring_setup` takes and fills in.
#[repr(C)]
#[derive(Default)]
struct Params {
    submit_entries: u32,
    complete_entries: u32,
    flags: u32,
    thread_cpu: u32,
    thread_idle: u32,
    features: u32,
    work_queue: u32,
    reserved: [u32; 3],
    submit: SubmitOffsets,
    complete: CompleteOffsets,
}

/// One request: 64 bytes.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Request {
    opcode: u8,
    flags: u8,
    priority: u16,
    fd: i32,
    offset: u64,
    addr: u64,
    len: u32,
    op_flags: u32,
    user_data: u64,
    rest: [u64; 3],
}

/// One answer: 16 bytes.
#[repr(C)]
#[derive(Clone, Copy)]
struct Answer {
    user_data: u64,
    result: i32,
    flags: u32,
}

const OP_FSYNC: u8 = 3;
const OP_READ: u8 = 22;
const OP_WRITE: u8 = 23;
/// Where in the ring's file each piece of shared memory is.
const OFFSET_SUBMIT_RING: i64 = 0;
const OFFSET_COMPLETE_RING: i64 = 0x800_0000;
const OFFSET_REQUESTS: i64 = 0x1000_0000;
/// `io_uring_enter`: wait for answers, do not only hand requests over.
const ENTER_GET_EVENTS: u32 = 1;

fn failed(call: &str) -> io::Error {
    let error = io::Error::last_os_error();
    io::Error::new(error.kind(), format!("{call}: {error}"))
}

/// A piece of memory shared with the kernel.
struct Shared {
    start: *mut u8,
    len: usize,
}

impl Shared {
    fn map(ring: &OwnedFd, len: usize, offset: i64) -> io::Result<Self> {
        // SAFETY: a new shared mapping of `len` bytes of the ring's file, at an address the
        // kernel picks. Nothing else in the program knows this memory.
        let start = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_POPULATE,
                ring.as_raw_fd(),
                offset,
            )
        };
        if start == libc::MAP_FAILED {
            return Err(failed("mmap of a ring"));
        }
        Ok(Self { start: start.cast(), len })
    }

    /// The 32-bit number at `offset`, which the kernel reads and writes too.
    fn number(&self, offset: u32) -> &AtomicU32 {
        assert!(offset as usize + 4 <= self.len && offset.is_multiple_of(4));
        // SAFETY: the offset is inside the mapping and aligned, the mapping lives as long
        // as `self`, and both sides reach these numbers through atomic operations only.
        unsafe { &*self.start.add(offset as usize).cast::<AtomicU32>() }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        // SAFETY: the mapping was made by `map` with this length, and nothing borrowed
        // from it outlives `self`.
        unsafe { libc::munmap(self.start.cast(), self.len) };
    }
}

/// An `io_uring`: two rings shared with the kernel, and the table of requests.
struct Ring {
    fd: OwnedFd,
    submit: Shared,
    complete: Shared,
    requests: Shared,
    params: Params,
}

impl Ring {
    fn new(entries: u32) -> io::Result<Self> {
        let mut params = Params::default();
        // SAFETY: the pointer is to a value of the size and layout the kernel fills in,
        // which lives until the call returns.
        let fd = unsafe {
            libc::syscall(libc::SYS_io_uring_setup, entries, std::ptr::from_mut(&mut params))
        };
        if fd < 0 {
            return Err(failed("io_uring_setup"));
        }
        // SAFETY: the kernel just returned this descriptor, and nothing else owns it.
        let fd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
        let submit_len = params.submit.array as usize + params.submit_entries as usize * 4;
        let complete_len = params.complete.entries as usize
            + params.complete_entries as usize * size_of::<Answer>();
        let submit = Shared::map(&fd, submit_len, OFFSET_SUBMIT_RING)?;
        let complete = Shared::map(&fd, complete_len, OFFSET_COMPLETE_RING)?;
        let requests = Shared::map(
            &fd,
            params.submit_entries as usize * size_of::<Request>(),
            OFFSET_REQUESTS,
        )?;
        Ok(Self { fd, submit, complete, requests, params })
    }

    /// Hands `batch` to the kernel in one go and waits for all the answers. Returns them
    /// in the order they came back.
    fn run(&mut self, batch: &[Request]) -> io::Result<Vec<Answer>> {
        let offsets = &self.params.submit;
        assert!(batch.len() <= self.params.submit_entries as usize);
        let mask = self.submit.number(offsets.ring_mask).load(Ordering::Relaxed);
        let mut tail = self.submit.number(offsets.tail).load(Ordering::Relaxed);
        for request in batch {
            let index = tail & mask;
            // SAFETY: `index` is below the number of entries, so both writes land inside
            // their mappings, at places laid out for exactly these types. The kernel does
            // not look at them before the tail below moves.
            unsafe {
                self.requests.start.cast::<Request>().add(index as usize).write(*request);
                self.submit
                    .start
                    .add(offsets.array as usize)
                    .cast::<u32>()
                    .add(index as usize)
                    .write(index);
            }
            tail = tail.wrapping_add(1);
        }
        // From here on the kernel may read the new entries.
        self.submit.number(offsets.tail).store(tail, Ordering::Release);

        let mut answers = Vec::with_capacity(batch.len());
        let mut to_submit = batch.len() as u32;
        while answers.len() < batch.len() {
            let wanted = (batch.len() - answers.len()) as u32;
            // SAFETY: the call takes numbers and a null pointer for the signal mask.
            let ret = unsafe {
                libc::syscall(
                    libc::SYS_io_uring_enter,
                    self.fd.as_raw_fd(),
                    to_submit,
                    wanted,
                    ENTER_GET_EVENTS,
                    std::ptr::null::<libc::c_void>(),
                    0usize,
                )
            };
            if ret < 0 {
                return Err(failed("io_uring_enter"));
            }
            to_submit = 0;
            let offsets = &self.params.complete;
            let mask = self.complete.number(offsets.ring_mask).load(Ordering::Relaxed);
            let mut head = self.complete.number(offsets.head).load(Ordering::Relaxed);
            while head != self.complete.number(offsets.tail).load(Ordering::Acquire) {
                // SAFETY: the index is below the number of entries, and the kernel has
                // finished writing every entry up to the tail just read.
                let answer = unsafe {
                    self.complete
                        .start
                        .add(offsets.entries as usize)
                        .cast::<Answer>()
                        .add((head & mask) as usize)
                        .read()
                };
                answers.push(answer);
                head = head.wrapping_add(1);
            }
            self.complete.number(offsets.head).store(head, Ordering::Release);
        }
        Ok(answers)
    }
}

/// One block of memory at an address direct I/O accepts.
#[repr(align(4096))]
#[derive(Clone)]
struct Block([u8; BLOCK]);

/// What block `index` is filled with: bytes that tell every block and every place in it
/// apart.
fn pattern(index: usize) -> Block {
    let mut block = Block([0; BLOCK]);
    for (at, byte) in block.0.iter_mut().enumerate() {
        *byte = (index * 31 + at * 7 + at / 251) as u8;
    }
    block
}

fn run(path: &str, blocks: usize) -> io::Result<String> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .custom_flags(libc::O_DIRECT)
        .open(path)?;
    let mut ring = Ring::new(blocks.next_power_of_two() as u32)?;
    let request = |opcode: u8, index: usize, block: &Block| Request {
        opcode,
        fd: file.as_raw_fd(),
        offset: (index * BLOCK) as u64,
        addr: block.0.as_ptr() as u64,
        len: BLOCK as u32,
        user_data: index as u64,
        ..Request::default()
    };
    // Every answer must say that the whole block was done.
    let check = |what: &str, answers: &[Answer]| -> io::Result<Vec<u64>> {
        for answer in answers {
            if answer.result != BLOCK as i32 {
                let why = if answer.result < 0 {
                    io::Error::from_raw_os_error(-answer.result).to_string()
                } else {
                    format!("{} bytes of {BLOCK}", answer.result)
                };
                return Err(io::Error::other(format!(
                    "{what} of block {}: {why}",
                    answer.user_data
                )));
            }
        }
        Ok(answers.iter().map(|answer| answer.user_data).collect())
    };

    let written: Vec<Block> = (0..blocks).map(pattern).collect();
    let writes: Vec<Request> =
        written.iter().enumerate().map(|(index, block)| request(OP_WRITE, index, block)).collect();
    let write_order = check("the write", &ring.run(&writes)?)?;

    let sync = Request { opcode: OP_FSYNC, fd: file.as_raw_fd(), ..Request::default() };
    let synced = ring.run(&[sync])?[0].result;
    if synced != 0 {
        return Err(io::Error::other(format!("fsync: {}", io::Error::from_raw_os_error(-synced))));
    }

    let mut read_back: Vec<Block> = vec![Block([0; BLOCK]); blocks];
    let reads: Vec<Request> =
        read_back.iter().enumerate().map(|(index, block)| request(OP_READ, index, block)).collect();
    let read_order = check("the read", &ring.run(&reads)?)?;
    // The kernel wrote into these through the addresses in the requests.
    let read_back = std::hint::black_box(&mut read_back);
    for (index, (wrote, read)) in written.iter().zip(read_back.iter()).enumerate() {
        if wrote.0 != read.0 {
            return Err(io::Error::other(format!("block {index} did not read back as written")));
        }
    }
    let list = |order: &[u64]| order.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
    Ok(format!(
        "{blocks} blocks of {BLOCK} bytes written, synced and read back through io_uring. \
         Writes answered in the order {}, reads in the order {}",
        list(&write_order),
        list(&read_order)
    ))
}

pub fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (path, blocks) = match args.as_slice() {
        [path] => (path.as_str(), Some(8)),
        [path, flag, count] if flag == "--blocks" => {
            (path.as_str(), count.parse().ok().filter(|count| (1..=64).contains(count)))
        }
        _ => ("", None),
    };
    let Some(blocks) = blocks else {
        eprintln!("usage: uring <file> [--blocks N]   (N from 1 to 64)");
        return ExitCode::from(2);
    };
    match run(path, blocks) {
        Ok(report) => {
            println!("DETVM-URING: ok: {report}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            println!("DETVM-URING: FAILED: {error}");
            ExitCode::from(1)
        }
    }
}
