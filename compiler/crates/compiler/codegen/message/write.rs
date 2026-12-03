//! The writer of one event: a Luau function that appends a message to a stream.
//!
//! It reads the stream header, checks the head fits (if not, it calls `Overflow`, which
//! empties the stream through the full handler and calls the writer again), writes the head
//! words with the event id, then each tail in order, and stores the cursors back in the
//! header. Each kind of tail is written by the module named for it.

use std::cell::OnceCell;

use super::HeadCheck;
use crate::codegen::emitter::{Base, Emitter};
use crate::codegen::luau_types::{Perspective, fields_typed, parameters};
use crate::codegen::module::{Mode, Storage};
use crate::codegen::pieces::Piece;
use crate::layout::{Count, EventLayout, NodeId, PathId, Tail};
use crate::luau::builtins::{BAND, ERROR, READU32, WRITEU32};
use crate::luau::{Block, ExprId, Name, Parameter, Stmt, assign, local, when};

/// The header offsets of a stream, in bytes; the runtime's templates use the same.
pub(super) const HEADER_CURSOR: u32 = 0;
pub(super) const HEADER_LIMIT: u32 = 4;
pub(super) const HEADER_TOP: u32 = 8;
pub(super) const HEADER_INSTANCES: u32 = 12;
pub(super) const HEADER_MARK: u32 = 16;

