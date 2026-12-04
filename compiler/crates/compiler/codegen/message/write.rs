//! The writer of one event: a Luau function that appends a message to a stream.
//!
//! It reads the stream header, checks the head fits, writes the head words with the event id,
//! then each tail in order, and stores the cursors back in the header. When the head does not
//! fit, a message with tails calls `Overflow`, which empties the stream through the full
//! handler and calls the writer again; a message with only a head calls `Full` and carries on
//! writing into the emptied stream. Each kind of tail is written by the module named for it.

use std::cell::OnceCell;
use std::ops::Range;

use super::delta::DeltaFields;
use super::{HeadCheck, align_cursor};
use crate::codegen::emitter::{Binding, Emitter};
use crate::codegen::luau_types::{Perspective, fields_typed, parameters};
use crate::codegen::options::{Mode, Storage};
use crate::codegen::pieces::Piece;
use crate::layout::{Codec, Count, EventLayout, Layout, LeafKind, NodeId, PathId, Tail};
use crate::luau::builtins::{ERROR, READU32, STRING_SUB, WRITEU32};
use crate::luau::{BinOp, Block, Compile, ExprId, Name, Stmt, TableStyle, TypedName, assign, local, when};
use crate::schema::{ERROR_REASON, RESULT_OK, Role, UnionId};

/// The header offsets of a stream, in bytes; the runtime's templates use the same. The last
/// word, at 20, is the stream's length, which only the templates read: `buffer.len` costs
/// four times a read.
pub(super) const HEADER_CURSOR: u32 = 0;
pub(super) const HEADER_LIMIT: u32 = 4;
pub(super) const HEADER_TOP: u32 = 8;
pub(super) const HEADER_INSTANCES: u32 = 12;
pub(super) const HEADER_MARK: u32 = 16;

/// What the writer of one event generates its code from, and the state it keeps while it does.
pub(super) struct Writer<'e, 'f, 'a> {
    pub(super) emitter: &'f Emitter<'e, 'a>,
    /// What `Overflow` is called with: the stream, this writer and its arguments.
    overflow_arguments: Vec<ExprId>,
    /// `Overflow(Stream, WriteX, ...)`: empties the full stream and calls the writer again.
    /// Made when first needed, so a writer that cannot overflow does not use `Overflow`.
    overflow_call: OnceCell<ExprId>,
    pub(super) event_name: &'a str,
    /// The level `error` blames: the code that sent the message.
    sender_level: u32,
    /// In the API, the path of a reply's result union, which the writer takes as `Success`,
    /// `Reason` and the results rather than as a table: the table took 26 ns a reply to make.
    pub(super) reply: Option<PathId>,
    mark: Mark,
    /// A delta event's fields it may leave out.
    pub(super) delta: DeltaFields<'a>,
}

/// How a message keeps the bit where its first padded list's padding starts, in the local
/// `Mark`, for the stream's header once the message is written. `Append` copies the bits
/// before it shifted and those after it a byte at a time, so the padded lists stay on bytes.
/// The header is set only by a written message: one that fails or overflows half written
/// leaves it as it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    /// The message has no padded list.
    Unpadded,
    /// The top-level list at this path is the first padded one in every message.
    At(PathId),
    /// A padded list may come first or not at all: the first one written sets `Mark`.
    First,
}

impl Mark {
    fn of(layout: &Layout, node: NodeId) -> Mark {
        let padded = |tail: &Tail| matches!(tail, Tail::Array { padded: true, .. });
        let tails = layout.tails(node);
        let Some(first) = tails.iter().position(|tail| layout.tail_holds(tail, &padded)) else {
            return Mark::Unpadded;
        };
        match tails[first] {
            Tail::Array { path, padded: true, .. } => Mark::At(path),
            _ => Mark::First,
        }
    }
}

/// Where a node is being written.
#[derive(Clone, Copy)]
pub(super) struct Context<'c> {
    /// The node's place below its event, for error messages: `Items[].` inside a list.
    pub(super) prefix: &'c str,
    /// The node starts on a byte, inside a padded array, so whole bytes are written directly.
    pub(super) aligned: bool,
}

