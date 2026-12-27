//! Finding a run's processes on Linux through the parent chain, and signalling
//! them safely.
//!
//! `leash` makes itself a child subreaper, so a process whose parent dies is
//! re-parented to `leash` instead of to init, also after a double fork and a
//! new session. Everything the command starts therefore stays in the process
//! tree under `leash`, and the run's leftovers are the descendants of `leash`
//! read from `/proc`. The orphans it adopts become its children, so `leash`
//! reaps those that have ended before it reads the tree; otherwise they would
//! stay zombies.
//!
//! A program that execs `leash` hands it its pid, and with it the children
//! that program already had. Those, and what descends from them, are not part
//! of the run, so `leash` records them before the command starts and leaves
//! them out of the tree.
//!
//! A process is identified across pid reuse by its pid and the `starttime`
//! field of `/proc/<pid>/stat`.

use std::cell::Cell;
use std::env;
use std::fs;
use std::io::{self, Write};
use std::process;
use std::ptr;
use std::time::Duration;

use super::procfs::{self, Stat};
use super::{NO_TRACKING_WARNING, NoTracking, send_checked};
use crate::proc::{ProcId, ProcInfo, SignalOutcome, System};

/// Printed once when `/proc` cannot be read at cleanup, so the run's leftovers
/// cannot be found.
const PROC_UNREADABLE_WARNING: &str =
    "leash: warning: cannot read /proc; leftovers may still be running";

/// Makes `leash` a child subreaper and returns the backend that finds its
/// descendants, apart from those it already has. Must run before the command
/// starts.
///
/// Prints [`NO_TRACKING_WARNING`] to stderr and returns [`NoTracking`] when
/// `LEASH_TRACKING` is `off`, when `/proc` cannot be read, or when the kernel
/// refuses.
pub fn setup() -> Box<dyn System> {
    let off = env::var_os("LEASH_TRACKING").is_some_and(|value| value == "off");
    let me = process::id() as i32;
    // Read first, so that when it fails `leash` does not adopt orphans it will not clean up.
    let stats = if off { None } else { all_stats(me) };
    match stats {
        Some(stats) if become_subreaper() => Box::new(Subreaper {
            me,
            before: descendants(me, stats).map(|s| id_of(&s)).collect(),
            warned: Cell::new(false),
        }),
        _ => {
            // A closed or broken stderr must not keep the command from running.
            let _ = writeln!(io::stderr(), "{NO_TRACKING_WARNING}");
            Box::new(NoTracking)
        }
    }
}

fn become_subreaper() -> bool {
    let on: libc::c_ulong = 1;
    // SAFETY: this prctl option reads its one argument as a flag and takes no pointers.
    unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, on) == 0 }
}

/// The run's processes are the descendants of `leash` that are not reached
/// only through `before`.
struct Subreaper {
    /// `leash`'s own pid.
    me: i32,
    /// The descendants `leash` had before the command started.
    before: Vec<ProcId>,
    /// Whether [`PROC_UNREADABLE_WARNING`] has been printed.
    warned: Cell<bool>,
}

impl System for Subreaper {
    /// When `/proc` cannot be read, returns no leftovers, and the first time
    /// also prints [`PROC_UNREADABLE_WARNING`] to stderr.
    fn leftovers(&self) -> Vec<ProcInfo> {
        reap_ended_children();
        let Some(stats) = all_stats(self.me) else {
            if !self.warned.replace(true) {
                // A closed or broken stderr must not change how `leash` ends.
                let _ = writeln!(io::stderr(), "{PROC_UNREADABLE_WARNING}");
            }
            return Vec::new();
        };
        let stats = stats
            .into_iter()
            .filter(|s| !self.before.contains(&id_of(s)))
            .collect();
        descendants(self.me, stats)
            .filter(|s| !zombie(s))
            .map(describe)
            .collect()
    }

    fn signal(&self, id: ProcId, signal: i32) -> SignalOutcome {
        send_checked(self.me, id, signal, start_of)
    }

    fn is_alive(&self, id: ProcId) -> bool {
        reap_ended_children();
        start_of(id.pid) == Some(id.start)
    }
}

