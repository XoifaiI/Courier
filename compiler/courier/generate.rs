//! Compiling a unit's schemas and writing what the compiler generates: a module folder, with the
//! runtime beside it when it is bundled, or one serializer file.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use courier_compiler::codegen::{File, Generated, MADE_BY, Options, Runtime};
use courier_compiler::schema::SchemaFailure;

use crate::command::Target;
use crate::error::Error;
use crate::schemas::{Source, file_name, file_names, read_schema, tidy_path, units};

/// The runtime written beside a module whose runtime is `Runtime::Bundled`, as paths inside the
/// module folder.
const BUNDLED_RUNTIME: [(&str, &str); 5] = [
    ("Courier/init.luau", include_str!("../../src/init.luau")),
    ("Courier/Event.luau", include_str!("../../src/Event.luau")),
    ("Courier/Future.luau", include_str!("../../src/Future.luau")),
    ("Courier/Runner.luau", include_str!("../../src/Runner.luau")),
    ("Courier/Timeouts.luau", include_str!("../../src/Timeouts.luau")),
];

/// How a generated side's module starts the line that requires its runtime.
const REQUIRE_RUNTIME: &str = "local Courier = require(";

/// What that line requires when the runtime is bundled beside the module.
const BUNDLED_REQUIRE: &str = "\"./Courier\"";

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

