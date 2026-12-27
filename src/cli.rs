//! Hand-written command-line parsing for `leash`.
//!
//! Option parsing stops at the first argument that is not an option, so
//! everything from the command name onward belongs to the wrapped command
//! (`leash npm run dev --port 3000` passes `--port` to `npm`).

use std::ffi::OsString;
use std::time::Duration;

pub const USAGE: &str = "\
Usage: leash [--keep PATTERN]... [--grace SECONDS] [--interactive] [--quiet] [--]
             COMMAND [ARGS...]
       leash --completions SHELL

Run COMMAND and, when it ends, terminate every process it started.

Options:
  --keep PATTERN       Spare leftover processes whose command line contains PATTERN.
                       May be repeated.
  --grace SECONDS      How long leftovers get to exit after SIGTERM before SIGKILL,
                       and how long the command gets after leash passes on SIGTERM
                       or SIGHUP to it. Decimals are accepted. Default: 5.
  --interactive        When COMMAND ends, choose what to kill and what to keep.
  --quiet              Do not print the summary.
  --completions SHELL  Print shell completion script (bash, zsh, fish) and exit.
  --help               Print this help and exit.
  --version            Print the version and exit.
";

const DEFAULT_GRACE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    Bash,
    Zsh,
    Fish,
}

impl Shell {
    pub fn script(self) -> &'static str {
        match self {
            Shell::Bash => include_str!("../completions/leash.bash"),
            Shell::Zsh => include_str!("../completions/_leash"),
            Shell::Fish => include_str!("../completions/leash.fish"),
        }
    }
}

/// A validated request to run a command under supervision.
pub struct Config {
    /// Substrings of command lines whose processes are spared at cleanup. Never empty strings.
    pub keep: Vec<String>,
    /// Time leftovers get to exit after SIGTERM before they are sent SIGKILL.
    pub grace: Duration,
    /// Let the user choose which leftovers to spare.
    pub interactive: bool,
    /// Suppress the summary.
    pub quiet: bool,
    /// The command and its arguments. Never empty.
    pub command: Vec<OsString>,
}

pub enum Parsed {
    Run(Config),
    Completions(Shell),
    Help,
    Version,
}

/// A command-line mistake, described for the user.
pub struct UsageError(pub String);

/// Parses the arguments after `argv[0]`.
///
/// Returns `Parsed::Help` or `Parsed::Version` as soon as that option is seen,
/// without validating the rest. Fails on an unknown option, a missing or
/// invalid option value (including an empty `--keep` pattern or a negative or
/// non-numeric `--grace`), or when no command is given.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Parsed, UsageError> {
    let mut args = args.into_iter();
    let mut keep = Vec::new();
    let mut grace = DEFAULT_GRACE;
    let mut interactive = false;
    let mut quiet = false;
    let mut command = Vec::new();

    while let Some(arg) = args.next() {
        let option = match arg.to_str() {
            Some(text) if text.starts_with('-') && text != "-" => text,
            _ => {
                command.push(arg);
                break;
            }
        };
        match option {
            "--" => break,
            "--help" => return Ok(Parsed::Help),
            "--version" => return Ok(Parsed::Version),
            "--interactive" => interactive = true,
            "--quiet" => quiet = true,
            _ => {
                let (name, inline) = match option.split_once('=') {
                    Some((name, value)) => (name, Some(OsString::from(value))),
                    None => (option, None),
                };
                match name {
                    "--keep" => {
                        let value = option_value(name, inline, &mut args)?;
                        match value.into_string() {
                            // An empty substring matches every process.
                            Ok(pattern) if !pattern.is_empty() => keep.push(pattern),
                            _ => return Err(usage("--keep needs a non-empty pattern")),
                        }
                    }
                    "--grace" => {
                        let value = option_value(name, inline, &mut args)?;
                        grace = value
                            .to_str()
                            .and_then(|text| text.parse::<f64>().ok())
                            .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
                            .ok_or_else(|| {
                                usage("--grace needs a non-negative number of seconds")
                            })?;
                    }
                    "--completions" => {
                        let value = option_value(name, inline, &mut args)?;
                        let shell = match value.to_str() {
                            Some("bash") => Shell::Bash,
                            Some("zsh") => Shell::Zsh,
                            Some("fish") => Shell::Fish,
                            _ => {
                                return Err(usage(&format!(
                                    "unknown shell '{}'; expected bash, zsh, or fish",
                                    value.to_string_lossy()
                                )));
                            }
                        };
                        return Ok(Parsed::Completions(shell));
                    }
                    _ => return Err(usage(&format!("unknown option '{option}'"))),
                }
            }
        }
    }
    command.extend(args);

    if command.is_empty() {
        return Err(usage("no command given"));
    }
    Ok(Parsed::Run(Config {
        keep,
        grace,
        interactive,
        quiet,
        command,
    }))
}