/// Collects the exit status of every child of `leash` that has ended, without
/// waiting for any that is still running.
fn reap_ended_children() {
    // SAFETY: a null status pointer tells waitpid not to store the status.
    while unsafe { libc::waitpid(-1, ptr::null_mut(), libc::WNOHANG) } > 0 {}
}

/// The entries of `stats` whose parent chain within `stats` reaches `root`.
fn descendants(root: i32, stats: Vec<Stat>) -> impl Iterator<Item = Stat> {
    let parents: Vec<(i32, i32)> = stats.iter().map(|s| (s.pid, s.ppid)).collect();
    let ours = procfs::descendants(root, &parents);
    stats.into_iter().filter(move |s| ours.contains(&s.pid))
}

/// The `/proc/<pid>/stat` of every listed process that is still there; `None`
/// if `/proc` cannot be read or does not list `leash` (`me`), as when nothing
/// is mounted there.
fn all_stats(me: i32) -> Option<Vec<Stat>> {
    let stats: Vec<Stat> = all_pids().filter_map(stat).collect();
    stats.iter().any(|s| s.pid == me).then_some(stats)
}

/// Every pid listed under `/proc`; none if `/proc` cannot be read.
fn all_pids() -> impl Iterator<Item = i32> {
    fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
}

/// The process's `/proc/<pid>/stat`; `None` if the process is gone.
fn stat(pid: i32) -> Option<Stat> {
    let raw = fs::read(format!("/proc/{pid}/stat")).ok()?;
    // The kernel cuts the name to 15 bytes, which can split a UTF-8 character.
    procfs::parse_stat(&String::from_utf8_lossy(&raw))
}

/// The start token of `pid`; `None` if the process is missing or a [`zombie`].
fn start_of(pid: i32) -> Option<u64> {
    stat(pid).filter(|s| !zombie(s)).map(|s| s.starttime)
}

/// Whether the process in `stat` has ended and waits to be reaped.
///
/// Linux also shows state `Z` for a process whose main thread has exited while
/// its other threads run on. That process is not a zombie: `/proc/<pid>/task`
/// lists more than one thread, and `kill` on its pid reaches them. A `Z`
/// process whose `task` directory cannot be read counts as a zombie.
fn zombie(stat: &Stat) -> bool {
    stat.state == 'Z'
        && fs::read_dir(format!("/proc/{}/task", stat.pid)).map_or(0, |tasks| tasks.count()) <= 1
}

/// The description of the process in `stat`. Its command line is the process
/// name when `/proc/<pid>/cmdline` is blank or cannot be read, as when the
/// process or its main thread has just exited.
fn describe(stat: Stat) -> ProcInfo {
    let text = fs::read(format!("/proc/{}/cmdline", stat.pid))
        .map(|raw| procfs::cmdline_text(&raw))
        .unwrap_or_default();
    let blank = text.trim().is_empty();
    ProcInfo {
        id: id_of(&stat),
        ppid: stat.ppid,
        // An exec clears the flag before the new command line can be read,
        // which is blank in between.
        exec_pending: stat.flags & libc::PF_FORKNOEXEC as u32 != 0 || blank,
        cmdline: if blank { stat.comm } else { text },
        age: procfs::age(stat.starttime, ticks_per_second(), since_boot()),
    }
}

/// The unit of the `starttime` field of `/proc/<pid>/stat`.
fn ticks_per_second() -> u64 {
    // SAFETY: sysconf takes no pointers.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    u64::try_from(ticks).expect("Linux always has a clock tick rate")
}

/// The time since boot, including time spent suspended, as `starttime` counts it.
fn since_boot() -> Duration {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is writable for the duration of the call.
    unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut now) };
    Duration::new(now.tv_sec as u64, now.tv_nsec as u32)
}

fn id_of(stat: &Stat) -> ProcId {
    ProcId {
        pid: stat.pid,
        start: stat.starttime,
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;
    use std::thread;

    use super::*;

    #[test]
    fn age_is_the_time_since_the_start() {
        thread::sleep(Duration::from_millis(20));
        let mut child = Command::new("sleep").arg("30").spawn().unwrap();
        let age_of = |pid: u32| describe(stat(pid as i32).unwrap()).age;
        let (young, old) = (age_of(child.id()), age_of(process::id()));
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(young < Duration::from_secs(5), "{young:?}");
        assert!(old > young && old < Duration::from_secs(600), "{old:?}");
    }
}
