//! The terminate-wait-kill loop that ends a run's leftover processes.
//!
//! The loop works over [`System`], so it holds no platform code. A process can
//! start new ones while it is being shut down, so collection and killing repeat
//! for a bounded number of rounds.

use std::collections::HashSet;
use std::thread;
use std::time::{Duration, Instant};

use libc::{SIGKILL, SIGTERM};

use crate::proc::{ProcId, ProcInfo, SignalOutcome, System};

/// Upper bound on collect-and-kill rounds, so a process that keeps spawning
/// replacements cannot hold `leash` forever.
pub const MAX_ROUNDS: usize = 5;

/// How long a process gets to die after SIGKILL before the next round retries it.
const KILL_WAIT: Duration = Duration::from_secs(1);

/// How long `--keep` waits for a pending exec before it judges the process by
/// the command line it has. Bounded because a process may fork and never exec.
const EXEC_WAIT: Duration = Duration::from_millis(250);

const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// What the user decided about single processes. No process is in both sets.
#[derive(Default)]
pub struct Choices {
    /// Spared, together with the processes attached to them.
    pub keep: HashSet<ProcId>,
    /// Terminated, whatever `--keep` or a kept parent says.
    pub kill: HashSet<ProcId>,
}

pub struct Report {
    /// Processes that were signalled and are gone, or that exited before they could be.
    pub killed: Vec<ProcInfo>,
    /// Processes spared by a choice or by `--keep`, as of the final collection.
    pub kept: Vec<ProcInfo>,
    /// Processes that could not be signalled, or that survived every round. Each appears once.
    pub stuck: Vec<ProcInfo>,
}

/// Terminates every leftover that neither `choices` nor `keep` spares and
/// reports what became of each. A choice beats a `keep` pattern.
///
/// Each round sends SIGTERM, waits up to `grace`, then sends SIGKILL to the
/// survivors and waits up to one second. At most [`MAX_ROUNDS`] rounds run; a
/// process still listed afterwards is reported as stuck. A process that refuses
/// a signal is reported as stuck at once and not waited for. `hurry` returns
/// true once the user has interrupted again; the grace wait is then skipped.
///
/// With `keep` patterns, a leftover that is about to exec is given up to
/// [`EXEC_WAIT`], once, to get its own command line before it is judged.
pub fn cleanup(
    sys: &dyn System,
    keep: &[String],
    choices: &Choices,
    grace: Duration,
    hurry: &dyn Fn() -> bool,
) -> Report {
    let mut killed = Vec::new();
    let mut stuck: Vec<ProcInfo> = Vec::new();
    let mut waited = HashSet::new();

    for _ in 0..MAX_ROUNDS {
        let all = settled_leftovers(sys, keep, &mut waited);
        let spared = kept_ids(&all, keep, choices);
        let targets: Vec<ProcInfo> = all
            .into_iter()
            .filter(|p| !spared.contains(&p.id) && !stuck.iter().any(|s| s.id == p.id))
            .collect();
        if targets.is_empty() {
            break;
        }

        let terminated = signal_all(sys, targets, SIGTERM, &mut killed, &mut stuck);
        wait_until_gone(sys, &terminated, grace, hurry);
        let (dead, alive) = terminated.into_iter().partition(|p| !sys.is_alive(p.id));
        killed.extend(dead);

        let sent_kill = signal_all(sys, alive, SIGKILL, &mut killed, &mut stuck);
        wait_until_gone(sys, &sent_kill, KILL_WAIT, &|| false);
        killed.extend(sent_kill.into_iter().filter(|p| !sys.is_alive(p.id)));
    }

    let all = settled_leftovers(sys, keep, &mut waited);
    let spared = kept_ids(&all, keep, choices);
    let mut kept = Vec::new();
    for p in all {
        if spared.contains(&p.id) {
            kept.push(p);
        } else if !killed.iter().any(|k| k.id == p.id) && !stuck.iter().any(|s| s.id == p.id) {
            stuck.push(p);
        }
    }
    Report {
        killed,
        kept,
        stuck,
    }
}

