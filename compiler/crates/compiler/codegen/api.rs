//! The typed API games call: Fire, On, Invoke and the rest for every event and function.

use super::emitter::Emitter;
use super::luau_types::{
    Perspective, Typed, arguments, call_type, fields_typed, handler_type, luau_type, parameters, returns,
};
use super::message::{handlers_table, writer, writer_name};
use super::module::{ApiFile, Mode, Storage};
use super::pieces::Piece;
use crate::layout::{EventLayout, Remote};
use crate::luau::builtins::ERROR;
use crate::luau::{Block, Entry, ExprId, Name, Parameter, Stmt, TableStyle, TypeBody, assign, local, when};
use crate::schema::{CALL_ID, ERROR_REASON, Field, FunctionId, RESULT_ERROR, RESULT_OK, Role, Side, UNION_TAG};

/// The type function behind `Call<"Name">`: the call type of the event with that name.
const PICK_CALL: &str = concat!(
    "type function PickCall(Union: type, Name: type)\n",
    "\tlocal Variants = if Union:is(\"union\") then Union:components() else { Union }\n",
    "\tfor _, Variant in Variants do\n",
    "\t\tif Variant:readproperty(types.singleton(\"Name\")) == Name then\n",
    "\t\t\treturn Variant\n",
    "\t\tend\n",
    "\tend\n",
    "\tif Name:is(\"singleton\") then\n",
    "\t\terror(`no event is named {Name:value()}`)\n",
    "\tend\n",
    "\terror(\"Call takes an event's name in quotes\")\n",
    "end\n",
);

/// The players a server method fires an event to.
#[derive(Debug, Clone, Copy)]
enum Audience {
    All,
    Except,
    List,
}

impl Audience {
    fn method(self) -> &'static str {
        match self {
            Audience::All => "FireAll",
            Audience::Except => "FireExcept",
            Audience::List => "FireList",
        }
    }
}

/// A method of an event's or function's object.
struct Method<'a> {
    key: &'static str,
    parameters: Vec<Typed<'a>>,
    returns: String,
    body: Block<'a>,
}

impl<'a> Method<'a> {
    fn new(key: &'static str, parameters: Vec<Typed<'a>>, returns: &str, body: Block<'a>) -> Method<'a> {
        Method { key, parameters, returns: returns.to_string(), body }
    }

    fn field_type(&self) -> String {
        let returns = if self.returns.is_empty() { "()" } else { &self.returns };
        let parameters: Vec<String> =
            self.parameters.iter().map(|typed| format!("{}: {}", typed.name, typed.ty)).collect();
        format!("{}: ({}) -> {returns}", self.key, parameters.join(", "))
    }
}

struct Api<'f, 'e, 'a> {
    emitter: &'f Emitter<'e, 'a>,
}

