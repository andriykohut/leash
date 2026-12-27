//! Finding a run's processes on macOS through the responsible-process record,
//! and signalling them safely.
//!
//! macOS records for every process which process is "responsible" for it. A
//! new process inherits its parent's record, and keeps it through a double
//! fork, a new session and the death of its parent, but only while the
//! responsible process is alive. So `leash` makes itself responsible for
//! itself, by re-executing in place with the "disclaim" spawn attribute, and
//! starts the command with an ordinary spawn: everything the command starts is
//! then attributed to `leash`, and the run's leftovers are the processes still
//! attributed to it when the command has ended. The two calls behind this are
//! undocumented, so they are looked up at run time.
//!
//! A program that is responsible for itself, as a launchd job is, and execs
//! `leash` hands it its pid, and with it the attribution of what that program
//! already started. Those processes, and what descends from them, are not
//! part of the run, so `leash` records them before the command starts and
//! leaves them out.
//!
//! The kernel recycles pids, so every signal is preceded by a fresh read of the
//! target's start time; a process is the same one only if pid and start time
//! both match. [`send`] is the single path by which `leash` signals anything on
//! macOS: the shared guard [`super::send_checked`], given the start time read
//! here.

use std::env;
use std::ffi::{CStr, CString, OsStr};
use std::io::{self, Write};
use std::iter;
use std::mem::{size_of, transmute, zeroed};
use std::os::unix::ffi::OsStrExt;
use std::process;
use std::ptr::{null, null_mut};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use libc::{c_char, c_int, c_short, c_void, posix_spawnattr_t};

use super::{NO_TRACKING_WARNING, NoTracking, send_checked};
use crate::proc::{ProcId, ProcInfo, SignalOutcome, System};

/// Set in `pbi_flags` once a process has called exec; a fork starts without
/// it. From `<sys/proc_info.h>`; the `libc` crate does not define it.
const PROC_FLAG_EXEC: u32 = 0x4000;

/// The two undocumented libSystem calls behind responsible-process tracking.
pub(crate) struct Responsibility {
    /// `responsibility_get_pid_responsible_for_pid`
    get: unsafe extern "C" fn(libc::pid_t) -> libc::pid_t,
    /// `responsibility_spawnattrs_setdisclaim`
    disclaim: unsafe extern "C" fn(*mut libc::posix_spawnattr_t, libc::c_int) -> libc::c_int,
}

impl Responsibility {
    /// The pid of the process responsible for `pid`, or -1 when the kernel
    /// will not say, as for processes of other users.
    fn responsible_for(&self, pid: i32) -> i32 {
        // SAFETY: the function takes a pid by value and touches no memory of ours.
        unsafe { (self.get)(pid) }
    }
}

/// Resolves both calls with `dlsym(RTLD_DEFAULT, ..)`; `None` if either is missing.
pub(crate) fn lookup() -> Option<Responsibility> {
    let get = symbol(c"responsibility_get_pid_responsible_for_pid")?;
    let disclaim = symbol(c"responsibility_spawnattrs_setdisclaim")?;
    // SAFETY: libSystem exports both names as functions with these C signatures.
    unsafe {
        Some(Responsibility {
            get: transmute::<*mut c_void, _>(get),
            disclaim: transmute::<*mut c_void, _>(disclaim),
        })
    }
}

/// The address of `name` in any loaded image; `None` if no image exports it.
fn symbol(name: &CStr) -> Option<*mut c_void> {
    // SAFETY: `name` is NUL-terminated and RTLD_DEFAULT is a valid handle.
    let address = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    (!address.is_null()).then_some(address)
}

/// Makes `leash` the responsible process for everything the command will
/// start, and returns the backend that finds those processes. Must run before
/// the command starts.
///
/// First re-executes `leash` in place, responsible for itself: same pid,
/// parent, executable and arguments, with `LEASH_REEXEC` set to the pid. On
/// success that does not return; the new image calls `setup` again, finds its
/// pid in `LEASH_REEXEC` and goes on from there.
/// Prints [`NO_TRACKING_WARNING`] to stderr and returns [`NoTracking`] when
/// `LEASH_TRACKING` is `off`, when either call is missing, when the re-exec
/// fails, when a re-executed `leash` is not responsible for itself, or when
/// `leash` cannot read its own start time.
pub fn setup() -> Box<dyn System> {
    let me = process::id() as i32;
    let tracking = take_responsibility(me).and_then(|responsibility| {
        let mut tracking = Tracking {
            responsibility,
            me: info(me)?.id,
            before: Vec::new(),
        };
        tracking.before = tracking.leftovers().iter().map(|p| p.id).collect();
        Some(tracking)
    });
    match tracking {
        Some(tracking) => Box::new(tracking),
        None => {
            // A closed or broken stderr must not keep the command from running.
            let _ = writeln!(io::stderr(), "{NO_TRACKING_WARNING}");
            Box::new(NoTracking)
        }
    }
}

