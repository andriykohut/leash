//! Reading what Linux reports about processes under `/proc`.
//!
//! These functions only parse text and walk data, without touching `/proc`
//! themselves, so they are tested on every platform.

use std::time::Duration;

/// The fields of one `/proc/<pid>/stat` line that `leash` uses.
pub(crate) struct Stat {
    pub pid: i32,
    pub comm: String,
    pub state: char,
    pub ppid: i32,
    /// The kernel's `PF_*` flags.
    pub flags: u32,
    /// When the process started, in clock ticks after boot.
    pub starttime: u64,
}

/// Parses a `/proc/<pid>/stat` line; `None` if it ends before `starttime` or
/// a numeric field is not a number.
pub(crate) fn parse_stat(line: &str) -> Option<Stat> {
    let (pid, rest) = line.split_once(" (")?;
    // The name is the process's to choose, so it may itself hold ") ".
    let (comm, rest) = rest.rsplit_once(')')?;
    // `fields[i]` is field `i + 3` of the line, counting the pid as field 1.
    let fields: Vec<&str> = rest.split_whitespace().collect();
    Some(Stat {
        pid: pid.parse().ok()?,
        comm: comm.to_owned(),
        state: fields.first()?.chars().next()?,
        ppid: fields.get(1)?.parse().ok()?,
        flags: fields.get(6)?.parse().ok()?,
        starttime: fields.get(19)?.parse().ok()?,
    })
}

/// The time since a process started, given its `starttime` in clock ticks and
/// the time since boot. Zero if it starts after `since_boot`.
pub(crate) fn age(starttime: u64, ticks_per_second: u64, since_boot: Duration) -> Duration {
    since_boot.saturating_sub(Duration::from_micros(
        starttime * 1_000_000 / ticks_per_second,
    ))
}

/// The text of `/proc/<pid>/cmdline`: NUL separators become single spaces,
/// and the trailing NUL is dropped.
pub(crate) fn cmdline_text(raw: &[u8]) -> String {
    let raw = raw.strip_suffix(b"\0").unwrap_or(raw);
    String::from_utf8_lossy(raw).replace('\0', " ")
}

/// Every pid whose parent chain in `parents` reaches `root`, excluding `root`.
/// `parents` is (pid, ppid) pairs. Each pid appears once in the result, in no
/// particular order, even when the pairs form a cycle.
pub(crate) fn descendants(root: i32, parents: &[(i32, i32)]) -> Vec<i32> {
    let mut found = Vec::new();
    let mut unvisited = vec![root];
    while let Some(parent) = unvisited.pop() {
        for &(pid, ppid) in parents {
            if ppid == parent && pid != root && !found.contains(&pid) {
                found.push(pid);
                unvisited.push(pid);
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_plain_line() {
        let s = parse_stat("4242 (node) S 4000 4242 4000 0 -1 4194304 100 0 0 0 5 3 0 0 20 0 7 0 987654 1000 200 18446744073709551615 0 0").unwrap();
        assert_eq!(
            (s.pid, s.comm.as_str(), s.state, s.ppid, s.starttime),
            (4242, "node", 'S', 4000, 987654)
        );
        assert_eq!(s.flags, 4194304);
    }

    #[test]
    fn name_may_contain_spaces_and_parentheses() {
        let s =
            parse_stat("7 (my (odd) name) Z 1 7 7 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 55 0 0").unwrap();
        assert_eq!(
            (s.comm.as_str(), s.state, s.ppid, s.starttime),
            ("my (odd) name", 'Z', 1, 55)
        );
    }

    #[test]
    fn rejects_truncated_lines() {
        assert!(parse_stat("12 (x) S 1").is_none());
        assert!(parse_stat("").is_none());
    }

    #[test]
    fn age_counts_from_the_start_tick() {
        let since_boot = Duration::from_secs(15);
        assert_eq!(age(1_000, 100, since_boot), Duration::from_secs(5));
        assert_eq!(age(2_000, 100, since_boot), Duration::ZERO);
    }

    #[test]
    fn cmdline_joins_arguments() {
        assert_eq!(
            cmdline_text(b"node\0server.js\0--port\x003000\0"),
            "node server.js --port 3000"
        );
        assert_eq!(cmdline_text(b""), "");
    }

    #[test]
    fn descendants_follow_the_chain() {
        let p = [(2, 1), (3, 2), (4, 3), (5, 1), (6, 5)];
        let mut d = descendants(2, &p);
        d.sort();
        assert_eq!(d, [3, 4]);
    }

    #[test]
    fn descendants_of_a_leaf_are_empty() {
        assert!(descendants(4, &[(2, 1), (3, 2), (4, 3)]).is_empty());
    }

    #[test]
    fn descendants_survive_a_cycle() {
        assert_eq!(descendants(2, &[(2, 3), (3, 2)]), [3]);
    }
}
