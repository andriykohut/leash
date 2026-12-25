mod common;
use common::*;
use std::os::unix::fs::PermissionsExt;

/// Runs `leash [leash_args] orphaner leave <pidfile> [flags]` and returns the
/// run with the pidfile the leftover writes.
fn left(name: &str, leash_args: &[&str], flags: &[&str]) -> (Run, PathBuf) {
    let f = scratch(name).join("p.pid");
    let mut a: Vec<&str> = leash_args.to_vec();
    a.extend([ORPHANER, "leave", f.to_str().unwrap()]);
    a.extend(flags);
    (leash(&a), f)
}

#[test]
fn kills_orphaned_child() {
    let (r, f) = left("orphan", &[], &[]);
    assert!(r.status.success());
    assert!(gone_within(read_pid(&f), Duration::from_secs(2)));
}

#[test]
fn kills_detached() {
    let (_, f) = left("detached", &[], &["detach"]);
    assert!(gone_within(read_pid(&f), Duration::from_secs(2)));
}

#[test]
fn kills_detached_with_cleared_environment() {
    let (_, f) = left("cleanenv", &[], &["detach", "clean-env"]);
    assert!(gone_within(read_pid(&f), Duration::from_secs(2)));
}

#[test]
fn kills_a_process_whose_main_thread_exited() {
    let (_, f) = left("leader-exits", &[], &["leader-exits"]);
    assert!(gone_within(read_pid(&f), Duration::from_secs(2)));
}

#[test]
fn says_what_it_killed() {
    let (r, f) = left("says", &[], &[]);
    assert_eq!(
        r.stderr.trim(),
        format!(
            "leash: killed 1 leftover process:\n  {}  …/orphaner leave …/p.pid",
            read_pid(&f)
        )
    );
}

#[test]
fn names_a_process_with_a_blank_command_line() {
    let d = scratch("blank");
    let f = d.join("p.pid");
    // Opened for reading and writing, the fifo keeps the second bash waiting for input.
    let script = "mkfifo \"$0\" && exec -a ' ' /bin/bash <> \"$0\"";
    let fifo = d.join("fifo");
    let r = leash(&[
        "sh",
        "-c",
        "\"$@\"; sleep 0.5",
        "sh",
        ORPHANER,
        "leave-exec",
        f.to_str().unwrap(),
        "/bin/bash",
        "-c",
        script,
        fifo.to_str().unwrap(),
    ]);
    assert_eq!(
        r.stderr.trim(),
        format!(
            "leash: killed 1 leftover process:\n  {}  bash",
            read_pid(&f)
        )
    );
}

#[test]
fn quiet_says_nothing() {
    let (r, _) = left("quiet", &["--quiet"], &[]);
    assert_eq!(r.stderr, "");
}

#[test]
fn kills_stubborn_after_grace() {
    let (r, f) = left("stubborn", &["--grace", "1"], &["ignore-term"]);
    assert!(r.elapsed >= Duration::from_secs(1) && r.elapsed < Duration::from_secs(4));
    assert!(!alive(read_pid(&f)), "leash said: {}", r.stderr);
}

#[test]
fn kills_respawned_replacement() {
    let (r, f) = left("respawn", &[], &["respawn"]);
    assert!(gone_within(read_pid(&f), Duration::from_secs(2)));
    assert!(r.stderr.contains("killed 2 leftover processes"));
}

#[test]
fn keep_spares_and_reports() {
    let (r, f) = left("keep", &["--keep", "keep/p.pid"], &[]);
    let pid = read_pid(&f);
    assert!(alive(pid));
    assert_eq!(
        r.stderr.trim(),
        format!("leash: kept 1 process (--keep):\n  {pid}  …/orphaner leave …/p.pid")
    );
    kill_now(pid);
}

#[test]
fn keep_does_not_match_the_parents_command_line_before_an_exec() {
    let f = scratch("keep-late-victim").join("p.pid");
    let r = leash(&[
        "--keep",
        "leave-exec-late",
        ORPHANER,
        "leave-exec-late",
        f.to_str().unwrap(),
        "/bin/sleep",
        "60",
    ]);
    let pid = read_pid(&f);
    let gone = gone_within(pid, Duration::from_secs(2));
    if !gone {
        kill_now(pid);
    }
    assert!(gone, "leash said: {}", r.stderr);
    assert_eq!(
        r.stderr.trim(),
        format!("leash: killed 1 leftover process:\n  {pid}  …/sleep 60")
    );
}