/// The calls, once `me` is responsible for itself; `None` if it cannot become
/// so. Unless `LEASH_REEXEC` holds `me`, re-executes `leash` disclaimed, which
/// does not return on success.
fn take_responsibility(me: i32) -> Option<Responsibility> {
    if env::var_os("LEASH_TRACKING").is_some_and(|value| value == "off") {
        return None;
    }
    let responsibility = lookup()?;
    // macOS also reports a process as responsible for itself when the process
    // recorded as responsible for it has died, so that answer counts only in
    // the image `leash` re-executed with the disclaim attribute. Not
    // re-executing again there keeps a disclaim that did not take from looping.
    if env::var_os("LEASH_REEXEC").is_some_and(|value| value == me.to_string().as_str()) {
        return (responsibility.responsible_for(me) == me).then_some(responsibility);
    }
    reexec_disclaimed(&responsibility, me);
    None
}

/// Replaces this process image with the same executable and arguments,
/// responsible for itself, with `LEASH_REEXEC` set to `me`, its pid. Returns
/// only if that fails.
fn reexec_disclaimed(responsibility: &Responsibility, me: i32) {
    let Ok(exe) = env::current_exe() else {
        return;
    };
    let path = c_string_of(exe.as_os_str());
    let args: Vec<CString> = env::args_os().map(|arg| c_string_of(&arg)).collect();
    let mut vars: Vec<CString> = env::vars_os()
        // The first of two entries with one name wins, so an inherited one must go.
        .filter(|(name, _)| name != "LEASH_REEXEC")
        .map(|(name, value)| {
            let mut entry = name;
            entry.push("=");
            entry.push(value);
            c_string_of(&entry)
        })
        .collect();
    vars.push(CString::new(format!("LEASH_REEXEC={me}")).expect("a pid holds no NUL"));
    let (argv, envp) = (c_array(&args), c_array(&vars));

    let mut attr: posix_spawnattr_t = null_mut();
    // SAFETY: `attr` is initialised before use and destroyed once; `path`,
    // `argv` and `envp` are NUL-terminated and NULL-terminated as posix_spawn
    // requires, and outlive the call.
    unsafe {
        if libc::posix_spawnattr_init(&mut attr) != 0 {
            return;
        }
        if libc::posix_spawnattr_setflags(&mut attr, libc::POSIX_SPAWN_SETEXEC as c_short) == 0
            && (responsibility.disclaim)(&mut attr, 1) == 0
        {
            libc::posix_spawn(
                null_mut(),
                path.as_ptr(),
                null(),
                &attr,
                argv.as_ptr(),
                envp.as_ptr(),
            );
        }
        libc::posix_spawnattr_destroy(&mut attr);
    }
}

/// `text` as a C string. Paths, arguments and environment entries come from
/// the kernel as C strings, so they hold no NUL.
fn c_string_of(text: &OsStr) -> CString {
    CString::new(text.as_bytes()).expect("a string from the kernel holds no NUL")
}

/// A NULL-terminated array of pointers into `strings`, valid while they live.
fn c_array(strings: &[CString]) -> Vec<*mut c_char> {
    strings
        .iter()
        .map(|s| s.as_ptr().cast_mut())
        .chain(iter::once(null_mut()))
        .collect()
}

/// The run's processes are the ones that [`belongs_to_run`] accepts, apart
/// from those [`from_before`] finds.
struct Tracking {
    responsibility: Responsibility,
    /// `leash` itself.
    me: ProcId,
    /// The processes attributed to `leash` before the command started.
    before: Vec<ProcId>,
}

impl System for Tracking {
    fn leftovers(&self) -> Vec<ProcInfo> {
        all_pids()
            .into_iter()
            .filter_map(|pid| {
                let bsd = bsd_info(pid)?;
                let id = ProcId {
                    pid,
                    start: start_token(&bsd),
                };
                if !belongs_to_run(self.me, id, |pid| self.responsibility.responsible_for(pid))
                    || from_before(
                        self.me.pid,
                        &self.before,
                        id,
                        bsd.pbi_ppid as i32,
                        id_and_parent,
                    )
                {
                    return None;
                }
                // A different start token means the pid was reused since `id` was read.
                info(pid).filter(|p| p.id == id)
            })
            .collect()
    }

    fn signal(&self, id: ProcId, signal: i32) -> SignalOutcome {
        send(self.me.pid, id, signal)
    }

