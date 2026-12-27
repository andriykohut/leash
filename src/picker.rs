//! The list in which the user chooses what to kill and what to keep.
//!
//! [`Picker`] holds the list and knows nothing about terminals: it is fed the
//! current leftovers and the keys pressed, and draws itself as lines of text.
//! Rows and marks follow the processes, which come and go while it is open.
//! [`pick`] shows it to the user. What the screen shows is what happens,
//! whichever way the picker is closed.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{self, Write};
use std::thread;
use std::time::{Duration, Instant};

use crate::cleanup::{Choices, kept_ids};
use crate::proc::{ProcId, ProcInfo, System};
use crate::run::{self, CommandEnd};
use crate::summary::shorten;
use crate::terminal::Terminal;

const NO_TERMINAL_WARNING: &str =
    "leash: warning: no terminal to ask on; cleaning up without asking";

/// How long leftovers that are about to exit on their own get to do so before
/// the picker opens.
const SETTLE: Duration = Duration::from_millis(250);

const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// How long to wait for a key before drawing again, since leftovers may have
/// written over the list.
const KEY_WAIT: Duration = Duration::from_millis(100);

/// Time between two looks at which processes are still running.
const REFRESH: Duration = Duration::from_millis(500);

const ESC: u8 = 0x1b;

const CTRL_C: u8 = 0x03;

/// Lines above the list: a blank one, two of heading, and one for `↑ more`.
const ABOVE: usize = 4;

/// Lines below the list: one for `↓ more`, and the keys.
const BELOW: usize = 2;

/// Where command lines start, after the cursor and the mark.
const INDENT: usize = 12;

/// Space left free at the right edge, as wide as the cursor column on the left.
const MARGIN: usize = 2;

/// Width of the age column, with the space before it.
const AGE_WIDTH: usize = 6;

/// Windows narrower than this show no pids and ages, to leave room for the
/// command line.
const WIDTH_FOR_COLUMNS: usize = 60;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    Up,
    Down,
    /// Switch the current row between kill and keep.
    Toggle,
    /// Keep everything, or kill everything if all is kept.
    All,
    Confirm,
}

/// Shows the user the leftovers of `command` and returns what to do with each.
///
/// Waits until the user confirms, no leftover is running any more, a signal
/// that [`run::interrupts`] counts arrives, or the terminal is gone; in every
/// case the marks count as they are. Leftovers that `patterns` spare start as
/// kept.
///
/// Also returns the terminal, off the picker's screen but still holding the
/// keyboard, so that during the cleanup Ctrl-C does not reach kept processes.
///
/// Does not ask, and returns no choices and no terminal, when nothing was left
/// running, when `leash` was told to stop, and, after a warning on stderr, when
/// there is no terminal to ask on.
pub fn pick(
    sys: &dyn System,
    command: &[OsString],
    end: &CommandEnd,
    patterns: &[String],
) -> (Choices, Option<Terminal>) {
    let opens = Instant::now() + SETTLE;
    let mut all = sys.leftovers();
    while !all.is_empty() && !run::stop_requested() && Instant::now() < opens {
        thread::sleep(POLL_INTERVAL);
        all = sys.leftovers();
    }
    if all.is_empty() || run::stop_requested() {
        return (Choices::default(), None);
    }
    let Some(mut terminal) = Terminal::open() else {
        // A closed or broken stderr must not change how `leash` ends.
        let _ = writeln!(io::stderr(), "{NO_TERMINAL_WARNING}");
        return (Choices::default(), None);
    };
    // A Ctrl-C from before the list was on the screen says nothing about it.
    let seen = run::interrupts();

    let words: Vec<_> = command.iter().map(|word| word.to_string_lossy()).collect();
    let mut picker = Picker::new(words.join(" "), ended(end), patterns);
    picker.update(&all);
    let mut updated = Instant::now();
    while !picker.is_empty() && !run::stop_requested() && run::interrupts() == seen {
        let (width, height) = terminal.size();
        if terminal.draw(&picker.draw(width, height)).is_err() {
            break;
        }
        let Ok(typed) = terminal.read(KEY_WAIT) else {
            break;
        };
        if keys(&typed).into_iter().any(|key| picker.press(key)) {
            break;
        }
        if updated.elapsed() >= REFRESH {
            picker.update(&sys.leftovers());
            updated = Instant::now();
        }
    }
    terminal.leave_screen();
    (picker.choices(), Some(terminal))
}

