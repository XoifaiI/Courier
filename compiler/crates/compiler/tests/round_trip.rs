//! Runs the generated Luau. Each schema in `tests/schemas` is compiled in codec mode and handed
//! to `round_trip/harness.luau`, which writes random messages, reads them back and compares,
//! then feeds the readers damaged frames and checks that nothing invalid reaches a handler, and
//! that each value a reader checks against its largest, in a head or a list, is refused one
//! above it. The harness runs twice, interpreted and as native code, since the two can differ.
//!
//! The harness `require`s the module as `common` prepares it, so the native run is native.
//!
//! Every file of both modes is also compiled to native code for x64 and ARM, which fails if
//! any function cannot be: Luau would quietly run it interpreted instead.
//!
//! The harness needs a Luau interpreter: the `LUAU` environment variable names one, or `luau`
//! must be on `PATH`. The native compile needs `luau-compile`, named by `LUAU_COMPILE` or found
//! on `PATH`. `COURIER_SEED` and `COURIER_ROUNDS` repeat or lengthen a run.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

use common::{Execution, SHIMS, luau, run, schemas_folder, with_test_globals};

use courier_compiler::codegen::{Mode, Options, Runtime};
use courier_compiler::compile_schema;
use courier_compiler::layout::{Codec, EventLayout, Layout, LeafKind, Tail, layout};
use courier_compiler::schema::{Field, Schema, Side, SourceFile, Type, TypeId, parse_unit};

const HARNESS: &str = include_str!("round_trip/harness.luau");

const DEFAULT_SEED: u64 = 1;
const DEFAULT_ROUNDS: u32 = 300;

/// The Luau compiler: `LUAU_COMPILE`, or `luau-compile` on `PATH`.
fn luau_compile() -> PathBuf {
    env::var_os("LUAU_COMPILE").map_or_else(|| PathBuf::from("luau-compile"), PathBuf::from)
}

/// The machines native code is compiled for.
const TARGETS: [&str; 2] = ["x64_ms", "a64"];

/// The environment variable `name` as a number, or `default` when it is not set.
fn setting<T: std::str::FromStr>(name: &str, default: T) -> T {
    match env::var(name) {
        Ok(text) => text.parse().unwrap_or_else(|_| panic!("{name} must be a number, got {text:?}")),
        Err(_) => default,
    }
}

/// `value` as a Luau number that reads back exactly.
fn number(value: f64) -> String {
    format!("{value:?}")
}

/// The fields as a Luau list the harness reads, each a `Name` and `Type`.
fn fields(schema: &Schema, fields: &[Field]) -> String {
    let described: Vec<String> = fields
        .iter()
        .map(|field| format!("{{ Name = \"{}\", Type = {} }}", field.name, describe(schema, field.ty)))
        .collect();
    format!("{{ {} }}", described.join(", "))
}

/// A count's bounds as Luau table entries; no `Max` when there is no bound.
fn bounds(min: u32, max: Option<u32>) -> String {
    match max {
        Some(max) => format!("Min = {min}, Max = {max}"),
        None => format!("Min = {min}"),
    }
}

