//! Test fixture for `leash`, built only with the `fixtures` feature.
//!
//! Each mode either ends in a chosen way or leaves a process behind the way
//! real tools do, so tests can check what `leash` passes through and what it
//! cleans up. A leftover exits on its own after two minutes, so one that a
//! failed test missed does not linger.

use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{self, Command};
#[cfg(not(target_os = "linux"))]
use std::ptr::null_mut;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use libc::{SIG_DFL, SIG_IGN, SIGTERM, c_int};

const USAGE: &str = "usage: orphaner hold SECONDS EXIT_CODE | hold-ignoring-term SECONDS | die SIGNAL_NUMBER | leave PIDFILE [detach] [clean-env] [ignore-term] [respawn] [leader-exits] | leave-exec PIDFILE PROGRAM [ARGS...] | leave-exec-late PIDFILE PROGRAM [ARGS...]";

/// The mode that `leave ... clean-env` re-executes into: `orphaner leftover PIDFILE FLAGS...`.
const LEFTOVER: &str = "leftover";

const LIFETIME: Duration = Duration::from_secs(120);

const POLL: Duration = Duration::from_millis(10);

/// How long a `leave-exec-late` leftover waits before it execs.
const EXEC_DELAY: Duration = Duration::from_millis(50);

/// Upper bound on the descriptors [`close_inherited_fds`] closes, for when the
/// open-file limit is very high or unlimited.
const MAX_FD: libc::rlim_t = 4096;

/// Set by the SIGTERM handler of a `respawn` leftover.
static TERMINATED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy)]
enum OnTerm {
    Die,
    Ignore,
    Respawn,
}

struct LeaveFlags {
    detach: bool,
    clean_env: bool,
    on_term: OnTerm,
    leader_exits: bool,
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["hold", seconds, code] => {
            thread::sleep(Duration::from_secs(number(seconds)));
            process::exit(number(code));
        }
        ["hold-ignoring-term", seconds] => {
            set_disposition(SIGTERM, SIG_IGN);
            thread::sleep(Duration::from_secs(number(seconds)));
        }
        ["die", signal] => {
            let signal = number(signal);
            // Rust ignores SIGPIPE at startup, and other signals can be inherited ignored.
            set_disposition(signal, SIG_DFL);
            // SAFETY: raise has no memory-safety preconditions.
            unsafe { libc::raise(signal) };
            fail(&format!("signal {signal} did not end the process"));
        }
        ["leave", pidfile, flags @ ..] => leave(Path::new(pidfile), flags),
        [LEFTOVER, pidfile, flags @ ..] => stay(Path::new(pidfile), &leave_flags(flags)),
        ["leave-exec", pidfile, program, args @ ..] => {
            leave_exec(Path::new(pidfile), program, args)
        }
        ["leave-exec-late", pidfile, program, args @ ..] => {
            leave_exec_late(Path::new(pidfile), program, args)
        }
        _ => fail(USAGE),
    }
}

/// Starts a leftover that writes its own pid to `pidfile`, and exits once the file exists.
fn leave(pidfile: &Path, flags: &[&str]) -> ! {
    let options = leave_flags(flags);
    if fork() == 0 {
        if options.detach {
            detach();
        }
        if options.clean_env {
            let err = Command::new(env::current_exe().unwrap())
                .arg(LEFTOVER)
                .arg(pidfile)
                .args(flags)
                .env_clear()
                .exec();
            fail(&format!("cannot re-execute: {err}"));
        }
        stay(pidfile, &options);
    }
    while !pidfile.exists() {
        thread::sleep(POLL);
    }
    process::exit(0)
}

fn leave_flags(flags: &[&str]) -> LeaveFlags {
    let mut options = LeaveFlags {
        detach: false,
        clean_env: false,
        on_term: OnTerm::Die,
        leader_exits: false,
    };
    for flag in flags {
        match *flag {
            "detach" => options.detach = true,
            "clean-env" => options.clean_env = true,
            "ignore-term" => options.on_term = OnTerm::Ignore,
            "respawn" => options.on_term = OnTerm::Respawn,
            "leader-exits" => options.leader_exits = true,
            _ => fail(USAGE),
        }
    }
    options
}

