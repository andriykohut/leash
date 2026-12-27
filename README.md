# leash

`leash <command>` runs a command and, when it ends, kills every process the
command started, including ones that detached on purpose. It works on macOS
and Linux and needs no root and no background service. It signals only
processes of that run, with two exceptions: an unrelated process that takes
over a leftover's pid between `leash`'s last check and the signal (see How it
works), and a process started during the run by one that was there before the
command, once cut off from it (see Known gaps). See Known gaps also for what
it cannot see.

```
$ leash ./e2e.py
...
leash: killed 3 leftover processes:
  96833  sleep 300
  96836  node …/vite.js --port 5199
  96839  sleep 300
```

If `e2e.py` starts a dev server, an emulator or a browser and then exits, or
is interrupted, without stopping them, `leash` stops them. The command behaves
as it would without `leash`: same terminal, input, output, environment,
working directory and exit status, and Ctrl-C works, though on macOS
permission dialogs name `leash` instead of your terminal (see
Troubleshooting).

Windows is not supported.

## Install

With Homebrew (macOS on Apple Silicon and Linux):

```
brew install andriykohut/tap/leash
```

On Debian and Ubuntu, add the apt repository:

```
sudo install -d -m 0755 /etc/apt/keyrings
sudo curl -fsSLo /etc/apt/keyrings/leash.gpg https://andriykohut.github.io/leash/leash.gpg
echo 'deb [signed-by=/etc/apt/keyrings/leash.gpg] https://andriykohut.github.io/leash/deb stable main' | sudo tee /etc/apt/sources.list.d/leash.list
sudo apt update
sudo apt install leash
```

On Fedora, RHEL, Alma and Rocky, add the dnf repository:

```
sudo curl -fsSLo /etc/yum.repos.d/leash.repo https://andriykohut.github.io/leash/leash.repo
sudo dnf install leash
```

`dnf` asks you to accept the signing key. Its fingerprint is:

```
1D1C CB22 C6C7 F1A8 B354  A717 E95F 1C1E 9DE9 3304
```

New versions then arrive with `brew upgrade`, `apt upgrade` and `dnf upgrade`.

