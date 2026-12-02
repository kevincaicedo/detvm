//! The host's clock, as the run loop's source of time.
//!
//! **This is the one deliberate leak of milestones M1 and M2.** Until the guest's time is
//! virtual (M3), the timer has to tick on something, and that something is the host. Two runs
//! therefore get their timer interrupts at different points. Everything that leak touches
//! goes through this file, so that M3 can take it out in one piece.
//!
//! The clock has two jobs:
//!
//! 1. Tell the time, and sleep while the guest is idle.
//! 2. **Interrupt a guest that is busy.** `KVM_RUN` returns only when the guest exits, and a
//!    guest spinning in a loop never does. So a host timer sends this thread a signal a
//!    thousand times a second. A signal makes `KVM_RUN` return early, the run loop looks at
//!    the clock, and delivers a tick if one is due.

use std::io;
use std::mem;
use std::ptr;

use detvm_core::Clock;

use crate::linux::Error;

/// How often the busy guest is interrupted, in nanoseconds. A guest tick is 4 ms, so this
/// delivers each one at most a quarter of a tick late.
const KICK_NS: libc::c_long = 1_000_000;

/// The signal that interrupts `KVM_RUN`. Its handler does nothing: arriving is its whole job.
const KICK_SIGNAL: libc::c_int = libc::SIGALRM;

extern "C" fn on_kick(_signal: libc::c_int) {}

fn os_error(call: &'static str) -> Error {
    Error::Os { call, source: io::Error::last_os_error() }
}

fn monotonic_ns() -> u64 {
    let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `now` is a live timespec the kernel fills in. CLOCK_MONOTONIC always exists.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    (now.tv_sec as u64) * 1_000_000_000 + now.tv_nsec as u64
}

/// The host's monotonic clock, counted from the moment the clock was created, with a timer
/// that keeps interrupting the thread that created it.
///
/// It must be created on the thread that runs the virtual CPU, and stay there.
#[derive(Debug)]
pub struct HostClock {
    origin_ns: u64,
    timer: libc::timer_t,
    /// A raw pointer keeps the clock on its thread. The timer aims at that thread.
    _on_one_thread: std::marker::PhantomData<*const ()>,
}

impl HostClock {
    /// Starts the clock at zero and starts the timer that interrupts this thread.
    ///
    /// # Errors
    ///
    /// Fails when the host refuses the signal handler or the timer.
    pub fn start() -> Result<Self, Error> {
        // SAFETY: an all-zero sigaction is a valid starting point: no flags, an empty mask.
        let mut action: libc::sigaction = unsafe { mem::zeroed() };
        action.sa_sigaction = on_kick as extern "C" fn(libc::c_int) as usize;
        // No SA_RESTART: the point of the signal is that the system call it interrupts,
        // KVM_RUN, returns to us and is not quietly started again.
        action.sa_flags = 0;
        // SAFETY: `action` is fully initialised, and the handler touches nothing, so it is
        // safe to run at any point of the program.
        if unsafe { libc::sigaction(KICK_SIGNAL, &action, ptr::null_mut()) } != 0 {
            return Err(os_error("sigaction"));
        }

        // SAFETY: an all-zero sigevent is valid, and the fields that matter are set below.
        let mut event: libc::sigevent = unsafe { mem::zeroed() };
        event.sigev_notify = libc::SIGEV_THREAD_ID;
        event.sigev_signo = KICK_SIGNAL;
        // SAFETY: gettid takes no arguments and cannot fail.
        event.sigev_notify_thread_id = unsafe { libc::syscall(libc::SYS_gettid) } as libc::pid_t;

        let mut timer: libc::timer_t = ptr::null_mut();
        // SAFETY: `event` and `timer` are live for the call, and the kernel fills in `timer`.
        if unsafe { libc::timer_create(libc::CLOCK_MONOTONIC, &mut event, &mut timer) } != 0 {
            return Err(os_error("timer_create"));
        }
        let clock =
            Self { origin_ns: monotonic_ns(), timer, _on_one_thread: std::marker::PhantomData };

        let period = libc::timespec { tv_sec: 0, tv_nsec: KICK_NS };
        let schedule = libc::itimerspec { it_interval: period, it_value: period };
        // SAFETY: `clock.timer` was just created, and `schedule` is live for the call.
        if unsafe { libc::timer_settime(clock.timer, 0, &schedule, ptr::null_mut()) } != 0 {
            return Err(os_error("timer_settime"));
        }
        Ok(clock)
    }
}

impl Clock for HostClock {
    fn now_ns(&mut self) -> u64 {
        monotonic_ns() - self.origin_ns
    }

    fn wait_until(&mut self, deadline_ns: u64) {
        let deadline = self.origin_ns + deadline_ns;
        let until = libc::timespec {
            // The field types differ between C libraries, so they are left to the compiler.
            tv_sec: (deadline / 1_000_000_000) as _,
            tv_nsec: (deadline % 1_000_000_000) as _,
        };
        // The signal ends this sleep early. That is fine: the run loop asks again.
        // SAFETY: `until` is live for the call, and no remaining-time pointer is passed.
        unsafe {
            libc::clock_nanosleep(
                libc::CLOCK_MONOTONIC,
                libc::TIMER_ABSTIME,
                &until,
                ptr::null_mut(),
            );
        }
    }
}

impl Drop for HostClock {
    fn drop(&mut self) {
        // SAFETY: the timer was created in `start` and is deleted exactly once, here.
        unsafe { libc::timer_delete(self.timer) };
    }
}