/// Runs as a leftover: sets up the reaction to SIGTERM, writes this process's
/// pid to `pidfile`, then sleeps for [`LIFETIME`]. A `Respawn` leftover that
/// receives SIGTERM starts a replacement instead and exits.
///
/// With `leader_exits`, the main thread exits first and a second thread does
/// the rest, writing the pid only once the main thread is gone. On Linux the
/// process then shows state `Z` while it still runs.
fn stay(pidfile: &Path, options: &LeaveFlags) -> ! {
    close_inherited_fds(&[]);
    silence_stdio();
    match options.on_term {
        OnTerm::Die => set_disposition(SIGTERM, SIG_DFL),
        OnTerm::Ignore => set_disposition(SIGTERM, SIG_IGN),
        OnTerm::Respawn => set_disposition(
            SIGTERM,
            on_sigterm as extern "C" fn(c_int) as libc::sighandler_t,
        ),
    }
    if options.leader_exits {
        // SAFETY: pthread_self has no preconditions.
        let main = unsafe { libc::pthread_self() };
        let pidfile = pidfile.to_owned();
        thread::spawn(move || {
            wait_for_exit(main);
            live(&pidfile)
        });
        exit_thread();
    }
    live(pidfile)
}

/// Ends the calling thread; the process's other threads run on.
fn exit_thread() -> ! {
    #[cfg(target_os = "linux")]
    {
        // glibc's pthread_exit unwinds the stack. The catch_unwind that Rust
        // puts around main catches that unwind, and glibc then aborts the
        // process with "FATAL: exception not rethrown".
        // SAFETY: the exit system call ends only the calling thread and skips
        // unwinding, so no destructor of the abandoned frames runs.
        unsafe { libc::syscall(libc::SYS_exit, 0) };
        unreachable!("the exit system call returned");
    }
    #[cfg(not(target_os = "linux"))]
    {
        // SAFETY: on macOS, pthread_exit runs the thread's cleanup handlers
        // without unwinding its stack.
        unsafe { libc::pthread_exit(null_mut()) }
    }
}

/// Waits until `main`, the process's main thread, has exited. Fails if that is
/// not seen within [`LIFETIME`].
#[cfg(target_os = "linux")]
fn wait_for_exit(_main: libc::pthread_t) {
    // Joining a main thread that left through the exit system call never
    // returned on Ubuntu 26.04 (glibc 2.43, Linux 7.0). The state field of
    // /proc/self/stat describes the main thread and turns to `Z` once it exits.
    let deadline = Instant::now() + LIFETIME;
    loop {
        let stat = fs::read_to_string("/proc/self/stat")
            .unwrap_or_else(|err| fail(&format!("/proc/self/stat: {err}")));
        let state = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().next());
        if state == Some("Z") {
            return;
        }
        if Instant::now() >= deadline {
            fail("the main thread did not exit");
        }
        thread::sleep(POLL);
    }
}

/// Waits until `thread` has exited. Fails if it cannot be joined.
#[cfg(not(target_os = "linux"))]
fn wait_for_exit(thread: libc::pthread_t) {
    // SAFETY: `thread` is joinable and no other thread joins it; a null
    // pointer discards its exit value.
    let err = unsafe { libc::pthread_join(thread, null_mut()) };
    if err != 0 {
        fail(&format!(
            "pthread_join: {}",
            io::Error::from_raw_os_error(err)
        ));
    }
}

/// The rest of [`stay`], after the reaction to SIGTERM is set up.
fn live(pidfile: &Path) -> ! {
    write_pid(pidfile);
    let deadline = Instant::now() + LIFETIME;
    while !TERMINATED.load(Ordering::SeqCst) {
        if Instant::now() >= deadline {
            process::exit(0);
        }
        thread::sleep(POLL);
    }
    respawn(pidfile)
}

extern "C" fn on_sigterm(_: c_int) {
    TERMINATED.store(true, Ordering::SeqCst);
}

/// Starts a replacement that dies on SIGTERM, waits until it has written its
/// pid to `pidfile`, and exits.
fn respawn(pidfile: &Path) -> ! {
    let child = fork();
    if child == 0 {
        close_inherited_fds(&[]);
        set_disposition(SIGTERM, SIG_DFL);
        write_pid(pidfile);
        thread::sleep(LIFETIME);
        process::exit(0);
    }
    let expected = child.to_string();
    while !fs::read_to_string(pidfile).is_ok_and(|text| text == expected) {
        thread::sleep(POLL);
    }
    process::exit(0)
}