#[test]
fn keep_matches_the_command_line_after_a_late_exec() {
    let d = scratch("keep-late-keeper");
    let f = d.join("p.pid");
    // The kernel puts the interpreter in front of the script's path, so the
    // pattern is in no command line until the exec.
    let script = d.join("srv");
    std::fs::write(&script, "#!/bin/sh\nsleep 10\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let r = leash(&[
        "--keep",
        &format!("/bin/sh {}", script.display()),
        ORPHANER,
        "leave-exec-late",
        f.to_str().unwrap(),
        script.to_str().unwrap(),
    ]);
    let pid = read_pid(&f);
    let kept = alive(pid);
    if kept {
        kill_now(pid);
    }
    assert!(kept, "leash said: {}", r.stderr);
}

#[test]
fn bystander_survives() {
    let b = scratch("bystander").join("b.pid");
    Command::new(ORPHANER)
        .args(["leave", b.to_str().unwrap(), "detach"])
        .status()
        .unwrap();
    let by = read_pid(&b);
    let (_, f) = left("bystander-run", &[], &[]);
    assert!(!alive(read_pid(&f)));
    assert!(alive(by));
    kill_now(by);
}

#[test]
fn pipeline_neighbour_survives() {
    let d = scratch("neighbour");
    let n = d.join("n.pid");
    let f = d.join("p.pid");
    let script = format!(
        "sleep 30 & echo $! > {}; {LEASH} {ORPHANER} leave {}; wait",
        n.display(),
        f.display()
    );
    let mut c = Command::new("/bin/sh")
        .args(["-c", &script])
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pid = read_pid(&f);
    assert!(gone_within(pid, Duration::from_secs(3)));
    let nb = read_pid(&n);
    assert!(alive(nb));
    kill_now(nb);
    c.wait().unwrap();
}

#[test]
fn process_started_before_an_exec_of_leash_survives() {
    let d = scratch("before-exec");
    let n = d.join("n.pid");
    let f = d.join("p.pid");
    let script = format!(
        "sleep 30 & echo $! > {}; exec {LEASH} {ORPHANER} leave {}",
        n.display(),
        f.display()
    );
    let status = Command::new("/bin/sh")
        .args(["-c", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    let nb = read_pid(&n);
    let neighbour_alive = alive(nb);
    kill_now(nb);
    assert!(status.success());
    assert!(gone_within(read_pid(&f), Duration::from_secs(2)));
    assert!(neighbour_alive);
}

#[test]
fn ctrl_c_cleans_up_and_dies_from_the_interrupt() {
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    let dir = scratch("ctrlc");
    let f = dir.join("p.pid");
    let ready = dir.join("sh.pid");
    // The interrupt must not reach the shell while it waits for the fixture to
    // exit: bash then sees a child that exited normally, assumes the child
    // handled the interrupt, and runs on. So the shell reports, with builtins
    // only, that it is done waiting, and becomes the sleep.
    let script = format!(
        "{ORPHANER} leave {} detach; echo $$ > {}; exec sleep 60",
        f.display(),
        ready.display()
    );
    let mut cmd = Command::new(LEASH);
    cmd.args(["/bin/sh", "-c", &script])
        .process_group(0)
        .stderr(Stdio::null());
    // A test runner started in the background hands its children SIGINT
    // ignored, and `leash` leaves an ignored SIGINT ignored.
    // SAFETY: the closure runs between fork and exec and only calls signal,
    // which is async-signal-safe.
    unsafe {
        cmd.pre_exec(|| {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            Ok(())
        })
    };
    let mut c = cmd.spawn().unwrap();
    let pid = read_pid(&f);
    read_pid(&ready);
    // What a terminal does on Ctrl-C.
    // SAFETY: kill has no memory-safety preconditions; the negative pid names
    // the process group that `leash` leads.
    unsafe { libc::kill(-(c.id() as i32), libc::SIGINT) };
    assert_eq!(c.wait().unwrap().signal(), Some(libc::SIGINT));
    assert!(gone_within(pid, Duration::from_secs(2)));
}

#[test]
fn nested_leash_leaves_nothing() {
    let f = scratch("nested").join("p.pid");
    leash(&[LEASH, ORPHANER, "leave", f.to_str().unwrap(), "detach"]);
    assert!(gone_within(read_pid(&f), Duration::from_secs(2)));
}
