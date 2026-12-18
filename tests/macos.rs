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
        format!("leash: killed 1 leftover process: sleep ({pid})")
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
