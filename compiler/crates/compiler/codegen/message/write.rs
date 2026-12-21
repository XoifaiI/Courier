//! The writer of one event: a Luau function that appends a message to a stream.
//!
//! It reads the stream header, checks the head fits, writes the head words with the event id,
//! then each tail in order, and stores the cursors back in the header. When the head does not
//! fit, a message of unknown size calls `Overflow`, which empties the stream through the full
//! handler and calls the writer again; a message of known size (a head alone, or a head and
//! aligned floats) calls `Full` and carries on writing into the emptied stream. Each kind of
//! tail is written by the module named for it.

use std::cell::OnceCell;
use std::ops::Range;

use super::HeadCheck;
use super::aligned::{align_cursor, aligned_run, continues_run, is_sized};
use super::delta::{DeltaFields, ListDelta};
use super::field_checks::{CheckBinding, CheckSide, check_fields};
use super::whole::DirectLeaf;
use crate::codegen::emitter::{Binding, Emitter};
use crate::codegen::luau_types::{Perspective, batch_parameters, parameters, typed_fields};
use crate::codegen::options::{Mode, Storage};
use crate::codegen::pieces::Piece;
use crate::layout::{BatchLayout, Count, EventLayout, Layout, LeafKind, NodeId, PathId, Tail};
use crate::luau::builtins::{BAND, ERROR, MIN, READU32, WRITEU32};
use crate::luau::{
    BinOp, Block, Compile, ExprId, Function, Name, Stmt, TypedName, assign, increase, local, typed_local, when,
    when_else,
};
use crate::schema::{ERROR_REASON, Field, ListForm, RESULT_OK, Role, UnionId};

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
    /// `Reason` and the results rather than as a table.
    ///
    /// Measured: making the table took 26 ns a reply.
    pub(super) reply: Option<PathId>,
    mark: Mark,
    /// The message's tails are all aligned floats, so it takes a known number of bits at most
    /// and its head's check covers them.
    pub(super) sized: bool,
    /// A delta event's fields it may leave out.
    pub(super) delta: DeltaFields<'a>,
}

/// How a message keeps the bit where the padding of its first padded list or aligned floats
/// starts. It is kept in the local `Mark` and goes to the stream's header once the message is
/// written. `Append` copies the bits before it shifted and those after it a byte at a time, so
/// the padded lists stay on bytes. The header is set only by a written message: one that fails
/// or overflows half written leaves it as it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    /// The message has no padded list or aligned floats.
    Unpadded,
    /// The top-level list or aligned float at this path is the first padded in every message.
    At(PathId),
    /// A padded list may come first or not at all: the first one written sets `Mark`.
    First,
}