fn usage(message: &str) -> UsageError {
    UsageError(message.to_owned())
}

/// The value of `name`: the text after `=` if present, otherwise the next argument.
fn option_value(
    name: &str,
    inline: Option<OsString>,
    args: &mut impl Iterator<Item = OsString>,
) -> Result<OsString, UsageError> {
    inline
        .or_else(|| args.next())
        .ok_or_else(|| usage(&format!("{name} needs a value")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(args: &[&str]) -> Result<Parsed, UsageError> {
        parse(args.iter().map(OsString::from))
    }
    fn cfg(args: &[&str]) -> Config {
        match p(args) {
            Ok(Parsed::Run(c)) => c,
            _ => panic!("expected Run"),
        }
    }

    #[test]
    fn defaults() {
        let c = cfg(&["echo", "hi"]);
        assert_eq!(c.grace, Duration::from_secs(5));
        assert!(c.keep.is_empty());
        assert!(!c.quiet && !c.interactive);
        assert_eq!(c.command, ["echo", "hi"]);
    }
    #[test]
    fn options_stop_at_the_command() {
        assert_eq!(
            cfg(&["npm", "run", "dev", "--port", "3000", "--quiet"])
                .command
                .len(),
            6
        );
    }
    #[test]
    fn double_dash_ends_options() {
        assert_eq!(cfg(&["--", "--weird-name"]).command, ["--weird-name"]);
    }
    #[test]
    fn keep_repeats_and_takes_both_forms() {
        assert_eq!(
            cfg(&["--keep", "GradleDaemon", "--keep=tmux", "x"]).keep,
            ["GradleDaemon", "tmux"]
        );
    }
    #[test]
    fn grace_accepts_decimals_and_zero() {
        assert_eq!(
            cfg(&["--grace", "2.5", "x"]).grace,
            Duration::from_millis(2500)
        );
        assert_eq!(cfg(&["--grace=0", "x"]).grace, Duration::ZERO);
    }
    #[test]
    fn quiet_flag() {
        assert!(cfg(&["--quiet", "x"]).quiet);
    }
    #[test]
    fn interactive_flag() {
        assert!(cfg(&["--interactive", "x"]).interactive);
        assert!(!cfg(&["x", "--interactive"]).interactive);
    }
    #[test]
    fn help_and_version() {
        assert!(matches!(p(&["--help"]), Ok(Parsed::Help)));
        assert!(matches!(p(&["--version"]), Ok(Parsed::Version)));
    }
    #[test]
    fn completions_flag_accepts_both_forms() {
        assert!(matches!(
            p(&["--completions", "bash"]),
            Ok(Parsed::Completions(Shell::Bash))
        ));
        assert!(matches!(
            p(&["--completions", "zsh"]),
            Ok(Parsed::Completions(Shell::Zsh))
        ));
        assert!(matches!(
            p(&["--completions", "fish"]),
            Ok(Parsed::Completions(Shell::Fish))
        ));
        assert!(matches!(
            p(&["--completions=zsh"]),
            Ok(Parsed::Completions(Shell::Zsh))
        ));
    }
    #[test]
    fn completions_after_command_passes_through() {
        assert_eq!(
            cfg(&["echo", "--completions", "zsh"]).command,
            ["echo", "--completions", "zsh"]
        );
        assert_eq!(
            cfg(&["--", "--completions", "zsh"]).command,
            ["--completions", "zsh"]
        );
    }
    #[test]
    fn rejects_bad_input() {
        for bad in [
            &[][..],
            &["--quiet"],
            &["--nope", "x"],
            &["--grace", "abc", "x"],
            &["--grace", "-1", "x"],
            &["--grace"],
            &["--keep", "", "x"],
            &["--keep"],
            &["--completions"],
            &["--completions", ""],
            &["--completions", "powershell"],
            &["--completions=tcsh"],
        ] {
            assert!(p(bad).is_err(), "{bad:?}");
        }
    }
}