impl Context<'_> {
    pub(super) const TOP: Context<'static> = Context { prefix: "", aligned: false };
}

/// The Luau locals that hold a node's values while it is written.
pub(super) struct WriteLocals<'a> {
    /// One per leaf: its stored number.
    pub(super) leaves: Vec<Name<'a>>,
    /// One per tail whose count is sent: that count.
    pub(super) counts: Vec<Option<Name<'a>>>,
    /// One per union tail: the union's value, cast to `any` to read its fields.
    pub(super) unions: Vec<Option<Name<'a>>>,
}

impl<'a> WriteLocals<'a> {
    pub(super) fn new(emitter: &Emitter<'_, 'a>, node: NodeId) -> WriteLocals<'a> {
        let leaves = emitter.layout.leaves(node).iter().map(|_| emitter.temp('V')).collect();
        let tails = emitter.layout.tails(node);
        let counts = tails
            .iter()
            .map(|tail| match tail {
                Tail::Array { count, .. } | Tail::Map { count, .. } | Tail::Bytes { count, .. } => {
                    (!matches!(count, Count::Fixed(_))).then(|| emitter.temp('C'))
                }
                Tail::Optional { .. } | Tail::Instance { .. } | Tail::Union { .. } => None,
            })
            .collect();
        let unions = tails.iter().map(|tail| matches!(tail, Tail::Union { .. }).then(|| emitter.temp('U'))).collect();
        WriteLocals { leaves, counts, unions }
    }

    /// The count of tail `tail`: a number when fixed, else its local.
    pub(super) fn count(&self, emitter: &Emitter<'_, 'a>, tail: usize, count: Count) -> ExprId {
        match count {
            Count::Fixed(fixed) => emitter.ast.number(fixed),
            Count::Head { .. } | Count::Coded { .. } => {
                emitter.ast.name(self.counts[tail].expect("a tail whose count is sent has a count local"))
            }
        }
    }
}

impl<'a> Writer<'_, '_, 'a> {
    /// The field's place for an error message: `Hit.Items[].Damage`.
    pub(super) fn place(&self, context: Context, path: PathId) -> String {
        let mut steps = Vec::new();
        let mut at = Some(path);
        while let Some(id) = at {
            let step = self.emitter.layout.path(id);
            steps.extend(step.field);
            at = step.parent;
        }
        steps.reverse();
        let mut place = format!("{}.{}{}", self.event_name, context.prefix, steps.join("."));
        if place.ends_with('.') {
            place.pop();
        }
        place
    }

    /// The prefix for the nodes inside the value at `path`, such as `Items[].` for a list.
    pub(super) fn inner_prefix(&self, context: Context, path: PathId, step: &str) -> String {
        let place = self.place(context, path);
        let below_event = place.split_once('.').map_or("", |(_, rest)| rest);
        format!("{below_event}{step}")
    }

