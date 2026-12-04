//! The typed API games call: Fire, On, Invoke and the rest for every event and function.

use super::declarations::handler_names;
use super::emitter::Emitter;
use super::luau_types::{
    Perspective, Typed, arguments, call_type, fields_typed, handler_type, luau_type, parameters, returns,
};
use super::message::{writer, writer_name};
use super::options::{ApiFile, Mode, Storage};
use super::pieces::Piece;
use crate::layout::{EventLayout, Remote};
use crate::luau::builtins::ERROR;
use crate::luau::{
    Block, Compile, Entry, ExprId, Name, Stmt, TableStyle, TypeBody, TypeField, TypedName, assign, local, when,
    when_else,
};
use crate::schema::{CALL_ID, Field, FunctionId, Role, Side};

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
    compile: Compile,
    parameters: Vec<Typed<'a>>,
    /// The Luau return type, or `None` to leave it to Luau, which sees a method that returns
    /// nothing.
    returns: Option<String>,
    body: Block<'a>,
}

impl<'a> Method<'a> {
    /// A method left to the interpreter: one that checks its caller and calls a native writer
    /// times the same either way.
    fn new(key: &'static str, parameters: Vec<Typed<'a>>, returns: Option<&str>, body: Block<'a>) -> Method<'a> {
        Method { key, compile: Compile::Interpreted, parameters, returns: returns.map(str::to_string), body }
    }

    /// The method compiled natively, for one that loops over players: interpreted, `FireAll`
    /// to 16 players took a fifth longer.
    fn native(self) -> Method<'a> {
        Method { compile: Compile::Native, ..self }
    }

    fn field_type(&self) -> String {
        // A function type that returns nothing is written `-> ()`.
        let returns = self.returns.as_deref().unwrap_or("()");
        let parameters: Vec<String> =
            self.parameters.iter().map(|typed| format!("{}: {}", typed.name, typed.ty)).collect();
        format!("{}: ({}) -> {returns}", self.key, parameters.join(", "))
    }
}

/// An event's or function's object in the `API` table, and its Luau type.
struct Object {
    value: ExprId,
    ty: String,
}

/// Builds the objects of the `API` table.
struct Api<'f, 'e, 'a> {
    emitter: &'f Emitter<'e, 'a>,
}

/// The events a side handles: all but replies, which complete invokes instead.
fn received<'e, 'a>(emitter: &'e Emitter<'_, 'a>) -> impl Iterator<Item = &'e EventLayout> {
    emitter.layout.events().map(|(_, event)| event).filter(|event| !matches!(event.role, Role::Reply(_)))
}

/// The functions an event record uses to turn the handler's arguments into a table for
/// middleware, and back.
fn pack_and_unpack<'a>(emitter: &Emitter<'_, 'a>, event: &EventLayout) -> [ExprId; 2] {
    let ast = emitter.ast;
    let fields = arguments(&emitter.schema.events[event.event]);
    let pack_parameters = fields.iter().map(|field| {
        TypedName::new(Name::Field(&field.name), luau_type(emitter.schema, field.ty, Perspective::Receiver))
    });
    let packed = fields
        .iter()
        .map(|field| Entry { key: Some(field.name.as_ref().into()), value: ast.name(Name::Field(&field.name)) });
    let pack = ast.function(
        Compile::Interpreted,
        pack_parameters.collect(),
        None,
        vec![Stmt::Return(vec![ast.table(packed.collect::<Vec<_>>(), TableStyle::OneLine)])],
    );
    let unpacked = fields.iter().map(|field| ast.field(ast.fixed("Args"), &field.name)).collect();
    let unpack_parameters = vec![TypedName::new(Name::Fixed("Args"), "{ [string]: unknown }")];
    let unpack = ast.function(Compile::Interpreted, unpack_parameters, None, vec![Stmt::Return(unpacked)]);
    [pack, unpack]
}

