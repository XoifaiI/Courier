//! Puts a whole module together: the declarations, the runtime pieces the schema needs, every
//! writer and reader, and the exports.
//!
//! In `Mode::Codec` that is one file with no runtime to require. In `Mode::Api` it is a module
//! for each side, `Server.luau` and `Client.luau`, beside an `init.luau` that holds the public
//! types and requires the module of the side it runs on. A side's module holds the writers of
//! what it sends and the readers of what it receives, so neither side loads the other's code.

use super::api::{ApiTable, api, bindings, middleware_types};
use super::declarations::{alias, declarations, handler_names, lookup_tables, schema_types};
use super::emitter::Emitter;
use super::message::{ChannelNames, Reader, chunk_tables, writer, writer_name};
use super::options::{ApiFile, Mode, Options, Runtime, Storage, Target};
use super::pieces::{Piece, PieceSettings, declare, read_pad};
use crate::Error;
use crate::layout::{Layout, WIRE_FORMAT};
use crate::luau::builtins::REQUIRE;
use crate::luau::limits::{self, MAX_LOCALS, Oversized, Usage};
use crate::luau::{Ast, Entry, ExprId, Name, Stmt, TableStyle, TypeBody, local, print, typed_local};
use crate::schema::{Schema, Side};

/// The most lines a module may have and still be type checked. A longer module is marked
/// `--!nocheck`, because Luau's type checker is slow on very large code.
const MAX_CHECKED_LINES: usize = 10_000;
/// The most lines a function may have, found by `longest_function`, and still have its module
/// type checked. A module with a longer function is marked `--!nocheck` like a long module.
const MAX_CHECKED_FUNCTION: usize = 1_000;

/// The runtime functions a stream's owner calls itself. `SetOnFull` too, where the module's
/// code writes into streams (`Pieces::fills_streams`).
const STREAM_FUNCTIONS: [Piece; 3] = [Piece::NewStream, Piece::IsEmpty, Piece::Finish];

/// A module's statements, and in `Api` mode the `Api` type that `init.luau` declares.
struct Module<'a> {
    statements: Vec<Stmt<'a>>,
    api_type: Option<Stmt<'a>>,
}

/// A file of an API module. Its path is relative to the module's folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    pub path: &'static str,
    pub text: String,
}

/// What `generate` makes for each `Mode`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Generated {
    /// `Mode::Codec`: the text of one file, which the caller places.
    Codec(String),
    /// `Mode::Api`: `init.luau` and a file for each side, in the module's folder.
    Module(Vec<File>),
}

/// The runtime pieces the module's code used, after all of it is made.
fn runtime_pieces<'a>(emitter: &Emitter<'_, 'a>, target: Target) -> Vec<Stmt<'a>> {
    let layout = emitter.layout;
    let max_id_bits = layout.channels.iter().map(|channel| channel.ids.bits()).max().unwrap_or(1);
    let settings = PieceSettings {
        // The bits a writer may reach past its cursor: a 32-bit write from a cursor up to 7 bits
        // into its byte, and the id of a message, which is written with the head.
        gap: 32 + 7 + max_id_bits,
        read_pad: read_pad(layout),
        // A runtime function a writer calls is one level further from the sender.
        sender: target.mode().sender_level() + 1,
        delta: emitter.schema.events.iter().any(|event| event.is_delta()),
    };
    let mut out = declare(emitter.ast, emitter.used_pieces(), &settings);
    out.push(Stmt::Blank);
    out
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

/// What both modes export: the functions a stream's owner calls itself, the frame reader of
/// each channel the module reads, `Forget` and the schema hash. A codec returns them beside its
/// writers and handler tables, and a side's API module hands them to the runtime's `Bind`, with
/// its `Side`, by which `Bind` tells a server's module from a client's.
fn runtime_exports<'a>(emitter: &Emitter<'_, 'a>, target: Target) -> Vec<Entry<'a>> {
    let ast = emitter.ast;
    let mut entries: Vec<Entry> = Vec::new();
    if let Target::Api(side) = target {
        let name = match side {
            Side::Server => "Server",
            Side::Client => "Client",
        };
        entries.push(Entry { key: Some("Side".into()), value: ast.string(name) });
    }
    entries.extend(STREAM_FUNCTIONS.map(|piece| piece_entry(emitter, piece)));
    if emitter.used_pieces().fills_streams() {
        entries.push(piece_entry(emitter, Piece::SetOnFull));
    }
    for channel in emitter.layout.channels.iter().filter(|channel| target.reads(channel.from)) {
        let reader = ChannelNames::of(channel).reader;
        entries.push(Entry { key: Some(reader.into()), value: ast.fixed(reader) });
    }
    // `Forget`, which the runtime calls when a player leaves, where a client sends a delta
    // event: the server keeps what each player last sent of it.
    let forgets = emitter.schema.events.iter().any(|event| event.is_delta() && event.from == Side::Client);
    if forgets && target.reads(Side::Client) {
        entries.push(piece_entry(emitter, Piece::Forget));
    }
    entries.push(Entry { key: Some("SchemaHash".into()), value: ast.hex(schema_hash(emitter.schema).into()) });
    entries
}

/// The table a codec returns: the runtime exports, `Append`, the writers and the handler tables.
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
    let mut entries = runtime_exports(emitter, Target::Codec);
    let [from_client, from_server] = [Side::Client, Side::Server].map(handler_names);
    entries.extend([
        // The sender's code calls `AppendTo` directly, as it calls a writer, so it is exported as
        // it is, not wrapped in another function.
        Entry { key: Some("Append".into()), value: emitter.piece(Piece::AppendTo) },
        Entry { key: Some("Write".into()), value: writers },
        Entry { key: Some(from_client.type_name.into()), value: ast.fixed(from_client.table) },
        Entry { key: Some(from_server.type_name.into()), value: ast.fixed(from_server.table) },
    ]);
    Stmt::Return(vec![ast.table(entries, TableStyle::EntryPerLine)])
}