    pub(super) fn fail(&self, message: String) -> Stmt<'a> {
        Stmt::Call(self.error(message))
    }

    /// `error(message, level)`, blaming the code that sent the message.
    pub(super) fn error(&self, message: String) -> ExprId {
        let ast = self.emitter.ast;
        ast.invoke(ERROR, [ast.string(message), ast.number(self.sender_level)])
    }

    pub(super) fn stream(&self) -> ExprId {
        self.emitter.ast.fixed("Stream")
    }

    pub(super) fn cursor(&self) -> ExprId {
        self.emitter.ast.fixed("Cursor")
    }

    /// Overflows unless `bits` more fit below the limit, where string bytes begin.
    pub(super) fn room(&self, bits: Option<ExprId>) -> Stmt<'a> {
        let ast = self.emitter.ast;
        let end = match bits {
            Some(bits) => ast.add(self.cursor(), bits),
            None => self.cursor(),
        };
        when(ast.gt(end, ast.fixed("Limit")), self.overflow())
    }

    /// Returns what `Overflow` returns: the stream is full.
    pub(super) fn overflow(&self) -> Block<'a> {
        let call =
            self.overflow_call.get_or_init(|| self.emitter.call(Piece::Overflow, self.overflow_arguments.clone()));
        vec![Stmt::Return(vec![*call])]
    }

    /// The header word at `offset`.
    pub(super) fn header(&self, offset: u32) -> ExprId {
        let ast = self.emitter.ast;
        ast.invoke(READU32, [self.stream(), ast.number(offset)])
    }

    /// Sets the header word at `offset` to `value`.
    pub(super) fn write_header(&self, offset: u32, value: ExprId) -> Stmt<'a> {
        let ast = self.emitter.ast;
        Stmt::Call(ast.invoke(WRITEU32, [self.stream(), ast.number(offset), value]))
    }

    /// Writes a node in its own scope: its head, then its tails.
    pub(super) fn write_node(&self, node: NodeId, context: Context, check: HeadCheck) -> Block<'a> {
        let emitter = self.emitter;
        emitter.scope(emitter.layout.node(node).base, || {
            let locals = WriteLocals::new(emitter, node);
            let mut out = self.early_values(node, &locals, context);
            out.extend(self.counts(node, &locals, context));
            let bits = emitter.layout.node(node).bits;
            if check == HeadCheck::Needed && bits > 0 {
                out.push(self.room(Some(emitter.ast.number(bits))));
            }
            out.extend(self.head(node, &locals, context, None));
            out.extend(self.tails(node, &locals, context));
            out
        })
    }

    /// Writes each of the node's tails, in order, after its head.
    pub(super) fn tails(&self, node: NodeId, locals: &WriteLocals<'a>, context: Context) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let mut out = Vec::new();
        for (index, tail) in emitter.layout.tails(node).iter().enumerate() {
            match *tail {
                Tail::Optional { path, node: inner, delta, .. } => {
                    let sent =
                        if delta { ast.name(self.delta.changed(path)) } else { ast.ne(emitter.read(path), ast.nil()) };
                    out.push(when(sent, self.write_node(inner, context, HeadCheck::Needed)));
                }
                Tail::Array { path, count, element, form, .. } if form.sorted => {
                    out.extend(self.write_coded_count(count, locals.counts[index]));
                    let total = locals.count(emitter, index, count);
                    out.extend(self.write_sorted(path, element, form.distinct, total, context));
                }
                Tail::Array { path, count, element, chunk, padded, form } => {
                    out.extend(self.write_coded_count(count, locals.counts[index]));
                    let total = locals.count(emitter, index, count);
                    if padded {
                        out.extend(self.mark(path));
                        out.push(align_cursor(ast));
                    }
                    let prefix = self.inner_prefix(context, path, "[].");
                    let inner = Context { prefix: &prefix, aligned: padded };
                    if form.columns {
                        out.extend(self.write_columns(path, element, total, context, inner));
                    } else {
                        out.extend(self.write_array(path, count, element, chunk, total, inner));
                    }
                    if form.distinct {
                        out.push(self.fail_repeats(path, element, total, context));
                    }
                }
                Tail::Map { path, count, key, value } => {
                    out.extend(self.write_coded_count(count, locals.counts[index]));
                    let total = locals.count(emitter, index, count);
                    out.extend(self.write_map(path, key, value, total, context));
                }
                Tail::Bytes { path, count, kind } => {
                    let total = locals.count(emitter, index, count);
                    out.extend(self.write_bytes(path, count, kind, total, locals.counts[index], context));
                }
                Tail::Instance { path, kind } => out.extend(self.write_instance(path, kind)),
                Tail::Union { path, union, tag, ref variants, optional } => {
                    let prefix = self.inner_prefix(context, path, ".");
                    let inner = Context { prefix: &prefix, ..context };
                    let tag = locals.leaves[tag.0 as usize];
                    let value = locals.unions[index].expect("a union tail has a union local");
                    out.extend(self.write_variants(tag, variants, optional, |variant| {
                        if self.reply == Some(path) {
                            self.bind_result(union, variants, variant);
                        } else {
                            emitter.bind(emitter.layout.node(variant).base, Binding::Local(value));
                        }
                        self.write_node(variant, inner, HeadCheck::Needed)
                    }));
                }
            }
        }
        out
    }

    /// Keeps the cursor in `Mark`, before the padding of the padded list at `path`, if it may
    /// be the message's first.
    fn mark(&self, path: PathId) -> Option<Stmt<'a>> {
        let ast = self.emitter.ast;
        let at = ast.sub(self.cursor(), ast.minus(self.emitter.piece(Piece::HeaderBits), 1.0));
        match self.mark {
            Mark::At(first) if first == path => Some(local(Name::Fixed("Mark"), at)),
            Mark::First => Some(when(ast.eq(ast.fixed("Mark"), ast.number(0)), vec![assign(ast.fixed("Mark"), at)])),
            Mark::Unpadded | Mark::At(_) => None,
        }
    }

    /// What an item of a distinct list is sent as, so that two items its reader would see as
    /// one have the same key: an int or float as the number it is stored as, an f32 as its
    /// bits (with -0 as 0, which a reader sees as equal), and a string cut to its most bytes.
    fn sent_key(&self, element: NodeId, item: ExprId) -> ExprId {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let layout = emitter.layout;
        if let [Tail::Bytes { count, .. }] = layout.tails(element) {
            return match count.max() {
                Some(max) => ast.invoke(STRING_SUB, [item, ast.number(1), ast.number(max)]),
                None => item,
            };
        }
        let [leaf] = layout.leaves(element) else { panic!("a distinct list's item is one value or a string") };
        let LeafKind::Value(codec) = leaf.kind else { panic!("a distinct list's item has a value") };
        match codec {
            Codec::Int { min, span, wraps } => self.stored_int(min, span, wraps, item),
            Codec::Float { min, step, steps } => self.stored_float(min, step, steps, item),
            Codec::F32 => {
                let bits = emitter.call(Piece::F32Bits, [item]);
                ast.if_else(ast.eq(item, ast.number(0)), ast.number(0), bits)
            }
            // A table keys -0 and 0 as one, as a reader compares them.
            Codec::F64 { .. } | Codec::Bool | Codec::Enum { .. } => item,
        }
    }

    /// Raises an error when the distinct list at `path` holds an item twice among the `total`
    /// it sends, as its reader sees them, since a server refuses such a list from a client,
    /// dropping the whole frame. It runs after the items are written, so an item's own error,
    /// such as NaN, comes first.
    fn fail_repeats(&self, path: PathId, element: NodeId, total: ExprId, context: Context) -> Stmt<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let (seen, position, item) = (emitter.temp('S'), emitter.temp('I'), emitter.temp('V'));
        let message = format!("Courier: {} must hold no item twice", self.place(context, path));
        let key = self.sent_key(element, ast.index(emitter.read(path), ast.name(position)));
        let each = vec![
            local(item, key),
            when(ast.index(ast.name(seen), ast.name(item)), vec![self.fail(message)]),
            assign(ast.index(ast.name(seen), ast.name(item)), ast.boolean(true)),
        ];
        Stmt::Do(vec![
            Stmt::Local {
                name: seen,
                ty: Some("{ [any]: boolean }".into()),
                value: Some(ast.table(Vec::new(), TableStyle::OneLine)),
            },
            Stmt::For { variable: position, from: ast.number(1), to: total, body: each },
        ])
    }

    /// The writer's body: the values worked out before the stream is touched, the head with the
    /// event's id, the tails, then the header stored back.
    fn message_body(&self, event: &EventLayout) -> Block<'a> {
        let node = event.node;
        let locals = WriteLocals::new(self.emitter, node);
        let context = Context::TOP;
        let mut body = self.delta_start();
        body.extend(self.early_values(node, &locals, context));
        body.extend(self.counts(node, &locals, context));
        body.extend(self.open_stream(event));
        body.extend(self.head(node, &locals, context, Some(event.code)));
        if self.mark == Mark::First {
            body.push(local(Name::Fixed("Mark"), self.emitter.ast.number(0)));
        }
        body.extend(self.tails(node, &locals, context));
        body.extend(self.close_stream(event));
        body.extend(self.delta_end());
        body
    }

    /// Loads the stream's cursor, and checks it has room for the message's head.
    fn open_stream(&self, event: &EventLayout) -> Block<'a> {
        let (layout, ast) = (self.emitter.layout, self.emitter.ast);
        let bits = layout.node(event.node).bits;
        let mut out = vec![local(Name::Fixed("Cursor"), self.header(HEADER_CURSOR))];

        if layout.tails(event.node).is_empty() {
            // A message with only a head has a known size, so the full handler runs first.
            let full = self.emitter.call(Piece::Full, [self.stream(), ast.number(bits), ast.number(0)]);
            out.push(when(
                ast.gt(ast.add(self.cursor(), ast.number(bits)), self.header(HEADER_LIMIT)),
                vec![Stmt::Call(full), assign(self.cursor(), self.header(HEADER_CURSOR))],
            ));
            return out;
        }
        if self.has_tail(event, |tail| matches!(tail, Tail::Bytes { .. })) {
            out.push(local(Name::Fixed("Top"), self.header(HEADER_TOP)));
        }
        out.push(local(Name::Fixed("Limit"), self.header(HEADER_LIMIT)));
        out.push(self.room(Some(ast.number(bits))));
        if self.has_tail(event, |tail| matches!(tail, Tail::Instance { .. })) {
            let listed = ast.index(self.emitter.piece(Piece::StreamInstanceLists), self.stream());
            let list = ast.or(listed, self.emitter.call(Piece::StreamInstances, [self.stream()]));
            out.push(local(Name::Fixed("Instances"), list));
            out.push(local(Name::Fixed("InstanceCount"), self.header(HEADER_INSTANCES)));
        }
        out
    }

    /// Stores the cursor, and whatever else the message moved, back in the stream's header.
    fn close_stream(&self, event: &EventLayout) -> Block<'a> {
        let ast = self.emitter.ast;
        let mut out = vec![self.write_header(HEADER_CURSOR, self.cursor())];
        let unmarked = ast.eq(self.header(HEADER_MARK), ast.number(0));
        let set = vec![self.write_header(HEADER_MARK, ast.fixed("Mark"))];
        match self.mark {
            Mark::Unpadded => {}
            Mark::At(_) => out.push(when(unmarked, set)),
            Mark::First => {
                let marked = ast.gt(ast.fixed("Mark"), ast.number(0));
                out.push(when(ast.binary(BinOp::And, marked, unmarked), set));
            }
        }
        if self.has_tail(event, |tail| matches!(tail, Tail::Instance { .. })) {
            out.push(self.write_header(HEADER_INSTANCES, ast.fixed("InstanceCount")));
        }
        if self.has_tail(event, |tail| matches!(tail, Tail::Bytes { .. })) {
            out.push(self.write_header(HEADER_TOP, ast.fixed("Top")));
            out.push(self.write_header(HEADER_LIMIT, ast.fixed("Limit")));
        }
        out
    }

    fn has_tail(&self, event: &EventLayout, found: impl Fn(&Tail) -> bool) -> bool {
        self.emitter.layout.any_tail(event.node, &found)
    }

    /// Reads a reply's variant from the writer's parameters: the results are parameters of
    /// their own names, and a failed call's reason is `Reason`, which a result may also be named.
    fn bind_result(&self, union: UnionId, variants: &Range<u32>, variant: NodeId) {
        let (emitter, layout) = (self.emitter, self.emitter.layout);
        let position = layout.variant_nodes(variants).iter().position(|node| *node == variant);
        let declared = &emitter.schema.union(union).variants[position.expect("the variant is the union's")];
        if declared.name == RESULT_OK {
            emitter.bind(layout.node(variant).base, Binding::Parameters);
            return;
        }
        let [Tail::Bytes { path, .. }] = *layout.tails(variant) else {
            panic!("a failed call's one field is its reason")
        };
        // `Reason` is nil when the call succeeded, so the parameter is optional.
        let reason = emitter.ast.cast(emitter.ast.name(Name::Fixed(ERROR_REASON)), "string");
        emitter.bind(path, Binding::Value(reason));
    }
}

