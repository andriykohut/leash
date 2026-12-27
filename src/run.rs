//! Starting the wrapped command and waiting for it without changing how it
//! behaves.
//!
//! The command shares `leash`'s process group, so Ctrl-C and Ctrl-\ from the
//! terminal reach it directly; `leash` only counts them and keeps waiting.
//! SIGTERM and SIGHUP are addressed to `leash` alone, so `leash` passes them on
//! and, if the command outlives the grace period, kills it. The signal
//! handlers and the waiting code share state only through atomics, because a
//! handler may do nothing that is not async-signal-safe.

use std::ffi::{CStr, OsStr, OsString};
use std::io;
use std::os::unix::process::CommandExt;
use std::process::Command;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering::SeqCst};
use std::time::Duration;

use libc::{SIG_DFL, SIG_IGN, SIGALRM, SIGCHLD, SIGHUP, SIGINT, SIGKILL, SIGQUIT, SIGTERM, c_int};

pub enum CommandEnd {
    /// The command exited with this status.
    Exited(i32),
    /// The command was killed by this signal.
    Signaled(i32),
}

/// Why the command could not be started. Each variant holds the message for stderr.
pub enum SpawnError {
    NotFound(String),
    CannotExecute(String),
}

/// Pid of the running command; 0 while there is none.
static COMMAND: AtomicI32 = AtomicI32::new(0);

/// SIGTERM or SIGHUP that arrived while there was no command to pass it to; 0 if none.
static PENDING_STOP: AtomicI32 = AtomicI32::new(0);

static INTERRUPTS: AtomicUsize = AtomicUsize::new(0);

/// The grace period in whole seconds, rounded up and capped at
/// [`MAX_ALARM_SECONDS`]. 0 means SIGKILL at once.
static GRACE_SECONDS: AtomicU32 = AtomicU32::new(0);

/// macOS `alarm` fails for longer timers, which would leave the command never killed.
const MAX_ALARM_SECONDS: u64 = 100_000_000;

/// Set by the first SIGTERM or SIGHUP passed to the command. Only that one
/// starts the grace timer, so a supervisor that repeats the signal cannot
/// postpone the SIGKILL. Until it is set, no SIGALRM comes from `leash`'s timer.
static GRACE_STARTED: AtomicBool = AtomicBool::new(false);

/// SIGCHLD was ignored when `leash` started. `leash` sets it to the default,
/// because an ignored SIGCHLD can make the kernel reap the command before
/// `waitpid` sees it end; [`run`] gives the command SIGCHLD back ignored.
static SIGCHLD_IGNORED: AtomicBool = AtomicBool::new(false);

/// SIGALRM was ignored when `leash` started. `leash` handles it anyway for the
/// grace timer; [`run`] gives the command SIGALRM back ignored.
static SIGALRM_IGNORED: AtomicBool = AtomicBool::new(false);

/// Installs handlers for SIGINT, SIGQUIT, SIGTERM and SIGHUP. Must be called before [`run`].
///
/// Each of the four is counted by [`interrupts`]. SIGTERM and SIGHUP are also
/// sent on to the command, which gets SIGKILL if it is still running `grace`
/// after the first of them, rounded up to whole seconds and capped at about
/// three years. A signal of the four that is ignored when `leash` starts (as
/// under `nohup` or `&` in a script) gets no handler and stays ignored, so the
/// command inherits it ignored. SIGCHLD is set to the default and SIGALRM gets
/// a handler even when ignored at start; [`run`] restores them for the command.
pub fn install_handlers(grace: Duration) {
    let seconds = grace
        .as_secs()
        .saturating_add(u64::from(grace.subsec_nanos() > 0))
        .min(MAX_ALARM_SECONDS);
    GRACE_SECONDS.store(seconds as u32, SeqCst);

    let handlers: [(c_int, extern "C" fn(c_int)); 4] = [
        (SIGINT, on_interrupt),
        (SIGQUIT, on_interrupt),
        (SIGTERM, on_stop),
        (SIGHUP, on_stop),
    ];
    for (signal, handler) in handlers {
        // A handled signal is reset to the default in the command at exec.
        if !ignored(signal) {
            set_action(signal, handler as libc::sighandler_t);
        }
    }
    if ignored(SIGCHLD) {
        SIGCHLD_IGNORED.store(true, SeqCst);
        set_action(SIGCHLD, SIG_DFL);
    }
    SIGALRM_IGNORED.store(ignored(SIGALRM), SeqCst);
    set_action(
        SIGALRM,
        on_alarm as extern "C" fn(c_int) as libc::sighandler_t,
    );
}

/// How many of SIGINT, SIGQUIT, SIGTERM and SIGHUP have arrived so far.
pub fn interrupts() -> usize {
    INTERRUPTS.load(SeqCst)
}

/// Whether SIGTERM or SIGHUP has arrived, so that `leash` was told to stop.
pub fn stop_requested() -> bool {
    GRACE_STARTED.load(SeqCst) || PENDING_STOP.load(SeqCst) != 0
}

