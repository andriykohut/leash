//! Helpers shared by the integration tests: running `leash`, scratch
//! directories, and watching the processes the `orphaner` fixture leaves.

#![allow(dead_code)]

pub use std::path::{Path, PathBuf};
pub use std::process::{Command, ExitStatus, Stdio};
pub use std::time::{Duration, Instant};

use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::process::Child;
use std::ptr::null_mut;
use std::sync::Mutex;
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

/// A pseudo-terminal of 100 columns and 30 rows, with a shell in it as a user
/// has: the shell leads the session, runs `leash` in the foreground and
/// outlives it. Dropping it closes the terminal and ends the shell.
pub struct Tty {
    /// The side a terminal emulator holds; `None` once closed.
    emulator: Option<File>,
    /// The side the shell has, held open to read its settings.
    device: File,
    shell: Child,
    output: Vec<u8>,
    /// Where in `output` the next [`Tty::wait_for`] starts looking.
    from: usize,
}

/// Held while a terminal is made, so that no shell started by another test
/// inherits its descriptors and keeps it open.
static MAKING_TTY: Mutex<()> = Mutex::new(());

impl Tty {
    /// Runs `leash` with `args`, then prints `status=` and its exit status.
    pub fn leash(args: &[&str]) -> Tty {
        Tty::script(r#""$@"; echo "status=$?"; read -r _"#, args)
    }

    /// Runs `script` in the shell, with `leash` and `args` as its arguments.
    pub fn script(script: &str, args: &[&str]) -> Tty {
        let _guard = MAKING_TTY.lock().unwrap_or_else(|e| e.into_inner());
        let mut size = libc::winsize {
            ws_row: 30,
            ws_col: 100,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let (mut emulator, mut device) = (-1, -1);
        // SAFETY: every pointer is null or valid for the call, and both
        // descriptors are new and owned by nothing else.
        let (emulator, device) = unsafe {
            let made = libc::openpty(
                &mut emulator,
                &mut device,
                null_mut(),
                null_mut(),
                &raw mut size,
            );
            assert_eq!(made, 0, "openpty: {}", std::io::Error::last_os_error());
            for fd in [emulator, device] {
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
            libc::fcntl(emulator, libc::F_SETFL, libc::O_NONBLOCK);
            (File::from_raw_fd(emulator), File::from_raw_fd(device))
        };
        let mut shell = Command::new("/bin/sh");
        shell
            .args(["-c", script, "sh", LEASH])
            .args(args)
            .env("TERM", "xterm")
            .stdin(device.try_clone().unwrap())
            .stdout(device.try_clone().unwrap())
            .stderr(device.try_clone().unwrap());
        // SAFETY: the closure runs between fork and exec and only makes system
        // calls. Descriptor 0 is the terminal by then.
        unsafe {
            shell.pre_exec(|| {
                libc::setsid();
                libc::ioctl(0, libc::TIOCSCTTY as _, 0);
                for signal in [libc::SIGINT, libc::SIGQUIT, libc::SIGHUP] {
                    libc::signal(signal, libc::SIG_DFL);
                }
                Ok(())
            })
        };
        Tty {
            emulator: Some(emulator),
            device,
            shell: shell.spawn().unwrap(),
            output: Vec::new(),
            from: 0,
        }
    }

    /// Reads output until `text` appears after what an earlier call waited
    /// for, and returns all output so far. Panics after 10 seconds.
    pub fn wait_for(&mut self, text: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            self.drain();
            let new = &self.output[self.from..];
            let found = new.windows(text.len()).position(|w| w == text.as_bytes());
            let output = String::from_utf8_lossy(&self.output).into_owned();
            if let Some(at) = found {
                self.from += at + text.len();
                return output;
            }
            assert!(Instant::now() < deadline, "no {text:?} in {output:?}");
            thread::sleep(POLL);
        }
    }

    /// Reads whatever output there is. A terminal nobody reads from fills up
    /// and blocks the programs that write to it.
    pub fn drain(&mut self) {
        let mut chunk = [0; 4096];
        while let Some(emulator) = &mut self.emulator {
            match emulator.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => self.output.extend(&chunk[..n]),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    }

    /// Types `keys`.
    pub fn send(&mut self, keys: &[u8]) {
        self.emulator.as_mut().unwrap().write_all(keys).unwrap();
    }

    /// Closes the terminal, as closing its window does.
    pub fn close(&mut self) {
        self.emulator = None;
    }

    /// The input, output and local modes and the special characters.
    pub fn settings(&self) -> impl PartialEq + std::fmt::Debug + use<> {
        // SAFETY: termios is plain data, and `t` is writable for the call.
        let t = unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            assert_eq!(libc::tcgetattr(self.device.as_raw_fd(), &mut t), 0);
            t
        };
        (t.c_iflag, t.c_oflag, t.c_lflag, t.c_cc)
    }
}

impl Drop for Tty {
    fn drop(&mut self) {
        self.close();
        let _ = self.shell.kill();
        let _ = self.shell.wait();
    }
}
