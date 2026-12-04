//! A schema whose generated module Luau could not load is refused with the reason, rather
//! than written out to fail when the game starts.

use courier_compiler::codegen::{Mode, Options, Runtime};
use courier_compiler::schema::{SourceFile, parse_unit};
use courier_compiler::{Error, compile_schema};

#[test]
fn a_top_level_with_more_locals_than_luau_allows_is_refused() {
    // Each enum's table of names is a local at the top level, even with the functions moved
    // into tables.
    let mut source: String = (0..300).map(|index| format!("enum E{index} {{ A, B }}\n")).collect();
    let fields: Vec<String> = (0..300).map(|index| format!("F{index}: E{index}")).collect();
    for (index, fields) in fields.chunks(20).enumerate() {
        source.push_str(&format!("event Ping{index} from Client {{ {} }}\n", fields.join(", ")));
    }
    let schema = parse_unit(&[SourceFile::new("Wide.courier", source.as_str())]).expect("the schema parses");
    for mode in [Mode::Codec, Mode::Api] {
        let result = compile_schema(&schema, &Options { mode, runtime: Runtime::Bundled });
        assert!(matches!(result, Err(Error::TooManyLocals { .. })), "{mode:?}: {:?}", result.err());
    }
}