fn ended(end: &CommandEnd) -> String {
    match end {
        CommandEnd::Exited(0) => "ended".to_owned(),
        CommandEnd::Exited(status) => format!("ended with status {status}"),
        CommandEnd::Signaled(signal) => format!("was killed by signal {signal}"),
    }
}

/// The keys in `bytes` as a terminal sends them. Bytes and escape sequences
/// that mean nothing to the picker are left out.
pub fn keys(bytes: &[u8]) -> Vec<Key> {
    let mut keys = Vec::new();
    let mut rest = bytes;
    while let Some((&first, after)) = rest.split_first() {
        let len = if first == ESC { escape_len(rest) } else { 1 };
        keys.extend(match &rest[..len] {
            b"k" | b"\x1b[A" | b"\x1bOA" => Some(Key::Up),
            b"j" | b"\x1b[B" | b"\x1bOB" => Some(Key::Down),
            b" " => Some(Key::Toggle),
            b"a" => Some(Key::All),
            // A terminal in raw mode sends Enter as a carriage return.
            b"\r" | b"\n" | [CTRL_C] => Some(Key::Confirm),
            _ => None,
        });
        rest = &after[len - 1..];
    }
    keys
}

/// The length of the escape sequence that `bytes` starts with, so that the
/// letters in one are not taken for keys. Alt with a key sends ESC and that key.
fn escape_len(bytes: &[u8]) -> usize {
    let len = match bytes.get(1) {
        None => 1,
        Some(b'[') => bytes[2..]
            .iter()
            .position(|b| (0x40..=0x7e).contains(b))
            .map_or(bytes.len(), |last| last + 3),
        Some(b'O') => 3,
        Some(_) => 2,
    };
    len.min(bytes.len())
}

/// A process with the processes attached to it, which share its mark.
struct Row {
    /// The process itself, then its descendants, depth first. Never empty.
    procs: Vec<ProcInfo>,
    keep: bool,
}

pub struct Picker {
    command: String,
    ended: String,
    patterns: Vec<String>,
    /// Whether a process is kept, for those where it is settled: a key decided
    /// it, or a pattern spared the process or the one it was attached to. All
    /// others are killed unless they come to match a pattern.
    marks: HashMap<ProcId, bool>,
    rows: Vec<Row>,
    /// Index into `rows` of the row that keys act on.
    cursor: usize,
}

impl Picker {
    /// An empty list, headed by the wrapped `command` and how it `ended`.
    /// Processes that `patterns` spare start as kept, all others as killed.
    pub fn new(command: String, ended: String, patterns: &[String]) -> Picker {
        Picker {
            command,
            ended,
            patterns: patterns.to_vec(),
            marks: HashMap::new(),
            rows: Vec::new(),
            cursor: 0,
        }
    }

    /// Replaces the listed processes with `all`.
    ///
    /// A process that was listed before keeps its mark, also when its parent is
    /// gone, except that one no key was pressed for becomes kept when it comes
    /// to match a pattern, as after an exec. Rows keep their order, new ones follow by pid, and the cursor
    /// stays on its process, or near where it was if that is gone.
    pub fn update(&mut self, all: &[ProcInfo]) {
        let mut all = all.to_vec();
        all.sort_by_key(|p| p.id.pid);
        let all = &all[..];
        let matching = kept_ids(all, &self.patterns, &Choices::default());
        let starts_row = |p: &ProcInfo| {
            all.iter()
                .find(|q| q.id.pid == p.ppid)
                .is_none_or(|parent| matching.contains(&p.id) && !matching.contains(&parent.id))
        };
        let place = |p: &ProcInfo| self.row_of(p.id).unwrap_or(usize::MAX);
        let mut first: Vec<&ProcInfo> = all.iter().filter(|p| starts_row(p)).collect();
        first.sort_by_key(|p| place(p));

        let rows: Vec<Row> = first
            .into_iter()
            .map(|p| {
                let mut procs = vec![p.clone()];
                attach(&mut procs, all, &starts_row);
                let keep = self.marks.get(&p.id).copied();
                Row {
                    procs,
                    keep: keep.unwrap_or_else(|| matching.contains(&p.id)),
                }
            })
            .collect();
        let current: Vec<ProcId> = self
            .rows
            .get(self.cursor)
            .map(|row| row.procs.iter().map(|p| p.id).collect())
            .unwrap_or_default();
        self.rows = rows;
        self.cursor = current
            .into_iter()
            .find_map(|id| self.row_of(id))
            .unwrap_or(self.cursor)
            .min(self.rows.len().saturating_sub(1));

        for row in &self.rows {
            // Until it execs, a process shows its parent's command line, so
            // that a pattern matches it may be about its parent.
            let first = &row.procs[0];
            if self.marks.contains_key(&first.id) || (row.keep && !first.exec_pending) {
                let ids = row.procs.iter().map(|p| p.id);
                self.marks.extend(ids.map(|id| (id, row.keep)));
            }
        }
    }