impl<'a> Api<'_, '_, 'a> {
    fn event_name(&self, event: &EventLayout) -> &'a str {
        &self.emitter.schema.events[event.event].name
    }

    fn closure(&self, parameters: Vec<Parameter<'a>>, returns: &str, body: Block<'a>) -> ExprId {
        self.emitter.ast.function(parameters, returns.to_string(), body)
    }

    /// An object as `(function() <prelude> return { <methods> } end)()`, so the prelude's
    /// locals stay its own, and the object's Luau type.
    fn object(&self, prelude: Block<'a>, methods: Vec<Method<'a>>) -> (ExprId, String) {
        let ast = self.emitter.ast;
        let types: Vec<String> = methods.iter().map(Method::field_type).collect();
        let entries: Vec<Entry> = methods
            .into_iter()
            .map(|method| Entry {
                key: Some(method.key.into()),
                value: self.closure(parameters(&method.parameters), &method.returns, method.body),
            })
            .collect();
        let mut body = prelude;
        body.push(Stmt::Return(vec![ast.table(entries, TableStyle::EntryPerLine)]));
        (ast.call(self.closure(Vec::new(), "", body), []), format!("{{ {} }}", types.join(", ")))
    }

    fn names(&self, fields: &'a [Field<'a>]) -> Vec<ExprId> {
        fields.iter().map(|field| self.emitter.ast.name(Name::Field(&field.name))).collect()
    }

    fn write_call(&self, event: &EventLayout, stream: ExprId, arguments: Vec<ExprId>) -> Stmt<'a> {
        let ast = self.emitter.ast;
        let mut all = vec![stream];
        all.extend(arguments);
        Stmt::Call(ast.call(ast.name(writer_name(self.emitter, event)), all))
    }

    /// Raises that `what` may only be used on `side`.
    fn wrong_side(&self, what: &str, side: Side) -> Stmt<'a> {
        let ast = self.emitter.ast;
        let side = match side {
            Side::Server => "server",
            Side::Client => "client",
        };
        let message = format!("{what} is {side} only");
        Stmt::Call(ast.invoke(ERROR, [ast.string(message), ast.number(2)]))
    }

    /// Raises unless the code runs on `side`.
    fn expect_side(&self, what: &str, side: Side) -> Stmt<'a> {
        let ast = self.emitter.ast;
        let wrong = match side {
            Side::Server => ast.not(ast.fixed("IS_SERVER")),
            Side::Client => ast.fixed("IS_SERVER"),
        };
        when(wrong, vec![self.wrong_side(what, side)])
    }

    /// The remote the event's messages go out on.
    fn remote(&self, event: &EventLayout) -> Remote {
        Remote::of(&self.emitter.schema.events[event.event])
    }

    /// The remote's index in a player's or the client's streams.
    fn stream_index(&self, remote: Remote) -> ExprId {
        let index = match remote {
            Remote::Reliable => 1,
            Remote::Unreliable => 2,
        };
        self.emitter.ast.number(index)
    }

    /// The client's stream for `remote`, as the local `Stream`; on the server there is none,
    /// and `what` raises.
    fn client_stream(&self, what: &str, remote: Remote) -> Block<'a> {
        let ast = self.emitter.ast;
        vec![
            local(Name::Fixed("Stream"), ast.index(ast.fixed("CLIENT_STREAMS"), self.stream_index(remote))),
            when(ast.eq(ast.fixed("Stream"), ast.nil()), vec![self.wrong_side(what, Side::Client)]),
        ]
    }

    fn player_stream(&self, streams: ExprId, remote: Remote) -> ExprId {
        self.emitter.ast.index(streams, self.stream_index(remote))
    }

    /// `On(Handler)`: sets the event's handler and returns a function that removes it.
    fn on(&self, event: &EventLayout, label: &str, receiver: Side, handler: String) -> Method<'a> {
        let ast = self.emitter.ast;
        let slot = || ast.field(ast.fixed(handlers_table(receiver.other())), self.event_name(event));
        let disconnect = self.closure(
            Vec::new(),
            "",
            vec![when(ast.eq(slot(), ast.fixed("Handler")), vec![assign(slot(), ast.nil())])],
        );
        let body = vec![
            self.expect_side(&format!("{label}.On"), receiver),
            assign(slot(), ast.fixed("Handler")),
            Stmt::Return(vec![disconnect]),
        ];
        Method::new("On", vec![Typed::new("Handler", handler)], "() -> ()", body)
    }

    fn add_middleware(&self, event: &EventLayout, label: &str, receiver: Side) -> Method<'a> {
        let ast = self.emitter.ast;
        let record = ast.field(ast.fixed("EVENTS"), self.event_name(event));
        let body = vec![
            self.expect_side(&format!("{label}.AddMiddleware"), receiver),
            Stmt::Return(vec![ast.method(record, "AddMiddleware", [ast.fixed("Middleware")])]),
        ];
        let call = call_type(self.emitter.schema, &self.emitter.schema.events[event.event]);
        Method::new("AddMiddleware", vec![Typed::new("Middleware", format!("(Call: {call}) -> ()"))], "() -> ()", body)
    }

    /// `API.AddMiddleware`: adds a middleware to every event `RECEIVED` names.
    fn add_everywhere(&self) -> ExprId {
        let ast = self.emitter.ast;
        let removers = ast.fixed("Removers");
        let index = ast.fixed("Index");
        let event = ast.index(ast.fixed("EVENTS"), ast.fixed("Name"));
        let added = ast.method(event, "AddMiddleware", [ast.fixed("Middleware")]);
        let add = Stmt::ForIn(
            vec![Name::Fixed("Index"), Name::Fixed("Name")],
            vec![ast.fixed("RECEIVED")],
            vec![assign(ast.index(removers, index), added)],
        );
        let remove = Stmt::For(
            Name::Fixed("Index"),
            ast.number(1),
            ast.length(removers),
            vec![Stmt::Call(ast.call(ast.index(removers, index), []))],
        );
        let body = vec![
            Stmt::Local(Name::Fixed("Removers"), Some("{ () -> () }".into()), Some(ast.table([], TableStyle::OneLine))),
            add,
            Stmt::Return(vec![self.closure(Vec::new(), "", vec![remove])]),
        ];
        let parameters = vec![Parameter::new(Name::Fixed("Middleware"), "(Call: Calls) -> ()")];
        self.closure(parameters, "() -> ()", body)
    }

    /// The methods that send a message.
    fn fires(&self, event: &EventLayout) -> Vec<Method<'a>> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let declared = &emitter.schema.events[event.event];
        let typed = fields_typed(emitter.schema, &declared.fields, Perspective::Sender);
        if declared.from == Side::Server {
            return self.server_fires(event, typed);
        }
        let label = self.event_name(event);
        let mut body = self.client_stream(&format!("{label}.Fire"), self.remote(event));
        body.push(self.write_call(event, ast.fixed("Stream"), self.names(&declared.fields)));
        vec![Method::new("Fire", typed, "", body)]
    }

    /// `Fire` to one player, `FireAll`, `FireExcept` and `FireList`. A message with tails sent
    /// to several players is written once to a scratch stream and appended to each player's.
    fn server_fires(&self, event: &EventLayout, typed: Vec<Typed<'a>>) -> Vec<Method<'a>> {
        let with = |first: Typed<'a>| {
            let mut all = vec![first];
            all.extend(typed.iter().cloned());
            all
        };
        let many = |audience: Audience, parameters| {
            Method::new(audience.method(), parameters, "", self.fire_many(event, audience))
        };
        vec![
            Method::new("Fire", with(Typed::new("Recipient", "Player")), "", self.fire_one(event)),
            many(Audience::All, typed.clone()),
            many(Audience::Except, with(Typed::new("Except", "Player"))),
            many(Audience::List, with(Typed::new("Recipients", "{ Player }"))),
        ]
    }

    /// Writes the event to the streams of `Streams`, a player's.
    fn write_to_streams(&self, event: &EventLayout) -> Stmt<'a> {
        let fields = &self.emitter.schema.events[event.event].fields;
        let stream = self.player_stream(self.emitter.ast.fixed("Streams"), self.remote(event));
        self.write_call(event, stream, self.names(fields))
    }

    /// The body of `Fire`: writes the event to one player's streams.
    fn fire_one(&self, event: &EventLayout) -> Block<'a> {
        let ast = self.emitter.ast;
        let label = self.event_name(event);
        vec![
            local(Name::Fixed("Streams"), ast.index(ast.fixed("PLAYER_STREAMS"), ast.fixed("Recipient"))),
            when(
                ast.eq(ast.fixed("Streams"), ast.nil()),
                vec![self.expect_side(&format!("{label}.Fire"), Side::Server), Stmt::Return(Vec::new())],
            ),
            self.write_to_streams(event),
        ]
    }

    /// The body of a method that fires to several players. An event with tails is written
    /// once and its bytes appended to each player's stream, unless there are few players.
    fn fire_many(&self, event: &EventLayout, audience: Audience) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let label = self.event_name(event);
        let mut body = vec![self.expect_side(&format!("{label}.{}", audience.method()), Side::Server)];
        if emitter.layout.tails(event.node).is_empty() {
            body.push(self.each_player(audience, self.write_to_streams(event)));
            return body;
        }
        let each_write = self.each_player(audience, self.write_to_streams(event));
        body.push(when(self.is_few(audience), vec![each_write, Stmt::Return(Vec::new())]));
        let kind = self.stream_index(self.remote(event));
        let first = ast.index(ast.index(ast.fixed("STREAM_LIST"), ast.number(1)), kind);
        body.push(local(Name::Fixed("Scratch"), self.emitter.call(Piece::Broadcast, [first])));
        body.push(self.write_call(event, ast.fixed("Scratch"), self.names(&emitter.schema.events[event.event].fields)));
        let stream = self.player_stream(ast.fixed("Streams"), self.remote(event));
        let append = Stmt::Call(self.emitter.call(Piece::AppendTo, [stream, ast.fixed("Scratch")]));
        body.push(self.each_player(audience, append));
        body
    }

    /// A loop that sets `Streams` to each player's streams in turn and runs `deliver`.
    fn each_player(&self, audience: Audience, deliver: Stmt<'a>) -> Stmt<'a> {
        let ast = self.emitter.ast;
        let index = || ast.fixed("Index");
        let streams_at = || local(Name::Fixed("Streams"), ast.index(ast.fixed("STREAM_LIST"), index()));
        let (list, body) = match audience {
            Audience::All => ("STREAM_LIST", vec![streams_at(), deliver]),
            Audience::Except => (
                "PLAYER_LIST",
                vec![when(
                    ast.ne(ast.index(ast.fixed("PLAYER_LIST"), index()), ast.fixed("Except")),
                    vec![streams_at(), deliver],
                )],
            ),
            Audience::List => {
                let recipient = ast.index(ast.fixed("Recipients"), index());
                (
                    "Recipients",
                    vec![
                        local(Name::Fixed("Streams"), ast.index(ast.fixed("PLAYER_STREAMS"), recipient)),
                        when(ast.fixed("Streams"), vec![deliver]),
                    ],
                )
            }
        };
        Stmt::For(Name::Fixed("Index"), ast.number(1), ast.length(ast.fixed(list)), body)
    }

    /// Whether so few players receive the event that writing it to each is cheaper than
    /// writing it once and copying.
    fn is_few(&self, audience: Audience) -> ExprId {
        let ast = self.emitter.ast;
        let below = |list: &'static str, count: u32| ast.lt(ast.length(ast.fixed(list)), ast.number(count));
        match audience {
            Audience::All => below("STREAM_LIST", 2),
            Audience::Except => below("PLAYER_LIST", 3),
            Audience::List => ast.or(below("Recipients", 2), below("STREAM_LIST", 1)),
        }
    }

    fn event_object(&self, event: &EventLayout) -> (ExprId, String) {
        let declared = &self.emitter.schema.events[event.event];
        let receiver = declared.from.other();
        let handler = handler_type(self.emitter.schema, declared, Mode::Api).expect("a message has a handler");
        let mut methods = self.fires(event);
        methods.push(self.on(event, &declared.name, receiver, handler));
        methods.push(self.add_middleware(event, &declared.name, receiver));
        self.object(vec![writer(self.emitter, event, Storage::Locals, Mode::Api)], methods)
    }

    /// The function that answers an invoke: the handler's results, or the error it raised,
    /// written as the reply event.
    fn reply(&self, request: &EventLayout, reply: &EventLayout, function: FunctionId) -> Stmt<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let results = &emitter.schema.function(function).results;
        let mut body = match emitter.schema.events[request.event].from {
            Side::Client => vec![
                local(
                    Name::Fixed("Streams"),
                    ast.index(ast.fixed("PLAYER_STREAMS"), ast.cast(ast.fixed("Peer"), "Player")),
                ),
                when(ast.eq(ast.fixed("Streams"), ast.nil()), vec![Stmt::Return(Vec::new())]),
                local(Name::Fixed("Stream"), self.player_stream(ast.fixed("Streams"), Remote::Reliable)),
            ],
            Side::Server => {
                vec![local(
                    Name::Fixed("Stream"),
                    ast.index(ast.fixed("CLIENT_STREAMS"), self.stream_index(Remote::Reliable)),
                )]
            }
        };
        let union = |variant: &'a str, fields: Vec<Entry<'a>>| {
            let mut entries = vec![Entry { key: Some(UNION_TAG.into()), value: ast.string(variant) }];
            entries.extend(fields);
            ast.table(entries, TableStyle::OneLine)
        };
        let mut succeeded = Vec::new();
        if !results.is_empty() {
            let names = results.iter().map(|field| Name::Field(&field.name)).collect();
            succeeded.push(Stmt::Locals(names, None, ast.vararg()));
        }
        let fields = results
            .iter()
            .map(|field| Entry { key: Some(field.name.as_ref().into()), value: ast.name(Name::Field(&field.name)) });
        succeeded.push(self.write_call(
            reply,
            ast.fixed("Stream"),
            vec![ast.fixed(CALL_ID), union(RESULT_OK, fields.collect())],
        ));
        let reason = vec![Entry { key: Some(ERROR_REASON.into()), value: ast.vararg() }];
        let failed =
            vec![self.write_call(reply, ast.fixed("Stream"), vec![ast.fixed(CALL_ID), union(RESULT_ERROR, reason)])];
        body.push(Stmt::If(vec![(ast.fixed("Success"), succeeded)], Some(failed)));
        let parameters = vec![
            Parameter::new(Name::Fixed("Peer"), "Player?"),
            Parameter::new(Name::Fixed(CALL_ID), "number"),
            Parameter::new(Name::Fixed("Success"), "boolean"),
            Parameter::vararg(),
        ];
        let target = ast.field(ast.field(ast.fixed("EVENTS"), self.event_name(request)), "Reply");
        assign(target, self.closure(parameters, "", body))
    }

    fn function_object(&self, request: &EventLayout, reply: &EventLayout, function: FunctionId) -> (ExprId, String) {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let declared = &emitter.schema.events[request.event];
        let label: &str = &emitter.schema.function(function).name;
        let arguments = &declared.fields[1..];
        let typed = fields_typed(emitter.schema, arguments, Perspective::Sender);
        let future = format!(
            "Future<{}>",
            returns(emitter.schema, &emitter.schema.function(function).results, Perspective::Receiver)
        );
        let send = |stream: ExprId| {
            let mut all = vec![ast.fixed(CALL_ID)];
            all.extend(self.names(arguments));
            let parameters = vec![Parameter::new(Name::Fixed(CALL_ID), "number")];
            self.closure(parameters, "", vec![self.write_call(request, stream, all)])
        };
        let (invoke_parameters, invoke_body) = if declared.from == Side::Client {
            let mut body = self.client_stream(&format!("{label}.Invoke"), Remote::Reliable);
            let invoked = ast.invoke("INVOKE", [ast.nil(), send(ast.fixed("Stream"))]);
            body.push(Stmt::Return(vec![ast.cast(invoked, "any")]));
            (typed, body)
        } else {
            let mut all = vec![Typed::new("Recipient", "Player")];
            all.extend(typed);
            let stream =
                self.player_stream(ast.index(ast.fixed("PLAYER_STREAMS"), ast.fixed("Recipient")), Remote::Reliable);
            let invoked = ast.invoke("INVOKE", [ast.fixed("Recipient"), send(stream)]);
            let body = vec![
                self.expect_side(&format!("{label}.Invoke"), Side::Server),
                Stmt::Return(vec![ast.cast(invoked, "any")]),
            ];
            (all, body)
        };
        let receiver = declared.from.other();
        let handler = handler_type(emitter.schema, declared, Mode::Api).expect("a request has a handler");
        let methods = vec![
            Method::new("Invoke", invoke_parameters, &future, invoke_body),
            self.on(request, label, receiver, handler),
            self.add_middleware(request, label, receiver),
        ];
        let prelude = vec![
            writer(emitter, request, Storage::Locals, Mode::Api),
            writer(emitter, reply, Storage::Locals, Mode::Api),
            self.reply(request, reply, function),
        ];
        self.object(prelude, methods)
    }
}

