//! Puts a whole module together: the declarations, the runtime pieces the schema needs, every
//! writer and reader, and the exports.
//!
//! In `Mode::Codec` that is one file with no runtime to require. In `Mode::Api` it is
//! `Implementation.luau` beside an `init.luau` that holds the public types.

use super::api::{api, bindings, middleware_types};
use super::declarations::{alias, declarations, schema_types};
use super::emitter::Emitter;
use super::message::{Reader, chunk_tables, map_power, writer, writer_name};
use crate::Error;
use crate::layout::{BytesKind, Codec, Count, Layout, LeafKind, Tail};
use crate::luau::builtins::REQUIRE;
use crate::luau::limits::{self, MAX_LOCALS, Oversized, Usage};
use crate::luau::{Ast, Entry, ExprId, Name, Stmt, TableStyle, TypeBody, local, print};
use crate::schema::{Role, Schema, Side};

const RUNTIME: &str = include_str!("templates/runtime.luau");
const FULL: &str = include_str!("templates/full.luau");
const OVERFLOW: &str = include_str!("templates/overflow.luau");
const BROADCAST: &str = include_str!("templates/broadcast.luau");
const APPEND: &str = include_str!("templates/append.luau");
const CODED: &str = include_str!("templates/coded.luau");
const INSTANCES: &str = include_str!("templates/instances.luau");
const ROTATION: &str = include_str!("templates/rotation.luau");
const FLOATS: &str = include_str!("templates/floats.luau");
const MAPS: &str = include_str!("templates/maps.luau");

/// Luau's type checker is slow on very large code, so a module longer than this, or with a
/// function longer than `MAX_CHECKED_FUNCTION`, is marked `--!nocheck`.
const MAX_CHECKED_LINES: usize = 10_000;
const MAX_CHECKED_FUNCTION: usize = 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Plain write and read functions with handler tables, in one file.
    Codec,
    /// An `API` table with an object per event (`Fire`, `On`, `AddMiddleware`) and per
    /// function (`Invoke`), on top of the Courier runtime.
    Api,
}

/// Where a module keeps its writer and reader functions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Storage {
    /// Each in a local of its own, called directly.
    Locals,
    /// In the `WRITERS` and `READERS` tables, for a module whose functions would be more
    /// locals than Luau allows.
    Tables,
}

/// The file of an `Api` module being written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiFile {
    /// `init.luau`: the public types, in front of the implementation.
    Init,
    /// `Implementation.luau`.
    Implementation,
}

/// Where an `Api` module finds the Courier runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Runtime {
    /// Beside the module.
    Bundled,
    /// The value of this Luau expression.
    Expression(String),
}

#[derive(Debug, Clone)]
pub struct Options {
    pub mode: Mode,
    pub runtime: Runtime,
}

/// A generated file. Its path is relative to the module's folder; empty for a module that is
/// one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    pub path: &'static str,
    pub text: String,
}

/// The Luau files of a laid out schema.
pub fn generate(schema: &Schema, layout: &Layout, options: &Options) -> Result<Vec<File>, Error> {
    let (implementation, api_type) = implementation(schema, layout, options)?;
    let Some(api_type) = api_type else {
        return Ok(vec![File { path: "", text: implementation }]);
    };
    Ok(vec![
        File { path: "init.luau", text: front(schema, layout, options, api_type) },
        File { path: "Implementation.luau", text: implementation },
    ])
}

fn uses(layout: &Layout, found: impl Fn(&LeafKind) -> bool + Copy) -> bool {
    layout.events().any(|(_, event)| layout.any_leaf(event.node, &|leaf| found(&leaf.kind)))
}

fn uses_tail(layout: &Layout, found: impl Fn(&Tail) -> bool + Copy) -> bool {
    layout.events().any(|(_, event)| layout.any_tail(event.node, &found))
}

/// Whether the server sends any message with tails, which `Broadcast` must handle.
fn broadcasts(layout: &Layout, schema: &Schema) -> bool {
    layout.events().any(|(direction, event)| {
        direction.from == Side::Server
            && schema.events[event.event].role == Role::Message
            && !layout.tails(event.node).is_empty()
    })
}

