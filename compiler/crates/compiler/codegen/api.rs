//! The typed API games call: Fire, On, Invoke and the rest for every event and function.

use super::declarations::{alias, handler_names};
use super::emitter::Emitter;
use super::luau_types::{
    Perspective, Typed, arguments, batch_parameters, call_type, function_type, handler_type, parameters, returns,
    typed_fields,
};
use super::message::{batch_writer, batch_writer_name, deliver_function, writer, writer_name};
use super::options::{Mode, Storage, Target};
use super::pieces::{Piece, stream_position};
use crate::layout::{EventLayout, Remote};
use crate::luau::builtins::{TABLE_CREATE, TABLE_PACK, TABLE_UNPACK};
use crate::luau::{
    Block, Compile, Entry, ExprId, Function, Name, Stmt, TableStyle, TypeBody, TypeField, TypedName, assign, local,
    typed_local, when, when_else,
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

    fn batch_method(self) -> &'static str {
        match self {
            Audience::All => "FireAllBatch",
            Audience::Except => "FireExceptBatch",
            Audience::List => "FireListBatch",
        }
    }
}

/// A method of an event's or function's object.
struct Method<'a> {
    key: &'static str,
    compile: Compile,
    parameters: Vec<Typed<'a>>,
    /// The Luau return type, or `None` for a method that returns nothing, which the method's
    /// type shows as `()`.
    returns: Option<String>,
    body: Block<'a>,
}

impl<'a> Method<'a> {
    /// A method compiled for the interpreter, which suits one that checks its caller and calls a
    /// native writer.
    ///
    /// Measured: such a method timed the same interpreted and native.
    fn new(key: &'static str, parameters: Vec<Typed<'a>>, returns: Option<&str>, body: Block<'a>) -> Method<'a> {
        Method { key, compile: Compile::Interpreted, parameters, returns: returns.map(str::to_string), body }
    }

    /// The method compiled natively, for one that loops over players.
    ///
    /// Measured: interpreted, `FireAll` to 16 players took a fifth longer.
    fn native(self) -> Method<'a> {
        Method { compile: Compile::Native, ..self }
    }

    fn field_type(&self) -> String {
        // A function type that returns nothing is written `-> ()`.
        let returns = self.returns.as_deref().unwrap_or("()");
        format!("{}: {}", self.key, function_type(&self.parameters, returns))
    }
}

/// An event's or function's object in the `API` table, and its Luau type.
struct Object {
    value: ExprId,
    ty: String,
}

/// Builds the objects of the `API` table of `side`'s module, each with only the methods that
/// side calls: the sender's `Fire` or `Invoke`, the receiver's `On` and `AddMiddleware`.
struct Api<'f, 'e, 'a> {
    emitter: &'f Emitter<'e, 'a>,
    side: Side,
}

/// Every event that is not a reply. Replies complete invokes instead of reaching a handler.
pub(crate) fn received<'e, 'a>(emitter: &'e Emitter<'_, 'a>) -> impl Iterator<Item = &'e EventLayout> {
    emitter.layout.events().map(|(_, event)| event).filter(|event| !matches!(event.role, Role::Reply(_)))
}

/// The argument field names of `event` as a one-line Luau string array, or `None` when it has
/// no fields.
fn field_names_table<'a>(emitter: &Emitter<'_, 'a>, event: &EventLayout) -> Option<ExprId> {
    let fields = arguments(&emitter.schema.events[event.event]);
    if fields.is_empty() {
        return None;
    }
    let ast = emitter.ast;
    let entries: Vec<Entry> =
        fields.iter().map(|field| Entry { key: None, value: ast.string(field.name.as_ref()) }).collect();
    Some(ast.table(entries, TableStyle::OneLine))
}

/// Calls `MakeEvent("Name")` or `MakeEvent("Name", { "Field", ... })`.
fn make_event_call<'a>(emitter: &Emitter<'_, 'a>, event: &EventLayout) -> ExprId {
    let ast = emitter.ast;
    let name = ast.string(emitter.schema.events[event.event].name.as_ref());
    match field_names_table(emitter, event) {
        Some(fields) => ast.invoke("MakeEvent", [name, fields]),
        None => ast.invoke("MakeEvent", [name]),
    }
}

