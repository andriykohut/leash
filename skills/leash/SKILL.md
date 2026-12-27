---
name: leash
description: Run a command under `leash` so every process it starts is killed when it ends. Use for dev servers, test and e2e runs, emulators, browsers, `npm run dev`, scripts that background something with `&`, and any command that may leave processes running after it returns.
---

# leash

`leash <command>` runs the command unchanged (same output, environment and
exit status) and, when it ends, kills every process it started, including
ones that detached. It then prints a summary on stderr, with the pid and
shortened command line of each process:

```
leash: killed 2 leftover processes:
  4120  node …/vite.js --port 5199
  4125  sleep 300
```

Check that it is installed with `command -v leash`. If it is not, ask the user
before installing it (`brew install andriykohut/tap/leash`, or see
https://github.com/andriykohut/leash#install for APT, RPM, and binaries).

## When to use it

- A test, e2e or build command that may start servers, browsers, emulators or
  watchers: `leash npm test`, `leash ./gradlew connectedCheck`.
- A server that a test run needs, scoped to that run:
  `leash sh -c 'npm run dev & npx wait-on http://localhost:3000 && npm run e2e'`.
  The server dies when the tests end.
- A long-running command you start in the background: run it as
  `leash npm run dev`, so stopping it with SIGTERM or SIGHUP also stops
  everything it started. `kill -9` on `leash` leaves them running.

Do not use it for something that must keep running after the command
returns: `leash sh -c 'server &'` kills the server at once.

## Options

- `--keep PATTERN`: spare leftovers whose command line contains PATTERN,
  for example `--keep GradleDaemon`. Repeatable.
- `--grace SECONDS`: time between SIGTERM and SIGKILL (default 5).
- `--interactive`: do not use it. It waits for a person to choose what to keep.
- `--quiet`: no summary. Use it when arguments contain secrets, because the
  summary shows command lines. It also hides what could not be killed.

Options go before the command; everything after the command name belongs to
the command.

## Reading the result

- The exit status is the command's own. `125`: wrong use of `leash`; `126`:
  the command cannot be executed; `127`: not found.
- `killed` lists processes the command left behind; mention them if it matters
  to the user. To spare one next time, pass part of its command line to
  `--keep`, without any `…`. `could not kill` lists processes that are still
  running, usually because they belong to another user.
- `leash: warning: cannot track processes on this system; nothing will be
  cleaned up` means the command ran but nothing was cleaned up.

## Limits

- Not cleaned up: anything started through `open`, `brew services`,
  `systemd-run` or Docker, and, on macOS, processes running as root or
  another user (for example through `sudo`).
- On macOS, a wrapped command that touches Documents, Desktop, Downloads,
  network volumes or the local network makes macOS show the user a
  permission dialog for `leash`. Tell the user if they may see one.
  `LEASH_TRACKING=off` avoids the dialogs and turns cleanup off.