/// The type as a Luau table the harness reads: a `Kind` and what that kind needs.
fn describe(schema: &Schema, ty: TypeId) -> String {
    match schema.ty(ty) {
        Type::Bool => "{ Kind = \"bool\" }".to_string(),
        Type::Int { min, max, .. } => format!("{{ Kind = \"int\", Min = {min}, Max = {max} }}"),
        Type::Float { min, max, step } => {
            format!("{{ Kind = \"float\", Min = {}, Max = {}, Step = {} }}", number(*min), number(*max), number(*step))
        }
        Type::Real { wide: false } => "{ Kind = \"f32\" }".to_string(),
        Type::Real { wide: true } => "{ Kind = \"f64\" }".to_string(),
        Type::Vector { min, max, step } => {
            format!("{{ Kind = \"vector\", Min = {}, Max = {}, Step = {} }}", number(*min), number(*max), number(*step))
        }
        Type::RealVector => "{ Kind = \"realvector\" }".to_string(),
        Type::Rotation { degrees } => format!("{{ Kind = \"rotation\", Degrees = {} }}", number(*degrees)),
        Type::Unit { degrees } => format!("{{ Kind = \"unit\", Degrees = {} }}", number(*degrees)),
        Type::CFrame { min, max, step, degrees } => format!(
            "{{ Kind = \"cframe\", Min = {}, Max = {}, Step = {}, Degrees = {} }}",
            number(*min),
            number(*max),
            number(*step),
            number(*degrees)
        ),
        Type::Enum(id) => {
            let values: Vec<String> =
                schema.enumeration(*id).values.iter().map(|value| format!("\"{value}\"")).collect();
            format!("{{ Kind = \"enum\", Values = {{ {} }} }}", values.join(", "))
        }
        Type::Struct(id) => {
            format!("{{ Kind = \"struct\", Fields = {} }}", fields(schema, &schema.structure(*id).fields))
        }
        Type::Union(id) => {
            let variants: Vec<String> = schema
                .union(*id)
                .variants
                .iter()
                .map(|variant| {
                    format!("{{ Name = \"{}\", Fields = {} }}", variant.name, fields(schema, &variant.fields))
                })
                .collect();
            format!("{{ Kind = \"union\", Variants = {{ {} }} }}", variants.join(", "))
        }
        Type::Optional(inner) => format!("{{ Kind = \"optional\", Inner = {} }}", describe(schema, *inner)),
        Type::Array { element, bounds: limits, form } => format!(
            "{{ Kind = \"array\", Element = {}, {}, Sorted = {}, Distinct = {}, Columns = {}, View = {} }}",
            describe(schema, *element),
            bounds(limits.min, limits.max),
            form.sorted,
            form.distinct,
            form.columns,
            form.view
        ),
        Type::Map { key, value, bounds: limits } => format!(
            "{{ Kind = \"map\", Key = {}, Value = {}, {} }}",
            describe(schema, *key),
            describe(schema, *value),
            bounds(limits.min, limits.max)
        ),
        Type::String(limits) => format!("{{ Kind = \"string\", {} }}", bounds(limits.min, limits.max)),
        Type::Ascii(limits) => format!("{{ Kind = \"ascii\", {} }}", bounds(limits.min, limits.max)),
        Type::Buffer(limits) => format!("{{ Kind = \"buffer\", {} }}", bounds(limits.min, limits.max)),
        Type::Instance { class } => match class {
            Some(class) => format!("{{ Kind = \"instance\", Class = \"{class}\" }}"),
            None => "{ Kind = \"instance\" }".to_string(),
        },
        Type::Handle => "{ Kind = \"handle\" }".to_string(),
    }
}

/// The event's id as sent, and each value in its head that a reader checks against the largest
/// a writer stores: its first bit in the message, its width and that largest value. Also each
/// field that is a padded list of whole-byte ints a reader checks the same way: the ints'
/// minimum, their bytes and the largest number stored.
fn limits(layout: &Layout, event: &EventLayout) -> String {
    let limits: Vec<String> = layout
        .leaves(event.node)
        .iter()
        .filter(|leaf| leaf.is_placed())
        .filter_map(|leaf| {
            let max = leaf.check_max?;
            Some(format!("{{ Position = {}, Bits = {}, Max = {max} }}", leaf.position, leaf.bits))
        })
        .collect();
    let root = layout.node(event.node).base;
    let mut items: Vec<String> = Vec::new();
    for tail in layout.tails(event.node) {
        let Tail::Array { path, element, padded: true, .. } = tail else { continue };
        let array_path = layout.path(*path);
        if array_path.parent != Some(root) {
            continue;
        }
        let Some(field) = array_path.field else { continue };
        let [leaf] = layout.leaves(*element) else { continue };
        let (LeafKind::Value(Codec::Int { min, .. }), Some(max)) = (leaf.kind, leaf.check_max) else { continue };
        if leaf.bits % 8 != 0 {
            continue;
        }
        let bytes = leaf.bits / 8;
        items.push(format!("{{ Field = \"{field}\", Min = {min}, Bytes = {bytes}, Max = {max} }}"));
    }
    format!(
        "Code = {}, CodeBits = {}, Limits = {{ {} }}, Items = {{ {} }}",
        event.code,
        event.code_bits,
        limits.join(", "),
        items.join(", ")
    )
}

