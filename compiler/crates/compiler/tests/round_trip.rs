//! Runs the generated Luau. Each schema in `tests/schemas` is compiled in codec mode and handed
//! to `round_trip/harness.luau`, which writes random messages, reads them back and compares,
//! then feeds the readers damaged frames and checks that nothing invalid reaches a handler.
//!
//! The harness needs a Luau interpreter: the `LUAU` environment variable names one, or `luau`
//! must be on `PATH`. `COURIER_SEED` and `COURIER_ROUNDS` repeat or lengthen a run.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

use courier_compiler::codegen::{Mode, Options, Runtime};
use courier_compiler::compile_schema;
use courier_compiler::schema::{Field, Schema, Side, Type, TypeId, parse_unit};

const HARNESS: &str = include_str!("round_trip/harness.luau");

const DEFAULT_SEED: u64 = 1;
const DEFAULT_ROUNDS: u32 = 300;

fn luau() -> PathBuf {
    env::var_os("LUAU").map_or_else(|| PathBuf::from("luau"), PathBuf::from)
}

fn setting<T: std::str::FromStr>(name: &str, default: T) -> T {
    match env::var(name) {
        Ok(text) => text.parse().unwrap_or_else(|_| panic!("{name} must be a number, got {text:?}")),
        Err(_) => default,
    }
}

fn number(value: f64) -> String {
    format!("{value:?}")
}

fn fields(schema: &Schema, fields: &[Field]) -> String {
    let described: Vec<String> = fields
        .iter()
        .map(|field| format!("{{ Name = \"{}\", Type = {} }}", field.name, describe(schema, field.ty)))
        .collect();
    format!("{{ {} }}", described.join(", "))
}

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
        Type::Array { element, bounds: limits } => format!(
            "{{ Kind = \"array\", Element = {}, {} }}",
            describe(schema, *element),
            bounds(limits.min, limits.max)
        ),
        Type::Map { key, value, bounds: limits } => format!(
            "{{ Kind = \"map\", Key = {}, Value = {}, {} }}",
            describe(schema, *key),
            describe(schema, *value),
            bounds(limits.min, limits.max)
        ),
        Type::Text(limits) => format!("{{ Kind = \"string\", {} }}", bounds(limits.min, limits.max)),
        Type::Buffer(limits) => format!("{{ Kind = \"buffer\", {} }}", bounds(limits.min, limits.max)),
        Type::Instance { class } => match class {
            Some(class) => format!("{{ Kind = \"instance\", Class = \"{class}\" }}"),
            None => "{ Kind = \"instance\" }".to_string(),
        },
        Type::Handle => "{ Kind = \"handle\" }".to_string(),
    }
}

fn events(schema: &Schema) -> String {
    let described: Vec<String> = schema
        .events
        .iter()
        .map(|event| {
            format!(
                "{{ Name = \"{}\", FromClient = {}, Fields = {} }}",
                event.name,
                event.from == Side::Client,
                fields(schema, &event.fields)
            )
        })
        .collect();
    format!("{{\n\t{}\n}}", described.join(",\n\t"))
}

/// A Luau long string holding `text`, with enough `=` that nothing inside closes it early.
fn long_string(text: &str) -> String {
    let mut level = 0;
    while text.contains(&format!("]{}]", "=".repeat(level))) {
        level += 1;
    }
    let equals = "=".repeat(level);
    format!("[{equals}[\n{text}]{equals}]")
}

fn driver(name: &str, schema: &Schema, generated: &str) -> String {
    let seed = setting("COURIER_SEED", DEFAULT_SEED);
    let rounds = setting("COURIER_ROUNDS", DEFAULT_ROUNDS);
    format!(
        "local NAME = \"{name}\"\nlocal SEED = {seed}\nlocal ROUNDS = {rounds}\nlocal EVENTS = {}\nlocal GENERATED = {}\n\n{HARNESS}",
        events(schema),
        long_string(generated)
    )
}

fn round_trip(name: &str) {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("schemas");
    let source = fs::read_to_string(folder.join(format!("{name}.courier"))).expect("the test schema exists");
    let file_name = format!("{name}.courier");
    let schema = parse_unit(&[(file_name.as_str(), source.as_str())]).expect("the test schema parses");
    let options = Options { mode: Mode::Codec, runtime: Runtime::Bundled };
    let files = compile_schema(&schema, &options).expect("the test schema compiles");
    let [generated] = files.as_slice() else { panic!("codec mode writes one file") };

    let script = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("round_trip_{name}.luau"));
    fs::write(&script, driver(name, &schema, &generated.text)).expect("the driver script is written");
    let output = Command::new(luau()).arg(&script).output().unwrap_or_else(|problem| {
        panic!("could not run luau ({problem}); set LUAU to a Luau interpreter or put luau on PATH")
    });
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains(&format!("ok {name}")),
        "the round trip of {name} failed; rerun with the same COURIER_SEED to repeat it, script at {}\n{stdout}\n{stderr}",
        script.display()
    );
}

#[test]
fn scalars() {
    round_trip("Scalars");
}

#[test]
fn unions() {
    round_trip("Unions");
}

#[test]
fn arrays() {
    round_trip("Arrays");
}

#[test]
fn maps() {
    round_trip("Maps");
}

#[test]
fn instances() {
    round_trip("Instances");
}

#[test]
fn functions() {
    round_trip("Functions");
}

#[test]
fn wide() {
    round_trip("Wide");
}

#[test]
fn many() {
    round_trip("Many");
}

#[test]
fn bench() {
    round_trip("Bench");
}