/// `Courier.Bind(...)`, given the runtime exports of `side`'s module.
fn bind_to_runtime<'a>(emitter: &Emitter<'_, 'a>, side: Side) -> Stmt<'a> {
    let codec = emitter.ast.table(runtime_exports(emitter, Target::Api(side)), TableStyle::EntryPerLine);
    emitter.ast.run(emitter.ast.invoke("Courier.Bind", [codec]))
}

/// `function Name(...)` as `target = function(...)`, for a module that keeps its functions in
/// tables (`Storage::Tables`).
fn into_field<'a>(ast: &Ast<'a>, function: Stmt<'a>, target: ExprId) -> Stmt<'a> {
    let Stmt::Function { function, .. } = function else {
        panic!("only functions become fields");
    };
    Stmt::Assign(vec![target], vec![ast.function_value(function)])
}

/// `local Courier = require(...)`, with the path the options give the runtime.
fn require_runtime<'a>(ast: &Ast<'a>, options: &'a Options, file: ApiFile) -> Stmt<'a> {
    let path = match (&options.runtime, file) {
        (Runtime::Bundled, ApiFile::Init) => ast.string("@self/Courier"),
        (Runtime::Bundled, ApiFile::Side) => ast.string("./Courier"),
        (Runtime::Expression(expression), _) => ast.fixed(expression),
    };
    local(Name::Fixed("Courier"), ast.invoke(REQUIRE, [path]))
}

/// The `Future` alias and the middleware types.
fn runtime_types<'a>(emitter: &Emitter<'_, 'a>, file: ApiFile) -> Vec<Stmt<'a>> {
    let mut out = vec![alias("Future", "<T...>", TypeBody::Inline("Courier.Future<T...>".into())), Stmt::Blank];
    out.extend(middleware_types(emitter, file));
    out
}

/// The file of a side's API module, and its name in a require from `init.luau`.
struct SideFile {
    path: &'static str,
    require: &'static str,
}

impl SideFile {
    fn of(side: Side) -> SideFile {
        match side {
            Side::Server => SideFile { path: "Server.luau", require: "@self/Server" },
            Side::Client => SideFile { path: "Client.luau", require: "@self/Client" },
        }
    }
}