impl Mark {
    fn of(layout: &Layout, node: NodeId) -> Mark {
        let padded = |tail: &Tail| matches!(tail, Tail::Array { padded: true, .. } | Tail::Aligned { .. });
        let tails = layout.tails(node);
        let Some(first) = tails.iter().position(|tail| layout.tail_holds(tail, &padded)) else {
            return Mark::Unpadded;
        };
        match tails[first] {
            Tail::Array { path, padded: true, .. } | Tail::Aligned { path, .. } => Mark::At(path),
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

/// The Luau locals that hold a node's values while it is written.
pub(super) struct WriteLocals<'a> {
    /// One per leaf: its stored number. A count stored from 0 shares its count's local.
    pub(super) leaves: Vec<Name<'a>>,
    /// One per tail whose count is sent: that count.
    pub(super) counts: Vec<Option<Name<'a>>>,
    /// One per union tail: the union's value, cast to `any` to read its fields.
    pub(super) unions: Vec<Option<Name<'a>>>,
}

impl<'a> WriteLocals<'a> {
    pub(super) fn new(emitter: &Emitter<'_, 'a>, node: NodeId) -> WriteLocals<'a> {
        let mut leaves: Vec<Name<'a>> = emitter.layout.leaves(node).iter().map(|_| emitter.temp('V')).collect();
        let tails = emitter.layout.tails(node);
        let counts: Vec<Option<Name<'a>>> = tails
            .iter()
            .map(|tail| match tail {
                Tail::Array { count, .. } | Tail::Map { count, .. } | Tail::Bytes { count, .. } => {
                    (!matches!(count, Count::Fixed(_))).then(|| emitter.temp('C'))
                }
                Tail::Optional { .. } | Tail::Instance { .. } | Tail::Aligned { .. } | Tail::Union { .. } => None,
            })
            .collect();
        // A count stored as it is, from 0, is its own count's local.
        for (tail, count) in tails.iter().zip(&counts) {
            let (Tail::Array { count: Count::Head { leaf, .. }, .. }
            | Tail::Map { count: Count::Head { leaf, .. }, .. }
            | Tail::Bytes { count: Count::Head { leaf, .. }, .. }) = tail
            else {
                continue;
            };
            if let (LeafKind::Count { min: 0 }, Some(count)) = (emitter.layout.leaf(node, *leaf).kind, count) {
                leaves[leaf.index()] = *count;
            }
        }
        let unions = tails.iter().map(|tail| matches!(tail, Tail::Union { .. }).then(|| emitter.temp('U'))).collect();
        WriteLocals { leaves, counts, unions }
    }

    /// Whether the leaf at `slot` is stored in its count's local: a count stored as it is.
    pub(super) fn is_count(&self, slot: usize) -> bool {
        self.counts.contains(&Some(self.leaves[slot]))
    }

    /// The count of the tail at `tail_index`: a number when fixed, else its local.
    pub(super) fn count(&self, emitter: &Emitter<'_, 'a>, tail_index: usize, count: Count) -> ExprId {
        match count {
            Count::Fixed(fixed) => emitter.ast.number(fixed),
            Count::Head { .. } | Count::Coded { .. } => {
                emitter.ast.name(self.counts[tail_index].expect("a tail whose count is sent has a count local"))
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
        self.emitter.ast.run(self.error(message))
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
    pub(super) fn check_room(&self, bits: ExprId) -> Stmt<'a> {
        let ast = self.emitter.ast;
        self.overflow_past_limit(ast.add(self.cursor(), bits))
    }

    /// Overflows when the cursor is past the limit.
    pub(super) fn check_cursor(&self) -> Stmt<'a> {
        self.overflow_past_limit(self.cursor())
    }

    /// Overflows when `end` is past the limit.
    fn overflow_past_limit(&self, end: ExprId) -> Stmt<'a> {
        let ast = self.emitter.ast;
        when(ast.gt(end, ast.fixed("Limit")), self.overflow())
    }

    /// Returns what `Overflow` returns: the stream is full.
    pub(super) fn overflow(&self) -> Block<'a> {
        let call =
            self.overflow_call.get_or_init(|| self.emitter.call(Piece::Overflow, self.overflow_arguments.clone()));
        vec![Stmt::Return(vec![*call])]
    }

    /// The header word `word`, one of the `Header...` pieces that give an offset.
    pub(super) fn header(&self, word: Piece) -> ExprId {
        self.emitter.ast.invoke(READU32, [self.stream(), self.emitter.piece(word)])
    }

