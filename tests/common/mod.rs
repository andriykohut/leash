//! Helpers shared by the integration tests: running `leash`, scratch
//! directories, and watching the processes the `orphaner` fixture leaves.

#![allow(dead_code)]

pub use std::path::{Path, PathBuf};
pub use std::process::{Command, ExitStatus, Stdio};
pub use std::time::{Duration, Instant};

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::thread;

pub const LEASH: &str = env!("CARGO_BIN_EXE_leash");
pub const ORPHANER: &str = env!("CARGO_BIN_EXE_orphaner");

const POLL: Duration = Duration::from_millis(10);

pub struct Run {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
    /// From starting `leash` until it exited and its output pipes closed.
    pub elapsed: Duration,
}

/// Runs `leash` with `args`, stdin from /dev/null and output captured.
pub fn leash(args: &[&str]) -> Run {
    leash_env(args, &[])
}

/// Like [`leash`], with `env` added to the inherited environment.
pub fn leash_env(args: &[&str], env: &[(&str, &str)]) -> Run {
    let start = Instant::now();
    let out = Command::new(LEASH)
        .args(args)
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    Run {
        status: out.status,
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        elapsed: start.elapsed(),
    }
}

/// An empty directory `<name>` under Cargo's temporary directory for tests.
/// Anything left there by an earlier run is deleted.
pub fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// The pid in `file`, waiting up to 5 seconds for the file to hold one. Panics
/// if it does not.
pub fn read_pid(file: &Path) -> i32 {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        // A shell's `echo $$ > file` creates the file before writing the pid.
        if let Some(pid) = fs::read_to_string(file)
            .ok()
            .and_then(|text| text.trim().parse().ok())
        {
            return pid;
        }
        assert!(Instant::now() < deadline, "no pid in {}", file.display());
        thread::sleep(POLL);
    }
}

/// Whether `pid` names a running process. False if it is missing or a zombie.
pub fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 delivers nothing; kill only reports whether the pid exists.
    let exists = unsafe { libc::kill(pid, 0) } == 0;
    exists && !zombie(pid)
}

/// Whether `/proc/<pid>/stat` shows state `Z` and `/proc/<pid>/task` lists at
/// most one thread. Linux shows `Z` for a process whose main thread has
/// exited while its other threads run on.
#[cfg(target_os = "linux")]
fn zombie(pid: i32) -> bool {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    // The state follows the command name, which is in parentheses and may itself contain ')'.
    let state_z = stat
        .rsplit_once(')')
        .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z'));
    state_z && fs::read_dir(format!("/proc/{pid}/task")).map_or(0, |tasks| tasks.count()) <= 1
}

/// Whether the kernel reports `pid` as a zombie. A killed leftover whose
/// parent is launchd stays one until launchd reaps it. False if `pid` cannot
/// be inspected.
#[cfg(target_os = "macos")]
fn zombie(pid: i32) -> bool {
    // SAFETY: proc_bsdinfo is plain data, for which all zero bytes is valid.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = size_of::<libc::proc_bsdinfo>() as i32;
    // SAFETY: `info` is a writable proc_bsdinfo of `size` bytes.
    let written =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    written == size && info.pbi_status == libc::SZOMB
}

/// Whether `pid` stops being [`alive`] within `limit`.
pub fn gone_within(pid: i32, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    while alive(pid) {
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(POLL);
    }
    true
}

/// Sends SIGKILL to `pid`, for test teardown.
pub fn kill_now(pid: i32) {
    // kill(0, ..) and kill(-1, ..) would reach the test's own process group or every process.
    assert!(pid > 0, "refusing to signal pid {pid}");
    // SAFETY: kill has no memory-safety preconditions.
    unsafe { libc::kill(pid, libc::SIGKILL) };
}

/// The first executable file named `program` in a directory on `PATH`.
pub fn which(program: &str) -> Option<String> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|file| {
            fs::metadata(file).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
        .map(|file| file.to_string_lossy().into_owned())
}