/// Whether the file at `path` exists and was not written by Courier, which never writes over one.
/// A file that cannot be read is theirs: Courier cannot tell that it wrote it.
fn is_theirs(path: &Path) -> bool {
    match std::fs::read(path) {
        Ok(bytes) => !bytes.windows(MADE_BY.len()).any(|window| window == MADE_BY.as_bytes()),
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

/// Writes a module's files into the folder `output`, and the runtime beside them when it is
/// bundled, unless a file of the module's is already there and was not written by Courier. An
/// init.luau Courier wrote, which picked a side's module before a game required each side's
/// itself, is removed; any other init.luau is left alone.
fn write_module(output: &Path, files: &[File], runtime: &Runtime) -> Result<(), Error> {
    if let Some(theirs) = files.iter().map(|file| output.join(file.path)).find(|path| is_theirs(path)) {
        return Err(Error::NotOurs { path: theirs });
    }
    let init = output.join("init.luau");
    if init.exists() && !is_theirs(&init) {
        std::fs::remove_file(&init).map_err(|source| Error::Remove { path: init.clone(), source })?;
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

/// The runtime the module in `folder` was built with, read from the line that requires it in
/// either side's file: the expression `--runtime` gave, or `Runtime::Bundled` when the module
/// bundles it, there is no module yet, or the line was edited out of the shape Courier writes.
pub(crate) fn runtime_in(folder: &Path) -> Runtime {
    for side in ["Server.luau", "Client.luau"] {
        let Ok(text) = std::fs::read_to_string(folder.join(side)) else { continue };
        let Some(line) = text.lines().find(|line| line.starts_with(REQUIRE_RUNTIME)) else { continue };
        let expression = line[REQUIRE_RUNTIME.len()..].strip_suffix(')').unwrap_or_default();
        return match expression {
            "" | BUNDLED_REQUIRE => Runtime::Bundled,
            _ => Runtime::Expression(expression.to_string()),
        };
    }
    Runtime::Bundled
}

/// Reads each schema.
fn read_sources(schemas: &[PathBuf]) -> Result<Vec<Source>, Error> {
    let mut sources = Vec::with_capacity(schemas.len());
    for path in schemas {
        let text = read_schema(path).map_err(|source| Error::Read { path: path.clone(), source })?;
        sources.push(Source { name: file_name(path), text });
    }
    Ok(sources)
}

/// A schema that does not parse, named by its file, with the line it fails on.
fn schema_error(schemas: &[PathBuf], sources: &[Source], problem: SchemaFailure) -> Error {
    let file = problem.span.file as usize;
    let lines = excerpt(&sources[file].text, problem.span.line, problem.span.column);
    Error::Schema { schema: tidy_path(&schemas[file]).display().to_string(), problem, excerpt: lines }
}

/// Compiles one unit's schemas into `output`: a module folder, or with `Mode::Serializer` one file.
pub(crate) fn compile(options: &Options, schemas: &[PathBuf], output: &Path) -> Result<(), Error> {
    let sources = read_sources(schemas)?;
    let files: Vec<_> = sources.iter().map(Source::file).collect();
    let schema =
        courier_compiler::schema::parse_unit(&files).map_err(|problem| schema_error(schemas, &sources, problem))?;
    let generated = courier_compiler::compile_schema(&schema, options)
        .map_err(|problem| Error::Compile { folder: tidy_path(output).display().to_string(), problem })?;
    match generated {
        Generated::Serializer(_) if is_theirs(output) => Err(Error::NotOurs { path: output.to_path_buf() }),
        Generated::Serializer(text) => write_if_changed(output, &text),
        Generated::Module(files) => write_module(output, &files, &options.runtime),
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

/// Compiles every unit `target` names, printing what happened to each.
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
    fn courier_writes_over_its_own_files_and_leaves_others_alone() {
        let root = std::env::temp_dir().join(format!("courier-generate-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let [ours, theirs, their_init, their_bytes] =
            ["Ours", "Theirs", "TheirInit", "TheirBytes"].map(|name| root.join(name));
        for folder in [&ours, &theirs, &their_init, &their_bytes] {
            std::fs::create_dir_all(folder).expect("the folder is made");
        }
        let write = |path: PathBuf, text: &[u8]| std::fs::write(path, text).expect("written");
        let read = |path: PathBuf| std::fs::read(path).expect("read");
        write(ours.join("Server.luau"), format!("-- {MADE_BY}\nreturn 1\n").as_bytes());
        write(ours.join("init.luau"), format!("-- {MADE_BY}\nreturn require(\"@self/Server\")\n").as_bytes());
        write(theirs.join("Server.luau"), b"return {}\n");
        write(their_init.join("init.luau"), b"return {}\n");
        // Not UTF-8: a file Courier did not write, whatever its bytes.
        let their_text = b"return \"\xff\"\n";
        write(their_bytes.join("Server.luau"), their_text);
        write(their_bytes.join("init.luau"), their_text);
        let server = format!("-- {MADE_BY}\nreturn 2\n");
        let files = [File { path: "Server.luau", text: server.clone() }];
        let runtime = Runtime::Expression("nil".into());

        write_module(&ours, &files, &runtime).expect("a module Courier wrote is written again");
        assert_eq!(read(ours.join("Server.luau")), server.as_bytes());
        assert!(!ours.join("init.luau").exists(), "the init.luau Courier wrote is removed");

        assert!(matches!(write_module(&theirs, &files, &runtime), Err(Error::NotOurs { .. })));
        assert_eq!(read(theirs.join("Server.luau")), b"return {}\n");

        write_module(&their_init, &files, &runtime).expect("a folder with its own init.luau is written");
        assert_eq!(read(their_init.join("init.luau")), b"return {}\n");

        assert!(matches!(write_module(&their_bytes, &files, &runtime), Err(Error::NotOurs { .. })));
        assert_eq!(read(their_bytes.join("Server.luau")), their_text, "a file that is not UTF-8 is kept");
        assert_eq!(read(their_bytes.join("init.luau")), their_text);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_modules_runtime_is_read_back_from_what_it_requires() {
        let root = std::env::temp_dir().join(format!("courier-runtime-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let schema = root.join("Net").join("Net.courier");
        std::fs::create_dir_all(schema.parent().expect("a folder")).expect("the folder is made");
        std::fs::write(&schema, "event Hit from Client { Damage: u8 }\n").expect("written");
        let folder = schema.parent().expect("a folder").to_path_buf();
        assert_eq!(runtime_in(&folder), Runtime::Bundled, "a folder with no module");

        let expression = "game:GetService(\"ReplicatedStorage\"):WaitForChild(\"Courier\")".to_string();
        let built = Options { mode: courier_compiler::codegen::Mode::Api, runtime: Runtime::Expression(expression) };
        compile(&built, std::slice::from_ref(&schema), &folder).expect("it compiles");
        assert_eq!(runtime_in(&folder), built.runtime);

        let bundled = Options { mode: courier_compiler::codegen::Mode::Api, runtime: Runtime::Bundled };
        compile(&bundled, std::slice::from_ref(&schema), &folder).expect("it compiles");
        assert_eq!(runtime_in(&folder), Runtime::Bundled);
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
