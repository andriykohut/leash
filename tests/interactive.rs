//! `leash --interactive` in a real terminal: what is shown, what each way of
//! closing the picker does, and what is left of it afterwards.

mod common;
use common::*;

use std::os::unix::process::CommandExt;
use std::thread;

const OPENED: &str = "\x1b[?1049h";
const CLOSED: &str = "\x1b[?1049l";
const NO_TERMINAL: &str = "leash: warning: no terminal to ask on; cleaning up without asking";

/// A run that leaves two detached processes behind and exits with status 3.
struct TwoLeft {
    dir: PathBuf,
}

impl TwoLeft {
    fn new(name: &str) -> TwoLeft {
        TwoLeft {
            dir: scratch(&format!("interactive-{name}")),
        }
    }

    /// The command to run, which does `extra` before it exits.
    fn command(&self, extra: &str) -> String {
        let dir = self.dir.display();
        format!(
            "echo $PPID > {dir}/leash.pid; {ORPHANER} leave {dir}/a.pid detach; \
             {ORPHANER} leave {dir}/b.pid detach; {extra} exit 3"
        )
    }

    /// Starts the run in a terminal, with `flags` for `leash`.
    fn start(&self, flags: &[&str]) -> Tty {
        let command = self.command("");
        Tty::leash(&[&["--interactive"], flags, &["/bin/sh", "-c", &command]].concat())
    }

    /// Starts the run in a terminal and waits for the picker to open.
    fn open(&self, flags: &[&str]) -> Tty {
        let mut tty = self.start(flags);
        tty.wait_for("confirm");
        tty
    }

    /// The pids of the two leftovers in the order the picker lists them.
    fn pids(&self) -> (i32, i32) {
        let a = read_pid(&self.dir.join("a.pid"));
        let b = read_pid(&self.dir.join("b.pid"));
        (a.min(b), a.max(b))
    }

    fn leash_pid(&self) -> i32 {
        read_pid(&self.dir.join("leash.pid"))
    }

    /// Asserts which of the two are still running, once `leash` has ended.
    fn expect(&self, first: bool, second: bool) {
        let pids = self.pids();
        assert_eq!((alive(pids.0), alive(pids.1)), (first, second));
    }

    fn expect_both_gone(&self) {
        for pid in [self.pids().0, self.pids().1] {
            assert!(gone_within(pid, Duration::from_secs(8)));
        }
    }
}

impl Drop for TwoLeft {
    fn drop(&mut self) {
        for file in ["a.pid", "b.pid"] {
            let pid = std::fs::read_to_string(self.dir.join(file)).unwrap_or_default();
            if let Ok(pid) = pid.trim().parse()
                && alive(pid)
            {
                kill_now(pid);
            }
        }
    }
}

#[test]
fn space_keeps_the_first() {
    let run = TwoLeft::new("space");
    let mut tty = run.open(&[]);
    tty.send(b" \r");
    let output = tty.wait_for("status=3");
    run.expect(true, false);
    assert!(output.contains("ended with status 3"));
    assert!(output.contains("leash: kept 1 process:"), "{output}");
    assert!(output.contains("leash: killed 1 leftover process:"));
}

#[test]
fn j_and_down_move() {
    for (name, down) in [("j", &b"j"[..]), ("down", b"\x1b[B")] {
        let run = TwoLeft::new(name);
        let mut tty = run.open(&[]);
        tty.send(&[down, b" \r"].concat());
        tty.wait_for("status=3");
        run.expect(false, true);
    }
}

#[test]
fn enter_alone_kills_everything() {
    let run = TwoLeft::new("enter");
    let mut tty = run.open(&[]);
    tty.send(b"\r");
    let output = tty.wait_for("status=3");
    run.expect(false, false);
    assert!(!output.contains("leash: kept"), "{output}");
}

#[test]
fn keep_matches_start_as_keep() {
    let run = TwoLeft::new("keep");
    let mut tty = run.open(&["--keep", "a.pid"]);
    tty.send(b"\r");
    tty.wait_for("status=3");
    let a = read_pid(&run.dir.join("a.pid"));
    let b = read_pid(&run.dir.join("b.pid"));
    assert_eq!((alive(a), alive(b)), (true, false));
}

