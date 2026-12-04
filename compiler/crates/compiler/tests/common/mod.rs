//! What the integration tests share: the folder of test schemas, finding luau.exe, and turning a
//! generated module into one luau.exe can require.
//!
//! A module is required, so luau.exe compiles it as Roblox does: at `-O2`, and with `--codegen`
//! its `@native` functions to machine code (a `loadstring` chunk is neither). What luau.exe
//! lacks comes from `round_trip/shims.luau`, which the module reads as globals assigned on its
//! first blank line; the only calls renamed are those in `RENAMED_CALLS`.

// Each test file uses its own part of this module.
#![allow(dead_code)]

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const SHIMS: &str = include_str!("../round_trip/shims.luau");

/// The globals the module reads from the shims, in the order `Globals` returns them. Assigned on
/// a line of its own, they add no local to the module, so it keeps its own limits.
const TEST_GLOBALS: &str = "Vector3, CFrame, InstanceHandle, typeof, SHIM_READ_VECTOR, SHIM_WRITE_VECTOR, SHIM_TABLE_CREATE = require(\"./Shims\").Globals()";

/// Calls luau.exe cannot make, each renamed to its stand-in: Roblox's vector buffer functions,
/// and `table.create`, counted so a damaged frame cannot make a reader allocate much.
const RENAMED_CALLS: [(&str, &str); 3] = [
    ("buffer.readvectorf32x3(", "SHIM_READ_VECTOR("),
    ("buffer.writevectorf32x3(", "SHIM_WRITE_VECTOR("),
    ("table.create(", "SHIM_TABLE_CREATE("),
];

/// The folder of test schemas, `tests/schemas`.
pub fn schemas_folder() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("schemas")
}

/// The Luau interpreter: `LUAU`, or `luau` on `PATH`.
pub fn luau() -> PathBuf {
    env::var_os("LUAU").map_or_else(|| PathBuf::from("luau"), PathBuf::from)
}

/// How luau.exe runs the generated code.
#[derive(Debug, Clone, Copy)]
pub enum Execution {
    Interpreted,
    Native,
}

impl Execution {
    pub const BOTH: [Execution; 2] = [Execution::Interpreted, Execution::Native];

    /// The luau.exe flags that run a script this way.
    pub fn flags(self) -> &'static [&'static str] {
        match self {
            Execution::Interpreted => &[],
            Execution::Native => &["--codegen", "-O2"],
        }
    }
}

/// The generated module as a test requires it: the test globals on its first blank line, after
/// its pragmas, so no line moves, and the calls luau.exe cannot make renamed.
pub fn with_test_globals(generated: &str) -> String {
    let blank = generated.find("\n\n").expect("the pragmas are followed by a blank line");
    let mut module = format!("{}\n{TEST_GLOBALS}\n{}", &generated[..blank], &generated[blank + 2..]);
    for (call, stand_in) in RENAMED_CALLS {
        module = module.replace(call, stand_in);
    }
    module
}

/// Runs `script` and fails unless it succeeds and prints `ok`, showing what it printed.
pub fn run(script: &Path, execution: Execution, what: &str) {
    check(Command::new(luau()).args(execution.flags()).arg(script), script, execution, what);
}

/// Runs `script` from `folder`, by its path there. luau.exe resolves the requires of a module
/// folder's `init.luau` only for a script named relative to where it runs.
pub fn run_in(folder: &Path, script: &str, execution: Execution, what: &str) {
    let mut command = Command::new(luau());
    command.current_dir(folder).args(execution.flags()).arg(script);
    check(&mut command, &folder.join(script), execution, what);
}

/// Runs `command` and fails unless it succeeds and prints `ok`, showing what it printed.
fn check(command: &mut Command, script: &Path, execution: Execution, what: &str) {
    let output = command.output().unwrap_or_else(|problem| {
        panic!("could not run luau ({problem}); set LUAU to a Luau interpreter or put luau on PATH")
    });
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("ok "),
        "{what} failed {execution:?}, script at {}\n{stdout}\n{}",
        script.display(),
        String::from_utf8_lossy(&output.stderr)
    );
}