    /// Sets the header word `word` to `value`.
    pub(super) fn write_header(&self, word: Piece, value: ExprId) -> Stmt<'a> {
        let ast = self.emitter.ast;
        ast.run(ast.invoke(WRITEU32, [self.stream(), self.emitter.piece(word), value]))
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
                out.push(self.check_room(emitter.ast.number(bits)));
            }
            out.extend(self.head(node, &locals, context, None));
            out.extend(self.tails(node, &locals, context, bits));
            out
        })
    }

    /// Writes each of the node's tails, in order, after its head, which the cursor is still
    /// `behind` bits short of.
    pub(super) fn tails(&self, node: NodeId, locals: &WriteLocals<'a>, context: Context, behind: u32) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let layout = emitter.layout;
        let mut out = Vec::new();
        let tails = layout.tails(node);
        if behind > 0 && !matches!(tails.first(), Some(Tail::Aligned { .. })) {
            out.push(increase(self.cursor(), ast.number(behind)));
        }
        for (index, tail) in tails.iter().enumerate() {
            match *tail {
                // A run of aligned floats is written at its first.
                Tail::Aligned { .. } if continues_run(layout, node, index) => {}
                Tail::Aligned { path, .. } => {
                    let run_behind = if index == 0 { behind } else { 0 };
                    out.extend(self.write_aligned(path, &aligned_run(layout, node, index), run_behind));
                }
                Tail::Optional { path, node: inner, delta, .. } => {
                    let sent =
                        if delta { ast.name(self.delta.changed(path)) } else { ast.ne(emitter.read(path), ast.nil()) };
                    out.push(when(sent, self.write_node(inner, context, HeadCheck::Needed)));
                }
                Tail::Array { path, count, element, form: ListForm::Sorted { distinct }, .. } => {
                    out.extend(self.write_coded_count(count, locals.counts[index]));
                    let total = locals.count(emitter, index, count);
                    out.extend(self.write_sorted(path, element, distinct, total, context));
                }
                Tail::Array { path, count, element, chunk, padded, form } => {
                    out.extend(self.write_coded_count(count, locals.counts[index]));
                    let total = locals.count(emitter, index, count);
                    let mut whole = Vec::new();
                    if padded {
                        whole.extend(self.mark(path, 0));
                        whole.push(align_cursor(ast));
                    }
                    let prefix = self.inner_prefix(context, path, "[].");
                    let inner = Context { prefix: &prefix, aligned: padded };
                    match form {
                        ListForm::Columns { deep, .. } => {
                            whole.extend(self.write_columns(path, element, total, deep, context, inner));
                        }
                        ListForm::Plain { .. } | ListForm::View => {
                            whole.extend(self.write_array(path, count, element, chunk, total, inner));
                        }
                        ListForm::Sorted { .. } => unreachable!("handled above"),
                    }
                    match self.delta.list(path) {
                        Some(ListDelta { by_item: Some(by_item), .. }) => {
                            let items = self.write_changed_items(path, element, total, by_item.words_before, inner);
                            out.push(when_else(ast.name(by_item.flag), items, whole));
                        }
                        _ => out.extend(whole),
                    }
                    if matches!(form, ListForm::Plain { distinct: true, .. }) {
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
                    let tag = (!emitter.layout.leaf(node, tag).is_constant()).then(|| locals.leaves[tag.index()]);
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

    /// Keeps the bit `behind` bits past the cursor in `Mark`, where the padding of the padded
    /// list or aligned float at `path` starts, if it may be the message's first.
    pub(super) fn mark(&self, path: PathId, behind: u32) -> Option<Stmt<'a>> {
        let ast = self.emitter.ast;
        let cursor = if behind == 0 { self.cursor() } else { ast.add(self.cursor(), ast.number(behind)) };
        let at = ast.sub(cursor, ast.minus(self.emitter.piece(Piece::HeaderBits), 1.0));
        match self.mark {
            Mark::At(first) if first == path => Some(local(Name::Fixed("Mark"), at)),
            Mark::First => Some(when(ast.eq(ast.fixed("Mark"), ast.number(0)), vec![assign(ast.fixed("Mark"), at)])),
            Mark::Unpadded | Mark::At(_) => None,
        }
    }

    /// The writer's body: the values worked out before the stream is touched, the head with the
    /// event's id if its channel sends ids, the tails, then the header stored back.
    /// The checks of the checked fields' values (`field_checks`), before anything is written, so
    /// a value that fails one sends nothing. A reply in the API checks its results, as
    /// parameters, when the call succeeded.
    fn argument_checks(&self, event: &EventLayout, mode: Mode) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let declared = &emitter.schema.events[event.event];
        let (owner, fields, binding): (&str, &'a [Field<'a>], CheckBinding) = match (mode, event.role) {
            (Mode::Api, Role::Reply(function)) => {
                let function = emitter.schema.function(function);
                (&function.name, &function.results, CheckBinding::None)
            }
            _ => (&declared.name, &declared.fields, CheckBinding::TopLevel(emitter.layout.node(event.node).base)),
        };
        let mut values: Vec<ExprId> = fields.iter().map(|field| ast.name(Name::Field(&field.name))).collect();
        let checks = check_fields(emitter, CheckSide::Write, binding, owner, fields, &mut values, &|failure, place| {
            vec![self.fail(failure.message(place))]
        });
        match (mode, event.role) {
            (Mode::Api, Role::Reply(_)) if !checks.is_empty() => vec![when(ast.fixed("Success"), checks)],
            _ => checks,
        }
    }

    fn message_body(&self, event: &EventLayout) -> Block<'a> {
        let node = event.node;
        let locals = WriteLocals::new(self.emitter, node);
        let aligned = self.emitter.layout.channels[event.channel].is_byte_aligned(self.emitter.layout);
        let context = Context { prefix: "", aligned };
        let mut body = self.delta_start();
        body.extend(self.early_values(node, &locals, context));
        body.extend(self.counts(node, &locals, context));
        body.extend(self.open_stream(event));
        body.extend(self.head(node, &locals, context, self.emitter.layout.sent_id(event)));
        if self.mark == Mark::First {
            body.push(local(Name::Fixed("Mark"), self.emitter.ast.number(0)));
        }
        body.extend(self.tails(node, &locals, context, self.emitter.layout.node(node).bits));
        body.extend(self.close_stream(event));
        body.extend(self.delta_end());
        body
    }

    fn fixed_item_bits(&self, event: &EventLayout) -> u32 {
        let layout = self.emitter.layout;
        let mut bits = layout.node(event.node).bits;
        if self.sized {
            let floats = layout.tails(event.node).iter().filter_map(|tail| match *tail {
                Tail::Aligned { node, .. } => Some(layout.node(node).bits),
                _ => None,
            });
            bits += floats.sum::<u32>() + 7;
        }
        bits
    }

    fn commit_batch_header(&self) -> Block<'a> {
        let ast = self.emitter.ast;
        let mut out = vec![self.write_header(Piece::HeaderCursor, self.cursor())];
        if self.mark != Mark::Unpadded {
            let marked = ast.gt(ast.fixed("Mark"), ast.number(0));
            let unmarked = ast.eq(self.header(Piece::HeaderMark), ast.number(0));
            out.push(when(
                ast.binary(BinOp::And, marked, unmarked),
                vec![self.write_header(Piece::HeaderMark, ast.fixed("Mark"))],
            ));
        }
        out
    }

    fn batch_argument_checks(&self, event: &EventLayout, count: ExprId) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let declared = &emitter.schema.events[event.event];
        if !declared.fields.iter().any(|field| emitter.schema.is_checked(field)) {
            return Vec::new();
        }
        let index = emitter.temp('I');
        let mut values: Vec<ExprId> = declared
            .fields
            .iter()
            .map(|field| ast.index(ast.name(Name::Field(&field.name)), ast.name(index)))
            .collect();
        let checks = check_fields(
            emitter,
            CheckSide::Write,
            CheckBinding::None,
            &declared.name,
            &declared.fields,
            &mut values,
            &|failure, place| vec![self.fail(failure.message(place))],
        );
        vec![Stmt::For { variable: index, from: ast.number(1), to: count, body: checks }]
    }

    /// Wire-batched loop for a whole-byte `@batch` event: writes one batch tag, coded count,
    /// byte-alignment pad, and tight byte-aligned `buffer.write*` item loop per stream chunk.
    fn batch_wire_body(&self, event: &EventLayout, batch: &BatchLayout, count: ExprId) -> Block<'a> {
        const MAX_CHUNK: f64 = 1_048_576.0;
        const BATCH_COUNT_K: u32 = 2;
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let batch_code = emitter.layout.batch_code(event).expect("a batch layout carries a channel code");
        let stride_bits = emitter.layout.node(batch.node).bits;
        let overhead = batch_code.width + 48 + 7;
        let writes: Vec<DirectLeaf> = emitter
            .layout
            .leaves(batch.node)
            .iter()
            .map(|leaf| DirectLeaf::of(leaf).expect("a wire batch item holds only whole-byte leaves"))
            .collect();
        let vectors = emitter.layout.byte_vectors(batch.node);
        let base = emitter.layout.node(batch.node).base;
        let batch_index = emitter.temp('I');
        let byte = emitter.temp('B');
        let done = emitter.temp('D');
        let room = emitter.temp('R');
        let chunk = emitter.temp('K');

        for field in &emitter.schema.events[event.event].fields {
            let child = emitter.layout.child(base, &field.name);
            emitter.bind(child, Binding::Column { column: Name::Field(&field.name), position: batch_index });
        }
        let item_body =
            self.write_whole_item(batch.node, &writes, byte, &vectors, Context { prefix: "", aligned: true });

        let avail = || {
            ast.floor_div(
                ast.sub(ast.sub(ast.fixed("Limit"), self.cursor()), ast.number(overhead)),
                ast.number(stride_bits),
            )
        };
        let mut flush_block = self.commit_batch_header();
        flush_block.push(assign(ast.fixed("Mark"), ast.number(0)));
        let (rest, aligned, bytes) = (ast.number(0), ast.boolean(false), ast.number(0));
        flush_block.push(
            ast.run(
                emitter.call(Piece::Full, [self.stream(), ast.number(overhead + stride_bits), rest, aligned, bytes]),
            ),
        );
        flush_block.push(assign(self.cursor(), self.header(Piece::HeaderCursor)));
        flush_block.push(assign(ast.fixed("Limit"), self.header(Piece::HeaderLimit)));
        flush_block.push(assign(ast.name(room), avail()));

        let mut loop_body = vec![
            local(room, avail()),
            when(ast.binary(BinOp::Le, ast.name(room), ast.number(0)), flush_block),
            local(chunk, ast.invoke(MIN, [ast.sub(count, ast.name(done)), ast.name(room)])),
            when(ast.gt(ast.name(chunk), ast.number(MAX_CHUNK)), vec![assign(ast.name(chunk), ast.number(MAX_CHUNK))]),
            assign(
                self.cursor(),
                emitter.call(
                    Piece::AppendBits,
                    [self.stream(), self.cursor(), ast.number(batch_code.code), ast.number(batch_code.width)],
                ),
            ),
            assign(
                self.cursor(),
                emitter.call(
                    Piece::WriteCoded,
                    [self.stream(), self.cursor(), ast.sub(ast.name(chunk), ast.number(1)), ast.number(BATCH_COUNT_K)],
                ),
            ),
            when(
                ast.eq(ast.fixed("Mark"), ast.number(0)),
                vec![assign(
                    ast.fixed("Mark"),
                    ast.add(ast.sub(self.cursor(), emitter.piece(Piece::HeaderBits)), ast.number(1)),
                )],
            ),
            assign(self.cursor(), ast.invoke(BAND, [ast.add(self.cursor(), ast.number(7)), ast.hex(0xffff_fff8)])),
            local(byte, ast.floor_div(self.cursor(), ast.number(8))),
            Stmt::For {
                variable: batch_index,
                from: ast.add(ast.name(done), ast.number(1)),
                to: ast.add(ast.name(done), ast.name(chunk)),
                body: item_body,
            },
            increase(self.cursor(), ast.mul(ast.name(chunk), ast.number(stride_bits))),
            increase(ast.name(done), ast.name(chunk)),
        ];

        let mut out = vec![
            local(Name::Fixed("Cursor"), self.header(Piece::HeaderCursor)),
            local(Name::Fixed("Limit"), self.header(Piece::HeaderLimit)),
            local(Name::Fixed("Mark"), ast.number(0)),
            local(done, ast.number(0)),
            Stmt::While { condition: ast.lt(ast.name(done), count), body: std::mem::take(&mut loop_body) },
        ];
        out.extend(self.commit_batch_header());
        out
    }

    /// Chunked register-resident loop for a sized or tail-free `@batch` event: reads `Cursor`
    /// and `Limit` once, runs zero-check inner loops per stream chunk, and flushes via `Full`
    /// automatically if a batch spans multiple frames.
    fn batch_sized_body(&self, event: &EventLayout, count: ExprId) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let node = event.node;
        let item_bits = self.fixed_item_bits(event);
        if item_bits == 0 {
            return Vec::new();
        }
        let base = emitter.layout.node(node).base;
        let batch_index = emitter.temp('I');
        let done = emitter.temp('D');
        let room = emitter.temp('R');
        let stop = emitter.temp('E');

        for field in &emitter.schema.events[event.event].fields {
            let child = emitter.layout.child(base, &field.name);
            emitter.bind(child, Binding::Column { column: Name::Field(&field.name), position: batch_index });
        }

        let item_body = emitter.scope(base, || {
            let locals = WriteLocals::new(emitter, node);
            let aligned = emitter.layout.channels[event.channel].is_byte_aligned(emitter.layout);
            let context = Context { prefix: "", aligned };
            let mut body = self.early_values(node, &locals, context);
            body.extend(self.head(node, &locals, context, emitter.layout.sent_id(event)));
            body.extend(self.tails(node, &locals, context, emitter.layout.node(node).bits));
            body
        });

        let mut flush_block = self.commit_batch_header();
        if self.mark != Mark::Unpadded {
            flush_block.push(assign(ast.fixed("Mark"), ast.number(0)));
        }
        let (rest, aligned, bytes) = (ast.number(0), ast.boolean(false), ast.number(0));
        flush_block
            .push(ast.run(emitter.call(Piece::Full, [self.stream(), ast.number(item_bits), rest, aligned, bytes])));
        flush_block.push(assign(self.cursor(), self.header(Piece::HeaderCursor)));
        flush_block.push(assign(ast.fixed("Limit"), self.header(Piece::HeaderLimit)));
        flush_block.push(assign(
            ast.name(room),
            ast.floor_div(ast.sub(ast.fixed("Limit"), self.cursor()), ast.number(item_bits)),
        ));

        let mut out = vec![
            local(Name::Fixed("Cursor"), self.header(Piece::HeaderCursor)),
            local(Name::Fixed("Limit"), self.header(Piece::HeaderLimit)),
        ];
        if self.mark != Mark::Unpadded {
            out.push(local(Name::Fixed("Mark"), ast.number(0)));
        }
        out.push(local(done, ast.number(0)));
        out.push(Stmt::While {
            condition: ast.lt(ast.name(done), count),
            body: vec![
                local(room, ast.floor_div(ast.sub(ast.fixed("Limit"), self.cursor()), ast.number(item_bits))),
                when(ast.binary(BinOp::Le, ast.name(room), ast.number(0)), flush_block),
                local(stop, ast.invoke(MIN, [count, ast.add(ast.name(done), ast.name(room))])),
                Stmt::For {
                    variable: batch_index,
                    from: ast.add(ast.name(done), ast.number(1)),
                    to: ast.name(stop),
                    body: item_body,
                },
                assign(ast.name(done), ast.name(stop)),
            ],
        });
        out.extend(self.commit_batch_header());
        out
    }

    /// Loads the stream's cursor, and checks it has room for the message's head.
    fn open_stream(&self, event: &EventLayout) -> Block<'a> {
        let (layout, ast) = (self.emitter.layout, self.emitter.ast);
        let bits = self.fixed_item_bits(event);
        let mut out = vec![local(Name::Fixed("Cursor"), self.header(Piece::HeaderCursor))];

        if self.sized || layout.tails(event.node).is_empty() {
            // A message of a known size calls `Full` if it does not fit, which empties the stream
            // through the full handler. Its bits count any padding already, so none is aligned.
            let (rest, aligned, bytes) = (ast.number(0), ast.boolean(false), ast.number(0));
            let full = self.emitter.call(Piece::Full, [self.stream(), ast.number(bits), rest, aligned, bytes]);
            out.push(when(
                ast.gt(ast.add(self.cursor(), ast.number(bits)), self.header(Piece::HeaderLimit)),
                vec![ast.run(full), assign(self.cursor(), self.header(Piece::HeaderCursor))],
            ));
            return out;
        }
        if self.has_bytes(event) {
            out.push(local(Name::Fixed("Top"), self.header(Piece::HeaderTop)));
        }
        out.push(local(Name::Fixed("Limit"), self.header(Piece::HeaderLimit)));
        out.push(self.check_room(ast.number(bits)));
        if self.has_instances(event) {
            let listed = ast.index(self.emitter.piece(Piece::StreamInstanceLists), self.stream());
            let list = ast.or(listed, self.emitter.call(Piece::StreamInstances, [self.stream()]));
            out.push(local(Name::Fixed("Instances"), list));
            out.push(local(Name::Fixed("InstanceCount"), self.header(Piece::HeaderInstances)));
        }
        out
    }

    /// Stores the cursor, and whatever else the message moved, back in the stream's header.
    fn close_stream(&self, event: &EventLayout) -> Block<'a> {
        let ast = self.emitter.ast;
        let mut out = vec![self.write_header(Piece::HeaderCursor, self.cursor())];
        let unmarked = ast.eq(self.header(Piece::HeaderMark), ast.number(0));
        let set = vec![self.write_header(Piece::HeaderMark, ast.fixed("Mark"))];
        match self.mark {
            Mark::Unpadded => {}
            Mark::At(_) => out.push(when(unmarked, set)),
            Mark::First => {
                let marked = ast.gt(ast.fixed("Mark"), ast.number(0));
                out.push(when(ast.binary(BinOp::And, marked, unmarked), set));
            }
        }
        if self.has_instances(event) {
            out.push(self.write_header(Piece::HeaderInstances, ast.fixed("InstanceCount")));
        }
        if self.has_bytes(event) {
            out.push(self.write_header(Piece::HeaderTop, ast.fixed("Top")));
            out.push(self.write_header(Piece::HeaderLimit, ast.fixed("Limit")));
        }
        out
    }

    fn has_bytes(&self, event: &EventLayout) -> bool {
        self.emitter.layout.any_tail(event.node, &|tail| matches!(tail, Tail::Bytes { .. }))
    }

    fn has_instances(&self, event: &EventLayout) -> bool {
        self.emitter.layout.any_tail(event.node, &|tail| matches!(tail, Tail::Instance { .. }))
    }

    /// Binds the fields of a reply's variant to the writer's parameters. A success's results are
    /// parameters of their own names, and a failed call's reason is `Reason`, which a result may
    /// also be named.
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
        // `Reason` is nil when the call succeeded, so the parameter is optional and is cast to
        // `string` here.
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
/// call succeeded, why it failed if it did, and its results if it succeeded.
fn reply_parameters<'a>(emitter: &Emitter<'_, 'a>, event: &EventLayout) -> Option<ReplySignature<'a>> {
    let Role::Reply(function) = event.role else { return None };
    let declared = &emitter.schema.events[event.event];
    let result = emitter.layout.tails(event.node).iter().find_map(|tail| match tail {
        Tail::Union { path, .. } => Some(*path),
        _ => None,
    })?;
    let mut all = parameters(&typed_fields(emitter.schema, &declared.fields[..1], Perspective::Sender));
    all.push(TypedName::new(Name::Fixed("Success"), "boolean"));
    all.push(TypedName::new(Name::Fixed(ERROR_REASON), "string?"));
    let results = &emitter.schema.function(function).results;
    all.extend(parameters(&typed_fields(emitter.schema, results, Perspective::Sender)));
    Some(ReplySignature { parameters: all, result })
}

