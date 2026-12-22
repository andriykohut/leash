mod common;
use common::*;

use std::fs;

fn completions_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("completions")
}

fn run_bash(script: &str, cwd: &Path) -> std::process::Output {
    Command::new("/bin/bash")
        .args(["--noprofile", "--norc", "-c", script])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .output()
        .expect("failed to run /bin/bash")
}

#[test]
fn bash_script_completes_options_values_and_delegates() {
    let dir = scratch("bash_completions");
    fs::write(dir.join("sentinel_file.txt"), "hello").unwrap();

    let bash_file = completions_dir().join("leash.bash");
    assert!(bash_file.exists(), "missing {}", bash_file.display());

    // Syntax check on stock /bin/bash (Bash 3.2 on macOS, Bash 5 on Linux).
    let syntax = Command::new("/bin/bash")
        .args(["-n", bash_file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        syntax.status.success(),
        "bash -n failed: {}",
        String::from_utf8_lossy(&syntax.stderr)
    );

    let script = format!(
        r#"
set -e
source "{bash_file}"

# Verify registration without -o default (so --keep/--grace don't leak filenames).
reg=$(complete -p leash)
case "$reg" in
    *"-F _leash"*) ;;
    *) echo "unexpected registration: $reg" >&2; exit 1 ;;
esac
case "$reg" in
    *"-o default"*) echo "should not use -o default: $reg" >&2; exit 1 ;;
esac

run_case() {{
    local label=$1
    local cword=$2
    shift 2
    COMP_WORDS=("$@")
    COMP_CWORD=$cword
    COMPREPLY=()
    _leash leash "${{COMP_WORDS[$cword]}}" "${{COMP_WORDS[$((cword - 1))]}}"
    printf '%s:%s\n' "$label" "${{COMPREPLY[*]}}"
}}

# 1. Options before COMMAND
run_case opts 1 leash --

# 2. --completions value (separate word, single-word =, and =-split)
run_case comp_sep 2 leash --completions ""
run_case comp_eq_single 1 leash --completions=z
run_case comp_eq_split 3 leash --completions = z

# 3. --keep and --grace suppress filename noise
run_case keep_sep 2 leash --keep ""
run_case keep_eq_single 1 leash --keep=
run_case keep_eq_split 3 leash --keep = ""
run_case grace_sep 2 leash --grace ""
run_case grace_eq_single 1 leash --grace=
run_case grace_eq_split 3 leash --grace = ""

# 4. After --, leash options are never suggested
run_case after_dd 2 leash -- --q

# 5. Completing command name without bash-completion falls back cleanly
run_case cmd_fallback 2 leash --quiet sh

# 6. Delegation offset with _comp_command_offset (bash-completion >= 2.12)
_comp_command_offset() {{
    COMPREPLY=("COMP_OFFSET:$1")
}}
run_case del_v2_quiet 3 leash --quiet git ch
run_case del_v2_multi 6 leash --keep node --grace 2.5 git ch
run_case del_v2_eq_single 3 leash --keep=node git ch
run_case del_v2_eq_split 5 leash --keep = node git ch
run_case del_v2_dd 3 leash -- git ch
run_case del_v2_dd_dash 3 leash -- --weird arg
unset -f _comp_command_offset