/// The events a side handles: all but replies, which complete invokes instead.
fn received<'e, 'a>(emitter: &'e Emitter<'_, 'a>) -> impl Iterator<Item = &'e EventLayout> {
    emitter.layout.events().map(|(_, event)| event).filter(|event| !matches!(event.role, Role::Reply(_)))
}

/// The `Calls` type, one call per handled event, and in `init.luau` the `Call<Name>` type.
pub fn middleware_types<'a>(emitter: &Emitter<'_, 'a>, file: ApiFile) -> Vec<Stmt<'a>> {
    let calls: Vec<String> =
        received(emitter).map(|event| call_type(emitter.schema, &emitter.schema.events[event.event])).collect();
    if calls.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    if file == ApiFile::Init {
        out.extend([Stmt::Verbatim(PICK_CALL.into()), Stmt::Blank]);
    }
    let union = TypeBody::Inline(calls.join("\n\t| ").into());
    out.push(Stmt::TypeAlias { name: "Calls".into(), generics: "", body: union });
    if file == ApiFile::Init {
        let pick = TypeBody::Inline("PickCall<Calls, N>".into());
        out.push(Stmt::TypeAlias { name: "Call".into(), generics: "<N>", body: pick });
    }
    out.push(Stmt::Blank);
    out
}

/// The functions an event record uses to turn the handler's arguments into a table for
/// middleware, and back.
fn pack_and_unpack<'a>(emitter: &Emitter<'_, 'a>, event: &EventLayout) -> [ExprId; 2] {
    let ast = emitter.ast;
    let fields = arguments(&emitter.schema.events[event.event]);
    let pack_parameters = fields.iter().map(|field| {
        Parameter::new(Name::Field(&field.name), luau_type(emitter.schema, field.ty, Perspective::Receiver))
    });
    let packed = fields
        .iter()
        .map(|field| Entry { key: Some(field.name.as_ref().into()), value: ast.name(Name::Field(&field.name)) });
    let pack = ast.function(
        pack_parameters.collect(),
        String::new(),
        vec![Stmt::Return(vec![ast.table(packed.collect::<Vec<_>>(), TableStyle::OneLine)])],
    );
    let unpacked = fields.iter().map(|field| ast.field(ast.fixed("Args"), &field.name)).collect();
    let unpack_parameters = vec![Parameter::new(Name::Fixed("Args"), "{ [string]: unknown }")];
    let unpack = ast.function(unpack_parameters, String::new(), vec![Stmt::Return(unpacked)]);
    [pack, unpack]
}