impl<'a> Api<'_, '_, 'a> {
    fn event_name(&self, event: &EventLayout) -> &'a str {
        &self.emitter.schema.events[event.event].name
    }

    fn closure(&self, parameters: Vec<TypedName<'a>>, returns: Option<&str>, body: Block<'a>) -> ExprId {
        let returns = returns.map(|ty| ty.to_string().into());
        self.emitter.ast.function(Compile::Interpreted, parameters, returns, body)
    }

    /// An object as `(function() <prelude> return { <methods> } end)()`, so the prelude's
    /// locals stay its own, and the object's Luau type.
    fn object(&self, prelude: Block<'a>, methods: Vec<Method<'a>>) -> Object {
        let ast = self.emitter.ast;
        let types: Vec<String> = methods.iter().map(Method::field_type).collect();
        let entries: Vec<Entry> = methods
            .into_iter()
            .map(|method| {
                let returns = method.returns.map(Into::into);
                let function = ast.function(method.compile, parameters(&method.parameters), returns, method.body);
                Entry { key: Some(method.key.into()), value: function }
            })
            .collect();
        let mut body = prelude;
        body.push(Stmt::Return(vec![ast.table(entries, TableStyle::EntryPerLine)]));
        Object { value: ast.call(self.closure(Vec::new(), None, body), []), ty: format!("{{ {} }}", types.join(", ")) }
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
        let slot = || ast.field(ast.fixed(handler_names(receiver.other()).table), self.event_name(event));
        let disconnect = self.closure(
            Vec::new(),
            None,
            vec![when(ast.eq(slot(), ast.fixed("Handler")), vec![assign(slot(), ast.nil())])],
        );
        let body = vec![
            self.expect_side(&format!("{label}.On"), receiver),
            assign(slot(), ast.fixed("Handler")),
            Stmt::Return(vec![disconnect]),
        ];
        Method::new("On", vec![Typed::new("Handler", handler)], Some("() -> ()"), body)
    }

    /// `AddMiddleware(Middleware)`. A message's record, which runs its middleware, is made here
    /// the first time: until then its handler is spawned with no record, and the module holds
    /// none. A function's record answers its invokes, so `bindings` makes it.
    fn add_middleware(&self, event: &EventLayout, label: &str, receiver: Side) -> Method<'a> {
        let ast = self.emitter.ast;
        let name = self.event_name(event);
        let mut body = vec![self.expect_side(&format!("{label}.AddMiddleware"), receiver)];
        let record = if event.role == Role::Message {
            let [pack, unpack] = pack_and_unpack(self.emitter, event);
            let made = ast.invoke("Courier.Event", [ast.string(name), pack, unpack]);
            body.extend([
                local(Name::Fixed("Record"), ast.field(ast.fixed("EVENTS"), name)),
                when(
                    ast.eq(ast.fixed("Record"), ast.nil()),
                    vec![
                        assign(ast.fixed("Record"), made),
                        assign(ast.field(ast.fixed("EVENTS"), name), ast.fixed("Record")),
                    ],
                ),
            ]);
            ast.fixed("Record")
        } else {
            ast.field(ast.fixed("EVENTS"), name)
        };
        body.push(Stmt::Return(vec![ast.method(record, "AddMiddleware", [ast.fixed("Middleware")])]));
        let call = call_type(self.emitter.schema, &self.emitter.schema.events[event.event]);
        Method::new(
            "AddMiddleware",
            vec![Typed::new("Middleware", format!("(Call: {call}) -> ()"))],
            Some("() -> ()"),
            body,
        )
    }

    /// `API.AddMiddleware`: adds a middleware to every event `RECEIVED` names, through the
    /// event's own `AddMiddleware`, which makes a message's record. A function's object has its
    /// request's name.
    fn add_everywhere(&self) -> ExprId {
        let ast = self.emitter.ast;
        let removers = ast.fixed("Removers");
        let index = ast.fixed("Index");
        let object = ast.index(ast.cast(ast.fixed("API"), "any"), ast.fixed("Name"));
        let added = ast.call(ast.field(object, "AddMiddleware"), [ast.fixed("Middleware")]);
        let add = Stmt::ForIn {
            names: vec![Name::Fixed("Index"), Name::Fixed("Name")],
            values: vec![ast.fixed("RECEIVED")],
            body: vec![assign(ast.index(removers, index), added)],
        };
        let remove = Stmt::For {
            variable: Name::Fixed("Index"),
            from: ast.number(1),
            to: ast.length(removers),
            body: vec![Stmt::Call(ast.call(ast.index(removers, index), []))],
        };
        let body = vec![
            Stmt::Local {
                name: Name::Fixed("Removers"),
                ty: Some("{ () -> () }".into()),
                value: Some(ast.table([], TableStyle::OneLine)),
            },
            add,
            Stmt::Return(vec![self.closure(Vec::new(), None, vec![remove])]),
        ];
        let parameters = vec![TypedName::new(Name::Fixed("Middleware"), "(Call: Calls) -> ()")];
        self.closure(parameters, Some("() -> ()"), body)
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
        Stmt::For { variable: Name::Fixed("Index"), from: ast.number(1), to: ast.length(ast.fixed(list)), body }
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

    /// The body of a method that fires to several players. An event with tails is written
    /// once and its bytes appended to each player's stream, unless there are few players. A
    /// delta event is written to each, against what that player last got.
    fn fire_many(&self, event: &EventLayout, audience: Audience) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let label = self.event_name(event);
        let mut body = vec![self.expect_side(&format!("{label}.{}", audience.method()), Side::Server)];
        if emitter.layout.tails(event.node).is_empty() || emitter.schema.events[event.event].delta {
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

    /// `Fire` to one player, `FireAll`, `FireExcept` and `FireList`.
    fn server_fires(&self, event: &EventLayout, typed: Vec<Typed<'a>>) -> Vec<Method<'a>> {
        let with = |first: Typed<'a>| {
            let mut all = vec![first];
            all.extend(typed.iter().cloned());
            all
        };
        let many = |audience: Audience, parameters| {
            Method::new(audience.method(), parameters, None, self.fire_many(event, audience)).native()
        };
        vec![
            Method::new("Fire", with(Typed::new("Recipient", "Player")), None, self.fire_one(event)),
            many(Audience::All, typed.clone()),
            many(Audience::Except, with(Typed::new("Except", "Player"))),
            many(Audience::List, with(Typed::new("Recipients", "{ Player }"))),
        ]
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
        vec![Method::new("Fire", typed, None, body)]
    }

    fn event_object(&self, event: &EventLayout) -> Object {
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
    fn reply(&self, request: &EventLayout, reply: &EventLayout) -> Stmt<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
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
        // The writer takes the call id, Success, the reason a call failed, and the results.
        let write = |success: bool, values: Vec<ExprId>| {
            let mut arguments = vec![ast.fixed(CALL_ID), ast.boolean(success)];
            arguments.extend(values);
            vec![self.write_call(reply, ast.fixed("Stream"), arguments)]
        };
        let succeeded = write(true, vec![ast.nil(), ast.vararg()]);
        let failed = write(false, vec![ast.vararg()]);
        body.push(when_else(ast.fixed("Success"), succeeded, failed));
        let parameters = vec![
            TypedName::new(Name::Fixed("Peer"), "Player?"),
            TypedName::new(Name::Fixed(CALL_ID), "number"),
            TypedName::new(Name::Fixed("Success"), "boolean"),
            TypedName::vararg(),
        ];
        let target = ast.field(ast.field(ast.fixed("EVENTS"), self.event_name(request)), "Reply");
        assign(target, self.closure(parameters, None, body))
    }

    fn function_object(&self, request: &EventLayout, reply: &EventLayout, function: FunctionId) -> Object {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let declared = &emitter.schema.events[request.event];
        let label: &str = &emitter.schema.function(function).name;
        let argument_fields = arguments(declared);
        let typed = fields_typed(emitter.schema, argument_fields, Perspective::Sender);
        let future = format!(
            "Future<{}>",
            returns(emitter.schema, &emitter.schema.function(function).results, Perspective::Receiver)
        );
        // The runtime's Invoke writes the call into the peer's reliable stream with the writer.
        let (peer, parameters) = match declared.from {
            Side::Client => (ast.nil(), typed),
            Side::Server => {
                let mut all = vec![Typed::new("Recipient", "Player")];
                all.extend(typed);
                (ast.fixed("Recipient"), all)
            }
        };
        let mut invoke_arguments = vec![peer, ast.name(writer_name(emitter, request))];
        invoke_arguments.extend(self.names(argument_fields));
        let invoked = ast.invoke("INVOKE", invoke_arguments);
        let invoke_body = vec![
            self.expect_side(&format!("{label}.Invoke"), declared.from),
            Stmt::Return(vec![ast.cast(invoked, "any")]),
        ];
        let receiver = declared.from.other();
        let handler = handler_type(emitter.schema, declared, Mode::Api).expect("a request has a handler");
        let methods = vec![
            Method::new("Invoke", parameters, Some(&future), invoke_body),
            self.on(request, label, receiver, handler),
            self.add_middleware(request, label, receiver),
        ];
        let prelude = vec![
            writer(emitter, request, Storage::Locals, Mode::Api),
            writer(emitter, reply, Storage::Locals, Mode::Api),
            self.reply(request, reply),
        ];
        self.object(prelude, methods)
    }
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
    if received(emitter).any(|event| event.role == Role::Message) {
        out.push(from_runtime("DELIVER", "Deliver"));
    }
    // Only functions' records are made here; a message's is made by its first middleware.
    let events = received(emitter).filter(|event| event.role != Role::Message).map(|event| {
        let name: &'a str = &emitter.schema.events[event.event].name;
        let [pack, unpack] = pack_and_unpack(emitter, event);
        let record = ast.invoke("Courier.Event", [ast.string(name), pack, unpack]);
        Entry { key: Some(name.into()), value: record }
    });
    let table = ast.table(events.collect::<Vec<_>>(), TableStyle::EntryPerLine);
    out.push(Stmt::Local {
        name: Name::Fixed("EVENTS"),
        ty: Some("{ [string]: Courier.Event }".into()),
        value: Some(table),
    });
    if received(emitter).next().is_some() {
        out.push(local(Name::Fixed("RECEIVED"), received_here(emitter)));
    }
    out.push(Stmt::Blank);
    out
}

/// The `API` table: its type, and the statements that build it.
pub struct ApiTable<'a> {
    pub alias: Stmt<'a>,
    pub statements: Block<'a>,
}