    /// Index of the row that lists the process `id`.
    fn row_of(&self, id: ProcId) -> Option<usize> {
        self.rows
            .iter()
            .position(|row| row.procs.iter().any(|p| p.id == id))
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Acts on `key`. Returns whether it confirms the marks as they are.
    pub fn press(&mut self, key: Key) -> bool {
        let last = self.rows.len().saturating_sub(1);
        match key {
            Key::Up => self.cursor = self.cursor.saturating_sub(1),
            Key::Down => self.cursor = (self.cursor + 1).min(last),
            Key::Toggle => {
                if let Some(row) = self.rows.get(self.cursor) {
                    self.mark(self.cursor, !row.keep);
                }
            }
            Key::All => {
                let keep = self.rows.iter().any(|row| !row.keep);
                (0..self.rows.len()).for_each(|index| self.mark(index, keep));
            }
            Key::Confirm => return true,
        }
        false
    }

    fn mark(&mut self, index: usize, keep: bool) {
        let row = &mut self.rows[index];
        row.keep = keep;
        self.marks.extend(row.procs.iter().map(|p| (p.id, keep)));
    }

    /// The marks, for every listed process.
    pub fn choices(&self) -> Choices {
        let ids = |keep: bool| {
            self.rows
                .iter()
                .filter(|row| row.keep == keep)
                .flat_map(|row| row.procs.iter().map(|p| p.id))
                .collect()
        };
        Choices {
            keep: ids(true),
            kill: ids(false),
        }
    }

    /// The picker as at most `height` lines of at most `width` characters,
    /// with colour codes. The list scrolls to show the row under the cursor. A
    /// window too low for the heading and the keys gets only the list.
    pub fn draw(&self, width: usize, height: usize) -> Vec<String> {
        let (list, cursor) = self.list(width);
        let framed = height > ABOVE + BELOW;
        let room = if framed {
            height - ABOVE - BELOW
        } else {
            height
        };
        let top = cursor
            .saturating_sub(room / 2)
            .min(list.len().saturating_sub(room));
        let more_below = list.len() > top + room;
        let mut visible: Vec<Line> = list.into_iter().skip(top).take(room).collect();

        let mut lines = Vec::new();
        if framed {
            visible.resize_with(room, Line::new);
            let more = |shown: bool, text: &str| match shown {
                true => vec![(Style::Dim, format!("{:INDENT$}{text}", ""))],
                false => Line::new(),
            };
            lines.push(Line::new());
            lines.extend(self.heading(width));
            lines.push(more(top > 0, "↑ more"));
            lines.append(&mut visible);
            lines.push(more(more_below, "↓ more"));
            lines.push(self.keys_and_counts(width));
        } else {
            lines.append(&mut visible);
        }
        lines.into_iter().map(|line| paint(line, width)).collect()
    }

    /// How many processes are kept, or killed.
    fn count(&self, keep: bool) -> usize {
        let marked = self.rows.iter().filter(|row| row.keep == keep);
        marked.map(|row| row.procs.len()).sum()
    }

    fn heading(&self, width: usize) -> [Line; 2] {
        let taken = 2 * MARGIN + 1 + self.ended.chars().count();
        let command = shorten(&self.command, width.saturating_sub(taken));
        let running = match self.count(true) + self.count(false) {
            1 => "1 process is still running".to_owned(),
            n => format!("{n} processes are still running"),
        };
        [
            vec![
                (Style::Plain, " ".repeat(MARGIN)),
                (Style::Bold, command),
                (Style::Dim, format!(" {}", self.ended)),
            ],
            vec![(Style::Plain, format!("{:MARGIN$}{running}", ""))],
        ]
    }

    /// One line per process, and the index of the line under the cursor.
    fn list(&self, width: usize) -> (Vec<Line>, usize) {
        let procs = || self.rows.iter().flat_map(|row| &row.procs);
        let pid_width = procs().map(|p| p.id.pid.to_string().len()).max();
        let columns = pid_width.filter(|_| width >= WIDTH_FOR_COLUMNS);
        let taken = INDENT + columns.map_or(0, |pid_width| 1 + pid_width + AGE_WIDTH) + MARGIN;
        let room = width.saturating_sub(taken);

        let mut lines = Vec::new();
        let mut cursor = 0;
        for (i, row) in self.rows.iter().enumerate() {
            let current = i == self.cursor;
            if current {
                cursor = lines.len();
            }
            for (k, p) in row.procs.iter().enumerate() {
                let mut line = if k == 0 {
                    first_line(row, current, room)
                } else {
                    let last = k + 1 == row.procs.len();
                    let branch = if last { "╰╴" } else { "├╴" };
                    let text = shorten(&p.cmdline, room.saturating_sub(2));
                    vec![(Style::Dim, format!("{:INDENT$}{branch}{text}", ""))]
                };
                if let Some(pid_width) = columns {
                    let gap = (INDENT + room + 1).saturating_sub(length(&line));
                    let mut text = format!("{:gap$}{:>pid_width$}", "", p.id.pid);
                    if k == 0 {
                        text += &format!("{:>AGE_WIDTH$}", age(p.age));
                    }
                    line.push((Style::Dim, text));
                }
                lines.push(line);
            }
        }
        (lines, cursor)
    }

    /// The keys on the left and the counts on the right. A window too narrow
    /// for both gets the counts first, so that the keys are what is cut off.
    fn keys_and_counts(&self, width: usize) -> Line {
        let mut keys = Line::new();
        for (key, action) in [
            ("↑↓ j/k", "move"),
            ("space", "kill/keep"),
            ("a", "all"),
            ("enter", "confirm"),
        ] {
            let gap = if keys.is_empty() { "" } else { "    " };
            keys.push((Style::Bold, format!("{gap}{key}")));
            keys.push((Style::Dim, format!(" {action}")));
        }
        let counts = vec![
            (Style::Kill, format!("{} kill", self.count(false))),
            (Style::Plain, "  ".to_owned()),
            (Style::Keep, format!("{} keep", self.count(true))),
        ];
        let taken = 2 * MARGIN + length(&keys) + length(&counts);
        let (left, gap, right) = match width.checked_sub(taken) {
            Some(gap) if gap >= 2 => (keys, gap, counts),
            _ => (counts, 4, keys),
        };
        let mut line = vec![(Style::Plain, " ".repeat(MARGIN))];
        line.extend(left);
        line.push((Style::Plain, " ".repeat(gap)));
        line.extend(right);
        line
    }
}

/// The cursor, the mark and the command line of a row's own process, with the
/// command line cut to `room` characters. The program's name stands out.
fn first_line(row: &Row, current: bool, room: usize) -> Line {
    let text = shorten(&row.procs[0].cmdline, room);
    let (program, arguments) = text.split_at(text.find(' ').unwrap_or(text.len()));
    vec![
        (Style::Cursor, if current { "❯ " } else { "  " }.to_owned()),
        match row.keep {
            true => (Style::Keep, "● keep    ".to_owned()),
            false => (Style::Kill, "✕ kill    ".to_owned()),
        },
        (Style::Bold, program.to_owned()),
        (
            if current { Style::Plain } else { Style::Dim },
            arguments.to_owned(),
        ),
    ]
}

/// Appends to `procs` the descendants in `all` of its last process, depth
/// first, leaving out those that start a row of their own.
fn attach(procs: &mut Vec<ProcInfo>, all: &[ProcInfo], starts_row: &dyn Fn(&ProcInfo) -> bool) {
    let Some(parent) = procs.last().map(|p| p.id.pid) else {
        return;
    };
    for child in all.iter().filter(|p| p.ppid == parent && !starts_row(p)) {
        procs.push(child.clone());
        attach(procs, all, starts_row);
    }
}

/// One line on the screen, as pieces of text in one style each.
type Line = Vec<(Style, String)>;

/// How many characters `line` shows.
fn length(line: &Line) -> usize {
    line.iter().map(|(_, text)| text.chars().count()).sum()
}

#[derive(Clone, Copy)]
enum Style {
    Plain,
    Bold,
    Dim,
    Cursor,
    Kill,
    Keep,
}

impl Style {
    /// Parameters of the escape code that turns the style on. Only the colours
    /// a theme defines, so the picker fits dark and light terminals.
    fn code(self) -> &'static str {
        match self {
            Style::Plain => "",
            Style::Bold => "1",
            Style::Dim => "2",
            Style::Cursor => "1;36",
            Style::Kill => "31",
            Style::Keep => "1;32",
        }
    }
}