pub(crate) fn writer_name<'a>(emitter: &Emitter<'_, 'a>, event: &EventLayout) -> Name<'a> {
    emitter.ast.symbol("writer", format!("Write{}", emitter.schema.events[event.event].name))
}

pub(crate) fn batch_writer_name<'a>(emitter: &Emitter<'_, 'a>, event: &EventLayout) -> Name<'a> {
    emitter.ast.symbol("batch writer", format!("WriteBatch{}", emitter.schema.events[event.event].name))
}

/// The batch writer function of a `@batch` event: writes `Count` messages from per-field column
/// arrays into `Stream`. Sized/tail-free events run a single chunked register-resident loop with
/// amortized header reads/writes and zero per-item limit checks; events with variable tails loop
/// natively over the single-message writer.
pub(crate) fn batch_writer<'a>(
    emitter: &Emitter<'_, 'a>,
    event: &EventLayout,
    storage: Storage,
    mode: Mode,
) -> Stmt<'a> {
    let ast = emitter.ast;
    emitter.begin_function();
    let declared = &emitter.schema.events[event.event];
    let mut signature = vec![TypedName::new(Name::Fixed("Stream"), "Stream")];
    signature.extend(parameters(&batch_parameters(emitter.schema, &declared.fields)));

    let count = ast.fixed("Count");
    // `not (Count > 0)` guards against 0, negative counts, and NaN in one check.
    let mut body = vec![when(ast.not(ast.gt(count, ast.number(0))), vec![Stmt::Return(Vec::new())])];

    let sized = is_sized(emitter.layout, event.node);
    let tail_free = emitter.layout.tails(event.node).is_empty();
    if let Some(batch) = &event.batch {
        let writer = Writer {
            emitter,
            overflow_arguments: Vec::new(),
            overflow_call: OnceCell::new(),
            event_name: &declared.name,
            sender_level: mode.sender_level(),
            reply: None,
            mark: Mark::First,
            sized: true,
            delta: DeltaFields::of(emitter, event.node),
        };
        body.extend(writer.batch_argument_checks(event, count));
        body.extend(writer.batch_wire_body(event, batch, count));
        emitter.hoist(&mut body);
    } else if sized || tail_free {
        let raw_mark = Mark::of(emitter.layout, event.node);
        let mark = if raw_mark == Mark::Unpadded { Mark::Unpadded } else { Mark::First };
        let writer = Writer {
            emitter,
            overflow_arguments: Vec::new(),
            overflow_call: OnceCell::new(),
            event_name: &declared.name,
            sender_level: mode.sender_level(),
            reply: None,
            mark,
            sized,
            delta: DeltaFields::of(emitter, event.node),
        };
        body.extend(writer.batch_argument_checks(event, count));
        body.extend(writer.batch_sized_body(event, count));
        emitter.hoist(&mut body);
    } else {
        let callee = match storage {
            Storage::Tables => ast.field(ast.fixed("WRITERS"), &declared.name),
            Storage::Locals => ast.name(writer_name(emitter, event)),
        };
        let index = emitter.temp('I');
        let mut args = vec![ast.fixed("Stream")];
        for field in &declared.fields {
            args.push(ast.index(ast.name(Name::Field(&field.name)), ast.name(index)));
        }
        body.push(Stmt::For {
            variable: index,
            from: ast.number(1),
            to: count,
            body: vec![ast.run(ast.call(callee, args))],
        });
    }

    let function = Function::new(Compile::Native, signature, Some("()".into()), body);
    Stmt::Function { name: batch_writer_name(emitter, event), function }
}

