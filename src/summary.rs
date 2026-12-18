//! The lines `leash` prints to stderr about what cleanup did.

use crate::cleanup::Report;
use crate::proc::ProcInfo;

/// Entries named per line before the rest are folded into "and N more".
const SHOWN: usize = 5;

/// One line each for killed, kept and stuck processes, in that order, omitting
/// any group that is empty. Entries are sorted by pid.
pub fn lines(report: &Report) -> Vec<String> {
    [
        (&report.killed, "killed", "leftover ", ""),
        (&report.kept, "kept", "", " (--keep)"),
        (&report.stuck, "could not kill", "", ""),
    ]
    .into_iter()
    .filter(|(procs, ..)| !procs.is_empty())
    .map(|(procs, verb, qualifier, note)| {
        let n = procs.len();
        let noun = if n == 1 { "process" } else { "processes" };
        format!("leash: {verb} {n} {qualifier}{noun}{note}: {}", list(procs))
    })
    .collect()
}

fn list(procs: &[ProcInfo]) -> String {
    let mut sorted: Vec<&ProcInfo> = procs.iter().collect();
    sorted.sort_by_key(|p| p.id.pid);
    let mut entries: Vec<String> = sorted
        .iter()
        .take(SHOWN)
        .map(|p| format!("{} ({})", p.name, p.id.pid))
        .collect();
    if sorted.len() > SHOWN {
        entries.push(format!("and {} more", sorted.len() - SHOWN));
    }
    entries.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proc::{ProcId, ProcInfo};

    fn infos(procs: &[(i32, &str)]) -> Vec<ProcInfo> {
        procs
            .iter()
            .map(|&(pid, name)| ProcInfo {
                id: ProcId { pid, start: 1 },
                ppid: 1,
                name: name.to_string(),
                cmdline: name.to_string(),
            })
            .collect()
    }

    fn rep(killed: &[(i32, &str)], kept: &[(i32, &str)], stuck: &[(i32, &str)]) -> Report {
        Report {
            killed: infos(killed),
            kept: infos(kept),
            stuck: infos(stuck),
        }
    }

    #[test]
    fn nothing_to_say() {
        assert!(lines(&rep(&[], &[], &[])).is_empty());
    }

    #[test]
    fn one_killed() {
        assert_eq!(
            lines(&rep(&[(96836, "node")], &[], &[])),
            ["leash: killed 1 leftover process: node (96836)"]
        );
    }

    #[test]
    fn several_killed_sorted_by_pid() {
        assert_eq!(
            lines(&rep(
                &[(96839, "sleep"), (96833, "sleep"), (96836, "node")],
                &[],
                &[]
            )),
            ["leash: killed 3 leftover processes: sleep (96833), node (96836), sleep (96839)"]
        );
    }

    #[test]
    fn many_stay_on_one_line() {
        let k: Vec<_> = (1..=8).map(|i| (i, "w")).collect();
        assert_eq!(
            lines(&rep(&k, &[], &[])),
            ["leash: killed 8 leftover processes: w (1), w (2), w (3), w (4), w (5), and 3 more"]
        );
    }

    #[test]
    fn kept_and_stuck_lines() {
        assert_eq!(
            lines(&rep(&[], &[(80000, "java")], &[(7, "rootthing"), (8, "x")])),
            [
                "leash: kept 1 process (--keep): java (80000)",
                "leash: could not kill 2 processes: rootthing (7), x (8)"
            ]
        );
    }
}