/// `line` with colour codes, cut to `width` characters, not counting the codes.
fn paint(line: Line, width: usize) -> String {
    let mut painted = String::new();
    let mut room = width;
    for (style, text) in line {
        let text: String = text.chars().take(room).collect();
        room -= text.chars().count();
        match style.code() {
            _ if text.is_empty() => {}
            "" => painted += &text,
            code => painted += &format!("\x1b[{code}m{text}\x1b[0m"),
        }
    }
    painted
}

/// `age` in its largest whole unit, such as `40s` or `3h`.
fn age(age: Duration) -> String {
    match age.as_secs() {
        s @ 0..60 => format!("{s}s"),
        s @ 60..3_600 => format!("{}m", s / 60),
        s @ 3_600..86_400 => format!("{}h", s / 3_600),
        s => format!("{}d", s / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::Key::*;
    use super::*;

    fn p(pid: i32, ppid: i32, cmdline: &str) -> ProcInfo {
        ProcInfo {
            id: ProcId { pid, start: 1 },
            ppid,
            cmdline: cmdline.to_string(),
            exec_pending: false,
            age: Duration::from_secs(125),
        }
    }

    fn picker(patterns: &[&str], all: &[ProcInfo]) -> Picker {
        let patterns: Vec<String> = patterns.iter().map(|s| s.to_string()).collect();
        let mut picker = Picker::new("./e2e.py".into(), "ended with status 1".into(), &patterns);
        picker.update(all);
        picker
    }

    fn press(picker: &mut Picker, keys: &[Key]) {
        for &key in keys {
            assert!(!picker.press(key), "{key:?} must not confirm");
        }
    }

    /// The pids to keep and the pids to kill, each sorted.
    fn chosen(picker: &Picker) -> (Vec<i32>, Vec<i32>) {
        let Choices { keep, kill } = picker.choices();
        let sorted = |ids: std::collections::HashSet<ProcId>| {
            let mut pids: Vec<i32> = ids.into_iter().map(|id| id.pid).collect();
            pids.sort();
            pids
        };
        (sorted(keep), sorted(kill))
    }

    /// What `lines` show, without their colour codes.
    fn text(lines: &[String]) -> Vec<String> {
        lines
            .iter()
            .map(|line| {
                let mut parts = line.split("\x1b[");
                let mut shown = parts.next().unwrap().to_string();
                for part in parts {
                    let (code, rest) = part.split_once('m').expect("only colour codes");
                    assert!(code.chars().all(|c| c.is_ascii_digit() || c == ';'));
                    shown.push_str(rest);
                }
                shown
            })
            .collect()
    }

    /// The pids in the order the list shows them.
    fn order(picker: &Picker) -> Vec<i32> {
        // Between the heading and the last two lines.
        text(&picker.draw(80, 40))[4..38]
            .iter()
            .filter(|line| !line.is_empty())
            .map(|line| {
                let words: Vec<&str> = line.split_whitespace().collect();
                let from_end = if line.contains('╴') { 1 } else { 2 };
                words[words.len() - from_end].parse().unwrap()
            })
            .collect()
    }

    #[test]
    fn says_how_the_command_ended() {
        assert_eq!(ended(&CommandEnd::Exited(0)), "ended");
        assert_eq!(ended(&CommandEnd::Exited(3)), "ended with status 3");
        assert_eq!(ended(&CommandEnd::Signaled(9)), "was killed by signal 9");
    }

    #[test]
    fn keys_regular_and_vim() {
        assert_eq!(keys(b"kj a\r"), [Up, Down, Toggle, All, Confirm]);
        assert_eq!(
            keys(b"\x1b[A\x1b[B\x1bOA\x1bOB\n\x03"),
            [Up, Down, Up, Down, Confirm, Confirm]
        );
    }

    #[test]
    fn other_keys_do_nothing() {
        assert_eq!(keys(b"q\x1b"), []);
        assert_eq!(keys(b"\x1ba\x1b[3~\x1b[1;5A\x1bOk\x1b[15~x\x1a"), []);
        assert_eq!(keys("é\x1b[".as_bytes()), []);
        // Something ignored does not swallow what comes after it.
        assert_eq!(keys(b"\x1b[3~j"), [Down]);
    }

    #[test]
    fn draws_the_design() {
        let mut all = [
            p(
                96833,
                1,
                "node /w/node_modules/vite/bin/vite.js --port 5199",
            ),
            p(96834, 96833, "/w/bin/esbuild --service --ping"),
            p(96836, 1, "postgres -D ./data"),
            p(96840, 96836, "postgres: checkpointer"),
            p(96841, 96836, "postgres: walwriter"),
            p(96851, 1, "redis-server *:6379"),
            p(96870, 1, "sleep 300"),
        ];
        all[6].age = Duration::from_secs(12);
        let mut picker = picker(&[], &all);
        press(&mut picker, &[Down, Toggle]);
        assert_eq!(
            text(&picker.draw(80, 14)).join("\n"),
            "
  ./e2e.py ended with status 1
  7 processes are still running

  ✕ kill    node …/vite.js --port 5199                             96833    2m
            ╰╴…/esbuild --service --ping                           96834
❯ ● keep    postgres -D ./data                                     96836    2m
            ├╴postgres: checkpointer                               96840
            ╰╴postgres: walwriter                                  96841
  ✕ kill    redis-server *:6379                                    96851    2m
  ✕ kill    sleep 300                                              96870   12s


  ↑↓ j/k move    space kill/keep    a all    enter confirm      4 kill  3 keep"
        );
    }

    #[test]
    fn one_process_is_singular() {
        let picker = picker(&[], &[p(10, 1, "a")]);
        assert_eq!(
            text(&picker.draw(80, 14))[2],
            "  1 process is still running"
        );
    }

    #[test]
    fn ages_are_short_and_rounded_down() {
        for (seconds, shown) in [
            (0, "0s"),
            (59, "59s"),
            (60, "1m"),
            (3_599, "59m"),
            (3_600, "1h"),
            (86_399, "23h"),
            (200_000, "2d"),
        ] {
            let mut proc = p(10, 1, "a");
            proc.age = Duration::from_secs(seconds);
            let drawn = text(&picker(&[], &[proc]).draw(80, 14));
            assert_eq!(drawn[4].split_whitespace().last(), Some(shown));
        }
    }

    #[test]
    fn everything_starts_as_kill_except_matches() {
        let picker = picker(&["srv"], &[p(10, 1, "a"), p(11, 1, "srv"), p(12, 11, "b")]);
        assert_eq!(chosen(&picker), (vec![11, 12], vec![10]));
    }

    #[test]
    fn attached_processes_share_the_mark() {
        let all = [p(10, 1, "a"), p(11, 10, "b"), p(12, 11, "c"), p(13, 1, "d")];
        let mut picker = picker(&[], &all);
        press(&mut picker, &[Toggle]);
        assert_eq!(chosen(&picker), (vec![10, 11, 12], vec![13]));
    }

    #[test]
    fn processes_are_listed_by_pid_whatever_order_they_come_in() {
        let all = [
            p(13, 10, "d"),
            p(20, 1, "e"),
            p(12, 11, "c"),
            p(11, 10, "b"),
            p(10, 1, "a"),
        ];
        assert_eq!(order(&picker(&[], &all)), [10, 11, 12, 13, 20]);
    }

    #[test]
    fn a_matching_child_gets_its_own_row() {
        let mut picker = picker(&["srv"], &[p(10, 1, "sh"), p(11, 10, "srv")]);
        assert_eq!(chosen(&picker), (vec![11], vec![10]));
        press(&mut picker, &[Down, Toggle]);
        assert_eq!(chosen(&picker), (vec![], vec![10, 11]));
    }

    #[test]
    fn all_keeps_everything_then_kills_everything() {
        let all = [p(10, 1, "a"), p(11, 1, "b"), p(12, 1, "c")];
        let mut picker = picker(&[], &all);
        press(&mut picker, &[Toggle, All]);
        assert_eq!(chosen(&picker), (vec![10, 11, 12], vec![]));
        press(&mut picker, &[All]);
        assert_eq!(chosen(&picker), (vec![], vec![10, 11, 12]));
    }

    #[test]
    fn only_confirm_confirms() {
        let mut picker = picker(&[], &[p(10, 1, "a")]);
        press(&mut picker, &[Up, Down, Toggle, All]);
        assert!(picker.press(Confirm));
    }

    #[test]
    fn the_cursor_stops_at_both_ends() {
        let mut picker = picker(&[], &[p(10, 1, "a"), p(11, 1, "b")]);
        press(&mut picker, &[Up, Down, Down, Down, Toggle]);
        assert_eq!(chosen(&picker), (vec![11], vec![10]));
        press(&mut picker, &[Up, Toggle]);
        assert_eq!(chosen(&picker), (vec![10, 11], vec![]));
    }

    #[test]
    fn marks_and_cursor_survive_an_update() {
        let mut picker = picker(&[], &[p(10, 1, "a"), p(11, 1, "b"), p(12, 1, "c")]);
        press(&mut picker, &[Down, Toggle]);
        picker.update(&[p(9, 1, "new"), p(11, 1, "b"), p(12, 1, "c")]);
        assert_eq!(order(&picker), [11, 12, 9]);
        assert_eq!(chosen(&picker), (vec![11], vec![9, 12]));
        press(&mut picker, &[Toggle]);
        assert_eq!(chosen(&picker), (vec![], vec![9, 11, 12]));
    }

    #[test]
    fn a_process_keeps_its_mark_and_place_when_its_parent_exits() {
        let mut picker = picker(&[], &[p(10, 1, "a"), p(11, 10, "b"), p(12, 1, "c")]);
        press(&mut picker, &[Toggle]);
        picker.update(&[p(11, 1, "b"), p(12, 1, "c")]);
        assert_eq!(chosen(&picker), (vec![11], vec![12]));
        assert_eq!(order(&picker), [11, 12]);
        press(&mut picker, &[Toggle]);
        assert_eq!(chosen(&picker), (vec![], vec![11, 12]));
    }

    #[test]
    fn a_forked_worker_stays_kept_when_its_matching_parent_exits() {
        let mut worker = p(11, 10, "postgres: walwriter");
        worker.exec_pending = true;
        let all = [p(10, 1, "postgres -D ./data"), worker.clone()];
        let mut picker = picker(&["-D ./data"], &all);
        worker.ppid = 1;
        picker.update(&[worker]);
        assert_eq!(chosen(&picker), (vec![11], vec![]));
    }

    #[test]
    fn a_new_child_that_execs_into_a_match_is_kept() {
        let mut child = p(11, 10, "sh");
        child.exec_pending = true;
        let mut picker = picker(&["srv"], &[p(10, 1, "sh"), child]);
        assert_eq!(chosen(&picker), (vec![], vec![10, 11]));
        picker.update(&[p(10, 1, "sh"), p(11, 10, "srv")]);
        assert_eq!(chosen(&picker), (vec![11], vec![10]));
    }

    #[test]
    fn a_new_worker_shares_what_a_key_decided_for_its_parent() {
        // A shell function in the background is forked and never execs.
        let mut parent = p(10, 1, "sh dev.sh");
        parent.exec_pending = true;
        for (patterns, decided) in [(&[][..], true), (&["dev.sh"][..], false)] {
            let mut picker = picker(patterns, &[parent.clone()]);
            press(&mut picker, &[Toggle]);
            let mut worker = p(11, 10, "sh dev.sh");
            worker.exec_pending = true;
            picker.update(&[parent.clone(), worker.clone()]);
            worker.ppid = 1;
            picker.update(&[worker]);
            let (keep, kill) = chosen(&picker);
            assert_eq!(
                (keep.len(), kill.len()),
                if decided { (1, 0) } else { (0, 1) }
            );
        }
    }

    #[test]
    fn an_untouched_process_that_execs_into_a_match_is_kept() {
        let mut picker = picker(&["sleep 299"], &[p(10, 1, "sh wait.sh"), p(11, 1, "b")]);
        assert_eq!(chosen(&picker), (vec![], vec![10, 11]));
        // A key on one row decides nothing about the others.
        press(&mut picker, &[Down, Toggle]);
        picker.update(&[p(10, 1, "sleep 299"), p(11, 1, "b")]);
        assert_eq!(chosen(&picker), (vec![10, 11], vec![]));
    }

    #[test]
    fn a_pending_exec_is_judged_again() {
        let mut forked = p(10, 1, "sh -c srv");
        forked.exec_pending = true;
        let mut picker = picker(&["srv"], &[forked]);
        assert_eq!(chosen(&picker), (vec![10], vec![]));
        picker.update(&[p(10, 1, "job")]);
        assert_eq!(chosen(&picker), (vec![], vec![10]));
    }

    #[test]
    fn a_key_decides_also_for_a_pending_exec() {
        let mut forked = p(10, 1, "sh");
        forked.exec_pending = true;
        let mut picker = picker(&[], &[forked]);
        press(&mut picker, &[Toggle]);
        picker.update(&[p(10, 1, "job")]);
        assert_eq!(chosen(&picker), (vec![10], vec![]));
    }

    #[test]
    fn the_cursor_moves_to_a_row_that_exists() {
        let mut picker = picker(&[], &[p(10, 1, "a"), p(11, 1, "b")]);
        press(&mut picker, &[Down]);
        picker.update(&[p(10, 1, "a")]);
        press(&mut picker, &[Toggle]);
        assert_eq!(chosen(&picker), (vec![10], vec![]));
    }

    #[test]
    fn keys_on_an_empty_list_do_nothing() {
        let mut picker = picker(&[], &[]);
        assert!(picker.is_empty());
        press(&mut picker, &[Up, Down, Toggle, All]);
        assert_eq!(chosen(&picker), (vec![], vec![]));
        assert!(picker.draw(80, 14).len() <= 14);
    }

    #[test]
    fn scrolls_with_the_cursor_and_says_so() {
        let all: Vec<_> = (100..130).map(|pid| p(pid, 1, "a")).collect();
        let mut picker = picker(&[], &all);
        let top = text(&picker.draw(80, 14)).join("\n");
        assert!(top.contains("↓ more") && !top.contains("↑ more"), "{top}");
        press(&mut picker, &[Down; 15]);
        let middle = text(&picker.draw(80, 14)).join("\n");
        assert!(middle.contains("↓ more") && middle.contains("↑ more"));
        assert!(middle.contains("❯ ✕ kill") && middle.contains(" 115 "));
        press(&mut picker, &[Down; 14]);
        let end = text(&picker.draw(80, 14)).join("\n");
        assert!(end.contains("↑ more") && !end.contains("↓ more"), "{end}");
        assert!(end.contains("❯ ✕ kill") && end.contains(" 129 "));
    }

    #[test]
    fn fits_any_window() {
        let long = "x".repeat(300);
        let all: Vec<_> = (100..120)
            .map(|pid| p(pid, if pid % 3 == 0 { pid - 1 } else { 1 }, &long))
            .collect();
        let mut picker = picker(&[], &all);
        press(&mut picker, &[Down, Down, Down]);
        for width in 0..=120 {
            for height in 0..=40 {
                let lines = text(&picker.draw(width, height));
                assert!(lines.len() <= height, "{width}x{height}");
                assert_eq!(lines.is_empty(), height == 0);
                for line in lines {
                    assert!(line.chars().count() <= width, "{width}x{height}: {line}");
                }
            }
        }
    }

    #[test]
    fn a_small_window_still_shows_the_row_and_the_counts() {
        let picker = picker(&[], &[p(10, 1, "node server.js")]);
        assert!(text(&picker.draw(30, 3))[0].contains("❯ ✕ kill    node server.js"));
        let narrow = text(&picker.draw(40, 14)).join("\n");
        assert!(narrow.contains("1 kill  0 keep"), "{narrow}");
    }

    #[test]
    fn control_characters_never_reach_the_terminal() {
        let picker = picker(&[], &[p(10, 1, "a\x1b[2Jb\nc"), p(11, 10, "d\x07e")]);
        let drawn = picker.draw(80, 14);
        assert!(drawn.iter().all(|line| !line.contains(['\n', '\x07'])));
        let shown = text(&drawn).join("\n");
        assert!(shown.contains("a [2Jb c") && shown.contains("d e"));
    }
}