Each [release](https://github.com/andriykohut/leash/releases) also has prebuilt
tarballs, `.deb` and `.rpm` packages for macOS on Apple Silicon and for Linux on
x86_64 and arm64 (static, so they run on any distribution). Unpack a tarball and
put `leash` on your `PATH`. On macOS, a file downloaded with a browser is
quarantined and will not run; `xattr -d com.apple.quarantine leash` clears that.

From a checkout of this repository, with a recent stable Rust toolchain (the
crate uses edition 2024):

```
cargo install --path .
```

This puts `leash` in `~/.cargo/bin`.

### Shell completion

Homebrew, APT, and DNF packages install completion scripts for bash, zsh, and
fish automatically (on macOS, Homebrew zsh completions require Homebrew's
`site-functions` directory in `$fpath` before `compinit`, which Oh My Zsh and
[Homebrew's shell completion setup](https://docs.brew.sh/Shell-Completion)
configure).

If you installed from a release tarball or with `cargo install`, enable
completions manually:

**zsh** (add to `~/.zshrc`, after `compinit`):

```sh
eval "$(leash --completions zsh)"
```

Or save `leash --completions zsh` as `_leash` in a directory on your `$fpath`.

**bash** (add to `~/.bashrc`):

```sh
eval "$(leash --completions bash)"
```

**fish**:

```sh
leash --completions fish > ~/.config/fish/completions/leash.fish
```

## For coding agents

[`skills/leash/SKILL.md`](skills/leash/SKILL.md) is an agent skill that tells
coding agents such as Claude Code and Antigravity (`agy`) when and how to run
commands under `leash`. To make it available in all your projects:

For Claude Code:

```
mkdir -p ~/.claude/skills/leash
curl -fsSL https://raw.githubusercontent.com/andriykohut/leash/main/skills/leash/SKILL.md -o ~/.claude/skills/leash/SKILL.md
```

For Antigravity (`agy`):

```
mkdir -p ~/.gemini/config/skills/leash
curl -fsSL https://raw.githubusercontent.com/andriykohut/leash/main/skills/leash/SKILL.md -o ~/.gemini/config/skills/leash/SKILL.md
```

## Usage

```
leash [--keep PATTERN]... [--grace SECONDS] [--interactive] [--quiet] [--]
      COMMAND [ARGS...]
leash --completions SHELL
```

- `--keep PATTERN` spares leftover processes whose command line contains
  `PATTERN`, together with the processes still attached to them. May be
  repeated.
- `--grace SECONDS` is how long leftovers get to exit after SIGTERM before
  they get SIGKILL, and how long the command gets after `leash` passes on
  SIGTERM or SIGHUP to it. Decimals are accepted. Default: 5.
- `--interactive` lets you choose what to kill and what to keep when the command
  ends (see Choosing what to keep).
- `--quiet` does not print the summary.
- `--completions SHELL` prints the shell completion script (`bash`, `zsh`, or
  `fish`) and exits.
- `--help` prints the usage text and exits.
- `--version` prints the version and exits.

Option parsing stops at the first argument that is not an option, so
everything after the command name belongs to the command:
`leash npm run dev --port 3000` passes `--port` to `npm`. Use `--` when the
command name itself starts with a dash.

When the command ends, `leash` sends SIGTERM to every leftover, waits up to
the grace period, then sends SIGKILL to those still running. It repeats this
up to five times, because a process can start others while it shuts down.

Examples:

```
leash ./e2e.py
leash sh -c './server & sleep 1; pytest'
leash --keep GradleDaemon ./gradlew test
leash --grace 0.5 --quiet make check
```

The second one scopes a background server to one test run: the server dies
when `pytest` ends.

Signals:

- `Ctrl-C` and `Ctrl-\` reach the command as usual. `leash` keeps waiting, then
  cleans up.
- SIGTERM or SIGHUP sent to `leash` is passed to the command. If the command
  is still running after the grace period, rounded up to whole seconds,
  `leash` kills it with SIGKILL; with `--grace 0`, at once. Cleanup follows.
  A server that reloads on SIGHUP is therefore stopped, not reloaded, when
  the SIGHUP goes to `leash`.
- A second interrupt while `leash` waits out the grace period skips the wait
  and kills at once.

## Choosing what to keep

`--keep` has to be given before the run. With `--interactive`, `leash` shows what
is still running when the command ends, and you choose:

```

  ./e2e.py ended with status 1
  7 processes are still running

  ✕ kill    node …/vite.js --port 5199                             96833    2m
            ╰╴…/esbuild --service --ping                           96834
❯ ● keep    postgres -D ./data                                     96836    2m
            ├╴postgres: checkpointer                               96840
            ╰╴postgres: walwriter                                  96841
  ✕ kill    redis-server *:6379                                    96851    2m
  ✕ kill    sleep 300                                              96870   12s


  ↑↓ j/k move    space kill/keep    a all    enter confirm      4 kill  3 keep
```

- `↑` and `↓`, or `k` and `j`, move. `space` switches between kill and keep, `a`
  keeps everything or, if everything is kept, kills everything. `Enter`
  confirms.
- Everything starts as `kill`, except what a `--keep` pattern matches. Both can
  be switched.
- A process and the processes attached to it are kept or killed together.
- The list follows the processes: those that exit disappear, new ones appear.
  When none is left, the list closes.
- `Ctrl-C` closes the list too. However it is closed, also by SIGTERM or by
  closing the terminal, what the screen shows is what happens: `keep` stays and
  `kill` is killed. Until the cleanup is done, `Ctrl-C` goes to `leash` alone:
  it skips the grace period and does not reach what you kept.
- If nothing is left running, or `leash` got a SIGTERM or SIGHUP while the
  command ran, `leash` does not ask. If something is left, but there is no
  terminal to ask on, as in CI or in the background, it prints
  `leash: warning: no terminal to ask on; cleaning up without asking` and does
  what it does without `--interactive`.

The leftovers go on running, and holding their ports, until you confirm. What they
print to the terminal while the list is open is lost when it closes, and one that
reads from the terminal can swallow keys. A process you keep is on its own: a
later `leash` does not find it.

## What it prints

When something was killed, kept or could not be killed, `leash` prints a
summary to stderr, in this order:

```
leash: killed 3 leftover processes:
  96833  sleep 300
  96836  node …/vite.js --port 5199
  96839  sleep 300
leash: kept 1 process (--keep):
  80000  …/java -cp …/gradle-daemon-main.jar org.gradle.launcher.daemon.bootstrap.Gradle…
leash: could not kill 1 process:
  96841  rootthing
```

With `--interactive` the second heading is `kept 1 process:`.

Each process has a line with its pid and command line, sorted by pid. After
five, a last line says `and N more`. Nothing is printed when no leftover was
found, or with `--quiet`.

Command lines are shortened: an absolute path loses its directories
(`/work/node_modules/vite/bin/vite.js` becomes `…/vite.js`), also in a list
such as a Java classpath, and what is still longer than 80 characters is cut. A `…` marks both. Newlines and other control
characters are shown as spaces. `--keep` matches the full command line, so any
part of the text without a `…` can be used as a pattern, unless one of its
spaces stands for a control character.

The summary can show secrets that were passed as arguments, such as
`--token=...`, and CI logs keep them. Use `--quiet` for such commands. It hides
the whole summary, so it does not tell you what could not be killed either.

## Exit codes

- The command's own exit status.
- If the command was killed by a signal, `leash` ends by dying from the same
  signal, so a script that runs it still sees the interrupt.
- `125`: `leash` itself was used wrongly (unknown option, missing value, no
  command).
- `126`: the command was found but cannot be executed.
- `127`: the command was not found.

## How it works

**macOS.** macOS records, for every process, which process is "responsible" for
it. A new process inherits the record, and keeps it through a double fork, a
new session and the death of its parent, as long as the responsible process is
alive. At startup `leash` re-executes itself in place (same pid, same parent)
so that it is responsible for itself, then starts the command normally. When
the command ends, the leftovers are the processes still attributed to `leash`.
The calls behind this are undocumented, so `leash` looks them up at run time.
If they are missing, or macOS names another process as responsible for the
command just after it starts, `leash` prints a warning, runs the command and
cleans up nothing.

**Linux.** `leash` makes itself a child subreaper, so a process whose parent
dies is handed to `leash` instead of to init, also after a double fork or a new
session. When the command ends, the leftovers are the descendants of `leash`,
read from `/proc`. `leash` reaps the orphans it adopts so they do not pile up
as zombies.

A program that ends with `exec leash ...`, such as a wrapper script, hands
`leash` its pid, and with it the processes that program already started (on
macOS only if that program is responsible for itself, as a launchd job is).
`leash` records them before it starts the command and leaves them alone,
together with the processes they start, as long as those stay attached to
them.

On both platforms `leash` reads a process's start time right before it sends a
signal and skips the process if the time changed, so a pid that was given to
another process after `leash` found the first one is skipped. The check and
the signal are two separate steps, though. In theory the process could exit
and its pid be given to an unrelated process in between, and that process
would get the signal. This is the first exception named at the top; the
second is in Known gaps. `leash` never signals pid 0, pid 1 or itself.

## Known gaps

- Processes started through a service manager are not attributed to the
  command and are left alone: apps opened with `open`, `brew services`,
  `systemd-run` and Docker containers.
- If `leash` itself is killed with `kill -9`, it cannot clean up. On macOS the
  attribution is lost when `leash` dies.
- A process that `leash` leaves alone because it was there before the command
  (see How it works) may start another one during the run. If that new
  process is cut off from it before the command ends, because its parent
  exits or it detaches, `leash` takes it for part of the run and kills it.
- A `leash` inside another `leash` cleans up its own run. The two platforms
  differ when the inner one does not finish its job:
  - macOS: an inner `leash` that is still running when the outer command ends
    is not seen by the outer one, nor is anything it started, because `leash`
    makes itself responsible for itself (see the last item). If the inner
    `leash` is killed with `kill -9`, the outer one does not see what it left
    either, because the attribution died with the inner `leash`. A process
    the inner run spared with `--keep` is also spared by the outer one.
  - Linux: the outer `leash` kills an inner one that is still running, with
    what it started, and adopts and kills what a `kill -9`ed inner one left.
    It also kills a process the inner run spared with `--keep`, unless the
    outer run has a matching `--keep`.
- macOS only: a leftover that runs as root or another user, for example one
  started through `sudo`, cannot be attributed. It is neither killed nor
  mentioned in the summary. On Linux `leash` finds it and reports it as "could
  not kill".
- macOS only: a process that makes itself responsible for itself is invisible
  to `leash`, and so is everything it starts. `leash` itself does this, which
  is why an outer `leash` does not see an inner one. Chromium's GPU process
  does it too; it is cleaned up only because it exits when its browser is
  killed. Any such process that outlives its parent is not found.

## Troubleshooting

**macOS asks "leash would like to access ...".** Under `leash`, macOS asks on
behalf of `leash`, not your terminal. The dialog appears the first time the
command touches a protected place (Documents, Desktop, Downloads, iCloud
Drive, removable or network volumes) or the local network, even if the
terminal already has access. The answer is remembered for that build of
`leash`. After an upgrade or a rebuild the dialogs come back, because the
binary is ad-hoc signed.

**You want no dialogs, or no tracking at all.** Set `LEASH_TRACKING=off`. The
command then runs with no tracking: `leash` prints one warning and cleans up
nothing, so macOS has nothing to ask about.

```
$ LEASH_TRACKING=off leash ./e2e.py
leash: warning: cannot track processes on this system; nothing will be cleaned up
```

The same warning appears without `LEASH_TRACKING` when the system cannot be
tracked: on macOS when the responsibility calls are missing, the re-execution
fails or the command is not attributed to `leash`, on Linux when `/proc`
cannot be read or the kernel refuses to make `leash` a subreaper. The command
still runs; nothing is cleaned up.

On Linux, if `/proc` can no longer be read when the command ends, `leash`
cannot find the leftovers and prints this warning:

```
leash: warning: cannot read /proc; leftovers may still be running
```

**A process is still running after the run.** Check, in this order:

1. Was it started through `open`, `brew services`, `systemd-run` or Docker?
   Those are not attributed to the command; see Known gaps.
2. Does the summary show it under `kept`? You kept it with `--interactive`, or a
   `--keep` pattern matched its command line (or the command line of a process
   it is attached to).
3. Does the summary show it under `could not kill`? `leash` is not allowed to
   signal it, usually because it runs as another user. Stop it yourself, for
   example with `sudo kill`.
4. On macOS, is it a leftover of another user, or one that disclaims
   responsibility for itself? See Known gaps.

**`leash` killed something you wanted to keep.** Add `--keep PATTERN`, where
the pattern is part of that process's command line. Copy it from the summary,
without any `…`, or from `ps -o args`. Or run with `--interactive` and choose when
the command has ended.

**No summary.** Either `leash` found nothing left, or `--quiet` was given.
A process `leash` cannot see (see Known gaps) is never listed.

## Tested on

- macOS 27.2.1 on Apple Silicon. This includes Playwright's headless Chromium
  shell and Chrome for Testing, started detached: nothing was left. Firefox
  could not be tested on this Mac.
- Linux in the `rust:1` Docker image (Debian), as root, with `tini` as pid 1.
- Ubuntu 26.04 (Linux 7.0, x86_64) on a server, under systemd, as an
  unprivileged user.
- On every push, in GitHub Actions: macOS 26.7 on Apple Silicon and
  Ubuntu 26.04 on x86_64.

Not tested: macOS before 26. The macOS calls are undocumented and may differ
on other versions; where they are missing, `leash` warns and cleans up
nothing.
