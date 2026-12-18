//! Process inspection and identity-checked signalling on macOS.
//!
//! The kernel recycles pids, so every signal is preceded by a fresh read of the
//! target's start time; a process is the same one only if pid and start time
//! both match. [`send`] is the single path by which `leash` signals anything on
//! macOS, and it is built from the primitives here: listing pids, describing
//! one process, and the guarded `kill`.

use std::io;
use std::mem::{size_of, zeroed};
use std::ptr::null_mut;

use libc::{c_char, c_int, c_void};

use crate::proc::{ProcId, ProcInfo, SignalOutcome};

/// Every pid the kernel lists, including pid 0 and processes of other users.
pub(crate) fn all_pids() -> Vec<i32> {
    // SAFETY: a null buffer of size 0 asks only for the number of pids.
    let count = unsafe { libc::proc_listallpids(null_mut(), 0) };
    // Processes may start between this call and the next, so leave headroom.
    let mut pids = vec![0i32; usize::try_from(count).unwrap_or(0) * 2 + 64];
    let bytes = (pids.len() * size_of::<i32>()) as c_int;
    // SAFETY: `pids` is writable for `bytes` bytes.
    let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    pids.truncate(usize::try_from(count).unwrap_or(0));
    pids
}

/// Describes the process `pid`, or returns `None` if it is missing or a zombie.
///
/// `cmdline` is the process's arguments joined by spaces. When the kernel
/// refuses to reveal them (other users' and protected processes), it is the
/// process name.
pub(crate) fn info(pid: i32) -> Option<ProcInfo> {
    let bsd = bsd_info(pid)?;
    let name = match c_string(&bsd.pbi_name) {
        name if name.is_empty() => c_string(&bsd.pbi_comm),
        name => name,
    };
    let cmdline = argv(pid).map_or_else(|| name.clone(), |words| words.join(" "));
    Some(ProcInfo {
        id: ProcId {
            pid,
            start: start_token(&bsd),
        },
        ppid: bsd.pbi_ppid as i32,
        name,
        cmdline,
    })
}

/// Extracts the arguments from a `KERN_PROCARGS2` buffer.
///
/// The buffer holds a native-endian `i32` argument count, the executable path,
/// NUL padding, that many NUL-terminated arguments, and then the environment,
/// which is ignored. Returns `None` if the buffer is too short for the count or
/// holds fewer arguments than it declares.
pub(crate) fn parse_procargs2(buf: &[u8]) -> Option<Vec<String>> {
    let (argc, rest) = buf.split_first_chunk::<4>()?;
    let argc = usize::try_from(i32::from_ne_bytes(*argc)).ok()?;
    let rest = &rest[rest.iter().position(|&b| b == 0)?..];
    let rest = &rest[rest.iter().position(|&b| b != 0)?..];
    let argv: Vec<String> = rest
        .split(|&b| b == 0)
        .take(argc)
        .map(|word| String::from_utf8_lossy(word).into_owned())
        .collect();
    (argv.len() == argc).then_some(argv)
}

/// Sends `signal` to `id` only if the process still has the start token in
/// `id`. `me` is `leash`'s own pid.
///
/// Returns `Denied` without signalling for pid 0, pid 1, `me`, and any
/// negative pid, which `kill` would read as a process group. Returns `Gone`
/// when the process is missing, a zombie, or has a different start token, or
/// when `kill` reports `ESRCH`. Any other `kill` failure, such as `EPERM`, is
/// `Denied`.
pub(crate) fn send(me: i32, id: ProcId, signal: i32) -> SignalOutcome {
    if id.pid <= 1 || id.pid == me {
        return SignalOutcome::Denied;
    }
    if !alive(id) {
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

/// Whether the process with the start token in `id` exists and is not a zombie.
pub(crate) fn alive(id: ProcId) -> bool {
    bsd_info(id.pid).is_some_and(|bsd| start_token(&bsd) == id.start)
}

/// The kernel's BSD-level description of `pid`; `None` if the process is
/// missing or a zombie.
fn bsd_info(pid: i32) -> Option<libc::proc_bsdinfo> {
    // SAFETY: `proc_bsdinfo` is plain integers and byte arrays, for which
    // all-zero is a valid value.
    let mut bsd: libc::proc_bsdinfo = unsafe { zeroed() };
    let size = size_of::<libc::proc_bsdinfo>() as c_int;
    // SAFETY: `bsd` is writable for `size` bytes.
    let written = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&raw mut bsd).cast::<c_void>(),
            size,
        )
    };
    (written == size && bsd.pbi_status != libc::SZOMB).then_some(bsd)
}

