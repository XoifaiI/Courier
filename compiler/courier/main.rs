//! Courier schema compiler. What it can be asked to do is listed in `command::USAGE`, which it
//! prints when its arguments are wrong.
//!
//! A folder's schemas are compiled together, in file name order, as one unit. Without
//! `--serializer` the unit becomes a module folder; with it, one file at `<output>`.

mod command;
mod error;
mod generate;
mod install;
mod lsp;
mod schemas;
mod watch;

use std::process::ExitCode;

use crate::command::Command;
use crate::error::Error;

/// Does what the arguments ask, and returns the exit code to end with.
fn run() -> Result<ExitCode, Error> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match command::parse_command(arguments)? {
        Command::Compile { options, target } => generate::compile_all(&options, &target),
        Command::Watch { options } => watch::watch(&options),
        Command::Lsp => {
            lsp::serve().map_err(Error::Lsp)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::InstallExtension => install::install_extension(),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
