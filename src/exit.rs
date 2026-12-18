//! Ending `leash` the way the command ended.
//!
//! Dying from the command's signal, rather than exiting with `128 + N`,
//! matters to callers: a shell script or loop that runs `leash` stops on
//! Ctrl-C only if it sees its child die from the interrupt.

use std::process;

use crate::run::CommandEnd;

/// Exits with the command's exit status, or dies from the signal that killed it.
///
/// Before dying, core dumps are disabled, since a dump of `leash` is of no use.
/// If the signal does not end `leash` (it is blocked in an inherited signal
/// mask), exits with `128 + signal`.
pub fn finish(end: CommandEnd) -> ! {
    match end {
        CommandEnd::Exited(code) => process::exit(code),
        CommandEnd::Signaled(signal) => {
            let no_core = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            // SAFETY: `no_core` is valid for the call; signal and raise have no
            // memory-safety preconditions.
            unsafe {
                libc::setrlimit(libc::RLIMIT_CORE, &no_core);
                // A handled or ignored signal would not end `leash` when raised:
                // `leash` handles the stop signals and SIGALRM, and the Rust
                // runtime ignores SIGPIPE at startup.
                libc::signal(signal, libc::SIG_DFL);
                libc::raise(signal);
            }
            process::exit(128 + signal)
        }
    }
}