/// `init.luau`: the public types, and the module of the side it runs on returned as the `Api`
/// type.
fn init_file<'a>(schema: &'a Schema<'a>, layout: &Layout<'a>, options: &'a Options, api_type: Stmt<'a>) -> String {
    let ast = Ast::default();
    let emitter = Emitter::new(schema, layout, &ast);
    let what = "The schema's API: its types, and the module of the side it runs on returned as Api";
    let mut out = vec![opening("--!strict\n", what), Stmt::Blank, require_runtime(&ast, options, ApiFile::Init)];
    let [server, client] =
        [Side::Server, Side::Client].map(|side| ast.invoke(REQUIRE, [ast.string(SideFile::of(side).require)]));
    let implementation = ast.if_else(ast.field(ast.fixed("Courier"), "IsServer"), server, client);
    out.push(local(Name::Fixed("Implementation"), implementation));
    out.push(Stmt::Blank);
    out.extend(runtime_types(&emitter, ApiFile::Init));
    out.extend(schema_types(schema));
    out.push(api_type);
    out.push(Stmt::Blank);
    out.push(Stmt::Return(vec![ast.cast(ast.cast(ast.fixed("Implementation"), "any"), "Api")]));
    print(&ast.finish(), &out)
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

/// The tables a module declares to hold its functions, when it keeps them in tables
/// (`Storage::Tables`): the readers', and in a codec the writers' too.
fn function_tables<'a>(emitter: &Emitter<'_, 'a>, target: Target, storage: Storage) -> Vec<Stmt<'a>> {
    let ast = emitter.ast;
    if storage == Storage::Locals {
        return Vec::new();
    }
    let mut out = vec![typed_local(Name::Fixed("READERS"), "{ [string]: any }", ast.table([], TableStyle::OneLine))];
    if target == Target::Codec {
        out.push(typed_local(Name::Fixed("WRITERS"), "{ [string]: any }", ast.table([], TableStyle::OneLine)));
    }
    out.push(Stmt::Blank);
    out
}

/// The readers of every channel the module reads.
fn read_channels<'a>(emitter: &Emitter<'_, 'a>, target: Target, storage: Storage) -> Vec<Stmt<'a>> {
    let mut out = Vec::new();
    for channel in emitter.layout.channels.iter().filter(|channel| target.reads(channel.from)) {
        let reader = Reader::new(emitter, channel.from, target.mode(), storage);
        out.extend(reader.readers(channel, |function, target| into_field(emitter.ast, function, target)));
    }
    out
}

/// The writers of every event, the readers of every channel, and the exports.
fn codec_code<'a>(emitter: &Emitter<'_, 'a>, storage: Storage) -> Module<'a> {
    let ast = emitter.ast;
    let mut out = function_tables(emitter, Target::Codec, storage);
    for (_, event) in emitter.layout.events() {
        let written = writer(emitter, event, storage, Mode::Codec);
        let name: &'a str = &emitter.schema.events[event.event].name;
        out.push(match storage {
            Storage::Tables => into_field(ast, written, ast.field(ast.fixed("WRITERS"), name)),
            Storage::Locals => written,
        });
        out.push(Stmt::Blank);
    }
    out.extend(read_channels(emitter, Target::Codec, storage));
    out.push(codec_exports(emitter, storage));
    Module { statements: out, api_type: None }
}

/// The code of `side`'s API module: those of what it sends and receives, and the `API` table.
fn api_code<'a>(emitter: &Emitter<'_, 'a>, side: Side, storage: Storage) -> Module<'a> {
    let ast = emitter.ast;
    let target = Target::Api(side);
    let mut out = function_tables(emitter, target, storage);
    out.extend(bindings(emitter, side));
    out.extend(read_channels(emitter, target, storage));
    let ApiTable { alias, statements } = api(emitter, side);
    out.extend([alias.clone(), Stmt::Blank]);
    out.extend(statements);
    out.extend([Stmt::Blank, bind_to_runtime(emitter, side), Stmt::Blank]);
    out.push(Stmt::Return(vec![ast.fixed("API")]));
    Module { statements: out, api_type: Some(alias) }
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

/// What a generated file's header says after its first line: where the file comes from, and the layout
/// of a stream, which the runtime pieces and the writers all read by the `HEADER_` names.
const STREAM_LAYOUT: &str = "
\tMade by the Courier compiler from a schema: change the schema and compile again rather than
\tediting this file

\tA stream is a buffer that holds a header of six 32-bit words, then the bits of the messages
\twritten so far, and the bytes of their strings and buffers, which grow down from its end. The
\twords, by name:
\t\tHEADER_CURSOR     the bit where the next message starts; HEADER_BITS in an empty stream
\t\tHEADER_LIMIT      the bit a message may not reach: 4 bytes before the end while the stream has
\t\t                  no string bytes, otherwise Top * 8 - GAP
\t\tHEADER_TOP        the byte where the string bytes begin, which the writers hold as Top
\t\tHEADER_INSTANCES  how many Instances the stream's list holds
\t\tHEADER_MARK       0, or 1 + the bit, counted from the header's end, where the padding of the
\t\t                  first padded list or aligned float starts, which the writers hold as Mark
\t\tHEADER_END        the stream's length in bytes, which costs less to read than buffer.len
\tAppending a stream to another moves the Lead bits before its Mark to the other's cursor, and
\tcopies the Rest, the bits after that padding, whole from the next byte boundary
";

/// The pragmas and the header block that open a generated file, saying what it is.
fn opening(pragmas: &str, what: &str) -> Stmt<'static> {
    let header = format!("{pragmas}\n--[=[\n\t{what}\n{STREAM_LAYOUT}--]=]\n");
    Stmt::Verbatim(header.into())
}

/// The whole module: its header, the declarations, the runtime pieces and the code.
fn assemble<'a>(emitter: &Emitter<'_, 'a>, options: &'a Options, storage: Storage, target: Target) -> Module<'a> {
    let what = match target {
        Target::Codec => "Codec: writes the schema's messages into streams and reads them from frames",
        Target::Api(Side::Server) => "Server: the schema's events and functions as the server sends and receives them",
        Target::Api(Side::Client) => "Client: the schema's events and functions as a client sends and receives them",
    };
    let mut out = vec![
        opening(
            "--!strict
--!optimize 2
",
            what,
        ),
        Stmt::Blank,
    ];
    if matches!(target, Target::Api(_)) {
        out.push(require_runtime(emitter.ast, options, ApiFile::Side));
        out.push(Stmt::Blank);
        out.extend(runtime_types(emitter, ApiFile::Side));
    }
    out.extend(declarations(emitter, target));
    let tables = chunk_tables(emitter);
    let module = match target {
        Target::Codec => codec_code(emitter, storage),
        Target::Api(side) => api_code(emitter, side, storage),
    };
    // The runtime and the name tables come before the code that uses them, but are known only
    // once the code is made.
    out.extend(runtime_pieces(emitter, target));
    out.extend(lookup_tables(emitter));
    out.extend(tables);
    out.extend(module.statements);
    Module { statements: out, api_type: module.api_type }
}

