#![cfg(target_os = "macos")]

mod common;
use common::*;

const WARNING: &str =
    "leash: warning: cannot track processes on this system; nothing will be cleaned up";

fn pidfile(name: &str) -> PathBuf {
    scratch(name).join("p.pid")
}

#[test]
fn kills_detached_apple_binary() {
    let f = pidfile("apple");
    let r = leash(&[
        ORPHANER,
        "leave-exec",
        f.to_str().unwrap(),
        "/bin/sleep",
        "60",
    ]);
    let pid = read_pid(&f);
    assert!(gone_within(pid, Duration::from_secs(2)));
    assert_eq!(
        r.stderr.trim(),
        format!("leash: killed 1 leftover process:\n  {pid}  …/sleep 60")
    );
}

#[test]
fn kills_detached_third_party_binary() {
    let Some(node) = which("node") else {
        eprintln!("skipped: node is not installed");
        return;
    };
    let f = pidfile("node");
    leash(&[
        ORPHANER,
        "leave-exec",
        f.to_str().unwrap(),
        &node,
        "-e",
        "setTimeout(()=>{},60000)",
    ]);
    assert!(gone_within(read_pid(&f), Duration::from_secs(2)));
}

#[test]
fn kills_through_apple_middlemen() {
    let py = "import subprocess,sys; subprocess.run(sys.argv[1], shell=True)";
    for (i, wrap) in [
        vec!["/usr/bin/env", "/bin/sh", "-c"],
        vec!["/bin/bash", "-c"],
        vec!["/usr/bin/python3", "-c", py],
    ]
    .into_iter()
    .enumerate()
    {
        if !Path::new(wrap[0]).exists() {
            continue;
        }
        let f = pidfile(&format!("middle{i}"));
        let inner = format!("{ORPHANER} leave-exec {} /bin/sleep 60", f.display());
        let mut a = wrap.clone();
        a.push(&inner);
        leash(&a);
        assert!(
            gone_within(read_pid(&f), Duration::from_secs(2)),
            "{wrap:?}"
        );
    }
}

#[test]
fn kills_through_make() {
    let d = scratch("make");
    let f = d.join("p.pid");
    let mk = d.join("Makefile");
    std::fs::write(
        &mk,
        format!(
            "go:\n\t{ORPHANER} leave-exec {} /bin/sleep 60\n",
            f.display()
        ),
    )
    .unwrap();
    leash(&["/usr/bin/make", "-s", "-f", mk.to_str().unwrap(), "go"]);
    assert!(gone_within(read_pid(&f), Duration::from_secs(2)));
}

#[test]
fn no_warning_in_normal_operation() {
    assert_eq!(leash(&["/usr/bin/true"]).stderr, "");
}

#[test]
fn guard_variable_does_not_reach_the_command() {
    assert!(!leash(&["/usr/bin/env"]).stdout.contains("LEASH_REEXEC"));
}

#[test]
fn inherited_guard_variable_does_not_stop_tracking() {
    let f = pidfile("foreign-guard");
    let r = leash_env(
        &[ORPHANER, "leave", f.to_str().unwrap(), "detach"],
        &[("LEASH_REEXEC", "1")],
    );
    let pid = read_pid(&f);
    let gone = gone_within(pid, Duration::from_secs(2));
    if !gone {
        kill_now(pid);
    }
    assert!(gone);
    assert_eq!(
        r.stderr.trim(),
        format!("leash: killed 1 leftover process:\n  {pid}  …/orphaner leave …/p.pid detach")
    );
}

#[test]
fn guard_variable_with_own_pid_and_no_responsibility_warns() {
    // `exec` keeps the shell's pid, so `leash` finds its own pid in the guard
    // and takes itself for a re-execution that did not make it responsible.
    let script = format!("LEASH_REEXEC=$$ exec {LEASH} /usr/bin/true");
    let out = Command::new("/bin/sh")
        .args(["-c", &script])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stderr).trim(), WARNING);
}