pub(crate) fn writer<'a>(emitter: &Emitter<'_, 'a>, event: &EventLayout, storage: Storage, mode: Mode) -> Stmt<'a> {
    let ast = emitter.ast;
    emitter.begin_function();
    let declared = &emitter.schema.events[event.event];
    let base = emitter.layout.node(event.node).base;
    emitter.bind(base, Binding::Parameters);

    let mut signature = vec![TypedName::new(Name::Fixed("Stream"), "Stream")];
    let reply_signature = match mode {
        Mode::Api => reply_parameters(emitter, event),
        Mode::Serializer => None,
    };
    let reply = match reply_signature {
        Some(ReplySignature { parameters, result }) => {
            signature.extend(parameters);
            Some(result)
        }
        None => {
            signature.extend(parameters(&typed_fields(emitter.schema, &declared.fields, Perspective::Sender)));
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
        sized: is_sized(emitter.layout, event.node),
        delta: DeltaFields::of(emitter, event.node),
    };
    let mut body = writer.argument_checks(event, mode);
    body.extend(emitter.scope(base, || writer.message_body(event)));
    emitter.hoist(&mut body);
    let function = Function::new(Compile::Native, signature, Some("()".into()), body);
    Stmt::Function { name: writer_name(emitter, event), function }
}

pub(super) fn local_number<'a>(name: Name<'a>, value: ExprId) -> Stmt<'a> {
    typed_local(name, "number", value)
}