/// A module printed: its text, and in `Api` mode the `Api` type that `init.luau` declares.
struct Printed<'a> {
    text: String,
    api_type: Option<Stmt<'a>>,
}

/// The text of one generated module: the codec's one file, or a side's API module.
fn generate_module<'a>(
    schema: &'a Schema<'a>,
    layout: &Layout<'a>,
    options: &'a Options,
    target: Target,
) -> Result<Printed<'a>, Error> {
    let mut ast = Ast::default();
    let mut module = assemble(&Emitter::new(schema, layout, &ast), options, Storage::Locals, target);
    // Functions kept in locals need room at the top level for all of them; failing that, they
    // go into tables, built again in the same tree.
    if !Usage::of(&ast, &[], &module.statements).fits() {
        ast.clear();
        module = assemble(&Emitter::new(schema, layout, &ast), options, Storage::Tables, target);
    }
    if let Some(oversized) = limits::check(&ast, &module.statements).into_iter().next() {
        return Err(too_large(oversized));
    }
    let mut text = print(&ast.finish(), &module.statements);
    let lines = text.bytes().filter(|&byte| byte == b'\n').count();
    if lines > MAX_CHECKED_LINES || longest_function(&text) > MAX_CHECKED_FUNCTION {
        // The size is known only after printing, so the pragma is patched into the text. Untyped,
        // Luau's lint takes a writer's `return Overflow(...)` for a value returned on one path
        // only, which the checker knows returns nothing, so that lint is turned off with it.
        text = text.replacen(
            "--!strict",
            "--!nocheck
--!nolint ImplicitReturn",
            1,
        );
    }
    Ok(Printed { text, api_type: module.api_type })
}

/// The Luau of a laid out schema.
pub fn generate(schema: &Schema, layout: &Layout, options: &Options) -> Result<Generated, Error> {
    if options.mode == Mode::Codec {
        return Ok(Generated::Codec(generate_module(schema, layout, options, Target::Codec)?.text));
    }
    let server = generate_module(schema, layout, options, Target::Api(Side::Server))?;
    let client = generate_module(schema, layout, options, Target::Api(Side::Client))?;
    let api_type = server.api_type.expect("an API module has the Api type");
    Ok(Generated::Module(vec![
        File { path: "init.luau", text: init_file(schema, layout, options, api_type) },
        File { path: SideFile::of(Side::Server).path, text: server.text },
        File { path: SideFile::of(Side::Client).path, text: client.text },
    ]))
}

