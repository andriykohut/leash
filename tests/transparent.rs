mod common;
use common::*;

/// Proves the fixture really leaves an orphan, before any test relies on
/// `leash` removing one.
#[test]
fn fixture_leaves_a_detached_process_when_run_bare() {
    let f = scratch("bare").join("p.pid");
    assert!(
        Command::new(ORPHANER)
            .args(["leave", f.to_str().unwrap(), "detach"])
            .status()
            .unwrap()
            .success()
    );
    let pid = read_pid(&f);
    assert!(alive(pid));
    kill_now(pid);
    assert!(gone_within(pid, Duration::from_secs(2)));
}

#[test]
fn exit_status_passes_through() {
    assert_eq!(leash(&[ORPHANER, "hold", "0", "7"]).status.code(), Some(7));
}

#[test]
fn output_passes_through() {
    let r = leash(&["/bin/sh", "-c", "echo out; echo err >&2"]);
    assert_eq!(r.stdout, "out\n");
    assert_eq!(r.stderr, "err\n");
}

#[test]
fn signal_death_passes_through() {
    use std::os::unix::process::ExitStatusExt;
    assert_eq!(leash(&[ORPHANER, "die", "15"]).status.signal(), Some(15));
}

#[test]
fn command_not_found_is_127() {
    let r = leash(&["/no/such/program"]);
    assert_eq!(r.status.code(), Some(127));
    assert!(r.stderr.starts_with("leash: "));
}

#[test]
fn not_executable_is_126() {
    let f = scratch("noexec").join("plain.txt");
    std::fs::write(&f, "x").unwrap();
    assert_eq!(leash(&[f.to_str().unwrap()]).status.code(), Some(126));
}

#[test]
fn usage_error_is_125() {
    assert_eq!(leash(&["--nope", "x"]).status.code(), Some(125));
    assert_eq!(leash(&[]).status.code(), Some(125));
}

#[test]
fn arguments_pass_through_unchanged() {
    assert_eq!(
        leash(&["/usr/bin/printf", "%s|%s", "a b", "--quiet"]).stdout,
        "a b|--quiet"
    );
}

#[test]
fn pipeline_ends_like_the_bare_command() {
    let script = format!("{LEASH} yes | head -n1 >/dev/null; echo ${{PIPESTATUS[0]}}");
    let t = Instant::now();
    let out = Command::new("bash").args(["-c", &script]).output().unwrap();
    assert!(t.elapsed() < Duration::from_secs(5));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "141");
}

#[test]
fn sigterm_to_leash_stops_the_command() {
    use std::os::unix::process::ExitStatusExt;
    let mut c = Command::new(LEASH)
        .args([ORPHANER, "hold", "60", "0"])
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    // SAFETY: kill has no memory-safety preconditions; the pid is the unreaped `leash` child.
    unsafe { libc::kill(c.id() as i32, libc::SIGTERM) };
    let t = Instant::now();
    let s = c.wait().unwrap();
    assert!(t.elapsed() < Duration::from_secs(3));
    assert_eq!(s.signal(), Some(15));
}

#[test]
fn sigterm_to_leash_kills_a_command_that_ignores_it() {
    use std::os::unix::process::ExitStatusExt;
    let mut c = Command::new(LEASH)
        .args(["--grace", "1", ORPHANER, "hold-ignoring-term", "60"])
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    // SAFETY: kill has no memory-safety preconditions; the pid is the unreaped `leash` child.
    unsafe { libc::kill(c.id() as i32, libc::SIGTERM) };
    let t = Instant::now();
    let s = c.wait().unwrap();
    assert!(t.elapsed() < Duration::from_secs(5));
    assert_eq!(s.signal(), Some(9));
}

#[test]
fn signal_ignored_at_start_stays_ignored_for_the_command() {
    use std::os::unix::process::CommandExt;
    let mut c = Command::new(LEASH);
    c.args(["/bin/sh", "-c", "kill -HUP $$; echo survived"]);
    // SAFETY: signal is async-signal-safe, so it may run between fork and exec.
    unsafe {
        c.pre_exec(|| {
            libc::signal(libc::SIGHUP, libc::SIG_IGN);
            Ok(())
        })
    };
    let out = c.output().unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout), "survived\n");
}

#[test]
fn sigchld_ignored_at_start_does_not_break_waiting() {
    use std::os::unix::process::CommandExt;
    let mut c = Command::new(LEASH);
    c.args([ORPHANER, "hold", "0", "7"]);
    // SAFETY: signal is async-signal-safe, so it may run between fork and exec.
    unsafe {
        c.pre_exec(|| {
            libc::signal(libc::SIGCHLD, libc::SIG_IGN);
            Ok(())
        })
    };
    let out = c.output().unwrap();
    assert_eq!(out.status.code(), Some(7));
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");
}

#[test]
fn sigalrm_ignored_at_start_stays_ignored_for_the_command() {
    use std::os::unix::process::CommandExt;
    let mut c = Command::new(LEASH);
    c.args(["/bin/sh", "-c", "kill -ALRM $$; echo survived"]);
    // SAFETY: signal is async-signal-safe, so it may run between fork and exec.
    unsafe {
        c.pre_exec(|| {
            libc::signal(libc::SIGALRM, libc::SIG_IGN);
            Ok(())
        })
    };
    let out = c.output().unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout), "survived\n");
}

#[test]
fn pending_alarm_reaches_a_command_that_ignores_sigalrm() {
    use std::os::unix::process::CommandExt;
    let mut c = Command::new(LEASH);
    c.args(["/bin/sleep", "2"]);
    // SAFETY: signal and alarm are async-signal-safe, so they may run between fork and exec.
    unsafe {
        c.pre_exec(|| {
            libc::signal(libc::SIGALRM, libc::SIG_IGN);
            libc::alarm(1);
            Ok(())
        })
    };
    assert_eq!(c.status().unwrap().code(), Some(0));
}

#[test]
fn pending_alarm_kills_the_command_as_it_would_bare() {
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    let mut c = Command::new(LEASH);
    c.args(["/bin/sleep", "2"]);
    // SAFETY: alarm is async-signal-safe, so it may run between fork and exec.
    unsafe {
        c.pre_exec(|| {
            libc::alarm(1);
            Ok(())
        })
    };
    assert_eq!(c.status().unwrap().signal(), Some(libc::SIGALRM));
}