/// The runtime pieces the schema uses, from `templates/`.
fn runtime<'a>(layout: &Layout, schema: &Schema, mode: Mode) -> Vec<Stmt<'a>> {
    let max_words = layout.events().map(|(_, event)| layout.node(event.node).words()).max().unwrap_or(0);
    let max_id_bits = layout.directions.iter().map(|direction| direction.ids.bits).max().unwrap_or(1);
    let text = RUNTIME
        .replace("@WRITERS@", &writers(layout, schema, mode))
        .replace("@GAP@", &(32 + 7 + max_id_bits).to_string())
        .replace("@READ_PAD@", &(max_words.max(2) * 4 + 8).to_string());
    let mut out = vec![Stmt::Verbatim(text.into())];
    out.extend(helpers(layout));
    out.push(Stmt::Blank);
    out
}

/// The runtime's functions that write a message to a stream: only those the module calls.
fn writers(layout: &Layout, schema: &Schema, mode: Mode) -> String {
    let broadcast = mode == Mode::Api && broadcasts(layout, schema);
    let append = mode == Mode::Codec || broadcast;
    let mut writers = String::new();
    if append || layout.events().any(|(_, event)| layout.tails(event.node).is_empty()) {
        writers.push_str(FULL);
        writers.push('\n');
    }
    if broadcast {
        writers.push_str(BROADCAST);
        writers.push('\n');
    }
    if layout.events().any(|(_, event)| !layout.tails(event.node).is_empty()) {
        let check = "\tif Stream == BROADCAST then\n\t\terror(`Courier: a message cannot fit a stream of {buffer.len(Stream) - HEADER - 4} bytes even when empty, so it is dropped`, 4)\n\tend\n";
        writers.push_str(&OVERFLOW.replace("@BROADCAST@\n", if broadcast { check } else { "" }));
        writers.push('\n');
    }
    if append {
        writers.push_str(APPEND);
        writers.push('\n');
    }
    if mode == Mode::Codec {
        writers.push_str(
            "local function Append(Stream: Stream, From: Stream)\n\tAppendTo(Stream, From, buffer.len(From))\nend\n\n",
        );
    }
    writers
}

/// The helpers the module's messages need beyond the runtime: for instances, coded counts,
/// strings, rotations, floats and maps.
fn helpers<'a>(layout: &Layout) -> Vec<Stmt<'a>> {
    let mut out = Vec::new();
    if uses_tail(layout, |tail| matches!(tail, Tail::Instance { .. })) {
        out.push(Stmt::Verbatim(INSTANCES.into()));
    }
    let coded = |tail: &Tail| {
        matches!(
            tail,
            Tail::Array { count: Count::Coded { .. }, .. }
                | Tail::Map { count: Count::Coded { .. }, .. }
                | Tail::Bytes { count: Count::Coded { .. }, .. }
        )
    };
    if uses_tail(layout, coded) {
        out.push(Stmt::Blank);
        out.push(Stmt::Verbatim(CODED.into()));
    }
    if uses_tail(layout, |tail| matches!(tail, Tail::Bytes { kind: BytesKind::Text, .. })) {
        out.push(Stmt::Blank);
        out.push(Stmt::Verbatim("local STRING_SCRATCH: { string } = {}".into()));
    }
    if uses(layout, |kind| matches!(kind, LeafKind::Rotation { .. })) {
        out.push(Stmt::Blank);
        out.push(Stmt::Verbatim(ROTATION.into()));
    }
    if uses(layout, |kind| matches!(kind, LeafKind::Value(Codec::F32 | Codec::F64 { .. }))) {
        out.push(Stmt::Blank);
        out.push(Stmt::Verbatim(FLOATS.into()));
    }
    let power = layout.tails.iter().filter_map(|tail| match tail {
        Tail::Map { count, .. } => Some(map_power(*count)),
        Tail::Optional { .. }
        | Tail::Array { .. }
        | Tail::Bytes { .. }
        | Tail::Instance { .. }
        | Tail::Union { .. } => None,
    });
    if let Some(power) = power.max().filter(|power| *power > 0) {
        out.push(Stmt::Blank);
        out.push(Stmt::Verbatim(MAPS.replace("@MAP_POWER@", &power.to_string()).into()));
    }
    out
}

fn entry<'a>(ast: &Ast<'a>, key: &'static str) -> Entry<'a> {
    Entry { key: Some(key.into()), value: ast.fixed(key) }
}

