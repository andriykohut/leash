//! The lines `leash` prints to stderr about what cleanup did.

use crate::cleanup::Report;
use crate::proc::ProcInfo;

/// Processes listed per group before the rest are folded into "and N more".
const SHOWN: usize = 5;

/// Most characters shown of one command line, counting the `…` that marks a cut.
const WIDTH: usize = 80;

/// A heading and one indented line per process for the killed, kept and stuck
/// groups, in that order, omitting any group that is empty. Processes are
/// sorted by pid, and their command lines are shortened to fit one line each.
/// The kept heading names `--keep`, unless the run was `interactive`, where the
/// user's choice may be what spared them.
pub fn lines(report: &Report, interactive: bool) -> Vec<String> {
    let why_kept = if interactive { "" } else { " (--keep)" };
    [
        (&report.killed, "killed", "leftover ", ""),
        (&report.kept, "kept", "", why_kept),
        (&report.stuck, "could not kill", "", ""),
    ]
    .into_iter()
    .filter(|(procs, ..)| !procs.is_empty())
    .flat_map(|(procs, verb, qualifier, note)| {
        let n = procs.len();
        let noun = if n == 1 { "process" } else { "processes" };
        let mut group = vec![format!("leash: {verb} {n} {qualifier}{noun}{note}:")];
        group.extend(list(procs));
        group
    })
    .collect()
}

fn list(procs: &[ProcInfo]) -> Vec<String> {
    let mut sorted: Vec<&ProcInfo> = procs.iter().collect();
    sorted.sort_by_key(|p| p.id.pid);
    let shown = &sorted[..sorted.len().min(SHOWN)];
    let pid_width = shown
        .last()
        .map_or(0, |widest| widest.id.pid.to_string().len());
    let mut entries: Vec<String> = shown
        .iter()
        .map(|p| format!("  {:>pid_width$}  {}", p.id.pid, shorten(&p.cmdline, WIDTH)))
        .collect();
    if sorted.len() > SHOWN {
        entries.push(format!("  and {} more", sorted.len() - SHOWN));
    }
    entries
}

/// `cmdline` as one line of at most `width` characters, but at least one if it
/// is cut. `…` stands for the directories of each absolute path and for
/// whatever is cut off the end. Control characters become spaces.
pub fn shorten(cmdline: &str, width: usize) -> String {
    // A process that rewrites its title can leave the rest of its argument
    // space behind as padding, so spaces at the ends carry nothing.
    let text = cmdline
        .replace(char::is_control, " ")
        .trim()
        .split(' ')
        .map(without_directories)
        .collect::<Vec<_>>()
        .join(" ");
    if text.chars().count() <= width {
        return text;
    }
    let kept = width.saturating_sub(1);
    text.chars().take(kept).chain(['…']).collect()
}

/// `/a/b/c` as `…/c`, also for each path in a list such as `/a/b:/c/d`. A word
/// that does not start with `/` is returned as it is, and so are `/` and `/a`.
fn without_directories(word: &str) -> String {
    if !word.starts_with('/') {
        return word.to_owned();
    }
    word.split(':')
        .map(|path| match path.trim_end_matches('/').rfind('/') {
            Some(last) if last > 0 && path.starts_with('/') => format!("…{}", &path[last..]),
            _ => path.to_owned(),
        })
        .collect::<Vec<_>>()
        .join(":")
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::proc::{ProcId, ProcInfo};

    fn infos(procs: &[(i32, &str)]) -> Vec<ProcInfo> {
        procs
            .iter()
            .map(|&(pid, cmdline)| ProcInfo {
                id: ProcId { pid, start: 1 },
                ppid: 1,
                cmdline: cmdline.to_string(),
                exec_pending: false,
                age: Duration::ZERO,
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
        assert!(lines(&rep(&[], &[], &[]), false).is_empty());
    }

    #[test]
    fn one_killed() {
        assert_eq!(
            lines(&rep(&[(96836, "node server.js")], &[], &[]), false),
            [
                "leash: killed 1 leftover process:",
                "  96836  node server.js"
            ]
        );
    }

    #[test]
    fn several_killed_sorted_by_pid_and_aligned() {
        assert_eq!(
            lines(
                &rep(
                    &[(10241, "sleep 2"), (987, "sleep 1"), (10240, "node a.js")],
                    &[],
                    &[]
                ),
                false
            ),
            [
                "leash: killed 3 leftover processes:",
                "    987  sleep 1",
                "  10240  node a.js",
                "  10241  sleep 2"
            ]
        );
    }

    #[test]
    fn lists_five_and_counts_the_rest() {
        let k: Vec<_> = (1..=8).map(|i| (i, "w")).collect();
        assert_eq!(
            lines(&rep(&k, &[], &[]), false),
            [
                "leash: killed 8 leftover processes:",
                "  1  w",
                "  2  w",
                "  3  w",
                "  4  w",
                "  5  w",
                "  and 3 more"
            ]
        );
    }

    #[test]
    fn kept_and_stuck_groups() {
        assert_eq!(
            lines(
                &rep(
                    &[],
                    &[(80000, "java Daemon")],
                    &[(7, "rootthing"), (8, "x")]
                ),
                false
            ),
            [
                "leash: kept 1 process (--keep):",
                "  80000  java Daemon",
                "leash: could not kill 2 processes:",
                "  7  rootthing",
                "  8  x"
            ]
        );
    }

    #[test]
    fn interactive_heading_does_not_mention_keep() {
        let report = rep(&[], &[(8, "x")], &[]);
        assert_eq!(lines(&report, true)[0], "leash: kept 1 process:");
    }

    #[test]
    fn absolute_paths_lose_their_directories() {
        assert_eq!(
            shorten(
                "/opt/bin/node /w/node_modules/vite/bin/vite.js --port 5199",
                80
            ),
            "…/node …/vite.js --port 5199"
        );
        assert_eq!(shorten("ls / /x /a/b/", 80), "ls / /x …/b/");
    }

    #[test]
    fn each_path_in_a_list_loses_its_directories() {
        assert_eq!(
            shorten("java -cp /opt/a/app.jar:/opt/b/lib.jar:conf Main", 80),
            "java -cp …/app.jar:…/lib.jar:conf Main"
        );
    }

    #[test]
    fn other_words_with_slashes_stay() {
        let line = "node ./bin/a.js --config=/etc/a.json http://localhost:3000/x";
        assert_eq!(shorten(line, 80), line);
    }

    #[test]
    fn long_lines_are_cut_by_character() {
        let fits = "é".repeat(80);
        assert_eq!(shorten(&fits, 80), fits);
        assert_eq!(shorten(&"é".repeat(81), 80), format!("{}…", "é".repeat(79)));
    }

    #[test]
    fn control_characters_become_spaces() {
        assert_eq!(
            shorten("sh -c a\n/usr/bin/b\t\u{1b}[31mc", 80),
            "sh -c a …/b  [31mc"
        );
    }

    #[test]
    fn padding_after_a_rewritten_title_is_dropped() {
        assert_eq!(
            shorten(&format!("npm run dev{}", " ".repeat(200)), 80),
            "npm run dev"
        );
    }
}