#[test]
fn a_key_beats_a_keep_match() {
    let run = TwoLeft::new("unkeep");
    // The pattern matches both, and the first is switched to kill.
    let mut tty = run.open(&["--keep", "interactive-unkeep"]);
    tty.send(b" \r");
    tty.wait_for("status=3");
    run.expect(false, true);
}

#[test]
fn ctrl_c_goes_by_the_screen() {
    let dir = scratch("interactive-ctrl-c");
    let pidfile = dir.join("p.pid");
    // Not detached, so a real interrupt from the terminal would reach it.
    let command = format!("{ORPHANER} leave {}; exit 3", pidfile.display());
    let mut tty = Tty::leash(&["--interactive", "/bin/sh", "-c", &command]);
    tty.wait_for("confirm");
    tty.send(b" \x03");
    tty.wait_for("status=3");
    let pid = read_pid(&pidfile);
    let kept = alive(pid);
    kill_now(pid);
    assert!(kept);
}

#[test]
fn sigterm_goes_by_the_screen() {
    let run = TwoLeft::new("sigterm");
    let mut tty = run.open(&[]);
    let open = tty.settings();
    tty.send(b" ");
    tty.wait_for("1 keep");
    // SAFETY: kill has no memory-safety preconditions.
    unsafe { libc::kill(run.leash_pid(), libc::SIGTERM) };
    let output = tty.wait_for("status=3");
    run.expect(true, false);
    assert!(output.contains(CLOSED));
    assert!(tty.settings() != open, "the settings are given back");
}

#[test]
fn closing_the_terminal_cleans_up() {
    let run = TwoLeft::new("close");
    let mut tty = run.open(&[]);
    tty.close();
    run.expect_both_gone();
    assert!(gone_within(run.leash_pid(), Duration::from_secs(8)));
}

#[test]
fn closing_the_terminal_cleans_up_when_the_hangup_is_ignored() {
    let run = TwoLeft::new("nohup");
    let command = run.command("");
    let mut tty = Tty::script(
        r#"trap "" HUP; "$@"; read -r _"#,
        &["--interactive", "/bin/sh", "-c", &command],
    );
    tty.wait_for("confirm");
    tty.close();
    run.expect_both_gone();
    assert!(gone_within(run.leash_pid(), Duration::from_secs(8)));
}

#[test]
fn the_terminal_is_given_back() {
    let run = TwoLeft::new("restore");
    let mut tty = run.start(&[]);
    let before = tty.settings();
    tty.wait_for("confirm");
    assert!(tty.settings() != before, "the picker changes the settings");
    tty.send(b"\r");
    let output = tty.wait_for("status=3");
    assert!(tty.settings() == before, "{before:?} {:?}", tty.settings());
    assert_eq!(output.matches(OPENED).count(), 1);
    assert!(output.rfind(CLOSED) > output.rfind("confirm"));
    assert!(output.rfind(CLOSED) < output.rfind("leash: killed"));
}

#[test]
fn raw_mode_left_behind_still_works() {
    let run = TwoLeft::new("raw");
    let command = run.command("stty raw -echo < /dev/tty;");
    let mut tty = Tty::leash(&["--interactive", "/bin/sh", "-c", &command]);
    tty.wait_for("confirm");
    tty.send(b" \r");
    tty.wait_for("status=3");
    run.expect(true, false);
}

#[test]
fn keys_typed_early_do_not_confirm() {
    let run = TwoLeft::new("early");
    let command = run.command("sleep 1;");
    let mut tty = Tty::leash(&["--interactive", "/bin/sh", "-c", &command]);
    run.pids();
    tty.send(b"\r");
    tty.wait_for("confirm");
    thread::sleep(Duration::from_millis(300));
    run.expect(true, true);
    tty.send(b"\r");
    tty.wait_for("status=3");
    run.expect(false, false);
}

#[test]
fn the_list_follows_the_processes() {
    let run = TwoLeft::new("follow");
    let mut tty = run.open(&[]);
    tty.wait_for("2 processes are still running");
    kill_now(run.pids().0);
    tty.wait_for("1 process is still running");
    kill_now(run.pids().1);
    let output = tty.wait_for("status=3");
    assert!(output.contains(CLOSED));
}