/// Every event as a Luau list the harness reads: its name, side, fields and limits.
fn events(schema: &Schema) -> String {
    let layout = layout(schema).expect("the test schema lays out");
    let described: Vec<String> = schema
        .events
        .iter()
        .enumerate()
        .map(|(index, event)| {
            let (_, laid) = layout.events().find(|(_, laid)| laid.event == index).expect("every event is laid out");
            // The fields a delta event leaves out when unchanged.
            let kept: Vec<String> = event
                .fields
                .iter()
                .filter(|field| event.delta && schema.delta_keeps(field.ty))
                .map(|field| format!("{} = true", field.name))
                .collect();
            format!(
                "{{ Name = \"{}\", FromClient = {}, Reliable = {}, Delta = {}, Kept = {{ {} }}, Fields = {}, {} }}",
                event.name,
                event.from == Side::Client,
                event.reliable,
                event.delta,
                kept.join(", "),
                fields(schema, &event.fields),
                limits(&layout, laid)
            )
        })
        .collect();
    format!("{{\n\t{}\n}}", described.join(",\n\t"))
}

/// The harness with the schema's events, the seed and the rounds above it.
fn driver(name: &str, schema: &Schema, rounds: u32) -> String {
    let seed = setting("COURIER_SEED", DEFAULT_SEED);
    format!(
        "local NAME = \"{name}\"\nlocal SEED = {seed}\nlocal ROUNDS = {rounds}\nlocal EVENTS = {}\n\n{HARNESS}",
        events(schema)
    )
}

/// Writes the harness, the shims and the module into a folder of their own, and returns the
/// harness's path.
fn write_round_trip(folder: &Path, name: &str, schema: &Schema, generated: &str, rounds: u32) -> PathBuf {
    fs::create_dir_all(folder).expect("the round trip folder is created");
    fs::write(folder.join("Shims.luau"), SHIMS).expect("the shims are written");
    fs::write(folder.join("Codec.luau"), with_test_globals(generated)).expect("the module is written");
    let harness = folder.join("Harness.luau");
    fs::write(&harness, driver(name, schema, rounds)).expect("the harness is written");
    harness
}

/// The text of the test schema `tests/schemas/<name>.courier`.
fn load(name: &str) -> String {
    fs::read_to_string(schemas_folder().join(format!("{name}.courier"))).expect("the test schema exists")
}

/// Round trips a schema both ways and checks that all its generated code compiles natively.
fn check(name: &str, source: &str) {
    let file_name = format!("{name}.courier");
    let schema = parse_unit(&[SourceFile::new(file_name.as_str(), source)]).expect("the test schema parses");
    let options = Options { mode: Mode::Codec, runtime: Runtime::Bundled };
    let files = compile_schema(&schema, &options).expect("the test schema compiles");
    let [generated] = files.as_slice() else { panic!("codec mode writes one file") };
    for execution in Execution::BOTH {
        round_trip(name, &schema, &generated.text, execution);
    }
    for mode in [Mode::Codec, Mode::Api] {
        let options = Options { mode, runtime: Runtime::Bundled };
        for file in compile_schema(&schema, &options).expect("the test schema compiles") {
            compiles_natively(name, mode, file.path, &file.text);
        }
    }
}

/// Runs the round trip of one codec, run as `execution` says.
fn round_trip(name: &str, schema: &Schema, generated: &str, execution: Execution) {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("round_trip_{name}_{execution:?}"));
    let rounds = setting("COURIER_ROUNDS", DEFAULT_ROUNDS);
    let script = write_round_trip(&folder, name, schema, generated, rounds);
    run(&script, execution, &format!("the round trip of {name} (rerun with the same COURIER_SEED to repeat it)"));
}