/// Runs `command` and waits for it to end. `started` gets the command's pid as
/// soon as it has started, before `run` waits.
///
/// The command inherits `leash`'s stdio, environment (minus `LEASH_REEXEC`),
/// working directory and process group. A signal ignored when `leash` started
/// reaches the command ignored, except SIGPIPE, which the standard library
/// resets to the default. Fails without running anything when the program
/// cannot be started. Any other child that ends meanwhile is reaped and
/// ignored. `command` must not be empty.
pub fn run(command: &[OsString], started: impl FnOnce(i32)) -> Result<CommandEnd, SpawnError> {
    let program = &command[0];
    let mut cmd = Command::new(program);
    cmd.args(&command[1..])
        // The guard `leash` sets when it re-executes itself on macOS.
        .env_remove("LEASH_REEXEC");
    let (chld_ignored, alrm_ignored) = (SIGCHLD_IGNORED.load(SeqCst), SIGALRM_IGNORED.load(SeqCst));
    if chld_ignored || alrm_ignored {
        // SAFETY: the closure runs between fork and exec, where it only calls
        // set_action, which is async-signal-safe.
        unsafe {
            cmd.pre_exec(move || {
                if chld_ignored {
                    set_action(SIGCHLD, SIG_IGN);
                }
                if alrm_ignored {
                    set_action(SIGALRM, SIG_IGN);
                }
                Ok(())
            })
        };
    }
    let pid = cmd.spawn().map_err(|err| spawn_error(program, &err))?.id() as i32;
    started(pid);

    COMMAND.store(pid, SeqCst);
    let pending = PENDING_STOP.swap(0, SeqCst);
    if pending != 0 {
        forward(pending);
    }

    loop {
        let mut status = 0;
        // SAFETY: `status` is a valid place for waitpid to write to.
        let reaped = unsafe { libc::waitpid(-1, &mut status, 0) };
        if reaped == -1 {
            let err = io::Error::last_os_error();
            assert_eq!(err.kind(), io::ErrorKind::Interrupted, "waitpid: {err}");
            continue;
        }
        if reaped != pid {
            continue;
        }
        COMMAND.store(0, SeqCst);
        // SAFETY: alarm has no memory-safety preconditions; 0 cancels the pending one.
        unsafe { libc::alarm(0) };
        return Ok(if libc::WIFSIGNALED(status) {
            CommandEnd::Signaled(libc::WTERMSIG(status))
        } else {
            CommandEnd::Exited(libc::WEXITSTATUS(status))
        });
    }
}

fn spawn_error(program: &OsStr, err: &io::Error) -> SpawnError {
    let message = format!("leash: {}: {}", program.display(), describe(err));
    if err.kind() == io::ErrorKind::NotFound {
        SpawnError::NotFound(message)
    } else {
        SpawnError::CannotExecute(message)
    }
}

/// The system's text for `err`, without the "(os error N)" that `Display` appends.
fn describe(err: &io::Error) -> String {
    match err.raw_os_error() {
        // SAFETY: strerror returns a NUL-terminated string that stays valid until
        // the next strerror call, and `leash` has a single thread.
        Some(code) => unsafe { CStr::from_ptr(libc::strerror(code)) }
            .to_string_lossy()
            .into_owned(),
        None => err.to_string(),
    }
}

fn ignored(signal: c_int) -> bool {
    // SAFETY: an all-zero sigaction is a valid value for sigaction to overwrite.
    let mut current: libc::sigaction = unsafe { std::mem::zeroed() };
    // SAFETY: a null new action only reads the current one into `current`.
    unsafe { libc::sigaction(signal, ptr::null(), &mut current) };
    current.sa_sigaction == libc::SIG_IGN
}

/// Sets the disposition of `signal` to `action`: SIG_DFL, SIG_IGN or a handler.
/// Without SA_RESTART, so a waitpid in progress returns EINTR when a handler
/// runs. Async-signal-safe.
fn set_action(signal: c_int, action: libc::sighandler_t) {
    // SAFETY: an all-zero sigaction is a valid value; every field that matters is set below.
    let mut new: libc::sigaction = unsafe { std::mem::zeroed() };
    new.sa_sigaction = action;
    // SAFETY: both pointers are valid for the duration of the calls, and each
    // handler only touches atomics and calls kill and alarm.
    unsafe {
        libc::sigemptyset(&mut new.sa_mask);
        libc::sigaction(signal, &new, ptr::null_mut());
    }
}

extern "C" fn on_interrupt(_: c_int) {
    INTERRUPTS.fetch_add(1, SeqCst);
}

extern "C" fn on_stop(signal: c_int) {
    INTERRUPTS.fetch_add(1, SeqCst);
    if !forward(signal) {
        PENDING_STOP.store(signal, SeqCst);
    }
}

/// Ends the grace period with SIGKILL. A SIGALRM that arrives before the grace
/// timer started is not `leash`'s: an alarm still pending from before `leash`
/// was exec'd, or one sent from outside. It is passed on, so the command sees
/// what it would see without `leash`.
extern "C" fn on_alarm(signal: c_int) {
    let pid = COMMAND.load(SeqCst);
    if pid > 0 {
        let send = if GRACE_STARTED.load(SeqCst) {
            SIGKILL
        } else {
            signal
        };
        // SAFETY: kill is async-signal-safe; `pid` is the command, never 0 or a group.
        unsafe { libc::kill(pid, send) };
    }
}

/// Sends `signal` to the command and, the first time, starts the grace timer.
/// Returns false, sending nothing, when there is no command. Async-signal-safe.
fn forward(signal: c_int) -> bool {
    let pid = COMMAND.load(SeqCst);
    // kill(0, ..) would reach the whole process group, which holds the user's shell pipeline.
    if pid <= 0 {
        return false;
    }
    // SAFETY: kill is async-signal-safe; `pid` is the command, never 0 or a group.
    unsafe { libc::kill(pid, signal) };
    if GRACE_STARTED.swap(true, SeqCst) {
        return true;
    }
    let seconds = GRACE_SECONDS.load(SeqCst);
    // SAFETY: kill and alarm are async-signal-safe; `pid` is the command, never 0 or a group.
    unsafe {
        if seconds == 0 {
            libc::kill(pid, SIGKILL);
        } else {
            libc::alarm(seconds);
        }
    }
    true
}
