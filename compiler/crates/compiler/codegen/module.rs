//! Puts a whole module together: the declarations, the runtime pieces the schema needs, every
//! writer and reader, and the exports.
//!
//! In `Mode::Codec` that is one file with no runtime to require. In `Mode::Api` it is
//! `Implementation.luau` beside an `init.luau` that holds the public types.

use super::api::{api, bindings, middleware_types};
use super::declarations::{alias, declarations, schema_types};
use super::emitter::Emitter;
use super::message::{ChannelNames, Reader, chunk_tables, writer, writer_name};
use super::pieces::{Numbers, Piece, declare};
use crate::Error;
use crate::layout::{Layout, WIRE_FORMAT};
use crate::luau::builtins::REQUIRE;
use crate::luau::limits::{self, MAX_LOCALS, Oversized, Usage};
use crate::luau::{Ast, Entry, ExprId, Name, Stmt, TableStyle, TypeBody, local, print};
use crate::schema::{Schema, Side};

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

impl Mode {
    /// How many levels up from a writer's `error` the code that sent the message is: the
    /// caller of `Write*` in a codec, and the caller of `Fire` in the API.
    pub fn sender_level(self) -> u32 {
        match self {
            Mode::Codec => 2,
            Mode::Api => 3,
        }
    }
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

/// The runtime pieces the module's code used, after all of it is made.
fn runtime<'a>(emitter: &Emitter<'_, 'a>, mode: Mode) -> Vec<Stmt<'a>> {
    let layout = emitter.layout;
    let max_words = layout.events().map(|(_, event)| layout.node(event.node).words()).max().unwrap_or(0);
    let max_id_bits = layout.channels.iter().map(|channel| channel.ids.bits).max().unwrap_or(1);
    let delta = emitter.schema.events.iter().any(|event| event.delta);
    // A delta schema's `AppendTo` forgets what a stream last sent.
    let used = if delta && emitter.used().contains(Piece::AppendTo) {
        emitter.used().with(Piece::DeltaSent)
    } else {
        emitter.used()
    };
    let numbers = Numbers {
        gap: 32 + 7 + max_id_bits,
        read_pad: max_words.max(2) * 4 + 8,
        // A runtime function a writer calls is one level further from the sender.
        sender: mode.sender_level() + 1,
        delta,
    };
    let mut out = declare(emitter.ast, used, &numbers);
    out.push(Stmt::Blank);
    out
}

fn entry<'a>(ast: &Ast<'a>, key: &'static str) -> Entry<'a> {
    Entry { key: Some(key.into()), value: ast.fixed(key) }
}

/// The runtime's `piece`, under its own name.
fn piece_entry<'a>(emitter: &Emitter<'_, 'a>, piece: Piece) -> Entry<'a> {
    Entry { key: Some(piece.name().into()), value: emitter.piece(piece) }
}

/// `SchemaHash`: a number that differs, almost surely, between two schemas, two frame formats
/// (`WIRE_FORMAT`) or two compiler versions, so a server and a client built apart find out
/// when the schema binds rather than misread each other's frames. The runtime's `Bind`
/// compares it.
fn schema_hash(schema: &Schema) -> u32 {
    // The format and the version hold no line break, so no two inputs make the same text.
    let input = format!("{WIRE_FORMAT}\n{}\n{}", env!("CARGO_PKG_VERSION"), schema.text());
    crc32fast::hash(input.as_bytes())
}

fn schema_hash_entry<'a>(emitter: &Emitter<'_, 'a>) -> Entry<'a> {
    Entry { key: Some("SchemaHash".into()), value: emitter.ast.hex(schema_hash(emitter.schema).into()) }
}

/// Each channel's frame reader, under its own name.
fn frame_readers<'a>(emitter: &Emitter<'_, 'a>) -> impl Iterator<Item = Entry<'a>> {
    emitter.layout.channels.iter().map(|channel| entry(emitter.ast, ChannelNames::of(channel).reader))
}

/// The runtime functions a stream's owner calls itself.
const STREAM_FUNCTIONS: [Piece; 4] = [Piece::NewStream, Piece::SetOnFull, Piece::IsEmpty, Piece::Finish];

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
    let mut entries: Vec<Entry> = STREAM_FUNCTIONS.map(|piece| piece_entry(emitter, piece)).into();
    entries.extend([
        // AppendTo stands in the sender's place, as a writer does, so it is exported itself.
        Entry { key: Some("Append".into()), value: emitter.piece(Piece::AppendTo) },
        Entry { key: Some("Write".into()), value: writers },
    ]);
    entries.extend(frame_readers(emitter));
    entries.extend(forget_entry(emitter));
    entries.extend([
        Entry { key: Some("ServerHandlers".into()), value: ast.fixed("SERVER_HANDLERS") },
        Entry { key: Some("ClientHandlers".into()), value: ast.fixed("CLIENT_HANDLERS") },
        schema_hash_entry(emitter),
    ]);
    Stmt::Return(vec![ast.table(entries, TableStyle::EntryPerLine)])
}