/// Calls `Receiver("Name")` or `Receiver("Name", { "Field", ... })`.
fn receiver_call<'a>(emitter: &Emitter<'_, 'a>, event: &EventLayout, with_fields: bool) -> ExprId {
    let ast = emitter.ast;
    let name = ast.string(emitter.schema.events[event.event].name.as_ref());
    match if with_fields { field_names_table(emitter, event) } else { None } {
        Some(fields) => ast.invoke("Receiver", [name, fields]),
        None => ast.invoke("Receiver", [name]),
    }
}

/// Shared `MakeEvent(Name, Fields?)` helper that builds a `Courier.Event` record with generic
/// pack/unpack closures from the event's field name list.
fn make_event_helper<'a>(emitter: &Emitter<'_, 'a>) -> Stmt<'a> {
    let ast = emitter.ast;
    let fields = ast.fixed("Fields");
    let count = ast.fixed("Count");
    let index = ast.fixed("Index");
    let args = ast.fixed("Args");
    let values = ast.fixed("Values");

    let empty_pack = ast.function(
        Compile::Interpreted,
        Vec::new(),
        Some("{ [string]: unknown }".into()),
        vec![Stmt::Return(vec![ast.table(Vec::new(), TableStyle::OneLine)])],
    );
    let empty_unpack = ast.function(Compile::Interpreted, Vec::new(), None, Vec::new());
    let empty_branch = when(
        ast.eq(fields, ast.nil()),
        vec![Stmt::Return(vec![ast.invoke("Courier.Event", [ast.fixed("Name"), empty_pack, empty_unpack])])],
    );

    let pack_loop = Stmt::For {
        variable: Name::Fixed("Index"),
        from: ast.number(1),
        to: count,
        body: vec![assign(ast.index(args, ast.index(fields, index)), ast.index(values, index))],
    };
    let pack = Function::new(
        Compile::Interpreted,
        Vec::new(),
        Some("{ [string]: unknown }".into()),
        vec![
            typed_local(Name::Fixed("Args"), "{ [string]: unknown }", ast.table(Vec::new(), TableStyle::OneLine)),
            local(Name::Fixed("Values"), ast.invoke(TABLE_PACK, [ast.vararg()])),
            pack_loop,
            Stmt::Return(vec![args]),
        ],
    )
    .with_vararg();

    let unpack_loop = Stmt::For {
        variable: Name::Fixed("Index"),
        from: ast.number(1),
        to: count,
        body: vec![assign(ast.index(values, index), ast.index(args, ast.index(fields, index)))],
    };
    let unpack = ast.function(
        Compile::Interpreted,
        vec![TypedName::new(Name::Fixed("Args"), "{ [string]: unknown }")],
        None,
        vec![
            typed_local(Name::Fixed("Values"), "{ unknown }", ast.invoke(TABLE_CREATE, [count])),
            unpack_loop,
            Stmt::Return(vec![ast.invoke(TABLE_UNPACK, [values, ast.number(1), count])]),
        ],
    );

    let body = vec![
        empty_branch,
        local(Name::Fixed("Count"), ast.length(fields)),
        Stmt::Return(vec![ast.invoke("Courier.Event", [ast.fixed("Name"), ast.function_value(pack), unpack])]),
    ];
    Stmt::Function {
        name: Name::Fixed("MakeEvent"),
        function: Function::new(
            Compile::Interpreted,
            vec![TypedName::new(Name::Fixed("Name"), "string"), TypedName::new(Name::Fixed("Fields"), "{ string }?")],
            Some("Courier.Event".into()),
            body,
        ),
    }
}

