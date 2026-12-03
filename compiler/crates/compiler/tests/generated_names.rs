//! The names the generated code declares never meet. Every type is one a schema cannot declare
//! itself: either the schema's own, or a name `RESERVED_TYPES` refuses. Every name at a file's
//! top level is declared once, so no function or table hides another. Compiles every test
//! schema in both modes, so a clash fails here rather than in a user's game.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use courier_compiler::codegen::{Mode, Options, Runtime};
use courier_compiler::compile_schema;
use courier_compiler::schema::{RESERVED_TYPES, parse_unit};

/// The names after `type ` or `type function ` at the start of a line, exported or not.
fn declared_types(text: &str) -> Vec<&str> {
    let mut names = Vec::new();
    for line in text.lines() {
        let line = line.trim_start();
        let rest = line.strip_prefix("export ").unwrap_or(line);
        let Some(rest) = rest.strip_prefix("type ") else { continue };
        // `type function PickCall(...)` declares `PickCall`.
        let rest = rest.strip_prefix("function ").unwrap_or(rest);
        let end = rest.find(|character: char| !(character.is_ascii_alphanumeric() || character == '_'));
        names.push(&rest[..end.unwrap_or(rest.len())]);
    }
    names
}

/// The names a file declares at its top level, as `local function Name` or `local A: T, B = `.
fn top_level_names(text: &str) -> Vec<&str> {
    let mut names = Vec::new();
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("local ") else { continue };
        if let Some(function) = rest.strip_prefix("function ") {
            names.push(identifier(function));
            continue;
        }
        // Each name is at the start of a part split at a comma outside brackets, up to the `=`.
        let mut depth = 0;
        let mut start = 0;
        for (at, character) in rest.char_indices() {
            match character {
                '(' | '{' | '[' => depth += 1,
                ')' | '}' | ']' => depth -= 1,
                ',' | '=' if depth == 0 => {
                    names.push(identifier(rest[start..at].trim_start()));
                    start = at + 1;
                    if character == '=' {
                        break;
                    }
                }
                _ => {}
            }
        }
    }
    names
}

/// The name at the start of `text`.
fn identifier(text: &str) -> &str {
    let end = text.find(|character: char| !(character.is_ascii_alphanumeric() || character == '_'));
    &text[..end.unwrap_or(text.len())]
}

/// The test schemas, each with its file name.
fn schemas() -> Vec<(String, String)> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("schemas");
    let entries = fs::read_dir(&folder).expect("the test schemas exist");
    let mut paths: Vec<_> = entries.map(|entry| entry.expect("a test schema is listed").path()).collect();
    paths.sort();
    paths
        .into_iter()
        .map(|path| {
            let name = path.file_name().expect("a schema file").to_string_lossy().into_owned();
            (name, fs::read_to_string(&path).expect("a test schema reads"))
        })
        .collect()
}

#[test]
fn top_level_names_are_declared_once() {
    let mut repeated = Vec::new();
    for (name, source) in schemas() {
        let schema = parse_unit(&[("Test.courier", source.as_str())]).expect("a test schema parses");
        for mode in [Mode::Codec, Mode::Api] {
            let options = Options { mode, runtime: Runtime::Bundled };
            for file in compile_schema(&schema, &options).expect("a test schema compiles") {
                let mut seen = HashSet::new();
                for declared in top_level_names(&file.text) {
                    if !seen.insert(declared) {
                        repeated.push(format!("{name} {mode:?} {}: {declared}", file.path));
                    }
                }
            }
        }
    }
    assert!(repeated.is_empty(), "names declared twice at a file's top level: {repeated:?}");
}

#[test]
fn generated_types_are_reserved() {
    let mut unreserved = Vec::new();
    for (_, source) in schemas() {
        let schema = parse_unit(&[("Test.courier", source.as_str())]).expect("a test schema parses");
        let mut declared: Vec<&str> = Vec::new();
        declared.extend(schema.enums.iter().map(|declared| declared.name.as_ref()));
        declared.extend(schema.structs.iter().map(|declared| declared.name.as_ref()));
        declared.extend(schema.unions.iter().map(|declared| declared.name.as_ref()));
        for mode in [Mode::Codec, Mode::Api] {
            let options = Options { mode, runtime: Runtime::Bundled };
            let files = compile_schema(&schema, &options).expect("a test schema compiles");
            for file in files.iter().filter(|file| matches!(file.path, "" | "init.luau" | "Implementation.luau")) {
                for name in declared_types(&file.text) {
                    if !declared.contains(&name)
                        && !RESERVED_TYPES.contains(&name)
                        && !unreserved.contains(&name.to_string())
                    {
                        unreserved.push(name.to_string());
                    }
                }
            }
        }
    }
    assert!(unreserved.is_empty(), "generated types a schema could also declare: {unreserved:?}");
}
