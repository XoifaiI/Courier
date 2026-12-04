//! Runs a compiled API end to end (`api/harness.luau`): the real runtime in `src/`, required
//! once as the server and once as a client, in a stand-in for the engine (`api/roblox.luau`).
//! It checks messages both ways, handlers, middleware, invokes and their failures, which only
//! the API and runtime together do; the codec round trips call no handler through the runtime.
//!
//! Each side's folder holds what a game holds: `Net/init.luau` and `Net/Implementation.luau`
//! from the compiler, and the runtime as `Net/Courier`, each runtime file reading the engine's
//! globals from the stand-in. Run from the folder, interpreted and natively. Needs `LUAU`, or
//! `luau` on `PATH`.

mod common;

use std::fs;
use std::path::Path;

use common::{Execution, SHIMS, run_in, with_test_globals};

use courier_compiler::codegen::{Mode, Options, Runtime};
use courier_compiler::compile_schema;
use courier_compiler::schema::{SourceFile, parse_unit};

const HARNESS: &str = include_str!("api/harness.luau");
const ROBLOX: &str = include_str!("api/roblox.luau");

/// The runtime's files, as a game holds them under the module.
const RUNTIME: [(&str, &str); 4] = [
    ("init.luau", include_str!("../../../../src/init.luau")),
    ("Types.luau", include_str!("../../../../src/Types.luau")),
    ("Future.luau", include_str!("../../../../src/Future.luau")),
    ("Result.luau", include_str!("../../../../src/Result.luau")),
];

/// Messages both ways and on the unreliable remote, and functions each way: one whose results
/// hold a union, an optional and a field named as a failed call's reason, and one with none.
const SCHEMA: &str = "
union Shape { Circle { Radius: u8 }, Point }
event Hello from Client { Text: string(..32), N: u16 }
event News from Server { Text: string(..32), N: u16 }
event Tick from Server unreliable { N: u16 }
function Add from Client { A: u16, B: u16 } -> { Sum: u32 }
function Ask from Server { Question: string(..16) } -> { Answer: string(..32) }
function Inspect from Client { N: u8 } -> { Reason: string(..8), Count: u8, Shape: Shape, Note: string(..8)? }
function Poke from Server {} -> {}
";

/// A runtime file with the stand-in's globals read on its first blank line, after its pragmas,
/// from `stand_in`, the stand-in's path relative to the file.
fn with_engine(file: &str, stand_in: &str) -> String {
    let blank = file.find("\n\n").expect("the pragmas are followed by a blank line");
    let globals = format!("local game, script, Instance, task, warn = require(\"{stand_in}\").Globals()");
    format!("{}\n{globals}\n{}", &file[..blank], &file[blank + 2..])
}

#[test]
fn a_server_and_a_client_talk_through_the_runtime() {
    let schema = parse_unit(&[SourceFile::new("Api.courier", SCHEMA)]).expect("the schema parses");
    let options = Options { mode: Mode::Api, runtime: Runtime::Bundled };
    let files = compile_schema(&schema, &options).expect("the schema compiles");

    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("api");
    let _ = fs::remove_dir_all(&folder);
    for side in ["Server", "Client"] {
        let net = folder.join(side).join("Net");
        fs::create_dir_all(net.join("Courier")).expect("the folders are created");
        for file in &files {
            let text =
                if file.path == "Implementation.luau" { with_test_globals(&file.text) } else { file.text.clone() };
            fs::write(net.join(file.path), text).expect("the module is written");
        }
        fs::write(net.join("Shims.luau"), SHIMS).expect("the shims are written");
        for (name, text) in RUNTIME {
            // `init.luau` requires relative to its folder's parent; the others to their folder.
            let stand_in = if name == "init.luau" { "../../Roblox" } else { "../../../Roblox" };
            fs::write(net.join("Courier").join(name), with_engine(text, stand_in)).expect("the runtime is written");
        }
    }
    fs::write(folder.join("Roblox.luau"), ROBLOX).expect("the stand-in is written");
    fs::write(folder.join("Harness.luau"), HARNESS).expect("the harness is written");
    for execution in Execution::BOTH {
        run_in(&folder, "Harness.luau", execution, "the API check");
    }
}
