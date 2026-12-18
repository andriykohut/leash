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

use std::env;
use std::fs;
use std::io::{self, Write};
use std::process;
use std::ptr;

use super::procfs::{self, Stat};
use super::{NO_TRACKING_WARNING, NoTracking, send_checked};
use crate::proc::{ProcId, ProcInfo, SignalOutcome, System};

/// Makes `leash` a child subreaper and returns the backend that finds its
/// descendants, apart from those it already has. Must run before the command
/// starts.
///
/// Prints [`NO_TRACKING_WARNING`] to stderr and returns [`NoTracking`] when
/// `LEASH_TRACKING` is `off` or the kernel refuses.
pub fn setup() -> Box<dyn System> {
    let off = env::var_os("LEASH_TRACKING").is_some_and(|value| value == "off");
    if off || !become_subreaper() {
        // A closed or broken stderr must not keep the command from running.
        let _ = writeln!(io::stderr(), "{NO_TRACKING_WARNING}");
        return Box::new(NoTracking);
    }
    let me = process::id() as i32;
    Box::new(Subreaper {
        me,
        before: descendants(me, all_stats()).map(|s| id_of(&s)).collect(),
    })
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
}

impl System for Subreaper {
    fn leftovers(&self) -> Vec<ProcInfo> {
        reap_ended_children();
        let stats = all_stats()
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

/// The `/proc/<pid>/stat` of every listed process that is still there.
fn all_stats() -> Vec<Stat> {
    all_pids().filter_map(stat).collect()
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
/// name when `/proc/<pid>/cmdline` is empty or cannot be read, as when the
/// process or its main thread has just exited.
fn describe(stat: Stat) -> ProcInfo {
    let text = fs::read(format!("/proc/{}/cmdline", stat.pid))
        .map(|raw| procfs::cmdline_text(&raw))
        .unwrap_or_default();
    let cmdline = if text.is_empty() {
        stat.comm.clone()
    } else {
        text
    };
    ProcInfo {
        id: id_of(&stat),
        ppid: stat.ppid,
        name: stat.comm,
        cmdline,
    }
}

fn id_of(stat: &Stat) -> ProcId {
    ProcId {
        pid: stat.pid,
        start: stat.starttime,
    }
}