/// Compiles one generated file to native code for each target, and fails if any function was
/// left to the interpreter or the register allocator gave up.
fn compiles_natively(name: &str, mode: Mode, path: &str, text: &str) {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("native_{name}_{mode:?}"));
    fs::create_dir_all(&folder).expect("the native folder is created");
    let file_name = if path.is_empty() { "Codec.luau" } else { path };
    let file = folder.join(file_name);
    fs::write(&file, text).expect("the generated file is written");
    for target in TARGETS {
        let stats = folder.join(format!("{file_name}.{target}.json"));
        let output = Command::new(luau_compile())
            .args(["--record-stats=function", "--codegennull", "-O2", "-t1"])
            .args(["--vector-lib=Vector3", "--vector-ctor=new", "--vector-type=Vector3"])
            .arg(format!("--target={target}"))
            .arg(format!("--stats-file={}", stats.display()))
            .arg(&file)
            .output()
            .unwrap_or_else(|problem| {
                panic!("could not run luau-compile ({problem}); set LUAU_COMPILE or put luau-compile on PATH")
            });
        let where_ = format!("{name} ({mode:?}) {file_name} for {target}");
        assert!(output.status.success(), "{where_} does not compile:\n{}", String::from_utf8_lossy(&output.stderr));
        let text = fs::read_to_string(&stats).expect("luau-compile writes its stats");
        let all: serde_json::Value = serde_json::from_str(&text).expect("the stats are JSON");
        let lower = &all.as_object().and_then(|files| files.values().next()).expect("stats for the file")["lowerStats"];
        for problem in ["skippedFunctions", "regAllocErrors", "loweringErrors"] {
            let count = lower[problem].as_u64().expect("a count in the stats");
            assert_eq!(count, 0, "{where_}: {problem} is {count}; stats at {}", stats.display());
        }
    }
}

/// How many events `hundreds` generates.
const HUNDREDS: u32 = 300;

/// A schema of `count` small events, enough for each mode to keep its functions in tables.
fn hundreds_of_events(count: u32) -> String {
    (1..=count)
        .map(|index| {
            let side = if index % 2 == 0 { "Client" } else { "Server" };
            format!(
                "event Message{index} from {side} {{ Value: u{}, Text: string(..{}) }}\n",
                index % 20 + 1,
                index % 7 + 1
            )
        })
        .collect()
}

/// The native round trip runs the module's `@native` functions as machine code: luau.exe's
/// counters, which list only native functions, name its writers and readers.
#[test]
fn the_native_round_trip_runs_machine_code() {
    let source = load("Scalars");
    let schema = parse_unit(&[SourceFile::new("Scalars.courier", source.as_str())]).expect("the test schema parses");
    let options = Options { mode: Mode::Codec, runtime: Runtime::Bundled };
    let files = compile_schema(&schema, &options).expect("the test schema compiles");
    let [generated] = files.as_slice() else { panic!("codec mode writes one file") };
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("round_trip_counters");
    let script = write_round_trip(&folder, "Scalars", &schema, &generated.text, 3);
    let counters = folder.join("callgrind.out");
    let _ = fs::remove_file(&counters);
    let output = Command::new(luau())
        .args(Execution::Native.flags())
        .arg("--counters")
        .arg(&script)
        .current_dir(&folder)
        .output()
        .expect("luau runs");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let counted = fs::read_to_string(&counters).expect("luau writes its counters");
    let native: Vec<&str> = counted.lines().filter_map(|line| line.strip_prefix("fn=")).collect();
    for function in ["Write", "ReadReliableOnServer", "ReadReliableOnClient", "Finish"] {
        assert!(native.iter().any(|name| name.starts_with(function)), "{function} ran natively: {native:?}");
    }
}

#[test]
fn scalars() {
    check("Scalars", &load("Scalars"));
}

#[test]
fn unions() {
    check("Unions", &load("Unions"));
}

#[test]
fn arrays() {
    check("Arrays", &load("Arrays"));
}

#[test]
fn maps() {
    check("Maps", &load("Maps"));
}

