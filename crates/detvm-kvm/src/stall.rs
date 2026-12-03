//! A guard against a guest that stops causing exits.
//!
//! On the virtual clock of milestone M3, time moves when the guest exits and when it halts.
//! A guest that spins in a loop with no exit in it, waiting for an interrupt, waits for
//! ever: the interrupt is due at a time that never comes. `KVM_RUN` then never returns, and
//! the monitor sits there at full speed and says nothing. Stopping a guest at a chosen
//! instruction is the work of milestone M5. Until then this guard ends such a run and says
//! what happened.
//!
//! **The guard reads the host's time, to end a run and for nothing else.** It never changes
//! what a guest sees: a run it does not end is the run that would have happened without it.
//! A run it does end is an error, and no result.

use std::io;
use std::mem;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::linux::Error;

/// The signal that makes `KVM_RUN` return. Its handler does nothing: arriving is its job.
const SIGNAL: libc::c_int = libc::SIGUSR1;

/// How often the guard looks.
const STEP: Duration = Duration::from_millis(100);

extern "C" fn on_signal(_signal: libc::c_int) {}

/// What a CPU tells its guard, and the guard tells the CPU.
#[derive(Debug, Default)]
pub(crate) struct Progress {
    /// How many times `KVM_RUN` has returned.
    pub(crate) runs: AtomicU64,
    /// Whether the CPU's thread is inside `KVM_RUN`.
    pub(crate) in_guest: AtomicBool,
    /// Set by the guard when it gives up on the guest. The CPU then refuses to run.
    pub(crate) stalled: AtomicBool,
    /// The guard's limit, in seconds, for the error message.
    pub(crate) limit_seconds: AtomicU64,
}

/// A running guard. Dropping it stops the guard.
#[derive(Debug)]
pub struct StallGuard {
    /// The guard waits on the other end of this between two looks. Dropping this end wakes
    /// it at once, so a run does not wait for its guard when it is over.
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl StallGuard {
    /// Starts a guard for the CPU that runs on the calling thread. When one `KVM_RUN` has
    /// lasted `limit` of real time, the guard marks the CPU as stalled and interrupts it.
    pub(crate) fn start(progress: Arc<Progress>, limit: Duration) -> Result<Self, Error> {
        // SAFETY: an all-zero sigaction is a valid starting point: no flags, an empty mask.
        let mut action: libc::sigaction = unsafe { mem::zeroed() };
        action.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as usize;
        // No SA_RESTART: the point of the signal is that KVM_RUN returns to us and is not
        // quietly started again.
        action.sa_flags = 0;
        // SAFETY: `action` is fully initialised, and the handler touches nothing, so it is
        // safe to run at any point of the program.
        if unsafe { libc::sigaction(SIGNAL, &action, ptr::null_mut()) } != 0 {
            return Err(Error::Os { call: "sigaction", source: io::Error::last_os_error() });
        }

        // SAFETY: neither call takes an argument, and neither can fail.
        let (process, cpu_thread) = unsafe { (libc::getpid(), libc::syscall(libc::SYS_gettid)) };
        progress.limit_seconds.store(limit.as_secs(), Ordering::Relaxed);
        let (stop, stopped) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("detvm stall guard".to_owned())
            .spawn(move || watch(&progress, &stopped, limit, process, cpu_thread))
            .map_err(|source| Error::Os { call: "start a thread", source })?;
        Ok(Self { stop: Some(stop), thread: Some(thread) })
    }
}

impl Drop for StallGuard {
    fn drop(&mut self) {
        // Closing the channel is the message.
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            // The guard has nothing to return, and a guard that panicked guards nothing.
            let _ = thread.join();
        }
    }
}

fn watch(
    progress: &Progress,
    stopped: &Receiver<()>,
    limit: Duration,
    process: libc::pid_t,
    cpu_thread: libc::c_long,
) {
    let mut seen = progress.runs.load(Ordering::Relaxed);
    let mut still = Duration::ZERO;
    // A wait that ends early, with anything but a timeout, means the guard was dropped.
    while matches!(stopped.recv_timeout(STEP), Err(RecvTimeoutError::Timeout)) {
        let runs = progress.runs.load(Ordering::Relaxed);
        // Time counts only while one and the same KVM_RUN is under way. Whatever the
        // monitor does between two runs is its own business.
        if runs != seen || !progress.in_guest.load(Ordering::Relaxed) {
            seen = runs;
            still = Duration::ZERO;
            continue;
        }
        still += STEP;
        if still >= limit {
            progress.stalled.store(true, Ordering::Relaxed);
            // SAFETY: tgkill takes three plain numbers. The thread it names belongs to this
            // process, and the signal has a handler.
            unsafe { libc::syscall(libc::SYS_tgkill, process, cpu_thread, SIGNAL) };
            return;
        }
    }
}