/// Shared `Receiver(Name, Fields?)` helper that builds `{ On, AddMiddleware }` for any received
/// event or function instead of emitting per-event closures.
fn receiver_helper<'a>(emitter: &Emitter<'_, 'a>, side: Side) -> Stmt<'a> {
    let ast = emitter.ast;
    let name = ast.fixed("Name");
    let handlers = ast.fixed("Handlers");
    let handler = ast.fixed("Handler");
    let slot = || ast.index(handlers, name);

    let disconnect = ast.function(
        Compile::Interpreted,
        Vec::new(),
        None,
        vec![when(ast.eq(slot(), handler), vec![assign(slot(), ast.nil())])],
    );
    let on = ast.function(
        Compile::Interpreted,
        vec![TypedName::new(Name::Fixed("Handler"), "any")],
        Some("() -> ()".into()),
        vec![assign(slot(), handler), Stmt::Return(vec![disconnect])],
    );

    let record = ast.fixed("Record");
    let events_slot = ast.index(ast.fixed("EVENTS"), name);
    let add_middleware = ast.function(
        Compile::Interpreted,
        vec![TypedName::new(Name::Fixed("Middleware"), "any")],
        Some("() -> ()".into()),
        vec![
            local(Name::Fixed("Record"), events_slot),
            when(
                ast.eq(record, ast.nil()),
                vec![assign(record, ast.invoke("MakeEvent", [name, ast.fixed("Fields")])), assign(events_slot, record)],
            ),
            Stmt::Return(vec![ast.method(record, "AddMiddleware", [ast.fixed("Middleware")])]),
        ],
    );

    let body = vec![
        typed_local(Name::Fixed("Handlers"), "any", ast.fixed(handler_names(side.other()).table)),
        Stmt::Return(vec![ast.table(
            vec![
                Entry { key: Some("On".into()), value: on },
                Entry { key: Some("AddMiddleware".into()), value: add_middleware },
            ],
            TableStyle::EntryPerLine,
        )]),
    ];
    Stmt::Function {
        name: Name::Fixed("Receiver"),
        function: Function::new(
            Compile::Interpreted,
            vec![TypedName::new(Name::Fixed("Name"), "string"), TypedName::new(Name::Fixed("Fields"), "{ string }?")],
            Some("any".into()),
            body,
        ),
    }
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
        ast.run(ast.call(ast.name(writer_name(self.emitter, event)), all))
    }

    fn write_batch_call(&self, event: &EventLayout, stream: ExprId) -> Stmt<'a> {
        let ast = self.emitter.ast;
        let fields = &self.emitter.schema.events[event.event].fields;
        let mut all = vec![stream, ast.fixed("Count")];
        all.extend(self.names(fields));
        ast.run(ast.call(ast.name(batch_writer_name(self.emitter, event)), all))
    }

    /// The remote the event's messages go out on.
    fn remote(&self, event: &EventLayout) -> Remote {
        Remote::of(&self.emitter.schema.events[event.event])
    }

    /// The remote's index in a player's or the client's streams.
    fn stream_index(&self, remote: Remote) -> ExprId {
        self.emitter.ast.number(stream_position(remote))
    }

    /// The client's stream for `remote`, which the runtime makes when the module binds.
    fn client_stream(&self, remote: Remote) -> ExprId {
        self.emitter.ast.index(self.emitter.ast.fixed("CLIENT_STREAMS"), self.stream_index(remote))
    }

    fn player_stream(&self, streams: ExprId, remote: Remote) -> ExprId {
        self.emitter.ast.index(streams, self.stream_index(remote))
    }

    /// The Luau type of a received event's or function's `{ On, AddMiddleware }` object.
    fn receiver_type(&self, event: &EventLayout) -> String {
        let declared = &self.emitter.schema.events[event.event];
        let handler = handler_type(self.emitter.schema, declared, Mode::Api).expect("a received event has a handler");
        let on_type = function_type(&[Typed::new("Handler", handler)], "() -> ()");
        let middleware = Typed::new("Middleware", format!("(Call: Call<\"{}\">) -> ()", declared.name));
        let middleware_type = function_type(&[middleware], "() -> ()");
        format!("{{ On: {on_type}, AddMiddleware: {middleware_type} }}")
    }

    /// `API.AddMiddleware`: adds a middleware to every event `RECEIVED` names, through the
    /// event's own `AddMiddleware`, which makes a message's record. A function's object has its
    /// request's name.
    fn add_everywhere(&self) -> ExprId {
        let ast = self.emitter.ast;
        let parameters = vec![TypedName::new(Name::Fixed("Middleware"), "(Call: Calls) -> ()")];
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
            body: vec![ast.run(ast.call(ast.index(removers, index), []))],
        };
        let body = vec![
            typed_local(Name::Fixed("Removers"), "{ () -> () }", ast.table([], TableStyle::OneLine)),
            add,
            Stmt::Return(vec![self.closure(Vec::new(), None, vec![remove])]),
        ];
        self.closure(parameters, Some("() -> ()"), body)
    }

    /// Writes the event to the local `Streams`, one player's streams.
    fn write_to_streams(&self, event: &EventLayout) -> Stmt<'a> {
        let fields = &self.emitter.schema.events[event.event].fields;
        let stream = self.player_stream(self.emitter.ast.fixed("Streams"), self.remote(event));
        self.write_call(event, stream, self.names(fields))
    }

    /// The body of `Fire`: writes the event to one player's streams, if the player has any.
    fn fire_one(&self, event: &EventLayout) -> Block<'a> {
        let ast = self.emitter.ast;
        vec![
            local(Name::Fixed("Streams"), ast.index(ast.fixed("PLAYER_STREAMS"), ast.fixed("Recipient"))),
            when(ast.eq(ast.fixed("Streams"), ast.nil()), vec![Stmt::Return(Vec::new())]),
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

    /// The body of a method that fires to several players. An event with no tails, or a delta
    /// event, is written to each player's streams (a delta event against what that player last
    /// got). Any other event is written once and its bytes appended to each player's stream,
    /// unless there are few players.
    fn fire_many(&self, event: &EventLayout, audience: Audience) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let each_write = self.each_player(audience, self.write_to_streams(event));
        if emitter.layout.tails(event.node).is_empty() || emitter.schema.events[event.event].is_delta() {
            return vec![each_write];
        }
        let mut body = vec![when(self.is_few(audience), vec![each_write, Stmt::Return(Vec::new())])];
        let remote_index = self.stream_index(self.remote(event));
        let first = ast.index(ast.index(ast.fixed("STREAM_LIST"), ast.number(1)), remote_index);
        body.push(local(Name::Fixed("Scratch"), self.emitter.call(Piece::Broadcast, [first])));
        body.push(self.write_call(event, ast.fixed("Scratch"), self.names(&emitter.schema.events[event.event].fields)));
        let stream = self.player_stream(ast.fixed("Streams"), self.remote(event));
        let append = ast.run(self.emitter.call(Piece::AppendTo, [stream, ast.fixed("Scratch")]));
        body.push(self.each_player(audience, append));
        body
    }

    /// Writes a batch of the event to the local `Streams`, one player's streams.
    fn write_batch_to_streams(&self, event: &EventLayout) -> Stmt<'a> {
        let stream = self.player_stream(self.emitter.ast.fixed("Streams"), self.remote(event));
        self.write_batch_call(event, stream)
    }

    /// The body of `FireBatch`: writes a batch of the event to one player's streams, if present.
    fn fire_batch_one(&self, event: &EventLayout) -> Block<'a> {
        let ast = self.emitter.ast;
        vec![
            local(Name::Fixed("Streams"), ast.index(ast.fixed("PLAYER_STREAMS"), ast.fixed("Recipient"))),
            when(ast.eq(ast.fixed("Streams"), ast.nil()), vec![Stmt::Return(Vec::new())]),
            self.write_batch_to_streams(event),
        ]
    }

    /// `Fire` to one player, `FireAll`, `FireExcept` and `FireList` (plus batch variants for `@batch`).
    fn server_fires(&self, event: &EventLayout, typed: Vec<Typed<'a>>) -> Vec<Method<'a>> {
        let with = |first: Typed<'a>, rest: &[Typed<'a>]| {
            let mut all = vec![first];
            all.extend(rest.iter().cloned());
            all
        };
        let many = |audience: Audience, parameters| {
            Method::new(audience.method(), parameters, None, self.fire_many(event, audience)).native()
        };
        let mut methods = vec![
            Method::new("Fire", with(Typed::new("Recipient", "Player"), &typed), None, self.fire_one(event)),
            many(Audience::All, typed.clone()),
            many(Audience::Except, with(Typed::new("Except", "Player"), &typed)),
            many(Audience::List, with(Typed::new("Recipients", "{ Player }"), &typed)),
        ];
        if self.emitter.schema.events[event.event].batch {
            let batch_typed = batch_parameters(self.emitter.schema, &self.emitter.schema.events[event.event].fields);
            let many_batch = |audience: Audience, parameters| {
                let deliver = self.write_batch_to_streams(event);
                Method::new(audience.batch_method(), parameters, None, vec![self.each_player(audience, deliver)])
                    .native()
            };
            methods.extend([
                Method::new(
                    "FireBatch",
                    with(Typed::new("Recipient", "Player"), &batch_typed),
                    None,
                    self.fire_batch_one(event),
                ),
                many_batch(Audience::All, batch_typed.clone()),
                many_batch(Audience::Except, with(Typed::new("Except", "Player"), &batch_typed)),
                many_batch(Audience::List, with(Typed::new("Recipients", "{ Player }"), &batch_typed)),
            ]);
        }
        methods
    }

    /// The methods that send a message.
    fn fires(&self, event: &EventLayout) -> Vec<Method<'a>> {
        let emitter = self.emitter;
        let declared = &emitter.schema.events[event.event];
        let typed = typed_fields(emitter.schema, &declared.fields, Perspective::Sender);
        if declared.from == Side::Server {
            return self.server_fires(event, typed);
        }
        let body = vec![self.write_call(event, self.client_stream(self.remote(event)), self.names(&declared.fields))];
        let mut methods = vec![Method::new("Fire", typed, None, body)];
        if declared.batch {
            let batch_body = vec![self.write_batch_call(event, self.client_stream(self.remote(event)))];
            methods.push(Method::new(
                "FireBatch",
                batch_parameters(emitter.schema, &declared.fields),
                None,
                batch_body,
            ));
        }
        methods
    }

    fn event_object(&self, event: &EventLayout) -> Object {
        let declared = &self.emitter.schema.events[event.event];
        if declared.from != self.side {
            return Object { value: receiver_call(self.emitter, event, true), ty: self.receiver_type(event) };
        }
        let mut prelude = vec![writer(self.emitter, event, Storage::Locals, Mode::Api)];
        if declared.batch {
            prelude.push(batch_writer(self.emitter, event, Storage::Locals, Mode::Api));
        }
        self.object(prelude, self.fires(event))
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
            Side::Server => vec![local(Name::Fixed("Stream"), self.client_stream(Remote::Reliable))],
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
        ];
        let target = ast.field(ast.field(ast.fixed("EVENTS"), self.event_name(request)), "Reply");
        let function = Function::new(Compile::Interpreted, parameters, None, body).with_vararg();
        assign(target, ast.function_value(function))
    }

    /// A function's object: `Invoke` on the side that calls it, which writes the request; `On`
    /// and `AddMiddleware` on the side that answers it with the reply.
    fn function_object(&self, request: &EventLayout, reply: &EventLayout, function: FunctionId) -> Object {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let declared = &emitter.schema.events[request.event];
        if declared.from != self.side {
            let body = vec![
                writer(emitter, reply, Storage::Locals, Mode::Api),
                self.reply(request, reply),
                Stmt::Return(vec![receiver_call(emitter, request, false)]),
            ];
            return Object {
                value: ast.call(self.closure(Vec::new(), None, body), []),
                ty: self.receiver_type(request),
            };
        }
        let argument_fields = arguments(declared);
        let typed = typed_fields(emitter.schema, argument_fields, Perspective::Sender);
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
        let invoke =
            Method::new("Invoke", parameters, Some(&future), vec![Stmt::Return(vec![ast.cast(invoked, "any")])]);
        self.object(vec![writer(emitter, request, Storage::Locals, Mode::Api)], vec![invoke])
    }
}

