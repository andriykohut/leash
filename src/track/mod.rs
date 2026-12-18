//! Choosing how this platform finds the processes a run leaves behind.
//!
//! Each platform attributes processes to a run its own way and gets its own
//! [`System`] backend. Where that is impossible, [`NoTracking`] lets `leash`
//! still run the command and clean up nothing.

#[cfg(target_os = "macos")]
mod macos;

use crate::proc::{ProcId, ProcInfo, SignalOutcome, System};

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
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
/// return, so it must run before anything that a fresh image would lose. When
/// tracking is impossible there, it prints [`NO_TRACKING_WARNING`] to stderr
/// and returns [`NoTracking`].
pub fn setup() -> Box<dyn System> {
    #[cfg(target_os = "macos")]
    {
        macos::setup()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Box::new(NoTracking)
    }
}