/// The runtime values the API uses, as locals, and the `EVENTS` records.
pub fn bindings<'a>(emitter: &Emitter<'_, 'a>) -> Block<'a> {
    let ast = emitter.ast;
    let from_runtime =
        |name: &'static str, field: &'static str| local(Name::Fixed(name), ast.field(ast.fixed("Courier"), field));
    let sends = |from: Side, role: fn(&Role) -> bool| {
        emitter.layout.events().any(|(channel, event)| channel.from == from && role(&event.role))
    };
    let mut out = vec![from_runtime("IS_SERVER", "IsServer")];
    if sends(Side::Server, |_| true) {
        out.push(from_runtime("PLAYER_STREAMS", "PlayerStreams"));
    }
    if sends(Side::Server, |role| *role == Role::Message) {
        out.push(from_runtime("PLAYER_LIST", "PlayerList"));
        out.push(from_runtime("STREAM_LIST", "StreamList"));
    }
    if sends(Side::Client, |_| true) {
        out.push(from_runtime("CLIENT_STREAMS", "ClientStreams"));
    }
    if !emitter.schema.functions.is_empty() {
        out.push(from_runtime("INVOKE", "Invoke"));
        out.push(from_runtime("COMPLETE", "Complete"));
    }
    let events = received(emitter).map(|event| {
        let name: &'a str = &emitter.schema.events[event.event].name;
        let [pack, unpack] = pack_and_unpack(emitter, event);
        let record = ast.invoke("Courier.Event", [ast.string(name), pack, unpack]);
        Entry { key: Some(name.into()), value: record }
    });
    out.push(local(Name::Fixed("EVENTS"), ast.table(events.collect::<Vec<_>>(), TableStyle::EntryPerLine)));
    if received(emitter).next().is_some() {
        out.push(local(Name::Fixed("RECEIVED"), received_here(emitter)));
    }
    out.push(Stmt::Blank);
    out
}