fn codec_exports<'a>(emitter: &Emitter<'_, 'a>, storage: Storage) -> Stmt<'a> {
    let ast = emitter.ast;
    let writers = match storage {
        Storage::Tables => ast.fixed("WRITERS"),
        Storage::Locals => {
            let entries: Vec<Entry> = emitter
                .layout
                .events()
                .map(|(_, event)| Entry {
                    key: Some(emitter.schema.events[event.event].name.as_ref().into()),
                    value: ast.name(writer_name(emitter, event)),
                })
                .collect();
            ast.table(entries, TableStyle::EntryPerLine)
        }
    };
    let entries = vec![
        entry(ast, "NewStream"),
        entry(ast, "SetOnFull"),
        entry(ast, "IsEmpty"),
        entry(ast, "Finish"),
        entry(ast, "Append"),
        Entry { key: Some("Write".into()), value: writers },
        entry(ast, "ReadOnServer"),
        entry(ast, "ReadOnClient"),
        Entry { key: Some("ServerHandlers".into()), value: ast.fixed("SERVER_HANDLERS") },
        Entry { key: Some("ClientHandlers".into()), value: ast.fixed("CLIENT_HANDLERS") },
    ];
    Stmt::Return(vec![ast.table(entries, TableStyle::EntryPerLine)])
}

fn bind<'a>(ast: &Ast<'a>) -> Stmt<'a> {
    let codec =
        ["NewStream", "SetOnFull", "IsEmpty", "Finish", "ReadOnServer", "ReadOnClient"].map(|key| entry(ast, key));
    Stmt::Call(ast.invoke("Courier.Bind", [ast.table(codec, TableStyle::EntryPerLine)]))
}

/// `function Name(...)` as `target = function(...)`, for a module that keeps its functions in
/// tables (`Storage::Tables`).
fn into_field<'a>(ast: &Ast<'a>, function: Stmt<'a>, target: ExprId) -> Stmt<'a> {
    let Stmt::Function { parameters, returns, body, .. } = function else {
        panic!("only functions become fields");
    };
    Stmt::Assign(vec![target], vec![ast.function(parameters, returns, body)])
}

fn require_runtime<'a>(ast: &Ast<'a>, options: &'a Options, file: ApiFile) -> Stmt<'a> {
    let path = match (&options.runtime, file) {
        (Runtime::Bundled, ApiFile::Init) => ast.string("@self/Courier"),
        (Runtime::Bundled, ApiFile::Implementation) => ast.string("./Courier"),
        (Runtime::Expression(expression), _) => ast.fixed(expression),
    };
    local(Name::Fixed("Courier"), ast.invoke(REQUIRE, [path]))
}

fn runtime_types<'a>(emitter: &Emitter<'_, 'a>, file: ApiFile) -> Vec<Stmt<'a>> {
    let mut out = vec![alias("Future", "<T...>", TypeBody::Inline("Courier.Future<T...>".into())), Stmt::Blank];
    out.extend(middleware_types(emitter, file));
    out
}

fn front<'a>(schema: &'a Schema<'a>, layout: &Layout<'a>, options: &'a Options, api_type: Stmt<'a>) -> String {
    let ast = Ast::default();
    let emitter = Emitter::new(schema, layout, &ast);
    let mut out =
        vec![Stmt::Verbatim("--!strict\n".into()), Stmt::Blank, require_runtime(&ast, options, ApiFile::Init)];
    let implementation = ast.invoke(REQUIRE, [ast.string("@self/Implementation")]);
    out.push(local(Name::Fixed("Implementation"), implementation));
    out.push(Stmt::Blank);
    out.extend(runtime_types(&emitter, ApiFile::Init));
    out.extend(schema_types(schema));
    out.push(api_type);
    out.push(Stmt::Blank);
    out.push(Stmt::Return(vec![ast.cast(ast.cast(ast.fixed("Implementation"), "any"), "Api")]));
    print(&ast.finish(), &out)
}

fn implementation<'a>(
    schema: &'a Schema<'a>,
    layout: &Layout<'a>,
    options: &'a Options,
) -> Result<(String, Option<Stmt<'a>>), Error> {
    let ast = Ast::default();
    let emitter = Emitter::new(schema, layout, &ast);
    let (mut out, mut api_type) = assemble(&emitter, options, Storage::Locals);
    if !Usage::of(&ast, &[], &out).fits() {
        (out, api_type) = assemble(&emitter, options, Storage::Tables);
    }
    if let Some(oversized) = limits::check(&ast, &out).into_iter().next() {
        return Err(too_large(oversized));
    }
    let text = print(&ast.finish(), &out);
    let lines = text.bytes().filter(|&byte| byte == b'\n').count();
    if lines > MAX_CHECKED_LINES || longest_function(&text) > MAX_CHECKED_FUNCTION {
        return Ok((text.replacen("--!strict", "--!nocheck", 1), api_type));
    }
    Ok((text, api_type))
}

