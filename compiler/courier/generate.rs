//! Compiling a unit's schemas and writing what the compiler generates: a module folder, with the
//! runtime beside it when it is bundled, or one codec file.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use courier_compiler::codegen::{File, Mode, Options, Runtime};

use crate::command::Target;
use crate::error::Error;
use crate::schemas::{Source, file_name, file_names, tidy_path, units};

/// The runtime written beside a module whose runtime is `Runtime::Bundled`, as paths inside the
/// module folder.
const BUNDLED_RUNTIME: [(&str, &str); 4] = [
    ("Courier/init.luau", include_str!("../../src/init.luau")),
    ("Courier/Future.luau", include_str!("../../src/Future.luau")),
    ("Courier/Result.luau", include_str!("../../src/Result.luau")),
    ("Courier/Types.luau", include_str!("../../src/Types.luau")),
];

/// Lines in the init.luau Courier writes: now, and before each side had a module of its own. An
/// init.luau with neither was written by someone else, and is never overwritten.
const GENERATED_INIT_MARKERS: [&str; 2] = ["require(\"@self/Server\")", "require(\"@self/Implementation\")"];

/// The one module an API had before each side had its own, which a module compiled again no
/// longer needs, and a line in every one Courier wrote.
const FORMER_IMPLEMENTATION: &str = "Implementation.luau";
const FORMER_IMPLEMENTATION_MARKER: &str = "Courier.Bind(";

/// Line `line` of `source`, with a `^` under `column` on the line below. `column` counts bytes
/// from 1, as compiler spans do; one past the line's end, or inside a character, puts the caret
/// at the end. The tabs before the column are kept, so the caret lines up however wide a tab is
/// shown.
fn excerpt(source: &str, line: u32, column: u32) -> String {
    let line_text = source.lines().nth((line as usize).saturating_sub(1)).unwrap_or("");
    let line_number = line.to_string();
    let gutter = " ".repeat(line_number.len());
    let before = line_text.get(..(column as usize).saturating_sub(1)).unwrap_or(line_text);
    let mut indent = String::with_capacity(before.len());
    for character in before.chars() {
        indent.push(if character == '\t' { '\t' } else { ' ' });
    }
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
/// bundled. A module written before each side had its own loses its former implementation.
fn write_module(output: &Path, files: &[File], runtime: &Runtime) -> Result<(), Error> {
    let init = output.join("init.luau");
    let ours = |text: &str| GENERATED_INIT_MARKERS.iter().any(|marker| text.contains(marker));
    if std::fs::read_to_string(&init).is_ok_and(|text| !ours(&text)) {
        return Err(Error::NotOurs { path: init });
    }
    for file in files {
        write_if_changed(&output.join(file.path), &file.text)?;
    }
    let former = output.join(FORMER_IMPLEMENTATION);
    if std::fs::read_to_string(&former).is_ok_and(|text| text.contains(FORMER_IMPLEMENTATION_MARKER)) {
        std::fs::remove_file(&former).map_err(|source| Error::Write { path: former, source })?;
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

/// Reads each schema.
fn read_sources(schemas: &[PathBuf]) -> Result<Vec<Source>, Error> {
    let mut sources = Vec::with_capacity(schemas.len());
    for path in schemas {
        let text = std::fs::read_to_string(path).map_err(|source| Error::Read { path: path.clone(), source })?;
        sources.push(Source { name: file_name(path), text });
    }
    Ok(sources)
}

/// A schema that does not parse, named by its file, with the line it fails on when the error has
/// one.
fn schema_error(schemas: &[PathBuf], sources: &[Source], problem: courier_compiler::Error) -> Error {
    let (path, excerpt) = match &problem {
        courier_compiler::Error::Schema(span, _) => {
            let file = span.file as usize;
            (&schemas[file], excerpt(&sources[file].text, span.line, span.column))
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
    let files: Vec<_> = sources.iter().map(Source::file).collect();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_module_compiled_again_loses_its_former_implementation_and_keeps_others_files() {
        let root = std::env::temp_dir().join(format!("courier-generate-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (ours, theirs) = (root.join("Ours"), root.join("Theirs"));
        for folder in [&ours, &theirs] {
            std::fs::create_dir_all(folder).expect("the folder is made");
        }
        let former_init = "local Implementation = require(\"@self/Implementation\")\n";
        std::fs::write(ours.join("init.luau"), former_init).expect("written");
        std::fs::write(ours.join(FORMER_IMPLEMENTATION), "Courier.Bind({})\n").expect("written");
        std::fs::write(theirs.join("init.luau"), "return {}\n").expect("written");
        std::fs::write(theirs.join(FORMER_IMPLEMENTATION), "return {}\n").expect("written");
        let files = [File { path: "init.luau", text: "require(\"@self/Server\")\n".into() }];
        let runtime = Runtime::Expression("nil".into());

        write_module(&ours, &files, &runtime).expect("a module Courier wrote is written again");
        assert!(!ours.join(FORMER_IMPLEMENTATION).exists(), "the former implementation is gone");
        assert!(matches!(write_module(&theirs, &files, &runtime), Err(Error::NotOurs { .. })));
        assert!(theirs.join(FORMER_IMPLEMENTATION).exists(), "a folder that is not ours is left alone");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_caret_counts_bytes_before_it_as_spans_do() {
        // `é` is two bytes, so `x` starts at byte column 4.
        assert_eq!(excerpt("é x", 1, 4), "1 | é x\n  |   ^");
        assert_eq!(excerpt("\tx", 1, 2), "1 | \tx\n  | \t^", "a tab stays a tab");
        assert_eq!(excerpt("ab", 1, 9), "1 | ab\n  |   ^", "a column past the end is the end");
    }
}