    fn is_alive(&self, id: ProcId) -> bool {
        alive(id)
    }

    fn tracks(&self, command: i32) -> bool {
        // -1 means the kernel will not say, as for a command that has already
        // exited or runs setuid; only another pid shows that the command is
        // not attributed to `leash`.
        let responsible = self.responsibility.responsible_for(command);
        responsible == self.me.pid || responsible == -1
    }
}

/// Whether the process `id` is part of the run of `leash` (`me`). `leash`
/// itself is not. `responsible_for` gives a process's responsible pid; it is
/// called only for a process that did not start before `leash`.
fn belongs_to_run(me: ProcId, id: ProcId, responsible_for: impl FnOnce(i32) -> i32) -> bool {
    // A process that started before `leash` cannot be part of its run.
    id.pid != me.pid && id.start >= me.start && responsible_for(id.pid) == me.pid
}

/// Whether the process `id`, whose parent is `ppid`, is one of `before` or
/// descends from one of them. The parent chain is followed while
/// `id_and_parent` describes each parent as (id, parent pid), and ends at
/// `leash` (`me`), at pid 1, or at a parent it returns `None` for.
fn from_before(
    me: i32,
    before: &[ProcId],
    id: ProcId,
    ppid: i32,
    id_and_parent: impl Fn(i32) -> Option<(ProcId, i32)>,
) -> bool {
    if before.is_empty() {
        return false;
    }
    let (mut id, mut ppid) = (id, ppid);
    loop {
        if before.contains(&id) {
            return true;
        }
        if ppid <= 1 || ppid == me {
            return false;
        }
        let Some(parent) = id_and_parent(ppid) else {
            return false;
        };
        (id, ppid) = parent;
    }
}

/// The id and parent pid of `pid`; `None` if it is missing or a zombie.
fn id_and_parent(pid: i32) -> Option<(ProcId, i32)> {
    let bsd = bsd_info(pid)?;
    let id = ProcId {
        pid,
        start: start_token(&bsd),
    };
    Some((id, bsd.pbi_ppid as i32))
}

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
/// `cmdline` is the process's arguments joined by spaces. When they are blank
/// or the kernel refuses to reveal them (other users' and protected
/// processes), it is the process name.
pub(crate) fn info(pid: i32) -> Option<ProcInfo> {
    let bsd = bsd_info(pid)?;
    let name = match c_string(&bsd.pbi_name) {
        name if name.is_empty() => c_string(&bsd.pbi_comm),
        name => name,
    };
    let argv = argv(pid);
    // The kernel also refuses the arguments of a process that is in the middle of an exec.
    let exec_pending = bsd.pbi_flags & PROC_FLAG_EXEC == 0 || argv.is_none();
    let cmdline = argv
        .map(|words| words.join(" "))
        .filter(|text| !text.trim().is_empty())
        .unwrap_or(name);
    Some(ProcInfo {
        id: ProcId {
            pid,
            start: start_token(&bsd),
        },
        ppid: bsd.pbi_ppid as i32,
        cmdline,
        exec_pending,
        age: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .saturating_sub(Duration::from_micros(start_token(&bsd))),
    })
}

/// Extracts the arguments from a `KERN_PROCARGS2` buffer.
///
/// The buffer holds a native-endian `i32` argument count, the executable path
/// padded with NULs to a multiple of 8 bytes, that many NUL-terminated
/// arguments, and then the environment, which is ignored. Returns `None` if the buffer is too short for the count or
/// holds fewer arguments than it declares.
pub(crate) fn parse_procargs2(buf: &[u8]) -> Option<Vec<String>> {
    let (argc, rest) = buf.split_first_chunk::<4>()?;
    let argc = usize::try_from(i32::from_ne_bytes(*argc)).ok()?;
    let path_len = rest.iter().position(|&b| b == 0)?;
    // NULs beyond the padding are empty arguments. Skipping them too would
    // take as many variables of the environment for arguments.
    let padded_len = (path_len + 1).next_multiple_of(8);
    let nuls = rest[path_len..].iter().position(|&b| b != 0)?;
    let argv: Vec<String> = rest[padded_len.min(path_len + nuls)..]
        .split(|&b| b == 0)
        .take(argc)
        .map(|word| String::from_utf8_lossy(word).into_owned())
        .collect();
    (argv.len() == argc).then_some(argv)
}

/// Sends `signal` to `id` through [`super::send_checked`], which states the
/// outcomes. `me` is `leash`'s own pid.
pub(crate) fn send(me: i32, id: ProcId, signal: i32) -> SignalOutcome {
    send_checked(me, id, signal, start_of)
}

