//! What `courier` was asked to do, parsed from its arguments.

use std::path::{Path, PathBuf};

use courier_compiler::codegen::{Mode, Options, Runtime};

use crate::error::Error;

/// What `courier` can be asked to do, printed when its arguments are wrong.
pub(crate) const USAGE: &str = "\
courier                  compile every folder of schemas here into itself
courier watch            the same, again whenever a schema changes, appears or goes
courier lsp              language server for the editor
courier vscode           install the editor extension into VS Code, Cursor and the like
courier [--serializer] [--runtime <path>] <schema or folder> [<output>]";

/// What `courier` was asked to do.
pub(crate) enum Command {
    /// Compile the schemas `target` names.
    Compile { options: Options, target: Target },
    /// Compile every folder of schemas, and again whenever one changes.
    Watch { options: Options },
    /// Run the language server.
    Lsp,
    /// Install the bundled editor extension.
    InstallExtension,
}

/// Which schemas a compile reads, and where it writes them.
pub(crate) enum Target {
    /// Every folder under the current one that holds a schema, each into itself.
    EveryFolder,
    /// One schema, or one folder's schemas, into `output`, or else into that folder.
    Path { input: PathBuf, output: Option<PathBuf> },
}

/// What plain `courier` compiles with: an API module, with the runtime bundled beside it.
pub(crate) fn default_options() -> Options {
    Options { mode: Mode::Api, runtime: Runtime::Bundled }
}

/// What the arguments, the program's name left out, ask for.
///
/// # Errors
///
/// `Error::Usage` for arguments that ask for nothing `USAGE` lists.
pub(crate) fn parse_command(arguments: Vec<String>) -> Result<Command, Error> {
    match arguments.first().map(String::as_str) {
        Some("vscode") if arguments.len() == 1 => return Ok(Command::InstallExtension),
        Some("vscode") => return Err(Error::Usage),
        // Many editors' clients name the transport; standard input and output is the one there is.
        Some("lsp") if arguments[1..].iter().all(|argument| argument == "--stdio") => return Ok(Command::Lsp),
        Some("lsp") => return Err(Error::Usage),
        _ => {}
    }

    let mut options = default_options();
    let mut paths = Vec::new();
    let mut arguments = arguments.into_iter();
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--serializer" => options.mode = Mode::Serializer,
            "--runtime" => {
                let runtime = arguments.next().ok_or(Error::Usage)?;
                options.runtime = Runtime::Expression(runtime_expression(&runtime));
            }
            _ if argument.starts_with("--") => return Err(Error::Usage),
            _ => paths.push(PathBuf::from(argument)),
        }
    }
    // A serializer is one file, so it needs an output path.
    if paths.len() > 2 || (options.mode == Mode::Serializer && paths.len() < 2) {
        return Err(Error::Usage);
    }

    let mut paths = paths.into_iter();
    Ok(match (paths.next(), paths.next()) {
        (Some(input), None) if input == Path::new("watch") => Command::Watch { options },
        (Some(input), output) => Command::Compile { options, target: Target::Path { input, output } },
        (None, _) => Command::Compile { options, target: Target::EveryFolder },
    })
}

/// The Luau expression for a `--runtime` path. Anything with a `(` is used as written. Otherwise
/// the first name is a service and the rest are children below it:
/// `ReplicatedStorage.Packages.Courier` waits for `Packages`, then `Courier`.
fn runtime_expression(runtime: &str) -> String {
    if runtime.contains('(') {
        return runtime.to_string();
    }
    let mut steps = runtime.split('.');
    let service = steps.next().expect("a split gives at least one piece, even of an empty text");
    let mut expression = format!("game:GetService(\"{service}\")");
    for step in steps {
        expression.push_str(&format!(":WaitForChild(\"{step}\")"));
    }
    expression
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(arguments: &[&str]) -> Result<Command, Error> {
        parse_command(arguments.iter().map(|argument| argument.to_string()).collect())
    }

    #[test]
    fn a_subcommand_takes_only_what_it_reads() {
        assert!(matches!(parse(&["lsp"]), Ok(Command::Lsp)));
        assert!(matches!(parse(&["lsp", "--stdio"]), Ok(Command::Lsp)), "the one transport, named");
        assert!(matches!(parse(&["lsp", "extra"]), Err(Error::Usage)));
        assert!(matches!(parse(&["vscode"]), Ok(Command::InstallExtension)));
        assert!(matches!(parse(&["vscode", "extra"]), Err(Error::Usage)));
    }

    #[test]
    fn a_serializer_needs_its_output_and_a_compile_takes_at_most_two_paths() {
        assert!(matches!(parse(&[]), Ok(Command::Compile { target: Target::EveryFolder, .. })));
        assert!(matches!(parse(&["watch"]), Ok(Command::Watch { .. })));
        assert!(matches!(parse(&["--serializer", "A.courier"]), Err(Error::Usage)));
        assert!(matches!(parse(&["A.courier", "B", "C"]), Err(Error::Usage)));
        assert!(matches!(parse(&["--wat", "A.courier"]), Err(Error::Usage)));
        let Ok(Command::Compile { options, target: Target::Path { output, .. } }) =
            parse(&["--serializer", "--runtime", "Shared/Courier", "A.courier", "Out.luau"])
        else {
            panic!("a serializer compile");
        };
        assert!(options.mode == Mode::Serializer && output.is_some());
    }
}