/// What a reply's writer takes in the API, rather than its fields: the parameters, and the path
/// of the result union they stand for.
struct ReplySignature<'a> {
    parameters: Vec<TypedName<'a>>,
    result: PathId,
}

/// The parameters a reply's writer takes after its stream in the API: the call id, whether the
/// call succeeded, why it failed if it did, and its results if it did not.
fn reply_parameters<'a>(emitter: &Emitter<'_, 'a>, event: &EventLayout) -> Option<ReplySignature<'a>> {
    let Role::Reply(function) = event.role else { return None };
    let declared = &emitter.schema.events[event.event];
    let result = emitter.layout.tails(event.node).iter().find_map(|tail| match tail {
        Tail::Union { path, .. } => Some(*path),
        _ => None,
    })?;
    let mut all = parameters(&fields_typed(emitter.schema, &declared.fields[..1], Perspective::Sender));
    all.push(TypedName::new(Name::Fixed("Success"), "boolean"));
    all.push(TypedName::new(Name::Fixed(ERROR_REASON), "string?"));
    let results = &emitter.schema.function(function).results;
    all.extend(parameters(&fields_typed(emitter.schema, results, Perspective::Sender)));
    Some(ReplySignature { parameters: all, result })
}

/// The name of `event`'s writer: `WriteHit`.
pub fn writer_name<'a>(emitter: &Emitter<'_, 'a>, event: &EventLayout) -> Name<'a> {
    emitter.ast.symbol("writer", format!("Write{}", emitter.schema.events[event.event].name))
}