/// The `Calls` type, one call per event `handled` names, and `Call<Name>`, the call of one of
/// them; nothing when it names none.
pub(crate) fn middleware_types<'e, 'a: 'e>(
    emitter: &Emitter<'_, 'a>,
    handled: impl Iterator<Item = &'e EventLayout>,
) -> Vec<Stmt<'a>> {
    let calls: Vec<String> =
        handled.map(|event| call_type(emitter.schema, &emitter.schema.events[event.event])).collect();
    if calls.is_empty() {
        return Vec::new();
    }
    let union = TypeBody::Inline(calls.join("\n\t| ").into());
    let pick = TypeBody::Inline("PickCall<Calls, N>".into());
    vec![
        Stmt::Verbatim(PICK_CALL.into()),
        Stmt::Blank,
        Stmt::TypeAlias { name: "Calls".into(), generics: "", body: union },
        Stmt::TypeAlias { name: "Call".into(), generics: "<N>", body: pick },
        Stmt::Blank,
    ]
}

/// The events `side` handles: those the other side sends, except replies.
pub(crate) fn received_on<'e, 'a>(emitter: &'e Emitter<'_, 'a>, side: Side) -> impl Iterator<Item = &'e EventLayout> {
    received(emitter).filter(move |event| Target::Api(side).reads(emitter.schema.events[event.event].from))
}

/// The names of the events `side` receives, which `API.AddMiddleware` adds to. The table holds
/// names because `API.AddMiddleware` only looks each event up by name.
fn received_here<'a>(emitter: &Emitter<'_, 'a>, side: Side) -> ExprId {
    let ast = emitter.ast;
    let entries: Vec<Entry> = received_on(emitter, side)
        .map(|event| Entry { key: None, value: ast.string(emitter.schema.events[event.event].name.as_ref()) })
        .collect();
    ast.table(entries, TableStyle::EntryPerLine)
}

