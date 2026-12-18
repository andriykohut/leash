#[allow(dead_code)]
mod cleanup;
mod cli;
#[allow(dead_code)]
mod proc;
#[allow(dead_code)]
mod summary;

use std::process::ExitCode;

use cli::{Parsed, USAGE, UsageError};

fn main() -> ExitCode {
    match cli::parse(std::env::args_os().skip(1)) {
        Ok(Parsed::Run(_)) => todo!(),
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
