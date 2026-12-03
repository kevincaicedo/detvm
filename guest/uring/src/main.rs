//! A program for the inside of a guest: it writes to a file through `io_uring`, makes the
//! writes durable, reads them back and compares.
//!
//! ```text
//! uring <file> [--blocks N]
//! ```
//!
//! `io_uring` is the interface a modern database uses for its disk: the program puts
//! several requests into a ring it shares with the kernel, and the kernel answers in
//! another ring, in whatever order the disk finished them. This program exists to see
//! that path work on a detvm disk, with more than one request on its way at a time.
//!
//! It opens the file for direct I/O, so every request goes to the disk and not to the
//! kernel's cache, and does three things:
//!
//! 1. N writes of one 4 KiB block each (default 8), all handed over in one go.
//! 2. One `fsync`.
//! 3. N reads, all in one go, compared with what was written.
//!
//! It prints one line that starts with `DETVM-URING:` and says how it went, with the
//! order the answers came back in, and exits with 0 when everything read back right.

#[cfg(target_os = "linux")]
mod linux;

fn main() -> std::process::ExitCode {
    #[cfg(target_os = "linux")]
    {
        linux::main()
    }
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("uring is a program for a Linux guest: io_uring exists nowhere else");
        std::process::ExitCode::from(2)
    }
}
