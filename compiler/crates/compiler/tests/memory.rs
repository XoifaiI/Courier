//! Checks that the codec holds nothing large it does not need (`memory/harness.luau`): nothing
//! made ahead of a message that may never come, and nothing left from one that came. Its
//! scratch tables and buffers serve every message, so one huge message must not leave them
//! holding what it was made of.
//!
//! The codec runs required, as `common` prepares it, interpreted and natively. Needs `LUAU`, or
//! `luau` on `PATH`.

mod common;

use std::fs;
use std::path::Path;

use common::{Execution, SHIMS, run, with_test_globals};

use courier_compiler::codegen::{Mode, Options, Runtime};
use courier_compiler::compile_schema;
use courier_compiler::schema::{SourceFile, parse_unit};

const HARNESS: &str = include_str!("memory/harness.luau");

/// A list of strings, which a writer gathers for one `table.concat`, and a map with no bound,
/// which a reader makes from templates up to the largest.
const SCHEMA: &str = "
event Names from Client { Items: string(..1000)[..2000] }
event Scores from Client { Points: map(u16, u8) }
";

#[test]
fn one_large_message_leaves_nothing_large_alive() {
    let schema = parse_unit(&[SourceFile::new("Memory.courier", SCHEMA)]).expect("the schema parses");
    let options = Options { mode: Mode::Codec, runtime: Runtime::Bundled };
    let files = compile_schema(&schema, &options).expect("the schema compiles");
    let [generated] = files.as_slice() else { panic!("codec mode writes one file") };

    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("memory");
    fs::create_dir_all(&folder).expect("the folder is created");
    fs::write(folder.join("Codec.luau"), with_test_globals(&generated.text)).expect("the codec is written");
    fs::write(folder.join("Shims.luau"), SHIMS).expect("the shims are written");
    let harness = folder.join("Harness.luau");
    fs::write(&harness, HARNESS).expect("the harness is written");
    for execution in Execution::BOTH {
        run(&harness, execution, "the memory check");
    }
}
