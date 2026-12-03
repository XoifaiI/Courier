//! Compiling a unit's schemas and writing what the compiler generates: a module folder, with the
//! runtime beside it when it is bundled, or one codec file.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use courier_compiler::codegen::{File, Mode, Options, Runtime};

use crate::command::Target;
use crate::error::Error;
use crate::schemas::{file_name, file_names, tidy_path, units};

/// The runtime written beside a module whose runtime is `Runtime::Bundled`, as paths inside the
/// module folder.
const BUNDLED_RUNTIME: [(&str, &str); 4] = [
    ("Courier/init.luau", include_str!("../../src/init.luau")),
    ("Courier/Future.luau", include_str!("../../src/Future.luau")),
    ("Courier/Result.luau", include_str!("../../src/Result.luau")),
    ("Courier/Types.luau", include_str!("../../src/Types.luau")),
];

/// A line in every init.luau Courier writes. An init.luau without it was written by someone else,
/// and is never overwritten.
const GENERATED_INIT_MARKER: &str = "require(\"@self/Implementation\")";

/// Line `line` of `source`, with a `^` under `column` on the line below. The tabs before the
/// column are kept, so the caret lines up however wide a tab is shown.
fn excerpt(source: &str, line: u32, column: u32) -> String {
    let line_text = source.lines().nth(line as usize - 1).unwrap_or("");
    let line_number = line.to_string();
    let gutter = " ".repeat(line_number.len());
    let indent: String = line_text
        .chars()
        .take(column as usize - 1)
        .map(|character| if character == '\t' { '\t' } else { ' ' })
        .collect();
    format!("{line_number} | {line_text}\n{gutter} | {indent}^")
}

/// Writes `text` to `path`, making its folders, unless the file already holds it.
fn write_if_changed(path: &Path, text: &str) -> Result<(), Error> {
    if std::fs::read_to_string(path).is_ok_and(|old| old == text) {
        return Ok(());
    }
    let failed = |source| Error::Write { path: path.to_path_buf(), source };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(failed)?;
    }
    std::fs::write(path, text).map_err(failed)
}

/// Writes a module's files into the folder `output`, and the runtime beside them when it is
/// bundled.
fn write_module(output: &Path, files: &[File], runtime: &Runtime) -> Result<(), Error> {
    let init = output.join("init.luau");
    if std::fs::read_to_string(&init).is_ok_and(|text| !text.contains(GENERATED_INIT_MARKER)) {
        return Err(Error::NotOurs { path: init });
    }
    for file in files {
        write_if_changed(&output.join(file.path), &file.text)?;
    }
    match runtime {
        Runtime::Bundled => {
            for (path, text) in BUNDLED_RUNTIME {
                write_if_changed(&output.join(path), text)?;
            }
        }
        Runtime::Expression(_) => {}
    }
    Ok(())
}

/// Each schema's file name and text.
fn read_sources(schemas: &[PathBuf]) -> Result<Vec<(String, String)>, Error> {
    let mut sources = Vec::with_capacity(schemas.len());
    for path in schemas {
        let text = std::fs::read_to_string(path).map_err(|source| Error::Read { path: path.clone(), source })?;
        sources.push((file_name(path), text));
    }
    Ok(sources)
}

/// A schema that does not parse, named by its file, with the line it fails on when the error has
/// one.
fn schema_error(schemas: &[PathBuf], sources: &[(String, String)], problem: courier_compiler::Error) -> Error {
    let (path, excerpt) = match &problem {
        courier_compiler::Error::Schema(span, _) => {
            let file = span.file as usize;
            (&schemas[file], excerpt(&sources[file].1, span.line, span.column))
        }
        courier_compiler::Error::Layout { .. }
        | courier_compiler::Error::TooManyLocals { .. }
        | courier_compiler::Error::FunctionTooLarge { .. } => (&schemas[0], String::new()),
    };
    Error::Schema { schema: tidy_path(path).display().to_string(), problem, excerpt }
}

/// Compiles one unit's schemas into `output`: a module folder, or with `Mode::Codec` one file.
pub(crate) fn compile(options: &Options, schemas: &[PathBuf], output: &Path) -> Result<(), Error> {
    let sources = read_sources(schemas)?;
    let files: Vec<(&str, &str)> = sources.iter().map(|(name, text)| (name.as_str(), text.as_str())).collect();
    let schema =
        courier_compiler::schema::parse_unit(&files).map_err(|problem| schema_error(schemas, &sources, problem))?;
    let generated = courier_compiler::compile_schema(&schema, options)
        .map_err(|problem| Error::Compile { folder: tidy_path(output).display().to_string(), problem })?;
    match options.mode {
        Mode::Codec => write_if_changed(output, &generated[0].text),
        Mode::Api => write_module(output, &generated, &options.runtime),
    }
}

/// Compiles a unit and prints what happened, returning whether it compiled.
pub(crate) fn compile_and_report(options: &Options, schemas: &[PathBuf], output: &Path) -> bool {
    match compile(options, schemas, output) {
        Ok(()) => {
            println!("compiled {} into {}", file_names(schemas), output.display());
            true
        }
        Err(error) => {
            eprintln!("{error}");
            false
        }
    }
}

pub(crate) fn compile_all(options: &Options, target: &Target) -> Result<ExitCode, Error> {
    let units = units(target)?;
    if units.is_empty() {
        return Err(Error::NothingToCompile);
    }
    let mut failed = false;
    for unit in &units {
        failed |= !compile_and_report(options, &unit.schemas, &unit.output);
    }
    Ok(if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS })
}
