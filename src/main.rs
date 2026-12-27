mod cleanup;
mod cli;
mod exit;
mod picker;
mod proc;
mod run;
mod summary;
mod terminal;
mod track;

use std::io::{self, Write};
use std::process::ExitCode;

use cleanup::Choices;
use cli::{Config, Parsed, USAGE, UsageError};
use run::SpawnError;
use terminal::Terminal;

fn main() -> ExitCode {
    match cli::parse(std::env::args_os().skip(1)) {
        Ok(Parsed::Run(config)) => supervise(config),
        Ok(Parsed::Completions(shell)) => {
            print!("{}", shell.script());
            ExitCode::SUCCESS
        }
        Ok(Parsed::Help) => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        Ok(Parsed::Version) => {
            println!("leash {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Err(UsageError(message)) => {
            eprintln!("leash: {message}\nTry 'leash --help'.");
            ExitCode::from(125)
        }
    }
}

/// Runs the command, cleans up after it, and ends the way it ended. Returns
/// only when the command could not be started.
fn supervise(config: Config) -> ExitCode {
    let mut system = track::setup();
    run::install_handlers(config.grace);
    let end = match run::run(&config.command, |command| {
        track::confirm(&mut system, command)
    }) {
        Ok(end) => end,
        Err(SpawnError::NotFound(message)) => {
            eprintln!("{message}");
            return ExitCode::from(127);
        }
        Err(SpawnError::CannotExecute(message)) => {
            eprintln!("{message}");
            return ExitCode::from(126);
        }
    };

    let (choices, terminal) = if config.interactive {
        picker::pick(&*system, &config.command, &end, &config.keep)
    } else {
        (Choices::default(), None)
    };
    // Read after the picker, so that a signal that closed it does not also cut
    // the grace period short.
    let seen = run::interrupts();
    let hurry = || run::interrupts() > seen || terminal.as_ref().is_some_and(Terminal::interrupted);
    let report = cleanup::cleanup(&*system, &config.keep, &choices, config.grace, &hurry);
    drop(terminal);
    if !config.quiet {
        let mut stderr = io::stderr().lock();
        for line in summary::lines(&report, config.interactive) {
            // A closed or broken stderr must not change how `leash` ends.
            let _ = writeln!(stderr, "{line}");
        }
    }
    exit::finish(end)
}
