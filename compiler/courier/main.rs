//! Courier schema compiler.
//!
//! ```text
//! courier                  compile every folder of schemas here into itself
//! courier watch            the same, again whenever a schema changes, appears or goes
//! courier lsp              language server for the editor
//! courier vscode           install the editor extension into VS Code, Cursor and the like
//! courier [--codec] [--runtime <path>] <schema or folder> [<output>]
//! ```
//!
//! A folder's schemas are compiled together, in file name order, as one unit. Without `--codec`
//! the unit becomes a module folder; with it, one file at `<output>`.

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

fn run() -> Result<ExitCode, Error> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match command::parse_command(arguments)? {
        Command::Compile { options, target } => generate::compile_all(&options, &target),
        Command::Watch { options } => {
            println!("watching for changes; stop with Ctrl+C");
            watch::watch(&options)
        }
        Command::Lsp => match lsp::serve() {
            Ok(()) => Ok(ExitCode::SUCCESS),
            Err(problem) => {
                eprintln!("courier lsp: {problem}");
                Ok(ExitCode::FAILURE)
            }
        },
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