pub(super) struct Writer<'e, 'f, 'a> {
    pub(super) emitter: &'f Emitter<'e, 'a>,
    /// What `Overflow` is called with: the stream, this writer and its arguments.
    overflow_arguments: Vec<ExprId>,
    /// `Overflow(Stream, WriteX, ...)`: empties the full stream and calls the writer again.
    /// Made when first needed, so a writer that cannot overflow does not use `Overflow`.
    overflow_call: OnceCell<ExprId>,
    event: &'a str,
    /// The level `error` blames: the code that sent the message.
    sender_level: u32,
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
        let mut place = format!("{}.{}{}", self.event, context.prefix, steps.join("."));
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
        self.emitter.fixed("Stream")
    }

    pub(super) fn cursor(&self) -> ExprId {
        self.emitter.fixed("Cursor")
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

    pub(super) fn header(&self, offset: u32) -> ExprId {
        let ast = self.emitter.ast;
        ast.invoke(READU32, [self.stream(), ast.number(offset)])
    }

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
            out.extend(self.head(node, &locals, context, None, None));
            out.extend(self.tails(node, &locals, context));
            out
        })
    }

    pub(super) fn tails(&self, node: NodeId, locals: &WriteLocals<'a>, context: Context) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let mut out = Vec::new();
        for (index, tail) in emitter.layout.tails(node).iter().enumerate() {
            match *tail {
                Tail::Optional { path, node: inner, .. } => {
                    out.push(when(
                        ast.ne(emitter.read(path), ast.nil()),
                        self.write_node(inner, context, HeadCheck::Needed),
                    ));
                }
                Tail::Array { path, count, element, chunk, padded } => {
                    out.extend(self.write_coded_count(count, locals.counts[index]));
                    let total = locals.count(emitter, index, count);
                    if padded {
                        out.push(self.align_cursor());
                    }
                    let prefix = self.inner_prefix(context, path, "[].");
                    let inner = Context { prefix: &prefix, aligned: padded };
                    out.extend(self.write_array(path, count, element, chunk, total, inner));
                }
                Tail::Map { path, count, key, value } => {
                    out.extend(self.write_coded_count(count, locals.counts[index]));
                    let total = locals.count(emitter, index, count);
                    out.extend(self.write_map(path, key, value, total, context));
                }
                Tail::Bytes { path, count, kind } => {
                    let total = locals.count(emitter, index, count);
                    out.extend(self.write_bytes(path, count, kind, total, locals.counts[index]));
                }
                Tail::Instance { path, kind } => out.extend(self.write_instance(path, kind)),
                Tail::Union { path, tag, ref variants, optional, .. } => {
                    let prefix = self.inner_prefix(context, path, ".");
                    let inner = Context { prefix: &prefix, ..context };
                    let tag = locals.leaves[tag.0 as usize];
                    let value = locals.unions[index].expect("a union tail has a union local");
                    out.extend(self.write_variants(tag, variants, optional, value, |variant| {
                        self.write_node(variant, inner, HeadCheck::Needed)
                    }));
                }
            }
        }
        out
    }

    /// Moves the cursor up to the next byte, where a padded list starts.
    pub(super) fn align_cursor(&self) -> Stmt<'a> {
        let ast = self.emitter.ast;
        let past = ast.add(self.cursor(), ast.number(7));
        assign(self.cursor(), ast.invoke(BAND, [past, ast.hex(0xFFFF_FFF8)]))
    }

    fn message_body(&self, event: &EventLayout) -> Block<'a> {
        let node = event.node;
        let locals = WriteLocals::new(self.emitter, node);
        let context = Context::TOP;
        let mut body = self.early_values(node, &locals, context);
        body.extend(self.counts(node, &locals, context));
        body.extend(self.open_stream(event));
        if event.aligned {
            body.extend(self.head(node, &locals, context, None, Some(self.aligned_id(event.code))));
        } else {
            body.extend(self.head(node, &locals, context, Some(event.code), None));
        }
        body.extend(self.tails(node, &locals, context));
        body.extend(self.close_stream(event));
        body
    }

    /// Loads the stream's cursor, and checks it has room for the message's head.
    fn open_stream(&self, event: &EventLayout) -> Block<'a> {
        let (layout, ast) = (self.emitter.layout, self.emitter.ast);
        let bits = layout.node(event.node).bits;
        let mut out = Vec::new();
        if event.aligned {
            // An aligned message's id goes at the cursor and its head starts on the next byte.
            out.push(local(Name::Fixed("Start"), self.header(HEADER_CURSOR)));
            let past = ast.add(ast.fixed("Start"), ast.number(event.code_bits + 7));
            let aligned = ast.invoke(BAND, [past, ast.hex(0xFFFF_FFF8)]);
            out.push(local(Name::Fixed("Cursor"), aligned));
        } else {
            out.push(local(Name::Fixed("Cursor"), self.header(HEADER_CURSOR)));
        }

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
        if event.aligned {
            // The mark tells Append where the first aligned message starts, so it can keep
            // the alignment when it copies this stream into another.
            let mark = ast.sub(
                ast.add(ast.fixed("Start"), ast.number(event.code_bits + 1)),
                self.emitter.piece(Piece::HeaderBits),
            );
            out.push(when(ast.eq(self.header(HEADER_MARK), ast.number(0)), vec![self.write_header(HEADER_MARK, mark)]));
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
}

/// The writer function of `event`.
pub fn writer<'a>(emitter: &Emitter<'_, 'a>, event: &EventLayout, storage: Storage, mode: Mode) -> Stmt<'a> {
    let ast = emitter.ast;
    emitter.begin_function();
    let declared = &emitter.schema.events[event.event];
    let base = emitter.layout.node(event.node).base;
    emitter.bind(base, Base::Parameters);

    let mut signature = vec![Parameter::new(Name::Fixed("Stream"), "Stream")];
    signature.extend(parameters(&fields_typed(emitter.schema, &declared.fields, Perspective::Sender)));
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
        event: &declared.name,
        sender_level: mode.sender_level(),
    };
    let mut body = emitter.scope(base, || writer.message_body(event));
    emitter.hoist(&mut body);
    Stmt::Function { name: writer_name(emitter, event), parameters: signature, returns: "()".into(), body }
}

pub fn writer_name<'a>(emitter: &Emitter<'_, 'a>, event: &EventLayout) -> Name<'a> {
    emitter.ast.symbol("writer", format!("Write{}", emitter.schema.events[event.event].name))
}

/// `local name: number = value`.
pub(super) fn number<'a>(name: Name<'a>, value: ExprId) -> Stmt<'a> {
    Stmt::Local(name, Some("number".into()), Some(value))
}