/// The current leftovers, collected again until none has an exec pending or
/// [`EXEC_WAIT`] has passed. Processes in `waited` are not waited for, and those
/// whose exec is still pending at the end are added to it. Without `keep`
/// patterns no command line is matched, so nothing is waited for.
fn settled_leftovers(
    sys: &dyn System,
    keep: &[String],
    waited: &mut HashSet<ProcId>,
) -> Vec<ProcInfo> {
    let mut all = sys.leftovers();
    if keep.is_empty() {
        return all;
    }
    let deadline = Instant::now() + EXEC_WAIT;
    while all
        .iter()
        .any(|p| p.exec_pending && !waited.contains(&p.id))
        && Instant::now() < deadline
    {
        thread::sleep(POLL_INTERVAL);
        all = sys.leftovers();
    }
    waited.extend(all.iter().filter(|p| p.exec_pending).map(|p| p.id));
    all
}

/// Ids that are spared: every process in `choices.keep` or whose command line
/// contains a pattern, plus every process in `all` whose parent chain within
/// `all` reaches one. A process in `choices.kill` is never spared, and ends the
/// chain.
pub fn kept_ids(all: &[ProcInfo], patterns: &[String], choices: &Choices) -> HashSet<ProcId> {
    let may_live = || all.iter().filter(|p| !choices.kill.contains(&p.id));
    let mut kept: HashSet<ProcId> = may_live()
        .filter(|p| {
            choices.keep.contains(&p.id)
                || patterns
                    .iter()
                    .any(|pattern| p.cmdline.contains(pattern.as_str()))
        })
        .map(|p| p.id)
        .collect();
    loop {
        let before = kept.len();
        let kept_pids: HashSet<i32> = all
            .iter()
            .filter(|p| kept.contains(&p.id))
            .map(|p| p.id.pid)
            .collect();
        kept.extend(
            may_live()
                .filter(|p| kept_pids.contains(&p.ppid))
                .map(|p| p.id),
        );
        if kept.len() == before {
            return kept;
        }
    }
}

/// Sends `signal` to each process. Returns those it reached; a process that was
/// already gone is recorded in `killed` and one that refused in `stuck`.
fn signal_all(
    sys: &dyn System,
    procs: Vec<ProcInfo>,
    signal: i32,
    killed: &mut Vec<ProcInfo>,
    stuck: &mut Vec<ProcInfo>,
) -> Vec<ProcInfo> {
    let mut sent = Vec::new();
    for p in procs {
        match sys.signal(p.id, signal) {
            SignalOutcome::Sent => sent.push(p),
            SignalOutcome::Gone => killed.push(p),
            SignalOutcome::Denied => stuck.push(p),
        }
    }
    sent
}