/// The names of the events this side receives, which `API.AddMiddleware` adds to: those the
/// other side sends. Names rather than the events themselves, as a list of constants is
/// built with the least code.
fn received_here<'a>(emitter: &Emitter<'_, 'a>) -> ExprId {
    let ast = emitter.ast;
    let sent_from = |side: Side| {
        let entries: Vec<Entry> = received(emitter)
            .map(|event| &emitter.schema.events[event.event])
            .filter(|declared| declared.from == side)
            .map(|declared| Entry { key: None, value: ast.string(declared.name.as_ref()) })
            .collect();
        ast.table(entries, TableStyle::EntryPerLine)
    };
    ast.if_else(ast.fixed("IS_SERVER"), sent_from(Side::Client), sent_from(Side::Server))
}

/// The `Api` type, and the statements that build the `API` table.
pub fn api<'a>(emitter: &Emitter<'_, 'a>) -> (Stmt<'a>, Vec<Stmt<'a>>) {
    let api = Api { emitter };
    let mut entries = Vec::new();
    let mut types = Vec::new();
    for (_, event) in emitter.layout.events() {
        let (key, (value, ty)): (&'a str, _) = match event.role {
            Role::Message => (&emitter.schema.events[event.event].name, api.event_object(event)),
            Role::Request(function) => {
                let (_, reply) = emitter
                    .layout
                    .events()
                    .find(|(_, other)| other.role == Role::Reply(function))
                    .expect("every request has a reply");
                (&emitter.schema.function(function).name, api.function_object(event, reply, function))
            }
            Role::Reply(_) => continue,
        };
        entries.push(assign(emitter.ast.field(emitter.ast.fixed("API"), key), value));
        types.push((key.into(), ty.into()));
    }
    if received(emitter).next().is_some() {
        entries.push(assign(emitter.ast.field(emitter.ast.fixed("API"), "AddMiddleware"), api.add_everywhere()));
        types.push(("AddMiddleware".into(), "(Middleware: (Call: Calls) -> ()) -> () -> ()".into()));
    }
    let alias = Stmt::TypeAlias { name: "Api".into(), generics: "", body: TypeBody::Fields(types) };
    let mut table = vec![Stmt::Local(
        Name::Fixed("API"),
        Some("Api".into()),
        Some(emitter.ast.cast(emitter.ast.table(Vec::new(), TableStyle::OneLine), "any")),
    )];
    table.extend(entries);
    (alias, table)
}