# 7. Delegation offset with _command_offset (bash-completion 2.x)
_command_offset() {{
    COMPREPLY=("LEGACY_OFFSET:$1")
}}
run_case del_v1_quiet 3 leash --quiet git ch
run_case del_v1_eq_split 5 leash --keep = node git ch
run_case del_v1_dd 3 leash -- git ch
"#,
        bash_file = bash_file.display()
    );

    let out = run_bash(&script, &dir);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "bash test script failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stderr.is_empty(), "unexpected bash stderr: {stderr}");

    let get = |label: &str| -> String {
        stdout
            .lines()
            .find_map(|line| line.strip_prefix(&format!("{label}:")))
            .unwrap_or_else(|| panic!("missing line for {label} in:\n{stdout}"))
            .to_owned()
    };

    let opts = get("opts");
    for flag in [
        "--keep",
        "--grace",
        "--quiet",
        "--completions",
        "--help",
        "--version",
        "--",
    ] {
        assert!(
            opts.split_whitespace().any(|w| w == flag),
            "expected {flag} in opts: {opts}"
        );
    }

    let comp_sep = get("comp_sep");
    for sh in ["bash", "zsh", "fish"] {
        assert!(
            comp_sep.split_whitespace().any(|w| w == sh),
            "expected {sh} in comp_sep: {comp_sep}"
        );
    }
    assert_eq!(get("comp_eq_single"), "--completions=zsh");
    assert_eq!(get("comp_eq_split"), "zsh");

    for label in [
        "keep_sep",
        "keep_eq_single",
        "keep_eq_split",
        "grace_sep",
        "grace_eq_single",
        "grace_eq_split",
    ] {
        assert_eq!(
            get(label),
            "",
            "{label} should suppress filename completion noise"
        );
    }

    let after_dd = get("after_dd");
    assert!(
        !after_dd.split_whitespace().any(|w| w == "--quiet"),
        "after -- should not suggest --quiet: {after_dd}"
    );

    let cmd_fallback = get("cmd_fallback");
    assert!(
        cmd_fallback.split_whitespace().any(|w| w == "sh"),
        "expected sh in fallback command completion: {cmd_fallback}"
    );

    assert_eq!(get("del_v2_quiet"), "COMP_OFFSET:2");
    assert_eq!(get("del_v2_multi"), "COMP_OFFSET:5");
    assert_eq!(get("del_v2_eq_single"), "COMP_OFFSET:2");
    assert_eq!(get("del_v2_eq_split"), "COMP_OFFSET:4");
    assert_eq!(get("del_v2_dd"), "COMP_OFFSET:2");
    assert_eq!(get("del_v2_dd_dash"), "COMP_OFFSET:2");

    assert_eq!(get("del_v1_quiet"), "LEGACY_OFFSET:2");
    assert_eq!(get("del_v1_eq_split"), "LEGACY_OFFSET:4");
    assert_eq!(get("del_v1_dd"), "LEGACY_OFFSET:2");
}