/// Polls until none of `procs` is alive, `limit` has passed, or `hurry` returns true.
fn wait_until_gone(
    sys: &dyn System,
    procs: &[ProcInfo],
    limit: Duration,
    hurry: &dyn Fn() -> bool,
) {
    let deadline = Instant::now() + limit;
    while procs.iter().any(|p| sys.is_alive(p.id)) && !hurry() && Instant::now() < deadline {
        thread::sleep(POLL_INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use Behavior::*;

    const NEVER: &dyn Fn() -> bool = &|| false;

    /// How a fake process reacts to signals.
    #[derive(Clone, Copy)]
    enum Behavior {
        DiesOnTerm,
        /// Ignores SIGTERM.
        DiesOnKill,
        /// Stays alive and listed; every signal is refused.
        Denied,
        /// Listed by the first `leftovers` call only, and gone from then on.
        AlreadyGone,
        /// Dies on any signal. Has an exec pending for this many `leftovers`
        /// calls, and has the given command line from then on.
        Execs(u32, &'static str),
        /// Dies on any signal, then starts a replacement that respawns one
        /// time fewer; `Respawns(0)` just dies.
        Respawns(u32),
    }

    struct FakeProc {
        info: ProcInfo,
        behavior: Behavior,
        alive: bool,
    }

    impl FakeProc {
        fn new(info: ProcInfo, behavior: Behavior) -> FakeProc {
            FakeProc {
                info,
                behavior,
                alive: true,
            }
        }
    }

    struct Fake {
        procs: RefCell<Vec<FakeProc>>,
        sent: RefCell<Vec<(i32, i32)>>,
    }

    impl Fake {
        fn new(procs: Vec<(ProcInfo, Behavior)>) -> Fake {
            Fake {
                procs: RefCell::new(
                    procs
                        .into_iter()
                        .map(|(info, behavior)| FakeProc::new(info, behavior))
                        .collect(),
                ),
                sent: RefCell::new(Vec::new()),
            }
        }

        /// The `(pid, signal)` pairs that were delivered, in order.
        fn signals_sent(&self) -> Vec<(i32, i32)> {
            self.sent.borrow().clone()
        }
    }

    impl System for Fake {
        fn leftovers(&self) -> Vec<ProcInfo> {
            let mut procs = self.procs.borrow_mut();
            let listed = procs
                .iter()
                .filter(|p| p.alive)
                .map(|p| p.info.clone())
                .collect();
            for p in procs.iter_mut() {
                match p.behavior {
                    AlreadyGone => p.alive = false,
                    Execs(1, cmdline) => {
                        p.info = proc(p.info.id.pid, p.info.ppid, cmdline);
                        p.behavior = DiesOnTerm;
                    }
                    Execs(n, cmdline) => p.behavior = Execs(n - 1, cmdline),
                    _ => {}
                }
            }
            listed
        }

        fn signal(&self, id: ProcId, signal: i32) -> SignalOutcome {
            let mut procs = self.procs.borrow_mut();
            let Some(target) = procs.iter_mut().find(|p| p.alive && p.info.id == id) else {
                return SignalOutcome::Gone;
            };
            let dies = match target.behavior {
                Denied => return SignalOutcome::Denied,
                DiesOnKill => signal == SIGKILL,
                DiesOnTerm | AlreadyGone | Execs(..) | Respawns(_) => true,
            };
            self.sent.borrow_mut().push((id.pid, signal));
            if dies {
                target.alive = false;
                let (behavior, cmdline) = (target.behavior, target.info.cmdline.clone());
                if let Respawns(n) = behavior
                    && n > 0
                {
                    let pid = procs.iter().map(|p| p.info.id.pid).max().unwrap() + 1;
                    procs.push(FakeProc::new(proc(pid, 1, &cmdline), Respawns(n - 1)));
                }
            }
            SignalOutcome::Sent
        }

        fn is_alive(&self, id: ProcId) -> bool {
            self.procs
                .borrow()
                .iter()
                .any(|p| p.alive && p.info.id == id)
        }
    }

    fn proc(pid: i32, ppid: i32, cmdline: &str) -> ProcInfo {
        ProcInfo {
            id: ProcId { pid, start: 1 },
            ppid,
            cmdline: cmdline.to_string(),
            exec_pending: false,
            age: Duration::ZERO,
        }
    }

    fn forked(pid: i32, cmdline: &str) -> ProcInfo {
        ProcInfo {
            exec_pending: true,
            ..proc(pid, 1, cmdline)
        }
    }

    fn choose(keep: &[i32], kill: &[i32]) -> Choices {
        let ids = |pids: &[i32]| pids.iter().map(|&pid| ProcId { pid, start: 1 }).collect();
        Choices {
            keep: ids(keep),
            kill: ids(kill),
        }
    }

    fn pids(v: &[ProcInfo]) -> Vec<i32> {
        let mut p: Vec<_> = v.iter().map(|x| x.id.pid).collect();
        p.sort();
        p
    }

    #[test]
    fn kills_everything_listed() {
        let f = Fake::new(vec![
            (proc(10, 1, "node a"), DiesOnTerm),
            (proc(11, 10, "sleep 9"), DiesOnTerm),
        ]);
        let r = cleanup(&f, &[], &Choices::default(), Duration::from_secs(5), NEVER);
        assert_eq!(pids(&r.killed), [10, 11]);
        assert!(r.kept.is_empty() && r.stuck.is_empty());
        assert_eq!(f.signals_sent(), [(10, SIGTERM), (11, SIGTERM)]);
    }

    #[test]
    fn escalates_to_kill_after_grace() {
        let f = Fake::new(vec![(proc(10, 1, "stubborn"), DiesOnKill)]);
        let t = Instant::now();
        let r = cleanup(
            &f,
            &[],
            &Choices::default(),
            Duration::from_millis(200),
            NEVER,
        );
        assert!(t.elapsed() >= Duration::from_millis(200));
        assert_eq!(pids(&r.killed), [10]);
        assert_eq!(f.signals_sent(), [(10, SIGTERM), (10, SIGKILL)]);
    }

    #[test]
    fn zero_grace_kills_at_once() {
        let f = Fake::new(vec![(proc(10, 1, "stubborn"), DiesOnKill)]);
        let t = Instant::now();
        cleanup(&f, &[], &Choices::default(), Duration::ZERO, NEVER);
        assert!(t.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn hurry_skips_the_grace_wait() {
        let f = Fake::new(vec![(proc(10, 1, "stubborn"), DiesOnKill)]);
        let t = Instant::now();
        cleanup(
            &f,
            &[],
            &Choices::default(),
            Duration::from_secs(30),
            &|| true,
        );
        assert!(t.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn follows_respawns_until_none_are_left() {
        let f = Fake::new(vec![(proc(10, 1, "phoenix"), Respawns(2))]);
        let r = cleanup(&f, &[], &Choices::default(), Duration::from_secs(1), NEVER);
        assert_eq!(r.killed.len(), 3);
        assert!(r.stuck.is_empty());
    }

    #[test]
    fn gives_up_after_max_rounds() {
        let f = Fake::new(vec![(proc(10, 1, "hydra"), Respawns(100))]);
        let r = cleanup(&f, &[], &Choices::default(), Duration::ZERO, NEVER);
        assert_eq!(r.killed.len(), MAX_ROUNDS);
        assert_eq!(r.stuck.len(), 1);
    }

    #[test]
    fn gone_before_signalling_counts_as_cleaned() {
        let f = Fake::new(vec![(proc(10, 1, "quick"), AlreadyGone)]);
        let r = cleanup(&f, &[], &Choices::default(), Duration::from_secs(5), NEVER);
        assert_eq!(pids(&r.killed), [10]);
        assert!(r.stuck.is_empty());
    }

    #[test]
    fn denied_is_reported_without_waiting() {
        let f = Fake::new(vec![(proc(10, 1, "rootthing"), Denied)]);
        let t = Instant::now();
        let r = cleanup(&f, &[], &Choices::default(), Duration::from_secs(30), NEVER);
        assert!(t.elapsed() < Duration::from_secs(2));
        assert_eq!(pids(&r.stuck), [10]);
        assert!(r.killed.is_empty());
    }

    #[test]
    fn keep_spares_match_and_attached_descendants() {
        let f = Fake::new(vec![
            (proc(10, 1, "java GradleDaemon"), DiesOnTerm),
            (proc(11, 10, "java worker"), DiesOnTerm),
            (proc(12, 1, "node srv"), DiesOnTerm),
        ]);
        let r = cleanup(
            &f,
            &["GradleDaemon".into()],
            &Choices::default(),
            Duration::from_secs(1),
            NEVER,
        );
        assert_eq!(pids(&r.kept), [10, 11]);
        assert_eq!(pids(&r.killed), [12]);
    }

    #[test]
    fn keep_waits_for_a_pending_exec() {
        let f = Fake::new(vec![
            (forked(10, "sh"), Execs(2, "srv --port 1")),
            (forked(11, "sh -c srv --port 1 & job"), Execs(2, "job")),
        ]);
        let r = cleanup(
            &f,
            &["srv".into()],
            &Choices::default(),
            Duration::from_secs(1),
            NEVER,
        );
        assert_eq!(pids(&r.kept), [10]);
        assert_eq!(pids(&r.killed), [11]);
        assert!(r.stuck.is_empty());
    }

    #[test]
    fn keep_waits_only_once_for_a_process_that_never_execs() {
        let f = Fake::new(vec![(forked(10, "python srv.py"), DiesOnTerm)]);
        let t = Instant::now();
        let r = cleanup(
            &f,
            &["srv.py".into()],
            &Choices::default(),
            Duration::from_secs(1),
            NEVER,
        );
        assert!(t.elapsed() >= EXEC_WAIT && t.elapsed() < EXEC_WAIT * 2);
        assert_eq!(pids(&r.kept), [10]);
    }

    #[test]
    fn without_keep_a_pending_exec_is_not_waited_for() {
        let f = Fake::new(vec![(forked(10, "sh"), DiesOnTerm)]);
        let t = Instant::now();
        let r = cleanup(&f, &[], &Choices::default(), Duration::from_secs(1), NEVER);
        assert!(t.elapsed() < EXEC_WAIT);
        assert_eq!(pids(&r.killed), [10]);
    }

    #[test]
    fn kept_ids_does_not_spare_unrelated_or_parents() {
        let all = [
            proc(10, 1, "sh"),
            proc(11, 10, "java GradleDaemon"),
            proc(12, 10, "node"),
        ];
        let k = kept_ids(&all, &["GradleDaemon".into()], &Choices::default());
        assert_eq!(k.len(), 1);
        assert!(k.contains(&all[1].id));
    }

    #[test]
    fn chosen_processes_are_kept_and_the_rest_killed() {
        let f = Fake::new(vec![
            (proc(10, 1, "a"), DiesOnTerm),
            (proc(11, 1, "b"), DiesOnTerm),
        ]);
        let choices = choose(&[10], &[11]);
        let r = cleanup(&f, &[], &choices, Duration::from_secs(1), NEVER);
        assert_eq!((pids(&r.kept), pids(&r.killed)), (vec![10], vec![11]));
    }

    #[test]
    fn a_choice_to_kill_beats_a_pattern() {
        let f = Fake::new(vec![
            (proc(10, 1, "srv"), DiesOnTerm),
            (proc(11, 10, "worker"), DiesOnTerm),
        ]);
        let choices = choose(&[], &[10, 11]);
        let r = cleanup(&f, &["srv".into()], &choices, Duration::from_secs(1), NEVER);
        assert_eq!(pids(&r.killed), [10, 11]);
    }

    #[test]
    fn a_chosen_kill_is_not_spared_by_a_kept_parent() {
        let f = Fake::new(vec![
            (proc(10, 1, "a"), DiesOnTerm),
            (proc(11, 10, "b"), DiesOnTerm),
        ]);
        let choices = choose(&[10], &[11]);
        let r = cleanup(&f, &[], &choices, Duration::from_secs(1), NEVER);
        assert_eq!((pids(&r.kept), pids(&r.killed)), (vec![10], vec![11]));
    }

    #[test]
    fn a_process_nobody_chose_is_killed_unless_attached_or_matching() {
        let f = Fake::new(vec![
            (proc(10, 1, "a"), DiesOnTerm),
            (proc(11, 10, "new"), DiesOnTerm),
            (proc(12, 1, "srv"), DiesOnTerm),
            (proc(13, 1, "late"), DiesOnTerm),
        ]);
        let choices = choose(&[10], &[]);
        let r = cleanup(&f, &["srv".into()], &choices, Duration::from_secs(1), NEVER);
        assert_eq!(
            (pids(&r.kept), pids(&r.killed)),
            (vec![10, 11, 12], vec![13])
        );
    }
}