/// The writer function of `event`.
pub fn writer<'a>(emitter: &Emitter<'_, 'a>, event: &EventLayout, storage: Storage, mode: Mode) -> Stmt<'a> {
    let ast = emitter.ast;
    emitter.begin_function();
    let declared = &emitter.schema.events[event.event];
    let base = emitter.layout.node(event.node).base;
    emitter.bind(base, Binding::Parameters);

    let mut signature = vec![TypedName::new(Name::Fixed("Stream"), "Stream")];
    let reply_signature = match mode {
        Mode::Api => reply_parameters(emitter, event),
        Mode::Codec => None,
    };
    let reply = match reply_signature {
        Some(ReplySignature { parameters, result }) => {
            signature.extend(parameters);
            Some(result)
        }
        None => {
            signature.extend(parameters(&fields_typed(emitter.schema, &declared.fields, Perspective::Sender)));
            None
        }
    };
    let callee = match storage {
        Storage::Tables => ast.field(ast.fixed("WRITERS"), &declared.name),
        Storage::Locals => ast.name(writer_name(emitter, event)),
    };
    let mut overflow_arguments = vec![ast.fixed("Stream"), callee];
    overflow_arguments.extend(signature[1..].iter().map(|parameter| ast.name(parameter.name)));

    let writer = Writer {
        emitter,
        overflow_arguments,
        overflow_call: OnceCell::new(),
        event_name: &declared.name,
        sender_level: mode.sender_level(),
        reply,
        mark: Mark::of(emitter.layout, event.node),
        delta: DeltaFields::of(emitter, event.node),
    };
    let mut body = emitter.scope(base, || writer.message_body(event));
    emitter.hoist(&mut body);
    Stmt::Function {
        compile: Compile::Native,
        name: writer_name(emitter, event),
        parameters: signature,
        returns: Some("()".into()),
        body,
    }
}

/// `local name: number = value`.
pub(super) fn number<'a>(name: Name<'a>, value: ExprId) -> Stmt<'a> {
    Stmt::Local { name, ty: Some("number".into()), value: Some(value) }
}