#[test]
fn instances() {
    check("Instances", &load("Instances"));
}

#[test]
fn functions() {
    check("Functions", &load("Functions"));
}

#[test]
fn wide() {
    check("Wide", &load("Wide"));
}

#[test]
fn many() {
    check("Many", &load("Many"));
}

#[test]
fn bench() {
    check("Bench", &load("Bench"));
}

#[test]
fn hundreds() {
    let source = hundreds_of_events(HUNDREDS);
    let schema =
        parse_unit(&[SourceFile::new("Hundreds.courier", source.as_str())]).expect("the generated schema parses");
    let options = Options { mode: Mode::Api, runtime: Runtime::Bundled };
    let files = compile_schema(&schema, &options).expect("the generated schema compiles");
    assert!(
        files.iter().any(|file| file.text.contains("READERS.")),
        "{HUNDREDS} events should be enough for the API to keep its functions in tables"
    );
    check("Hundreds", &source);
}

/// Declarations whose names differ only in case each keep their own generated tables.
const NAMES_BY_CASE: &str = "
enum AB { One, Two }
enum aB { Three, Four }
enum Large { L1, L2, L3, L4, L5, L6, L7, L8, L9 }
enum lARGE { M1, M2, M3, M4, M5, M6, M7, M8, M9 }
union Uv { U1, U2, U3, U4, U5, U6, U7, U8, U9 { Value: u8 } }
union uV { V1, V2, V3, V4, V5, V6, V7, V8, V9 { Other: u8 } }
event Ping from Client { First: AB, Second: aB, Third: Large, Fourth: lARGE, Fifth: Uv, Sixth: uV }
";

#[test]
fn names_differing_only_in_case() {
    check("NamesByCase", NAMES_BY_CASE);
}

/// Fields named after what the generated code itself uses: its runtime functions, its fixed
/// locals, a temporary's shape, an enum's table and Luau's libraries.
const FIELDS_NAMED_LIKE_THE_RUNTIME: &str = "
enum Weapon { Sword, Bow }
event Clash from Server {
    Overflow: u8, AppendTo: u8, Broadcast: u8, AppendBits: u8, Peek: u8, Full: u8,
    PackCFrame: cframe(-500..500, 0.01, 0.5), UnpackRotation: u8, StreamInstances: u8, NewHandle: u8, Part: Instance,
    Stream: u8, Cursor: u8, S12: u8, W0: u8, Weapon_NAMES: u8, EMPTY_HANDLE: u8,
    bit32: u8, buffer: u8, math: u8, error: u8, Kind: Weapon, Items: u32[], Text: string,
}
event Back from Client {
    Sender: u8, Source: u8, Frame: u8, Received: u8, ByteCursor: u8, Instances: u8, Valid: u8,
    ReadReliableOnServer: u8, WriteCoded: u8, ReadCoded: u8, Items: u16[], Text: string,
}
";

#[test]
fn fields_named_like_the_runtime() {
    check("FieldsNamedLikeTheRuntime", FIELDS_NAMED_LIKE_THE_RUNTIME);
}

/// Events named so their writers and readers are spelled like the runtime's functions, the
/// frame readers, or another declaration's table: `ReliableOnServer` reads as
/// `ReadReliableOnServer`, and `A_NAMES` as `ReadA_NAMES`, the names of the enum `ReadA`.
const EVENTS_NAMED_LIKE_THE_RUNTIME: &str = "
enum ReadA { One, Two }
union WriteB { U1, U2, U3, U4, U5, U6, U7, U8, U9 { Value: u8 } }
event Coded from Client { Items: u8[], Kind: ReadA }
event ReliableOnServer from Client { Value: u8, Items: u16[] }
event UnreliableOnClient from Server unreliable { Value: u8, Items: u16[] }
event A_NAMES from Server { Kind: ReadA, Items: u8[] }
event B_INDEX from Client { Choice: WriteB, Items: u8[] }
";

#[test]
fn events_named_like_the_runtime() {
    check("EventsNamedLikeTheRuntime", EVENTS_NAMED_LIKE_THE_RUNTIME);
}
