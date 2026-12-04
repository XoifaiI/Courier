//! Checks the runtime's coded counts, the long codes the inline fast path hands to `WriteCoded`
//! and `ReadCoded`, against a reference written bit by bit (`coded/harness.luau`). A list needs
//! thousands of items before its count takes that path, so the round trips never reach it.
//!
//! The functions are taken from a generated module, so what is checked is what ships. They run
//! required, once interpreted and once with `--codegen`. Needs `LUAU`, or `luau` on `PATH`.

mod common;

use std::fs;
use std::path::Path;

use common::{Execution, run};

use courier_compiler::codegen::{Mode, Options, Runtime};
use courier_compiler::compile_schema;
use courier_compiler::schema::{SourceFile, parse_unit};

const HARNESS: &str = include_str!("coded/harness.luau");

/// The runtime functions behind a coded count, in the order a module declares them.
const FUNCTIONS: [&str; 4] = ["AppendBits", "WriteCoded", "Peek", "ReadCoded"];

/// The declaration of `name` in `module`, with the attribute line above it if it has one.
fn declaration(module: &str, name: &str) -> String {
    let lines: Vec<&str> = module.lines().collect();
    let start = lines
        .iter()
        .position(|line| line.starts_with(&format!("local function {name}(")))
        .unwrap_or_else(|| panic!("the module declares {name}"));
    let start = if start > 0 && lines[start - 1] == "@native" { start - 1 } else { start };
    let end = start + lines[start..].iter().position(|line| *line == "end").expect("the function ends");
    lines[start..=end].join("\n")
}

#[test]
fn long_codes_match_the_reference() {
    let source = "event Coded from Client { Items: u8[] }";
    let schema = parse_unit(&[SourceFile::new("Coded.courier", source)]).expect("the schema parses");
    let options = Options { mode: Mode::Codec, runtime: Runtime::Bundled };
    let files = compile_schema(&schema, &options).expect("the schema compiles");
    let [generated] = files.as_slice() else { panic!("codec mode writes one file") };
    let mut module = String::from("--!strict\n--!optimize 2\n\ntype Stream = buffer\n\n");
    for name in FUNCTIONS {
        module.push_str(&declaration(&generated.text, name));
        module.push_str("\n\n");
    }
    module.push_str("return { WriteCoded = WriteCoded, ReadCoded = ReadCoded }\n");

    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("coded");
    fs::create_dir_all(&folder).expect("the folder is created");
    fs::write(folder.join("Coded.luau"), module).expect("the module is written");
    let harness = folder.join("Harness.luau");
    fs::write(&harness, HARNESS).expect("the harness is written");
    for execution in Execution::BOTH {
        run(&harness, execution, "the coded count check");
    }
}
