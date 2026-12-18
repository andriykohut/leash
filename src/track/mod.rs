//! Choosing how this platform finds the processes a run leaves behind.
//!
//! Each platform attributes processes to a run its own way and gets its own
//! [`System`] backend. Where that is impossible, [`NoTracking`] lets `leash`
//! still run the command and clean up nothing. The backends differ in how
//! they read a process's start time, but signal through one guard,
//! [`send_checked`].

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "linux", test))]
mod procfs;

use std::io::{self, Write};

use crate::proc::{ProcId, ProcInfo, SignalOutcome, System};

pub const NO_TRACKING_WARNING: &str =
    "leash: warning: cannot track processes on this system; nothing will be cleaned up";

/// A backend that reports no leftovers. Printing [`NO_TRACKING_WARNING`] is the caller's job.
pub struct NoTracking;

impl System for NoTracking {
    fn leftovers(&self) -> Vec<ProcInfo> {
        Vec::new()
    }

    fn signal(&self, _: ProcId, _: i32) -> SignalOutcome {
        SignalOutcome::Gone
    }

    fn is_alive(&self, _: ProcId) -> bool {
        false
    }
}

/// Prepares tracking for this platform and returns the backend.
///
/// On macOS this may replace the process image, in which case it does not
/// return, so it must run before anything that a fresh image would lose. On
/// Linux it makes `leash` a child subreaper. When tracking is impossible, it
/// prints [`NO_TRACKING_WARNING`] to stderr and returns [`NoTracking`].
pub fn setup() -> Box<dyn System> {
    #[cfg(target_os = "macos")]
    {
        macos::setup()
    }
    #[cfg(target_os = "linux")]
    {
        linux::setup()
    }
}

/// Replaces `system` with [`NoTracking`] and prints [`NO_TRACKING_WARNING`] to
/// stderr when [`System::tracks`] says that what the command, just started
/// with pid `command`, starts will not be found.
pub fn confirm(system: &mut Box<dyn System>, command: i32) {
    if !system.tracks(command) {
        // A closed or broken stderr must not change how the command runs.
        let _ = writeln!(io::stderr(), "{NO_TRACKING_WARNING}");
        *system = Box::new(NoTracking);
    }
}

/// Sends `signal` to `id` only if the process still has the start token in
/// `id`. `me` is `leash`'s own pid. `start_of` reads a pid's current start
/// token, or `None` when the process is missing or a zombie.
///
/// Returns `Denied` without signalling for pid 0, pid 1, `me`, and any
/// negative pid, which `kill` would read as a process group. Returns `Gone`
/// when the process is missing, a zombie, or has a different start token, or
/// when `kill` reports `ESRCH`. Any other `kill` failure, such as `EPERM`, is
/// `Denied`.
fn send_checked(
    me: i32,
    id: ProcId,
    signal: i32,
    start_of: impl FnOnce(i32) -> Option<u64>,
) -> SignalOutcome {
    if id.pid <= 1 || id.pid == me {
        return SignalOutcome::Denied;
    }
    if start_of(id.pid) != Some(id.start) {
        return SignalOutcome::Gone;
    }
    // SAFETY: `kill` takes no pointers; `id.pid` is above 1, so it cannot
    // address a process group or every process.
    if unsafe { libc::kill(id.pid, signal) } == 0 {
        return SignalOutcome::Sent;
    }
    match io::Error::last_os_error().raw_os_error() {
        Some(libc::ESRCH) => SignalOutcome::Gone,
        _ => SignalOutcome::Denied,
    }
}