#[test]
fn a_leftover_that_resets_the_terminal_changes_nothing() {
    let dir = scratch("interactive-reset");
    let (kept, reset) = (dir.join("p.pid"), dir.join("reset.pid"));
    // As a program does that restores on exit the settings it started with.
    let command = format!(
        "{ORPHANER} leave {}; saved=$(stty -g < /dev/tty); \
         (sleep 1; stty \"$saved\" < /dev/tty; echo 1 > {}; exec sleep 60) & exit 3",
        kept.display(),
        reset.display()
    );
    let mut tty = Tty::leash(&["--interactive", "/bin/sh", "-c", &command]);
    tty.wait_for("confirm");
    let pid = read_pid(&kept);
    read_pid(&reset);
    thread::sleep(Duration::from_millis(300));
    tty.send(b" ");
    tty.wait_for("1 keep");
    tty.send(b"\x03");
    tty.wait_for("status=3");
    let alive = alive(pid);
    kill_now(pid);
    assert!(alive, "Ctrl-C reached a process shown as keep");
}

#[test]
fn ctrl_c_during_the_grace_period_spares_what_was_kept() {
    let dir = scratch("interactive-hurry");
    let (kept, stubborn) = (dir.join("a.pid"), dir.join("b.pid"));
    let command = format!(
        "{ORPHANER} leave {}; {ORPHANER} leave {} ignore-term; exit 3",
        kept.display(),
        stubborn.display()
    );
    let mut tty = Tty::leash(&["--interactive", "--grace", "8", "/bin/sh", "-c", &command]);
    tty.wait_for("confirm");
    let (kept, stubborn) = (read_pid(&kept), read_pid(&stubborn));
    tty.send(if kept < stubborn { b" \r" } else { b"j \r" });
    tty.wait_for(CLOSED);
    thread::sleep(Duration::from_millis(300));
    let start = Instant::now();
    tty.send(b"\x03");
    tty.wait_for("status=3");
    let left = (alive(kept), alive(stubborn));
    kill_now(kept);
    assert_eq!(left, (true, false));
    assert!(start.elapsed() < Duration::from_secs(4), "it did not hurry");
}

#[test]
fn ctrl_c_before_the_list_opens_does_not_confirm() {
    let run = TwoLeft::new("early-ctrl-c");
    let done = run.dir.join("done.pid");
    let command = run.command(&format!("echo 1 > {};", done.display()));
    let command = format!("trap '' INT; {command}");
    let mut tty = Tty::script(
        r#"trap : INT; "$@"; echo "status=$?"; read -r _"#,
        &["--interactive", "/bin/sh", "-c", &command],
    );
    read_pid(&done);
    thread::sleep(Duration::from_millis(30));
    tty.send(b"\x03");
    tty.wait_for("confirm");
    run.expect(true, true);
    tty.send(b"\r");
    tty.wait_for("status=3");
}

#[test]
fn a_leash_told_to_stop_does_not_ask() {
    let run = TwoLeft::new("stop");
    let command = run.command("exec sleep 30;");
    let mut tty = Tty::leash(&["--interactive", "/bin/sh", "-c", &command]);
    run.pids();
    thread::sleep(Duration::from_millis(100));
    // SAFETY: kill has no memory-safety preconditions.
    unsafe { libc::kill(run.leash_pid(), libc::SIGTERM) };
    let output = tty.wait_for("status=143");
    run.expect(false, false);
    assert!(!output.contains(OPENED), "{output:?}");
}

#[test]
fn a_stalled_terminal_does_not_hold_up_the_cleanup() {
    let run = TwoLeft::new("stalled");
    let mut tty = run.open(&[]);
    // Nobody reads the terminal, so what the picker draws fills it up.
    thread::sleep(Duration::from_secs(2));
    // SAFETY: kill has no memory-safety preconditions.
    unsafe { libc::kill(run.leash_pid(), libc::SIGTERM) };
    run.expect_both_gone();
    tty.wait_for("status=3");
}