/// Whether the process with the start token in `id` exists and is not a zombie.
pub(crate) fn alive(id: ProcId) -> bool {
    start_of(id.pid) == Some(id.start)
}

/// The start token of `pid`; `None` if the process is missing or a zombie.
fn start_of(pid: i32) -> Option<u64> {
    bsd_info(pid).map(|bsd| start_token(&bsd))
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
    use std::os::unix::process::{CommandExt, ExitStatusExt};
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
        b.extend(b"/bin/zsh\0\0\0\0\0\0\0\0sh\0-c\0echo hi\0PATH=/bin\0");
        assert_eq!(parse_procargs2(&b).unwrap(), ["sh", "-c", "echo hi"]);
    }

    #[test]
    fn procargs2_keeps_leading_empty_arguments() {
        let mut b = 3i32.to_ne_bytes().to_vec();
        b.extend(b"/bin/zsh\0\0\0\0\0\0\0\0\0\0-l\0PATH=/bin\0");
        assert_eq!(parse_procargs2(&b).unwrap(), ["", "", "-l"]);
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
        assert_eq!(i.cmdline, "/bin/sleep 30");
        assert!(i.id.start > 0);
    }

    #[test]
    fn info_of_a_child_with_an_empty_argv0_leaves_out_the_environment() {
        let c = Sleeper(
            Command::new("/bin/sleep")
                .arg0("")
                .arg("30")
                .spawn()
                .unwrap(),
        );
        assert_eq!(info(c.id() as i32).unwrap().cmdline, " 30");
    }

    #[test]
    fn age_is_the_time_since_the_start() {
        std::thread::sleep(Duration::from_millis(20));
        let c = sleeper();
        let (child, parent) = (info(c.id() as i32).unwrap(), info(me()).unwrap());
        assert!(child.age < Duration::from_secs(5), "{:?}", child.age);
        assert!(parent.age > child.age && parent.age < Duration::from_secs(600));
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

    const LEASH: ProcId = ProcId {
        pid: 100,
        start: 5_000,
    };

    #[test]
    fn a_process_that_started_before_leash_is_not_part_of_the_run() {
        let older = ProcId {
            pid: 200,
            start: 4_999,
        };
        assert!(!belongs_to_run(LEASH, older, |_| LEASH.pid));
    }

    #[test]
    fn a_process_attributed_to_leash_since_it_started_is_part_of_the_run() {
        for start in [5_000, 5_001] {
            let id = ProcId { pid: 200, start };
            assert!(belongs_to_run(LEASH, id, |_| LEASH.pid));
        }
    }

    #[test]
    fn a_process_attributed_to_another_is_not_part_of_the_run() {
        let id = ProcId {
            pid: 200,
            start: 5_001,
        };
        assert!(!belongs_to_run(LEASH, id, |_| 300));
    }

    const EARLIER: ProcId = ProcId {
        pid: 300,
        start: 5_100,
    };

    /// [`from_before`] for [`LEASH`] with [`EARLIER`] recorded, over the
    /// processes in `procs`, given as (id, parent pid).
    fn left_out(id: ProcId, ppid: i32, procs: &[(ProcId, i32)]) -> bool {
        let id_and_parent = |pid| procs.iter().copied().find(|(p, _)| p.pid == pid);
        from_before(LEASH.pid, &[EARLIER], id, ppid, id_and_parent)
    }

    #[test]
    fn a_process_from_before_the_command_and_its_descendants_are_left_out() {
        let child = ProcId {
            pid: 301,
            start: 5_200,
        };
        let grandchild = ProcId {
            pid: 302,
            start: 5_300,
        };
        let procs = [(EARLIER, LEASH.pid), (child, EARLIER.pid)];
        assert!(left_out(EARLIER, LEASH.pid, &procs));
        assert!(left_out(grandchild, child.pid, &procs));
    }

    #[test]
    fn a_process_of_the_command_is_not_left_out() {
        let command = ProcId {
            pid: 400,
            start: 5_400,
        };
        let child = ProcId {
            pid: 401,
            start: 5_500,
        };
        let procs = [(EARLIER, LEASH.pid), (command, LEASH.pid)];
        assert!(!left_out(child, command.pid, &procs));
        assert!(!left_out(child, 1, &procs));
    }

    #[test]
    fn a_process_under_a_reused_pid_of_one_from_before_is_not_left_out() {
        let reused = ProcId {
            pid: EARLIER.pid,
            start: 6_000,
        };
        let child = ProcId {
            pid: 401,
            start: 6_100,
        };
        let procs = [(reused, LEASH.pid)];
        assert!(!left_out(reused, LEASH.pid, &procs));
        assert!(!left_out(child, reused.pid, &procs));
    }
}