/// Start time in microseconds since the epoch.
fn start_token(bsd: &libc::proc_bsdinfo) -> u64 {
    bsd.pbi_start_tvsec * 1_000_000 + bsd.pbi_start_tvusec
}

/// The text before the first NUL; a name that fills its field has no NUL.
fn c_string(field: &[c_char]) -> String {
    let bytes: Vec<u8> = field
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The arguments of `pid`; `None` if the kernel refuses them or the buffer
/// does not parse.
fn argv(pid: i32) -> Option<Vec<String>> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut len = 0usize;
    // SAFETY: `mib` has the 3 entries named by the count; a null output
    // buffer asks only for the size.
    let sized = unsafe { libc::sysctl(mib.as_mut_ptr(), 3, null_mut(), &mut len, null_mut(), 0) };
    if sized != 0 {
        return None;
    }
    let mut buf = vec![0u8; len];
    // SAFETY: `buf` is writable for `len` bytes, and `len` is updated to the
    // number of bytes written.
    let read = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buf.as_mut_ptr().cast(),
            &mut len,
            null_mut(),
            0,
        )
    };
    if read != 0 {
        return None;
    }
    buf.truncate(len);
    parse_procargs2(&buf)
}

#[cfg(test)]
mod tests {
    use std::ops::{Deref, DerefMut};
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Child, Command};

    use super::*;

    /// A `/bin/sleep 30` child that is killed and reaped when dropped, so a
    /// failing assertion leaves nothing running.
    struct Sleeper(Child);

    impl Deref for Sleeper {
        type Target = Child;

        fn deref(&self) -> &Child {
            &self.0
        }
    }

    impl DerefMut for Sleeper {
        fn deref_mut(&mut self) -> &mut Child {
            &mut self.0
        }
    }

    impl Drop for Sleeper {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn sleeper() -> Sleeper {
        Sleeper(Command::new("/bin/sleep").arg("30").spawn().unwrap())
    }

    fn me() -> i32 {
        std::process::id() as i32
    }

    #[test]
    fn procargs2_extracts_argv() {
        let mut b = 3i32.to_ne_bytes().to_vec();
        b.extend(b"/bin/sh\0\0\0\0sh\0-c\0echo hi\0PATH=/bin\0");
        assert_eq!(parse_procargs2(&b).unwrap(), ["sh", "-c", "echo hi"]);
    }

    #[test]
    fn procargs2_rejects_garbage() {
        assert!(parse_procargs2(&[1, 2]).is_none());
    }

    #[test]
    fn info_describes_a_child() {
        let c = sleeper();
        let i = info(c.id() as i32).unwrap();
        assert_eq!(i.ppid, me());
        assert_eq!(i.name, "sleep");
        assert_eq!(i.cmdline, "/bin/sleep 30");
        assert!(i.id.start > 0);
    }

    #[test]
    fn info_of_a_missing_pid_is_none() {
        assert!(info(i32::MAX - 7).is_none());
    }

    #[test]
    fn all_pids_includes_this_process() {
        assert!(all_pids().contains(&me()));
    }

    #[test]
    fn send_checks_identity() {
        let mut c = sleeper();
        let id = info(c.id() as i32).unwrap().id;
        let stale = ProcId {
            pid: id.pid,
            start: id.start + 1,
        };
        assert_eq!(send(me(), stale, libc::SIGTERM), SignalOutcome::Gone);
        assert!(alive(id));
        assert_eq!(send(me(), id, libc::SIGTERM), SignalOutcome::Sent);
        assert_eq!(c.wait().unwrap().signal(), Some(libc::SIGTERM));
        assert!(!alive(id));
    }

    #[test]
    fn send_refuses_init_and_self() {
        let own = info(me()).unwrap().id;
        assert_eq!(send(me(), own, 0), SignalOutcome::Denied);
        let init = ProcId { pid: 1, start: 0 };
        assert_eq!(send(me(), init, 0), SignalOutcome::Denied);
        let kernel = ProcId { pid: 0, start: 0 };
        assert_eq!(send(me(), kernel, 0), SignalOutcome::Denied);
    }
}