#[test]
fn helpers_that_exit_right_away_do_not_open_the_list() {
    let mut tty = Tty::leash(&["--interactive", "/bin/sh", "-c", "sleep 0.1 & exit 3"]);
    let output = tty.wait_for("status=3");
    assert!(!output.contains(OPENED), "{output:?}");
}

#[test]
fn closing_the_list_by_a_signal_leaves_the_grace_period() {
    let dir = scratch("interactive-grace");
    let (leash_pid, clean) = (dir.join("leash.pid"), dir.join("clean.pid"));
    let command = format!(
        "echo $PPID > {}; (trap 'sleep 0.5; echo 1 > {}; exit' TERM; \
         while :; do sleep 0.1; done) & exit 3",
        leash_pid.display(),
        clean.display()
    );
    let mut tty = Tty::leash(&["--interactive", "/bin/sh", "-c", &command]);
    tty.wait_for("confirm");
    // SAFETY: kill has no memory-safety preconditions.
    unsafe { libc::kill(read_pid(&leash_pid), libc::SIGTERM) };
    tty.wait_for("status=3");
    assert!(clean.exists(), "the leftover had no time to shut down");
}

#[test]
fn nothing_left_means_no_picker() {
    let mut tty = Tty::leash(&["--interactive", "true"]);
    let output = tty.wait_for("status=0");
    assert!(!output.contains(OPENED), "{output:?}");
}

#[test]
fn asks_also_when_output_is_redirected() {
    let run = TwoLeft::new("redirect");
    let command = run.command("");
    let log = run.dir.join("log");
    let script = format!(
        r#""$@" < /dev/null > {} 2>&1; echo "status=$?"; read -r _"#,
        log.display()
    );
    let mut tty = Tty::script(&script, &["--interactive", "/bin/sh", "-c", &command]);
    tty.wait_for("confirm");
    tty.send(b" \r");
    tty.wait_for("status=3");
    run.expect(true, false);
    let log = std::fs::read_to_string(log).unwrap();
    assert!(log.starts_with("leash: killed 1"), "{log:?}");
}

#[test]
fn a_dumb_terminal_is_not_used() {
    let run = TwoLeft::new("dumb");
    let command = run.command("");
    let mut tty = Tty::script(
        r#"TERM=dumb "$@"; echo "status=$?"; read -r _"#,
        &["--interactive", "/bin/sh", "-c", &command],
    );
    let output = tty.wait_for("status=3");
    run.expect(false, false);
    assert!(output.contains(NO_TERMINAL) && !output.contains(OPENED));
}

#[test]
fn in_the_background_it_does_not_ask() {
    let run = TwoLeft::new("background");
    let command = run.command("");
    let mut tty = Tty::script(
        r#"set -m; "$@" & wait $!; echo "status=$?"; read -r _"#,
        &["--interactive", "/bin/sh", "-c", &command],
    );
    let output = tty.wait_for("status=3");
    run.expect(false, false);
    assert!(output.contains(NO_TERMINAL) && !output.contains(OPENED));
}

/// Runs `leash --interactive` with `args` in a session without a terminal and
/// returns what it wrote to stderr.
fn without_a_terminal(args: &[&str]) -> String {
    let mut leash = Command::new(LEASH);
    leash.arg("--interactive").args(args).stdin(Stdio::null());
    // SAFETY: setsid is async-signal-safe and has no memory-safety preconditions.
    unsafe {
        leash.pre_exec(|| {
            libc::setsid();
            Ok(())
        })
    };
    String::from_utf8(leash.output().unwrap().stderr).unwrap()
}

#[test]
fn without_a_terminal_it_warns_and_cleans_up() {
    let run = TwoLeft::new("no-terminal");
    let stderr = without_a_terminal(&["/bin/sh", "-c", &run.command("")]);
    run.expect(false, false);
    assert!(stderr.starts_with(NO_TERMINAL), "{stderr}");
    assert!(stderr.contains("leash: killed 2 leftover processes:"));
}

#[test]
fn without_a_terminal_and_leftovers_it_says_nothing() {
    assert_eq!(without_a_terminal(&["true"]), "");
}