/// Runs `script` with `/bin/sh` in a detached shell whose responsible process
/// has died, as for a shell in a tmux server that outlived the terminal app it
/// was started from, and returns once the script has ended. A `leash` killed
/// with SIGKILL plays the dead responsible process. `script` must not end the
/// shell itself.
fn in_orphaned_shell(dir: &Path, script: &str) {
    let (shell, command) = (dir.join("shell.pid"), dir.join("command.pid"));
    let (go, done) = (dir.join("go"), dir.join("done"));
    let inner = dir.join("inner.sh");
    std::fs::write(
        &inner,
        format!(
            "n=0; while [ ! -e {go} ] && [ $n -lt 200 ]; do /bin/sleep 0.05; n=$((n+1)); done\n\
             [ -e {go} ] || exit 1\n\
             {script}\n\
             echo 1 > {done}.tmp && mv {done}.tmp {done}\n",
            go = go.display(),
            done = done.display(),
        ),
    )
    .unwrap();
    let outer_script = format!(
        "echo $$ > {c}.tmp && mv {c}.tmp {c}; {ORPHANER} leave-exec {s} /bin/sh {i}; exec /bin/sleep 60",
        c = command.display(),
        s = shell.display(),
        i = inner.display(),
    );
    let mut outer = Command::new(LEASH)
        .args(["/bin/sh", "-c", &outer_script])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    read_pid(&shell);
    let command = read_pid(&command);
    kill_now(outer.id() as i32);
    outer.wait().unwrap();
    kill_now(command);
    std::fs::write(&go, "").unwrap();
    read_pid(&done);
}

#[test]
fn tracks_when_started_where_the_responsible_process_is_dead() {
    let d = scratch("dead-responsible");
    let (left, err) = (d.join("p.pid"), d.join("err"));
    in_orphaned_shell(
        &d,
        &format!(
            "{LEASH} {ORPHANER} leave {} detach 2> {}",
            left.display(),
            err.display()
        ),
    );
    let pid = read_pid(&left);
    let gone = gone_within(pid, Duration::from_secs(2));
    if !gone {
        kill_now(pid);
    }
    assert!(gone);
    assert_eq!(
        std::fs::read_to_string(&err).unwrap().trim(),
        format!("leash: killed 1 leftover process:\n  {pid}  …/orphaner leave …/p.pid detach")
    );
}

#[test]
fn warns_when_the_command_is_not_attributed_to_leash() {
    let d = scratch("not-attributed");
    let (left, err) = (d.join("p.pid"), d.join("err"));
    // The guard makes `leash` skip the re-execution, and the dead responsible
    // process makes it look responsible for itself, so only the check on the
    // command can tell that nothing will be attributed to it.
    in_orphaned_shell(
        &d,
        &format!(
            "/bin/sh -c 'LEASH_REEXEC=$$ exec {LEASH} {ORPHANER} leave {} detach' 2> {}",
            left.display(),
            err.display()
        ),
    );
    let pid = read_pid(&left);
    let survived = alive(pid);
    if survived {
        kill_now(pid);
    }
    assert!(survived);
    assert_eq!(std::fs::read_to_string(&err).unwrap().trim(), WARNING);
}

#[test]
fn process_id_is_unchanged_by_setup() {
    let c = Command::new(LEASH)
        .args(["/bin/sh", "-c", "echo $PPID"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let id = c.id();
    let out = c.wait_with_output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), id.to_string());
}

#[test]
fn tracking_off_warns_and_cleans_up_nothing() {
    let f = pidfile("off");
    let r = leash_env(
        &[ORPHANER, "leave", f.to_str().unwrap(), "detach"],
        &[("LEASH_TRACKING", "off")],
    );
    let pid = read_pid(&f);
    assert_eq!(r.stderr.trim(), WARNING);
    assert!(r.status.success());
    assert!(alive(pid));
    kill_now(pid);
}