/// Detaches a process that writes its pid to `pidfile` and then execs
/// `program`, and exits once that exec has happened.
fn leave_exec(pidfile: &Path, program: &str, args: &[&str]) -> ! {
    // Both ends are close-on-exec. The reader sees end-of-file once the
    // detached process has exec'd or exited and the intermediate has exited.
    let (mut reader, writer) = io::pipe().unwrap();
    if fork() == 0 {
        drop(reader);
        close_inherited_fds(&[writer.as_raw_fd()]);
        detach();
        // A close-on-exec copy, so a failed exec can still be reported once
        // stderr points at /dev/null.
        let stderr = io::stderr().as_fd().try_clone_to_owned().unwrap();
        silence_stdio();
        write_pid(pidfile);
        let err = Command::new(program).args(args).exec();
        let _ = writeln!(File::from(stderr), "orphaner: cannot run {program}: {err}");
        process::exit(1);
    }
    drop(writer);
    reader.read_to_end(&mut Vec::new()).unwrap();
    process::exit(0)
}

/// Starts a process that writes its pid to `pidfile` and execs `program` only
/// [`EXEC_DELAY`] later, and exits once the file exists, so before that exec.
fn leave_exec_late(pidfile: &Path, program: &str, args: &[&str]) -> ! {
    if fork() == 0 {
        close_inherited_fds(&[]);
        silence_stdio();
        write_pid(pidfile);
        thread::sleep(EXEC_DELAY);
        let _ = Command::new(program).args(args).exec();
        process::exit(1);
    }
    while !pidfile.exists() {
        thread::sleep(POLL);
    }
    process::exit(0)
}

/// Returns 0 in the child and the child's pid in the parent.
fn fork() -> libc::pid_t {
    // SAFETY: the fixture is single-threaded, so the child can go on running Rust code.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork: {}", io::Error::last_os_error());
    pid
}

/// Double fork with a new session: the calling process starts a session,
/// forks, and exits, so execution continues in a process whose parent is gone
/// and that is not a session leader.
fn detach() {
    // SAFETY: setsid has no memory-safety preconditions.
    unsafe { libc::setsid() };
    if fork() != 0 {
        // SAFETY: _exit ends the intermediate without running exit handlers it inherited.
        unsafe { libc::_exit(0) };
    }
}

/// Points stdin, stdout and stderr at /dev/null. A test that reads `leash`'s
/// output through pipes waits until every holder closes them, so a leftover
/// that kept them would stall the test until it exits and hide whether `leash`
/// killed it.
fn silence_stdio() {
    let null = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/null")
        .unwrap();
    for fd in 0..=2 {
        // SAFETY: both descriptors are open; dup2 only replaces the standard one.
        unsafe { libc::dup2(null.as_raw_fd(), fd) };
    }
}

/// Closes every descriptor above 2 except those in `keep`, up to the soft
/// open-file limit or [`MAX_FD`], whichever is lower.
///
/// The standard library on macOS creates a pipe and then marks it
/// close-on-exec, so a test spawning a process in that gap leaks the pipe into
/// it, and from there into every leftover. A test reading `leash`'s output
/// through that pipe would wait until the leftover holding it exits.
fn close_inherited_fds(keep: &[RawFd]) {
    let mut limit = libc::rlimit {
        rlim_cur: MAX_FD,
        rlim_max: MAX_FD,
    };
    // SAFETY: `limit` is valid for getrlimit to write to.
    unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) };
    for fd in 3..limit.rlim_cur.min(MAX_FD) as RawFd {
        if !keep.contains(&fd) {
            // SAFETY: every descriptor above 2 that a Rust object in this
            // process owns is in `keep`, so none is closed under its owner.
            unsafe { libc::close(fd) };
        }
    }
}

/// Writes this process's pid through a rename, so a reader sees either no file
/// or the whole pid.
fn write_pid(pidfile: &Path) {
    let pid = process::id();
    let temp = pidfile.with_extension(format!("{pid}.tmp"));
    fs::write(&temp, pid.to_string()).unwrap();
    fs::rename(&temp, pidfile).unwrap();
}

fn set_disposition(signal: c_int, action: libc::sighandler_t) {
    // SAFETY: every action passed is SIG_DFL, SIG_IGN or a handler that only stores to an atomic.
    unsafe { libc::signal(signal, action) };
}

fn number<T: FromStr>(text: &str) -> T {
    text.parse().unwrap_or_else(|_| fail(USAGE))
}

fn fail(message: &str) -> ! {
    eprintln!("orphaner: {message}");
    process::exit(2)
}
