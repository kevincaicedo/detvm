//! The counter's interrupt: the only way to get back a guest that does not exit by itself.
//!
//! A hardware counter can be told to raise an interrupt when it has counted a given amount.
//! The alarm is a second counter of the guest's work, next to the one W is read from, that
//! is used for nothing else. It counts the same thing in the same place, in guest mode
//! only, so "after this much more work" means the same to both.
//!
//! When the amount is reached the CPU raises the interrupt, the interrupt throws the CPU
//! out of guest mode, and the kernel sends the guest's thread a signal. The signal makes
//! `KVM_RUN` return, and the monitor has its guest back, a little past the point it asked
//! for: see [`crate::stop`] for what "a little" is.
//!
//! **Why a second counter.** The kernel treats a counter that interrupts as a sampling
//! tool. One that interrupts too often is switched off until the next timer tick of the
//! host, and stops counting for that long. That must never happen to the count W is read
//! from. Switched off, the alarm only fails to ring, which a monitor notices: the guest
//! comes back past its target, and the run ends with an error.

use std::io;
use std::mem;
use std::ptr;
use std::sync::Once;

use detvm_core::WorkUnit;

use crate::counter::{Error, Event, attr, event_for};
use crate::sys;

/// The signal the kernel sends when the alarm goes off. Its handler does nothing: arriving
/// is its job, because a signal that arrives makes `KVM_RUN` return.
const SIGNAL: libc::c_int = libc::SIGUSR2;

/// The amount an alarm that is not set waits for: more work than any guest will ever do.
const NEVER: u64 = 1 << 62;

/// What the errors call this counter.
const ALARM: &str = "the alarm's counter";

extern "C" fn on_signal(_signal: libc::c_int) {}

/// Installs the signal's handler, once for the whole program.
fn install_handler() -> Result<(), Error> {
    static INSTALL: Once = Once::new();
    let mut result = Ok(());
    INSTALL.call_once(|| {
        // SAFETY: an all-zero sigaction is a valid starting point: no flags, an empty mask.
        let mut action: libc::sigaction = unsafe { mem::zeroed() };
        action.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as usize;
        // No SA_RESTART: the point of the signal is that KVM_RUN returns to the monitor
        // and is not quietly started again.
        action.sa_flags = 0;
        // SAFETY: `action` is fully initialised, and the handler touches nothing, so it is
        // safe to run at any point of the program.
        if unsafe { libc::sigaction(SIGNAL, &action, ptr::null_mut()) } != 0 {
            result = Err(Error::Os { call: "sigaction", source: io::Error::last_os_error() });
        }
    });
    result
}

/// A counter of the guest's work that interrupts the guest after a set amount.
///
/// It belongs to the thread that opens it, like [`GuestCounter`](crate::GuestCounter): open
/// it on the thread that runs the virtual CPU, after that thread is pinned to its core.
#[derive(Debug)]
pub struct Alarm {
    event: Event,
    /// Whether the alarm is set to go off after an amount the monitor chose.
    set: bool,
}

impl Alarm {
    /// Opens an alarm that counts `unit` in guest mode, for the calling thread. It is not
    /// set: nothing happens until [`Alarm::set`].
    ///
    /// # Errors
    ///
    /// Fails when the machine has no counters, when detvm does not know the event on this
    /// CPU, or when the kernel refuses the counter or the signal.
    pub fn open(unit: WorkUnit) -> Result<Self, Error> {
        install_handler()?;
        let (counters, config) = event_for(unit)?;
        let flags = sys::FLAG_PINNED | sys::FLAG_EXCLUDE_HOST;
        let attr =
            sys::perf_event_attr { sample_period: NEVER, ..attr(counters.type_, config, flags) };
        let event = Event::open(&attr, None)?;
        event.signal_this_thread(SIGNAL)?;
        Ok(Self { event, set: false })
    }

    /// Sets the alarm to go off after `after` more units of the guest's work, counted from
    /// now. Whatever it was set to before is forgotten. An amount of zero is read as one:
    /// the counter cannot interrupt before it has counted anything.
    ///
    /// The guest does no work while the monitor runs, so "from now" is "from where the
    /// guest stands".
    ///
    /// # Errors
    ///
    /// Fails when the kernel refuses.
    pub fn set(&mut self, after: u64) -> Result<(), Error> {
        self.event.set_period(after.clamp(1, NEVER))?;
        self.set = true;
        Ok(())
    }

    /// Makes sure the alarm does not go off. Does nothing to an alarm that is not set.
    ///
    /// # Errors
    ///
    /// Fails when the kernel refuses.
    pub fn clear(&mut self) -> Result<(), Error> {
        if self.set {
            self.event.set_period(NEVER)?;
            self.set = false;
        }
        Ok(())
    }

    /// What the alarm's own counter has counted since it was opened. It counts what the
    /// counter of W counts, so the two change by the same amount, and a test can ask
    /// whether a counter that interrupts still counts exactly.
    ///
    /// # Errors
    ///
    /// [`Error::Lost`] when the kernel took the counter away at some point.
    pub fn counted(&self) -> Result<u64, Error> {
        let (now, _) = self.event.read_counting(ALARM)?;
        Ok(now.value)
    }

    /// The raw descriptor, for a test that wants to look at it.
    #[must_use]
    pub fn as_raw_fd(&self) -> i32 {
        self.event.as_raw_fd()
    }
}