/// `Forget`, which the runtime calls when a player leaves, where a client sends a delta event:
/// the server keeps what each player last sent of it.
fn forget_entry<'a>(emitter: &Emitter<'_, 'a>) -> Option<Entry<'a>> {
    let kept = emitter.schema.events.iter().any(|event| event.delta && event.from == Side::Client);
    kept.then(|| piece_entry(emitter, Piece::Forget))
}

fn bind<'a>(emitter: &Emitter<'_, 'a>) -> Stmt<'a> {
    let ast = emitter.ast;
    let mut codec: Vec<Entry> = STREAM_FUNCTIONS.map(|piece| piece_entry(emitter, piece)).into();
    codec.extend(frame_readers(emitter));
    codec.extend(forget_entry(emitter));
    codec.push(schema_hash_entry(emitter));
    Stmt::Call(ast.invoke("Courier.Bind", [ast.table(codec, TableStyle::EntryPerLine)]))
}

/// `function Name(...)` as `target = function(...)`, for a module that keeps its functions in
/// tables (`Storage::Tables`).
fn into_field<'a>(ast: &Ast<'a>, function: Stmt<'a>, target: ExprId) -> Stmt<'a> {
    let Stmt::Function { compile, parameters, returns, body, .. } = function else {
        panic!("only functions become fields");
    };
    Stmt::Assign(vec![target], vec![ast.function(compile, parameters, returns, body)])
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
    let mut ast = Ast::default();
    let (mut out, mut api_type) = assemble(&Emitter::new(schema, layout, &ast), options, Storage::Locals);
    // Functions kept in locals need room at the top level for all of them; failing that, they
    // go into tables, built again in the same tree.
    if !Usage::of(&ast, &[], &out).fits() {
        ast.clear();
        (out, api_type) = assemble(&Emitter::new(schema, layout, &ast), options, Storage::Tables);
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
    let mut out = vec![Stmt::Verbatim("--!strict\n--!optimize 2\n".into()), Stmt::Blank];
    if mode == Mode::Api {
        out.push(require_runtime(ast, options, ApiFile::Implementation));
        out.push(Stmt::Blank);
        out.extend(runtime_types(emitter, ApiFile::Implementation));
    }
    out.extend(declarations(emitter, mode));
    let tables = chunk_tables(emitter);
    let (code, api_type) = code(emitter, mode, storage);
    // The runtime comes before the code that uses it, but is known only once the code is made.
    out.extend(runtime(emitter, mode));
    out.extend(tables);
    out.extend(code);
    (out, api_type)
}

/// The writers, the readers and the exports.
fn code<'a>(emitter: &Emitter<'_, 'a>, mode: Mode, storage: Storage) -> (Vec<Stmt<'a>>, Option<Stmt<'a>>) {
    let ast = emitter.ast;
    let mut out = Vec::new();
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
            let written = writer(emitter, event, storage, mode);
            let name: &'a str = &emitter.schema.events[event.event].name;
            out.push(match storage {
                Storage::Tables => field(written, ast.field(ast.fixed("WRITERS"), name)),
                Storage::Locals => written,
            });
            out.push(Stmt::Blank);
        }
    }
    for channel in &emitter.layout.channels {
        out.extend(Reader::new(emitter, channel.from, mode, storage).readers(channel, field));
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
            out.extend([Stmt::Blank, bind(emitter), Stmt::Blank]);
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
    use super::{Mode, Options, Runtime, longest_function, schema_hash};
    use crate::compile_schema;
    use crate::schema::parse;

    fn hash(source: &str) -> u32 {
        schema_hash(&parse(source).expect("the schema parses"))
    }

    #[test]
    fn the_schema_hash_follows_the_schema_not_its_spelling() {
        let schema = "event Hit from Client { Damage: u8 }";
        assert_eq!(hash(schema), hash("event   Hit from Client {\n\tDamage: u8,\n}"));
        assert_ne!(hash(schema), hash("event Hit from Client { Damage: u16 }"));
        assert_ne!(hash(schema), hash("event Hit from Client unreliable { Damage: u8 }"));
        assert_ne!(hash(schema), hash("event Hit from Server { Damage: u8 }"));
    }

    #[test]
    fn the_schema_hash_is_the_crc_of_format_version_and_schema() {
        let schema = parse("event Hit from Client { Damage: u8 }").expect("the schema parses");
        let input = format!("{}\n{}\n{}", crate::layout::WIRE_FORMAT, env!("CARGO_PKG_VERSION"), schema.text());
        assert_eq!(schema_hash(&schema), crc32fast::hash(input.as_bytes()), "a new frame format changes the hash");
    }

    #[test]
    fn both_modes_export_the_schema_hash() {
        let schema = parse("event Hit from Client { Damage: u8 }").expect("the schema parses");
        let expected = format!("SchemaHash = 0x{:X},", schema_hash(&schema));
        for mode in [Mode::Codec, Mode::Api] {
            let files = compile_schema(&schema, &Options { mode, runtime: Runtime::Bundled }).expect("it compiles");
            let module = files.last().expect("a module has a file");
            assert!(module.text.contains(&expected), "{mode:?} exports `{expected}`:\n{}", module.text);
        }
    }

    #[test]
    fn only_the_functions_messages_pass_through_are_native() {
        let schema = parse(concat!(
            "event Hit from Client { Damage: u8, Names: string[] }\n",
            "event Aim from Client unreliable { Yaw: u8 }\n",
            "event Seen from Server { At: f64, Names: string[] }\n",
            "event Moved from Server unreliable { At: f64 }\n",
        ))
        .expect("the schema parses");
        for mode in [Mode::Codec, Mode::Api] {
            let files = compile_schema(&schema, &Options { mode, runtime: Runtime::Bundled }).expect("it compiles");
            let module = &files.last().expect("a module has a file").text;
            assert!(!module.contains("--!native"), "{mode:?} compiles function by function:\n{module}");
            let mut lines = module.lines().map(str::trim).peekable();
            let (mut marked, mut unmarked) = (Vec::new(), Vec::new());
            while let Some(line) = lines.next() {
                let Some(function) = lines.peek().and_then(|next| next.strip_prefix("local function ")) else {
                    continue;
                };
                let name = function.split('(').next().expect("a function has a name");
                if line == "@native" { marked.push(name) } else { unmarked.push(name) }
            }
            let readers = ["ReadReliableOnServer", "ReadUnreliableOnServer", "ReadReliableOnClient"];
            let message_functions = ["WriteHit", "WriteAim", "WriteSeen", "WriteMoved", "ReadUnreliableOnClient"];
            for name in readers.into_iter().chain(message_functions).chain(["Finish", "IsEmpty"]) {
                assert!(marked.contains(&name), "{mode:?} marks {name} native: {marked:?}");
            }
            assert!(unmarked.contains(&"NewStream"), "{mode:?} leaves stream setup interpreted: {unmarked:?}");
            if mode == Mode::Api {
                assert!(module.contains("\tFire = function("), "Fire stays interpreted:\n{module}");
                for loops in ["FireAll", "FireExcept", "FireList"] {
                    let marked = format!("\t{loops} = @native function(");
                    assert!(module.contains(&marked), "{loops} loops over players natively:\n{module}");
                }
            }
        }
    }

    #[test]
    fn the_longest_function_counts_its_lines() {
        let text = "local function A()\n\tif x then\n\t\ty()\n\tend\nend\n\nlocal B = (function()\n\treturn {\n\t\tC = function() end,\n\t}\nend)()\n";
        assert_eq!(longest_function(text), 4);
    }
}
