//! The boundary between the platform-independent cleanup loop and the
//! per-OS backends.
//!
//! A backend knows which processes belong to a run and how to signal them
//! safely. The cleanup loop sees them only through [`System`], which keeps the
//! loop testable with a scripted fake.

use std::time::Duration;

/// Identifies one process across pid reuse: the kernel recycles pids, so a pid
/// is paired with the process's start time.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ProcId {
    pub pid: i32,
    /// Opaque per-OS start-time token. Outside the backend that made it, only
    /// equality is meaningful.
    pub start: u64,
}

#[derive(Clone, Debug)]
pub struct ProcInfo {
    pub id: ProcId,
    pub ppid: i32,
    /// The full command line, which `--keep` patterns match against. The
    /// program name when the command line is blank or cannot be read.
    pub cmdline: String,
    /// The process has not run exec since it was forked, or is in the middle of
    /// an exec, so `cmdline` may be its parent's command line or a bare program
    /// name. Stays true for a process that never execs. On Linux also true for
    /// a process whose command line is blank.
    pub exec_pending: bool,
    /// Time since the process started. Zero if the clock was set back to before that.
    pub age: Duration,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SignalOutcome {
    Sent,
    /// The process is missing, a zombie, or another process now holds the pid.
    Gone,
    /// Signalling is not permitted, or the target is pid 0, pid 1 or `leash` itself.
    Denied,
}

pub trait System {
    /// Processes attributed to this run, excluding `leash` itself and zombies.
    /// Only called after the command has ended.
    fn leftovers(&self) -> Vec<ProcInfo>;

    /// Sends `signal` only if the process still has the start token in `id`.
    fn signal(&self, id: ProcId, signal: i32) -> SignalOutcome;

    /// Whether the process with the start token in `id` is still running.
    fn is_alive(&self, id: ProcId) -> bool;

    /// Whether what the command starts will be attributed to this run, judged
    /// from the command itself right after it started with pid `command`.
    /// False only when the backend sees that it will not. A backend that
    /// settles this during setup keeps the default, true.
    fn tracks(&self, _command: i32) -> bool {
        true
    }
}