/// The `Api` type, and the statements that build the `API` table.
pub fn api<'a>(emitter: &Emitter<'_, 'a>) -> ApiTable<'a> {
    let api = Api { emitter };
    let mut entries = Vec::new();
    let mut types = Vec::new();
    for (_, event) in emitter.layout.events() {
        let (key, object): (&'a str, Object) = match event.role {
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
        entries.push(assign(emitter.ast.field(emitter.ast.fixed("API"), key), object.value));
        types.push(TypeField { name: key.into(), ty: object.ty.into() });
    }
    if received(emitter).next().is_some() {
        entries.push(assign(emitter.ast.field(emitter.ast.fixed("API"), "AddMiddleware"), api.add_everywhere()));
        types.push(TypeField {
            name: "AddMiddleware".into(),
            ty: "(Middleware: (Call: Calls) -> ()) -> () -> ()".into(),
        });
    }
    let alias = Stmt::TypeAlias { name: "Api".into(), generics: "", body: TypeBody::Fields(types) };
    let mut statements = vec![Stmt::Local {
        name: Name::Fixed("API"),
        ty: Some("Api".into()),
        value: Some(emitter.ast.cast(emitter.ast.table(Vec::new(), TableStyle::OneLine), "any")),
    }];
    statements.extend(entries);
    ApiTable { alias, statements }
}
