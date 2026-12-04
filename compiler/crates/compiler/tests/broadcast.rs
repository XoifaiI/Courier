//! Checks the server's broadcasts (`FireAll`, `FireExcept`, `FireList`) against `Fire`
//! (`broadcast/harness.luau`). Past a few players a broadcast writes the message once and
//! appends it to each player's stream, through `Broadcast` and `AppendTo`, which only the API
//! has, so the codec round trips never run them.
//!
//! The API module runs against a stand-in for the runtime (`broadcast/courier.luau`), required
//! as `common` prepares it, interpreted and natively. Needs `LUAU`, or `luau` on `PATH`.

mod common;

use std::fs;
use std::path::Path;

use common::{Execution, SHIMS, run, with_test_globals};

use courier_compiler::codegen::{Mode, Options, Runtime};
use courier_compiler::compile_schema;
use courier_compiler::schema::{SourceFile, parse_unit};

const HARNESS: &str = include_str!("broadcast/harness.luau");
const RUNTIME: &str = include_str!("broadcast/courier.luau");

/// Server events with no tails, with string and list tails, on the unreliable remote, with
/// instances, and with a tail past the 64 bytes `AppendTo` copies by hand. `Items` and
/// `Nested` hold padded lists, whose padding `AppendTo` keeps; in `Nested` the first padded
/// list may be inside the optional or not.
const SCHEMA: &str = "
event Ping from Server { N: u16 }
event Chat from Server { Text: string(..64), Count: u8 }
event Items from Server { Values: u16[], Names: string(..10)[..8] }
struct Block { Data: u8[] }
event Nested from Server { Maybe: Block?, Rows: u16[] }
event Moved from Server unreliable { X: u8, Note: string(..16) }
event Spawned from Server { Part: Instance, Label: string(..8) }
event Large from Server { Data: buffer(..300) }
";

#[test]
fn broadcasts_send_what_fire_sends() {
    let schema = parse_unit(&[SourceFile::new("Broadcast.courier", SCHEMA)]).expect("the schema parses");
    let options = Options { mode: Mode::Api, runtime: Runtime::Bundled };
    let files = compile_schema(&schema, &options).expect("the schema compiles");
    let implementation = files.iter().find(|file| file.path == "Implementation.luau").expect("the API has its code");

    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("broadcast");
    fs::create_dir_all(&folder).expect("the folder is created");
    fs::write(folder.join("Implementation.luau"), with_test_globals(&implementation.text)).expect("written");
    fs::write(folder.join("Courier.luau"), RUNTIME).expect("the runtime stand-in is written");
    fs::write(folder.join("Shims.luau"), SHIMS).expect("the shims are written");
    let harness = folder.join("Harness.luau");
    fs::write(&harness, HARNESS).expect("the harness is written");
    for execution in Execution::BOTH {
        run(&harness, execution, "the broadcast check");
    }
}