/// The error for a function over Luau's limits. The module's own top level is over them only
/// when it has too many locals even with its functions in tables.
fn too_large(oversized: Oversized) -> Error {
    let Usage { locals, registers, .. } = oversized.usage;
    match oversized.function {
        None if locals > MAX_LOCALS => Error::TooManyLocals { needed: locals as usize },
        None => Error::FunctionTooLarge { function: "at the module's top level".into(), locals, registers },
        Some(function) => Error::FunctionTooLarge { function, locals, registers },
    }
}

/// The module's statements, and in `Api` mode the `Api` type for `init.luau`.
fn assemble<'a>(
    emitter: &Emitter<'_, 'a>,
    options: &'a Options,
    storage: Storage,
) -> (Vec<Stmt<'a>>, Option<Stmt<'a>>) {
    let (mode, ast) = (options.mode, emitter.ast);
    let mut out = vec![Stmt::Verbatim("--!strict\n--!native\n--!optimize 2\n".into()), Stmt::Blank];
    if mode == Mode::Api {
        out.push(require_runtime(ast, options, ApiFile::Implementation));
        out.push(Stmt::Blank);
        out.extend(runtime_types(emitter, ApiFile::Implementation));
    }
    out.extend(declarations(emitter, mode));
    out.extend(runtime(emitter.layout, emitter.schema, mode));
    out.extend(chunk_tables(emitter));
    if storage == Storage::Tables {
        out.push(Stmt::Local(
            Name::Fixed("READERS"),
            Some("{ [string]: any }".into()),
            Some(ast.table([], TableStyle::OneLine)),
        ));
        if mode == Mode::Codec {
            out.push(Stmt::Local(
                Name::Fixed("WRITERS"),
                Some("{ [string]: any }".into()),
                Some(ast.table([], TableStyle::OneLine)),
            ));
        }
        out.push(Stmt::Blank);
    }
    let field = |function, target| into_field(ast, function, target);
    if mode == Mode::Api {
        out.extend(bindings(emitter));
    } else {
        for (_, event) in emitter.layout.events() {
            let written = writer(emitter, event, storage);
            let name: &'a str = &emitter.schema.events[event.event].name;
            out.push(match storage {
                Storage::Tables => field(written, ast.field(ast.fixed("WRITERS"), name)),
                Storage::Locals => written,
            });
            out.push(Stmt::Blank);
        }
    }
    for direction in &emitter.layout.directions {
        out.extend(Reader::new(emitter, direction.from, mode, storage).readers(direction, field));
    }
    match mode {
        Mode::Codec => {
            out.push(codec_exports(emitter, storage));
            (out, None)
        }
        Mode::Api => {
            let (alias, table) = api(emitter);
            out.extend([alias.clone(), Stmt::Blank]);
            out.extend(table);
            out.extend([Stmt::Blank, bind(ast), Stmt::Blank]);
            out.push(Stmt::Return(vec![ast.fixed("API")]));
            (out, Some(alias))
        }
    }
}

/// The most lines of any function in printed Luau, found by indentation.
fn longest_function(text: &str) -> usize {
    let mut open: Vec<(usize, usize)> = Vec::new();
    let mut longest = 0;
    for (number, line) in text.lines().enumerate() {
        let indent = line.len() - line.trim_start_matches('\t').len();
        let code = line.trim();
        if code.starts_with("end") && open.last().is_some_and(|(at, _)| *at == indent) {
            let (_, start) = open.pop().expect("an open function");
            longest = longest.max(number - start);
        }
        let opens = code.starts_with("local function ") || code.contains("function(");
        let closes = code.ends_with("end") || code.ends_with("end,") || code.ends_with("end)");
        if opens && !closes {
            open.push((indent, number));
        }
    }
    longest
}

#[cfg(test)]
mod tests {
    use super::longest_function;

    #[test]
    fn the_longest_function_counts_its_lines() {
        let text = "local function A()\n\tif x then\n\t\ty()\n\tend\nend\n\nlocal B = (function()\n\treturn {\n\t\tC = function() end,\n\t}\nend)()\n";
        assert_eq!(longest_function(text), 4);
    }
}