#[cfg(test)]
mod tests {
    use super::{File, Generated, Mode, Options, Runtime, longest_function, schema_hash};
    use crate::compile_schema;
    use crate::schema::parse;

    /// The files of `schema` in `mode`; a codec's one file is named `Codec.luau` here.
    fn compiled(schema: &crate::schema::Schema, mode: Mode) -> Vec<File> {
        let options = Options { mode, runtime: Runtime::Bundled };
        match compile_schema(schema, &options).expect("it compiles") {
            Generated::Codec(text) => vec![File { path: "Codec.luau", text }],
            Generated::Module(files) => files,
        }
    }

    /// The files of an API module.
    fn module_files(schema: &crate::schema::Schema, options: &Options) -> Vec<File> {
        match compile_schema(schema, options).expect("it compiles") {
            Generated::Module(files) => files,
            Generated::Codec(_) => panic!("a codec is one file, not a module"),
        }
    }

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
            for module in compiled(&schema, mode).iter().filter(|file| file.path != "init.luau") {
                assert!(module.text.contains(&expected), "{mode:?} exports `{expected}`:\n{}", module.text);
            }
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
            let files = compiled(&schema, mode);
            let modules: Vec<&str> =
                files.iter().filter(|file| file.path != "init.luau").map(|file| file.text.as_str()).collect();
            let module = &modules.concat();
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
    fn each_side_holds_only_the_code_of_what_it_sends_and_receives() {
        let schema = parse(concat!(
            "event Hit from Client { Damage: u8, Names: string[] }\n",
            "event Seen from Server { At: f64, Names: string[] }\n",
            "function Ask from Server { Question: u8 } -> { Answer: u8 }\n",
        ))
        .expect("the schema parses");
        let options = Options { mode: Mode::Api, runtime: Runtime::Bundled };
        let files = module_files(&schema, &options);
        let paths: Vec<&str> = files.iter().map(|file| file.path).collect();
        assert_eq!(paths, ["init.luau", "Server.luau", "Client.luau"]);
        let text = |path: &str| &files.iter().find(|file| file.path == path).expect("the file is written").text;
        let chooses = "if Courier.IsServer then require(\"@self/Server\") else require(\"@self/Client\")";
        assert!(text("init.luau").contains(chooses), "init.luau requires its side's module:\n{}", text("init.luau"));
        let server = ["WriteSeen", "WriteAsk(", "ReadReliableOnServer", "Broadcast"];
        let client = ["WriteHit", "WriteAskReply", "ReadReliableOnClient", "CLIENT_STREAMS"];
        for (module, holds, lacks) in [(text("Server.luau"), server, client), (text("Client.luau"), client, server)] {
            for name in holds {
                assert!(module.contains(name), "has {name}:\n{module}");
            }
            for name in lacks {
                assert!(!module.contains(name), "has no {name}:\n{module}");
            }
            assert!(!module.contains("IS_SERVER"), "checks no side at run time:\n{module}");
        }
    }

    #[test]
    fn only_the_server_checks_the_values_it_reads() {
        let fields = "{ Hp: int(0..200), Speed: f32, Names: string(..20)[..10] }";
        let text = format!("event Up from Client {fields}\nevent Down from Server {fields}\n");
        let schema = parse(&text).expect("the schema parses");
        let options = Options { mode: Mode::Api, runtime: Runtime::Bundled };
        let files = module_files(&schema, &options);
        let reader = |path: &str, name: &str| {
            let text = &files.iter().find(|file| file.path == path).expect("the file is written").text;
            let start = text.find(&format!("local function {name}(")).expect("the reader is written");
            let length = text[start..].find("\nend\n").expect("the reader ends");
            text[start..start + length].to_string()
        };
        let checks = ["> 200", "math.max("];
        let server = reader("Server.luau", "ReadUp");
        let client = reader("Client.luau", "ReadDown");
        for check in checks {
            assert!(server.contains(check), "the server checks with {check}:\n{server}");
            assert!(!client.contains(check), "the client trusts the server, with no {check}:\n{client}");
        }
        assert!(client.contains("if ByteCursor < H"), "the client checks its strings stay in the frame:\n{client}");
    }

    #[test]
    fn the_longest_function_counts_its_lines() {
        let text = "local function A()\n\tif x then\n\t\ty()\n\tend\nend\n\nlocal B = (function()\n\treturn {\n\t\tC = function() end,\n\t}\nend)()\n";
        assert_eq!(longest_function(text), 4);
    }
}