#[test]
fn zsh_script_works_with_eval_and_fpath_autoload() {
    let zsh_file = completions_dir().join("_leash");
    let content = fs::read_to_string(&zsh_file)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", zsh_file.display()));
    assert!(
        content.starts_with("#compdef leash\n"),
        "zsh completion must start with #compdef leash"
    );

    let Some(zsh) = which("zsh") else {
        return;
    };

    let syntax = Command::new(&zsh)
        .args(["-n", zsh_file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        syntax.status.success(),
        "zsh -n failed: {}",
        String::from_utf8_lossy(&syntax.stderr)
    );

    let dir = scratch("zsh_completions");
    fs::write(dir.join("sentinel_file.txt"), "hello").unwrap();

    // Verify eval mode registers _leash cleanly with zero stderr.
    let eval_out = Command::new(&zsh)
        .args([
            "-f",
            "-c",
            &format!(
                r#"
autoload -Uz compinit
compinit -i -d "{dump}"
eval "$(cat "{file}")"
print -r -- "${{_comps[leash]}}"
"#,
                dump = dir.join("zcompdump_eval").display(),
                file = zsh_file.display()
            ),
        ])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        eval_out.status.success(),
        "zsh eval mode failed: {}",
        String::from_utf8_lossy(&eval_out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&eval_out.stderr),
        "",
        "zsh eval mode wrote stderr"
    );
    assert_eq!(String::from_utf8_lossy(&eval_out.stdout).trim(), "_leash");

    // Verify fpath autoload mode registers _leash cleanly with zero stderr.
    let fpath_out = Command::new(&zsh)
        .args([
            "-f",
            "-c",
            &format!(
                r#"
fpath=("{cdir}" $fpath)
autoload -Uz compinit
compinit -i -d "{dump}"
print -r -- "${{_comps[leash]}}"
"#,
                cdir = completions_dir().display(),
                dump = dir.join("zcompdump_fpath").display()
            ),
        ])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        fpath_out.status.success(),
        "zsh fpath mode failed: {}",
        String::from_utf8_lossy(&fpath_out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&fpath_out.stderr),
        "",
        "zsh fpath mode wrote stderr"
    );
    assert_eq!(String::from_utf8_lossy(&fpath_out.stdout).trim(), "_leash");

    // Drive real zsh completion via zpty in both fpath autoload mode and eval mode.
    for mode in ["fpath", "eval"] {
        let load_snippet = if mode == "fpath" {
            format!(
                "fpath=(\"{cdir}\" $fpath); autoload -Uz compinit; compinit -i -d \"{dump}\"",
                cdir = completions_dir().display(),
                dump = dir.join(format!("zcompdump_pty_{mode}")).display()
            )
        } else {
            format!(
                "autoload -Uz compinit; compinit -i -d \"{dump}\"; eval \"$(cat \"{file}\")\"",
                dump = dir.join(format!("zcompdump_pty_{mode}")).display(),
                file = zsh_file.display()
            )
        };

        let log_file = dir.join(format!("comp_{mode}.log"));
        let rc_file = dir.join(format!("rc_{mode}.zsh"));
        let rc_script = format!(
            r#"
bindkey -e
{load_snippet}
compadd() {{
    if [[ ${{(M)@:#-[AO]*}} == "" ]]; then
        local -a _m
        builtin compadd -O _m "$@"
        (( $#_m )) && print -rl -- "${{_m[@]}}" >> "{log}"
    fi
    builtin compadd "$@"
}}
_run_one() {{
    print -r -- "=== $1 ===" >> "{log}"
    BUFFER=$2
    CURSOR=$#BUFFER
    zle complete-word
}}
_run_all_tests() {{
    _run_one opt_quiet "leash --q"
    _run_one comp_shells "leash --completions "
    _run_one keep_val "leash --keep "
    _run_one after_dd "leash -- --q"
    _run_one delegate_git "leash --quiet git check"
    _run_one delegate_git_eq "leash --keep=node git check"
    _run_one delegate_git_dd "leash -- git check"
    print -r -- "__ALL_DONE__" >> "{log}"
}}
zle -N _run_all_tests
bindkey "^T" _run_all_tests
PROMPT="__PR""__ "
"#,
            load_snippet = load_snippet,
            log = log_file.display(),
        );
        fs::write(&rc_file, rc_script).unwrap();

        let driver = format!(
            r#"
zmodload zsh/zpty
setopt no_monitor
rm -f "{log}"
zpty -b ztest zsh -f -Z -i
zpty -w ztest 'source "{rc}"'
zpty -r ztest out "*__PR__ *"
zpty -n -w ztest $'\x14'
waited=0
while [[ ! -f "{log}" ]] || ! grep -q "__ALL_DONE__" "{log}" 2>/dev/null; do
    sleep 0.05
    waited=$((waited + 1))
    if (( waited > 100 )); then
        print -u2 "timeout waiting for completion ({mode})"
        zpty -d ztest
        exit 1
    fi
done
zpty -d ztest
"#,
            log = log_file.display(),
            rc = rc_file.display(),
            mode = mode,
        );

        let out = Command::new(&zsh)
            .args(["-f", "-c", &driver])
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "zsh zpty ({mode}) failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );

        let log_content = fs::read_to_string(&log_file).unwrap();
        let section = |label: &str| -> Vec<String> {
            let header = format!("=== {label} ===");
            log_content
                .lines()
                .skip_while(|l| *l != header)
                .skip(1)
                .take_while(|l| !l.starts_with("=== ") && *l != "__ALL_DONE__")
                .map(str::to_owned)
                .collect()
        };

        let opt_quiet = section("opt_quiet");
        assert!(
            opt_quiet.iter().any(|m| m == "--quiet"),
            "zsh ({mode}): expected --quiet in {opt_quiet:?}"
        );

        let comp_shells = section("comp_shells");
        for sh in ["bash", "zsh", "fish"] {
            assert!(
                comp_shells.iter().any(|m| m == sh),
                "zsh ({mode}): expected {sh} in {comp_shells:?}"
            );
        }

        let keep_val = section("keep_val");
        assert!(
            !keep_val.iter().any(|m| m.contains("sentinel_file.txt")),
            "zsh ({mode}): --keep leaked filename: {keep_val:?}"
        );

        let after_dd = section("after_dd");
        assert!(
            !after_dd.iter().any(|m| m == "--quiet"),
            "zsh ({mode}): after -- leaked --quiet: {after_dd:?}"
        );

        for case_label in ["delegate_git", "delegate_git_eq", "delegate_git_dd"] {
            let matches = section(case_label);
            for flag in ["--quiet", "--keep", "--grace", "--completions"] {
                assert!(
                    !matches.iter().any(|m| m == flag),
                    "zsh ({mode}, {case_label}): delegated git leaked {flag}: {matches:?}"
                );
            }
            assert!(
                matches.iter().any(|m| m == "checkout"),
                "zsh ({mode}, {case_label}): expected git subcommand 'checkout' in {matches:?}"
            );
        }
    }
}

#[test]
fn fish_script_has_valid_structure_and_behavior() {
    let fish_file = completions_dir().join("leash.fish");
    let content = fs::read_to_string(&fish_file)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", fish_file.display()));

    for required in [
        "__leash_no_subcommand",
        "complete -c leash",
        "-l keep",
        "-l grace",
        "-l quiet",
        "-l completions",
        "-l help",
        "-l version",
        "bash zsh fish",
    ] {
        assert!(
            content.contains(required),
            "fish completion missing {required:?}"
        );
    }

    let Some(fish) = which("fish") else {
        return;
    };

    let syntax = Command::new(&fish)
        .args(["-n", fish_file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        syntax.status.success(),
        "fish -n failed: {}",
        String::from_utf8_lossy(&syntax.stderr)
    );

    let dir = scratch("fish_completions");
    fs::write(dir.join("sentinel_file.txt"), "hello").unwrap();

    let complete = |line: &str| -> String {
        let out = Command::new(&fish)
            .args([
                "--no-config",
                "-c",
                &format!(
                    "source '{}'; complete -C '{}'",
                    fish_file.display(),
                    line
                ),
            ])
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "fish complete failed for {line:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };

    assert!(complete("leash --q").contains("--quiet"));
    let shells = complete("leash --completions ");
    for sh in ["bash", "zsh", "fish"] {
        assert!(shells.contains(sh), "missing {sh} in fish completions: {shells}");
    }
    assert!(
        !complete("leash --keep ").contains("sentinel_file.txt"),
        "fish --keep leaked filename"
    );
    let after_git = complete("leash --quiet git --");
    for flag in ["--quiet", "--keep", "--grace"] {
        assert!(
            !after_git.contains(flag),
            "fish leaked {flag} after git: {after_git}"
        );
    }
    assert!(
        !complete("leash -- --q").contains("--quiet"),
        "fish leaked --quiet after --"
    );
    assert!(
        complete("leash --keep foo --q").contains("--quiet"),
        "fish mistook --keep value for COMMAND"
    );
}

#[test]
fn cli_prints_exact_completion_scripts() {
    for (args, filename) in [
        (&["--completions", "bash"][..], "leash.bash"),
        (&["--completions", "zsh"][..], "_leash"),
        (&["--completions", "fish"][..], "leash.fish"),
        (&["--completions=zsh"][..], "_leash"),
    ] {
        let r = leash(args);
        assert!(r.status.success(), "{args:?} failed: {}", r.stderr);
        assert_eq!(r.stderr, "", "{args:?} wrote unexpected stderr");
        let expected = fs::read_to_string(completions_dir().join(filename)).unwrap();
        assert_eq!(r.stdout, expected, "{args:?} did not match {filename}");
    }
}

#[test]
fn cli_rejects_missing_or_unknown_shell() {
    for (args, expected_msg) in [
        (&["--completions"][..], "--completions needs a value"),
        (
            &["--completions", "pwsh"][..],
            "unknown shell 'pwsh'; expected bash, zsh, or fish",
        ),
    ] {
        let r = leash(args);
        assert_eq!(r.status.code(), Some(125), "{args:?} exit code");
        assert_eq!(r.stdout, "", "{args:?} wrote unexpected stdout");
        assert!(
            r.stderr.starts_with("leash: "),
            "{args:?} stderr missing prefix: {}",
            r.stderr
        );
        assert!(
            r.stderr.contains(expected_msg),
            "{args:?} stderr missing {expected_msg:?}: {}",
            r.stderr
        );
        assert!(
            r.stderr.contains("Try 'leash --help'."),
            "{args:?} stderr missing help hint: {}",
            r.stderr
        );
    }
}

#[test]
fn cli_passes_completions_flag_through_after_command() {
    let r = leash(&["/usr/bin/printf", "%s|%s", "--completions", "zsh"]);
    assert!(r.status.success(), "stderr: {}", r.stderr);
    assert_eq!(r.stdout, "--completions|zsh");
}

#[test]
fn cli_help_documents_completions() {
    let r = leash(&["--help"]);
    assert!(r.status.success());
    assert!(
        r.stdout.contains("--completions"),
        "--help missing --completions:\n{}",
        r.stdout
    );
}