/// The runtime values `side`'s API uses, as locals, and the `EVENTS` records of the functions
/// it answers.
pub(crate) fn bindings<'a>(emitter: &Emitter<'_, 'a>, side: Side) -> Block<'a> {
    let ast = emitter.ast;
    let from_runtime =
        |name: &'static str, field: &'static str| local(Name::Fixed(name), ast.field(ast.fixed("Courier"), field));
    let sends = |role: fn(&Role) -> bool| {
        emitter.layout.events().any(|(channel, event)| channel.from == side && role(&event.role))
    };
    let mut out = Vec::new();
    match side {
        Side::Server if sends(|_| true) => {
            out.push(from_runtime("PLAYER_STREAMS", "PlayerStreams"));
            if sends(|role| *role == Role::Message) {
                out.push(from_runtime("PLAYER_LIST", "PlayerList"));
                out.push(from_runtime("STREAM_LIST", "StreamList"));
            }
        }
        Side::Client if sends(|_| true) => out.push(from_runtime("CLIENT_STREAMS", "ClientStreams")),
        Side::Server | Side::Client => {}
    }
    if sends(|role| matches!(role, Role::Request(_))) {
        out.push(from_runtime("INVOKE", "Invoke"));
        out.push(from_runtime("COMPLETE", "Complete"));
    }
    let messages = received_on(emitter, side)
        .filter(|event| event.role == Role::Message && !emitter.schema.events[event.event].sync);
    let mut delivers: Vec<(&'static str, &'static str)> =
        messages.map(|event| deliver_function(emitter.schema.events[event.event].fields.len())).collect();
    delivers.sort_unstable();
    delivers.dedup();
    for (name, field) in delivers {
        out.push(from_runtime(name, field));
    }
    if received_on(emitter, side).any(|event| event.role == Role::Message) {
        out.push(from_runtime("UNHANDLED", "Unhandled"));
    }
    // A side that receives nothing has no records and no middleware to add.
    if received_on(emitter, side).next().is_some() {
        out.push(make_event_helper(emitter));
        // Only functions' records are made here; a message's is made by its first middleware.
        let events = received_on(emitter, side).filter(|event| event.role != Role::Message).map(|event| {
            let name: &'a str = &emitter.schema.events[event.event].name;
            Entry { key: Some(name.into()), value: make_event_call(emitter, event) }
        });
        let table = ast.table(events.collect::<Vec<_>>(), TableStyle::EntryPerLine);
        out.push(typed_local(Name::Fixed("EVENTS"), "{ [string]: Courier.Event }", table));
        out.push(local(Name::Fixed("RECEIVED"), received_here(emitter, side)));
        out.push(receiver_helper(emitter, side));
    }
    out.push(Stmt::Blank);
    out
}

/// The `API` table: its type, and the statements that build it.
pub(crate) struct ApiTable<'a> {
    pub alias: Stmt<'a>,
    pub statements: Block<'a>,
}

/// The `Api` type of `side`'s module, and the statements that build its `API` table.
pub(crate) fn api<'a>(emitter: &Emitter<'_, 'a>, side: Side) -> ApiTable<'a> {
    let api = Api { emitter, side };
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
    if received_on(emitter, side).next().is_some() {
        entries.push(assign(emitter.ast.field(emitter.ast.fixed("API"), "AddMiddleware"), api.add_everywhere()));
        types.push(TypeField {
            name: "AddMiddleware".into(),
            ty: "(Middleware: (Call: Calls) -> ()) -> () -> ()".into(),
        });
    }
    let api_alias = alias("Api", "", TypeBody::Fields(types));
    let mut statements = vec![typed_local(
        Name::Fixed("API"),
        "Api",
        emitter.ast.cast(emitter.ast.table(Vec::new(), TableStyle::OneLine), "any"),
    )];
    statements.extend(entries);
    ApiTable { alias: api_alias, statements }
}
