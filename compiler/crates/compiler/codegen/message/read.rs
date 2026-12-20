//! The reader of one event: a Luau function that reads a message from a frame and calls the
//! event's handler. A reader refuses a bad frame by returning a cursor of -1, so the frame never
//! reaches a handler. `checks_values` says which readers check the values in a frame. A view
//! (`view.rs`) is read apart: the receiver's `Read` raises an error on a bad item instead of
//! refusing the frame.
//!
//! Bits are read from the front of the frame at `Cursor`, and string bytes from the back at
//! `ByteCursor`. Each kind of tail is read by the module named for it; `frame.rs` holds the
//! loop that reads a whole frame.

use std::cell::Cell;
use std::ops::Range;

use super::aligned::{align_cursor, aligned_cursor, aligned_run, continues_run, is_sized, run_bits};
use super::arrays::ListRead;
use super::delta::delta_fields;
use super::head::{FirstWord, GIVEN_FIRST_WORD};
use super::maps::MapEntry;
use super::segments::{HeadSize, reach, read_segments};
use super::unions::variant_tag;
use super::values::{LeafRead, Limit, accumulate_bad, limits_test};
use super::whole::{Direct, DirectLeaf, axis_of, vector_at};
use super::{BITS_PAST_CURSOR, HeadCheck};
use crate::codegen::emitter::Emitter;
use crate::codegen::luau_types::sender_type;
use crate::codegen::options::{Mode, Storage};
use crate::codegen::pieces::Piece;
use crate::layout::{ByteVector, Encoding, EventLayout, LeafKind, NodeId, Shape, ShapeId, Tail};
use crate::luau::builtins::{ERROR, RSHIFT, VECTOR3_NEW};
use crate::luau::{
    Block, Branch, CallStyle, Compile, Declaration, Entry, ExprId, Function, Name, Stmt, TableStyle, TypedName, assign,
    increase, local, when, when_else,
};
use crate::schema::{ListForm, RESULT_OK, Role, Side, UNION_TAG};

/// What the readers of one side's frames generate their code from, and the state they keep
/// while they do.
pub(crate) struct Reader<'f, 'e, 'a> {
    pub(super) emitter: &'f Emitter<'e, 'a>,
    /// The side that sent the frames.
    pub(super) from: Side,
    pub(super) mode: Mode,
    pub(super) storage: Storage,
    /// How many leaves the current reader function has read without a loop.
    pub(super) unrolled: Cell<u32>,
    /// The event whose reader is being made, when it is given its head's first word `W0`.
    pub(super) given_first_word: Cell<Option<NodeId>>,
    /// Whether the code being made reads an item of a view, where a frame cannot be refused.
    viewing: Cell<bool>,
}

/// Where a node being read starts.
#[derive(Clone, Copy, Default)]
pub(super) enum Start {
    /// At the cursor, on any bit.
    #[default]
    Bit,
    /// At the cursor, on a byte, inside a padded list, so whole bytes are read directly.
    Byte,
    /// On a byte at this expression, in a padded list read by index; the cursor is moved
    /// after the list instead of after each item.
    ItemByte(ExprId),
}

impl Start {
    /// Whether the node starts on a byte.
    pub(super) fn is_aligned(self) -> bool {
        match self {
            Start::Bit => false,
            Start::Byte | Start::ItemByte(_) => true,
        }
    }
}

/// Where a node is being read.
#[derive(Clone, Copy, Default)]
pub(super) struct ReadContext<'a> {
    pub(super) start: Start,
    /// In a list whose item heads are all read first, the byte where those heads end.
    pub(super) head_end: Option<Name<'a>>,
    /// The leaves' largest values and the strings' room are not checked here: they were checked
    /// together, or the reader trusts the frame and checks where the strings end later.
    pub(super) checked: bool,
    /// The head is the only one read in its block, an item's in a loop over a list of items with
    /// no tails, so its locals may stay in the block: the next head's would shadow them.
    pub(super) only_head_in_block: bool,
    /// When set inside a tail-free list loop, range checks accumulate into this local via
    /// `math.max` and are tested once after the loop instead of branching every iteration.
    pub(super) bad: Option<Name<'a>>,
}

/// The Luau locals of a node being read: one per leaf and one per tail.
pub(super) struct ReadLocals<'a> {
    pub(super) leaves: Vec<Name<'a>>,
    pub(super) tails: Vec<Name<'a>>,
}

impl<'a> ReadLocals<'a> {
    pub(super) fn new(emitter: &Emitter<'_, 'a>, node: NodeId) -> ReadLocals<'a> {
        ReadLocals {
            leaves: emitter.layout.leaves(node).iter().map(|_| emitter.temp('V')).collect(),
            tails: emitter.layout.tails(node).iter().map(|_| emitter.temp('T')).collect(),
        }
    }

    /// Locals for a node read only to check it, named `_1` and so on so Luau's lint knows
    /// they go unused.
    pub(super) fn unused(emitter: &Emitter<'_, 'a>, node: NodeId) -> ReadLocals<'a> {
        ReadLocals {
            leaves: emitter.layout.leaves(node).iter().map(|_| emitter.temp('_')).collect(),
            tails: emitter.layout.tails(node).iter().map(|_| emitter.temp('_')).collect(),
        }
    }
}

/// The name of `event`'s reader: `ReadHit`.
pub(super) fn reader_name<'a>(emitter: &Emitter<'_, 'a>, event: &EventLayout) -> Name<'a> {
    emitter.ast.symbol("reader", format!("Read{}", emitter.schema.events[event.event].name))
}

impl<'f, 'e, 'a> Reader<'f, 'e, 'a> {
    pub(crate) fn new(emitter: &'f Emitter<'e, 'a>, from: Side, mode: Mode, storage: Storage) -> Reader<'f, 'e, 'a> {
        Reader {
            emitter,
            from,
            mode,
            storage,
            unrolled: Cell::new(0),
            given_first_word: Cell::new(None),
            viewing: Cell::new(false),
        }
    }

    pub(super) fn cursor(&self) -> ExprId {
        self.emitter.ast.fixed("Cursor")
    }

    /// The byte the cursor is in.
    pub(super) fn cursor_byte(&self) -> ExprId {
        let ast = self.emitter.ast;
        ast.invoke(RSHIFT, [self.cursor(), ast.number(3)])
    }

    /// The frame being read.
    pub(super) fn source(&self) -> ExprId {
        self.emitter.ast.fixed("Source")
    }

    /// Where the bits end: the strings' bytes start at `ByteCursor`.
    pub(super) fn bit_limit(&self) -> ExprId {
        let ast = self.emitter.ast;
        ast.mul(ast.fixed("ByteCursor"), ast.number(8))
    }

    /// The bits left between the cursor and the strings.
    pub(super) fn bits_left(&self) -> ExprId {
        self.emitter.ast.sub(self.bit_limit(), self.cursor())
    }

    /// Whether the reader checks each value against the schema: its ranges, the lengths of
    /// strings against their largest and the room left for them, the order of a sorted list and
    /// the repeats of a distinct list. A reader checks them all except in the API's client
    /// module, which reads only frames the server sent: the server's writers refuse a count or
    /// length outside its bounds and clamp each number into its range, and no one else can send
    /// to a client. A serializer checks everything, since its frames may come from anywhere. Where
    /// the frame ends is checked either way.
    ///
    /// Measured: Bench's 500 strings read 20% faster interpreted without the checks, its State
    /// 9%.
    pub(super) fn checks_values(&self) -> bool {
        !(self.mode == Mode::Api && self.from == Side::Server)
    }

    /// Refuses the frame; inside a view's `Read`, raises an error instead.
    pub(super) fn refuse(&self) -> Stmt<'a> {
        let ast = self.emitter.ast;
        if self.viewing.get() {
            let message = ast.string("Courier: a view's item is damaged");
            return ast.run(ast.invoke(ERROR, [message, ast.number(2)]));
        }
        Stmt::Return(vec![ast.number(-1), ast.number(0), ast.number(0)])
    }

    /// Makes the code `make` makes read an item of a view.
    pub(super) fn in_view<T>(&self, make: impl FnOnce() -> T) -> T {
        let outer = self.viewing.replace(true);
        let made = make();
        self.viewing.set(outer);
        made
    }

    pub(super) fn name_exprs(&self, names: &[Name<'a>]) -> Vec<ExprId> {
        names.iter().map(|name| self.emitter.ast.name(*name)).collect()
    }

    /// The Luau value of a shape, from its leaves' and tails' values. `vectors` are read
    /// whole into their first axis; `tag` is a union variant's name.
    pub(super) fn shape_value(
        &self,
        shape: ShapeId,
        leaves: &[ExprId],
        tails: &[ExprId],
        vectors: &[ByteVector],
        tag: Option<&'a str>,
    ) -> ExprId {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        match emitter.layout.shape(shape) {
            Shape::Leaf(slot) => leaves[slot.index()],
            Shape::Vector(axes) if vectors.contains(&ByteVector::Vec3(*axes)) => leaves[axes[0].index()],
            Shape::Vector([x, y, z]) => {
                ast.invoke(VECTOR3_NEW, [leaves[x.index()], leaves[y.index()], leaves[z.index()]])
            }
            Shape::Vec2(axes) if vectors.contains(&ByteVector::Vec2(*axes)) => leaves[axes[0].index()],
            Shape::Vec2([x, y]) => ast.invoke(VECTOR3_NEW, [leaves[x.index()], leaves[y.index()], ast.number(0)]),
            Shape::Rotation { parts, position, steps } => {
                let mut arguments: Vec<ExprId> = match position {
                    Some(axes) => axes.iter().map(|axis| leaves[axis.index()]).collect(),
                    None => vec![ast.number(0), ast.number(0), ast.number(0)],
                };
                arguments.extend(parts.iter().map(|part| leaves[part.index()]));
                arguments.push(ast.number(std::f64::consts::SQRT_2 / f64::from(*steps)));
                self.emitter.call(Piece::UnpackRotation, arguments)
            }
            Shape::Unit { parts: [a, b], steps } => {
                let parts = [leaves[a.index()], leaves[b.index()], ast.number(1.0 / f64::from(steps / 2))];
                self.emitter.call(Piece::UnpackUnit, parts)
            }
            Shape::Tail(slot) => tails[slot.index()],
            Shape::Struct(fields) => {
                let mut entries = Vec::new();
                if let Some(variant) = tag {
                    entries.push(Entry { key: Some(UNION_TAG.into()), value: ast.string(variant) });
                }
                for field in emitter.layout.fields(fields) {
                    let value = self.shape_value(field.shape, leaves, tails, vectors, None);
                    entries.push(Entry { key: Some(field.name.into()), value });
                }
                ast.table(entries, TableStyle::OneLine)
            }
        }
    }

    /// The values of a struct node's fields, in order: the arguments of an event's handler,
    /// the results of a reply's variant, or what a view's `Read` returns for an item.
    pub(super) fn field_values(
        &self,
        node: NodeId,
        leaves: &[ExprId],
        tails: &[ExprId],
        vectors: &[ByteVector],
    ) -> Vec<ExprId> {
        let layout = self.emitter.layout;
        let Shape::Struct(fields) = layout.shape(layout.node(node).shape) else {
            panic!("field_values takes a struct node: an event, a reply's variant or a view's struct item");
        };
        layout.fields(fields).iter().map(|field| self.shape_value(field.shape, leaves, tails, vectors, None)).collect()
    }

    /// Reads a node and returns its value.
    pub(super) fn node_read(
        &self,
        context: ReadContext<'a>,
        node: NodeId,
        check: HeadCheck,
        tag: Option<&'a str>,
        out: &mut Block<'a>,
    ) -> ExprId {
        let locals = ReadLocals::new(self.emitter, node);
        let vectors = self.read_into(context, node, &locals, check, out);
        let shape = self.emitter.layout.node(node).shape;
        self.shape_value(shape, &self.name_exprs(&locals.leaves), &self.name_exprs(&locals.tails), &vectors, tag)
    }

    /// Reads a node's leaves and tails into its locals. Returns the vectors read whole.
    pub(super) fn read_into(
        &self,
        context: ReadContext<'a>,
        node: NodeId,
        locals: &ReadLocals<'a>,
        check: HeadCheck,
        out: &mut Block<'a>,
    ) -> Vec<ByteVector> {
        let layout = self.emitter.layout;
        let first = aligned_run(layout, node, 0);
        if first.is_empty() {
            let vectors = self.read_head_of(context, node, locals, check, true, out);
            self.read_tails(context, node, locals, 0, out);
            return vectors;
        }
        // The cursor moves past the head and the padding after it at once. A message of only
        // aligned floats has its room checked once, before its head is read.
        let ast = self.emitter.ast;
        let start = self.emitter.temp('S');
        let bits = ast.add(ast.name(start), ast.number(run_bits(layout, &first)));
        let fits = [
            local(start, aligned_cursor(ast, layout.node(node).bits)),
            when(ast.gt(bits, self.bit_limit()), vec![self.refuse()]),
        ];
        let sized = is_sized(layout, node);
        if sized {
            out.extend(fits.clone());
        }
        let check = if sized { HeadCheck::Done } else { check };
        let vectors = self.read_head_of(context, node, locals, check, false, out);
        if !sized {
            out.extend(fits);
        }
        self.read_aligned_into(&first, start, &locals.tails[..first.len()], out);
        self.read_tails(context, node, locals, first.len(), out);
        vectors
    }

    /// Reads a node's leaves into its locals and, if `advance`, moves the cursor past its
    /// head. Returns the vectors read whole.
    fn read_head_of(
        &self,
        context: ReadContext<'a>,
        node: NodeId,
        locals: &ReadLocals<'a>,
        check: HeadCheck,
        advance: bool,
        out: &mut Block<'a>,
    ) -> Vec<ByteVector> {
        let ast = self.emitter.ast;
        let bits = self.emitter.layout.node(node).bits;
        if check == HeadCheck::Needed && bits > 0 {
            out.push(when(ast.gt(ast.add(self.cursor(), ast.number(bits)), self.bit_limit()), vec![self.refuse()]));
        }
        let vectors = self.byte_vectors(context, node);
        if !self.emitter.layout.leaves(node).is_empty() {
            self.read_head(context, node, locals, &vectors, out);
        }
        if advance && bits > 0 && !matches!(context.start, Start::ItemByte(_)) {
            out.push(increase(self.cursor(), ast.number(bits)));
        }
        vectors
    }

    /// Reads a node's head into its leaves' locals, a segment at a time if it is wide.
    fn read_head(
        &self,
        context: ReadContext<'a>,
        node: NodeId,
        locals: &ReadLocals<'a>,
        vectors: &[ByteVector],
        out: &mut Block<'a>,
    ) {
        let ast = self.emitter.ast;
        let declared = self.declared_leaves(context, node, locals, vectors);
        let segments = read_segments(self.emitter.layout, node);
        let size = if segments.len() > 1 { HeadSize::Segments } else { HeadSize::Whole };
        let mut blocks = Vec::new();
        let mut all_limits: Vec<Limit<'a>> = Vec::new();
        for words in segments {
            let (block, limits) = self.read_segment(context, node, locals, vectors, words, size);
            blocks.push(block);
            all_limits.extend(limits);
        }
        let constants = self.read_constant_enums(node, &locals.leaves);
        if !constants.is_empty() {
            blocks.push(constants);
        }
        let (group_blocks, group_limits) = self.read_groups(context, node, &locals.leaves, size);
        blocks.extend(group_blocks);
        all_limits.extend(group_limits);
        if size == HeadSize::Whole && !all_limits.is_empty() {
            let check = match context.bad {
                Some(bad) => accumulate_bad(ast, bad, &all_limits),
                None => limits_test(ast, &all_limits).map(|test| when(test, vec![self.refuse()])),
            };
            if let Some(stmt) = check {
                blocks.push(vec![stmt]);
            }
        }
        match size {
            HeadSize::Segments => {
                if !declared.is_empty() {
                    out.push(Stmt::Declare(declared));
                }
                out.extend(blocks.into_iter().map(Stmt::Do));
            }
            HeadSize::Whole if context.only_head_in_block => {
                out.extend(ast.declare_where_assigned(declared, blocks.into_iter().flatten().collect()));
            }
            HeadSize::Whole => {
                if !declared.is_empty() {
                    out.push(Stmt::Declare(declared));
                }
                let body: Block<'a> = blocks.into_iter().flatten().collect();
                // A head of no values, such as a union of one variant with no fields, reads nothing.
                if !body.is_empty() {
                    out.push(Stmt::Do(body));
                }
            }
        }
    }

    /// The locals of a node's leaves. A vector read directly has one local, of its first axis,
    /// and a double read directly one, of its high word.
    fn declared_leaves(
        &self,
        context: ReadContext<'a>,
        node: NodeId,
        locals: &ReadLocals<'a>,
        vectors: &[ByteVector],
    ) -> Vec<Declaration<'a>> {
        let leaves = self.emitter.layout.leaves(node);
        let declared = leaves.iter().zip(&locals.leaves).enumerate().filter_map(|(slot, (leaf, name))| {
            match axis_of(vectors, slot) {
                Some(0) => Some(Declaration::typed(*name, "Vector3")),
                Some(_) => None,
                None if self.direct(context, leaf) == Some(Direct::F64) => None,
                None if leaf.is_constant_tag() => None,
                None => Some(Declaration::typed(*name, self.leaf_type(leaf))),
            }
        });
        declared.collect()
    }

    /// Reads the leaves that start in some words of a node's head. In a head read in segments,
    /// a leaf's statements get their own block, so their locals end there.
    fn read_segment(
        &self,
        context: ReadContext<'a>,
        node: NodeId,
        locals: &ReadLocals<'a>,
        vectors: &[ByteVector],
        words: Range<u32>,
        size: HeadSize,
    ) -> (Block<'a>, Vec<Limit<'a>>) {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let layout = emitter.layout;
        let add = |body: &mut Block<'a>, statements: Block<'a>| {
            if size == HeadSize::Segments && statements.len() > 1 {
                body.push(Stmt::Do(statements));
            } else {
                body.extend(statements);
            }
        };
        let mut limits = Vec::new();
        let leaves = layout.leaves(node);
        let mut body = self.load_words(context, node, FirstWord::Load, reach(layout, node, &words));
        for (slot, (leaf, name)) in leaves.iter().zip(&locals.leaves).enumerate() {
            if !words.contains(&leaf.word()) {
                continue;
            }
            let axis = axis_of(vectors, slot);
            let is_double_high = matches!(leaf.kind, LeafKind::Value(Encoding::F64 { high: true }));
            let read = match (axis, self.direct_leaf(context, leaf)) {
                (Some(_), _) => None,
                // A double read whole is read at its high word, whose local holds its value.
                (None, Some(DirectLeaf::Call(Direct::F64))) => None,
                (None, Some(DirectLeaf::HighWord)) => Some(self.leaf_read(context, &leaves[slot - 1], *name)),
                (None, _) if leaf.is_placed() && !is_double_high => Some(self.leaf_read(context, leaf, *name)),
                (None, _) => None,
            };
            match read {
                Some(LeafRead { statements, check }) => {
                    if let Some(limit) = check {
                        if size == HeadSize::Segments {
                            // Keep each range check inside its `do ... end` scope so temps stay
                            // under Luau's 200-local limit on wide segmented heads.
                            let mut scoped = statements;
                            if let Some(test) = limits_test(ast, &[limit]) {
                                scoped.push(when(test, vec![self.refuse()]));
                            }
                            add(&mut body, scoped);
                        } else {
                            limits.push(limit);
                            body.extend(statements);
                        }
                    } else {
                        add(&mut body, statements);
                    }
                }
                None => match axis {
                    Some(0) => {
                        let vec = vector_at(vectors, slot).expect("first axis belongs to a byte vector");
                        body.push(self.vector_assign(leaf, vec, *name));
                    }
                    Some(_) => {}
                    None if is_double_high => {
                        // The low word is already in the previous leaf's local.
                        let low = ast.name(locals.leaves[slot - 1]);
                        let high = emitter.temp('S');
                        body.push(local(high, self.extract(context, leaf)));
                        body.push(assign(
                            ast.name(*name),
                            self.emitter.call(Piece::BitsToFloat64, [low, ast.name(high)]),
                        ));
                    }
                    None => {}
                },
            }
        }
        (body, limits)
    }

    /// Reads each tail from tail `from` on into its local.
    pub(super) fn read_tails(
        &self,
        context: ReadContext<'a>,
        node: NodeId,
        locals: &ReadLocals<'a>,
        from: usize,
        out: &mut Block<'a>,
    ) {
        let (layout, ast) = (self.emitter.layout, self.emitter.ast);
        let tails = layout.tails(node);
        let by_item = layout.leaves(node).iter().position(|leaf| leaf.kind == LeafKind::ByItem);
        for (index, (tail, value)) in tails.iter().zip(&locals.tails).enumerate().skip(from) {
            let value = *value;
            // A delta list is read whole or by item, as its flag says.
            if let (Some(slot), &Tail::Array { path, count, element, .. }) = (by_item, tail) {
                let total = self.count_read(count, locals, out);
                out.push(Stmt::Declare(vec![Declaration::typed(value, "{ any }")]));
                let whole = self.emitter.temp('T');
                let mut read_whole = Vec::new();
                self.read_items(context, tail, total, whole, &mut read_whole);
                read_whole.push(assign(ast.name(value), ast.name(whole)));
                let mut read_by_item = Vec::new();
                self.read_changed_items(context, path, element, total, value, &mut read_by_item);
                out.push(when_else(ast.name(locals.leaves[slot]), read_by_item, read_whole));
                continue;
            }
            match tail {
                // A run of aligned floats is read at its first.
                Tail::Aligned { .. } if continues_run(layout, node, index) => {}
                Tail::Aligned { .. } => {
                    let run = aligned_run(layout, node, index);
                    let start = self.emitter.temp('S');
                    out.push(local(start, aligned_cursor(ast, 0)));
                    let bits = ast.add(ast.name(start), ast.number(run_bits(layout, &run)));
                    out.push(when(ast.gt(bits, self.bit_limit()), vec![self.refuse()]));
                    let values = &locals.tails[index..index + run.len()];
                    self.read_aligned_into(&run, start, values, out);
                }
                Tail::Optional { path, present, node: inner, delta } => {
                    out.push(local(value, ast.nil()));
                    let mut body = Vec::new();
                    let read = self.node_read(context, *inner, HeadCheck::Needed, None, &mut body);
                    body.push(assign(ast.name(value), read));
                    let present_flag = ast.name(locals.leaves[present.index()]);
                    if *delta {
                        out.push(when_else(present_flag, body, self.kept_value(*path, value)));
                    } else {
                        out.push(when(present_flag, body));
                    }
                }
                Tail::Map { count, key, value: entry, .. } => {
                    let total = self.count_read(*count, locals, out);
                    self.read_map(context, *count, MapEntry { key: *key, value: *entry }, total, value, out);
                }
                Tail::Array { count, element, form: ListForm::View, .. } => {
                    let total = self.count_read(*count, locals, out);
                    self.read_view(ReadContext { start: Start::Bit, ..context }, *element, total, value, out);
                }
                Tail::Array { count, element, form: ListForm::Sorted { distinct }, .. } => {
                    let total = self.count_read(*count, locals, out);
                    self.read_sorted(*element, *distinct, total, value, out);
                }
                Tail::Array { count, element, form, .. } => {
                    let total = self.count_read(*count, locals, out);
                    self.read_items(context, tail, total, value, out);
                    if matches!(form, ListForm::Plain { distinct: true, .. }) && self.checks_values() {
                        out.push(self.refuse_repeats(*element, value, total));
                    }
                }
                Tail::Bytes { count, kind, .. } => {
                    let total = self.count_read(*count, locals, out);
                    self.read_bytes(context, *kind, total, value, out);
                }
                Tail::Instance { kind, .. } => self.read_instance(*kind, value, out),
                Tail::Union { union, tag, variants, optional, .. } => {
                    let tag_local = (!layout.leaf(node, *tag).is_constant()).then(|| locals.leaves[tag.index()]);
                    out.extend(self.read_union(context, *union, tag_local, variants, *optional, value));
                }
            }
        }
    }

    /// Reads the `total` items of a list that is neither a view nor sorted into the local
    /// `list`, chunked or one by one, from the next byte if it is padded.
    fn read_items(&self, context: ReadContext<'a>, tail: &Tail, total: ExprId, list: Name<'a>, out: &mut Block<'a>) {
        let &Tail::Array { count, element, chunk, padded, form, .. } = tail else {
            panic!("read_items takes a Tail::Array")
        };
        if let Some(chunk) = chunk {
            out.extend(self.read_chunked(context, element, chunk, count, total, list));
            return;
        }
        if padded {
            out.push(align_cursor(self.emitter.ast));
        }
        let start = if padded { Start::Byte } else { Start::Bit };
        self.read_array(ReadContext { start, ..context }, count, form, ListRead { element, total, list }, out);
    }

    /// Whether the frame loop hands an event's reader the first word of its head, shifted down
    /// (`GIVEN_FIRST_WORD`): when the whole head is in the bits that word holds.
    pub(super) fn takes_first_word(&self, event: &EventLayout) -> bool {
        self.emitter.layout.node(event.node).bits <= BITS_PAST_CURSOR
    }

    /// The reader function of an event too large to read inline in the frame loop.
    pub(super) fn event_reader(&self, event: &EventLayout) -> Stmt<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        emitter.begin_function();
        self.unrolled.set(0);
        let takes_first_word = self.takes_first_word(event);
        self.given_first_word.set(takes_first_word.then_some(event.node));
        let instances = self.has_instances(event.node);
        let mut body = Vec::new();
        let locals = ReadLocals::new(emitter, event.node);
        match (self.mode, event.role) {
            (Mode::Api, Role::Reply(_)) => self.read_reply(event, &locals, &mut body),
            _ => {
                let event_name: &'a str = &emitter.schema.events[event.event].name;
                let delta = delta_fields(emitter.layout, event.node);
                body.extend(self.delta_start(event_name, &delta));
                let context = ReadContext::default();
                let vectors = self.read_into(context, event.node, &locals, HeadCheck::Needed, &mut body);
                let leaves = self.name_exprs(&locals.leaves);
                let mut values = self.field_values(event.node, &leaves, &self.name_exprs(&locals.tails), &vectors);
                let fields = &emitter.schema.events[event.event].fields;
                body.extend(self.refuse_failed_checks(fields, &mut values, &|| vec![self.refuse()]));
                body.extend(self.delta_end(event_name, &delta, &locals.tails));
                body.extend(self.deliver(event, values, CallStyle::OneLine));
            }
        }
        let instance_cursor = if instances { ast.fixed("InstanceCursor") } else { ast.number(0) };
        body.push(Stmt::Return(vec![self.cursor(), ast.fixed("ByteCursor"), instance_cursor]));

        self.given_first_word.set(None);

        let mut parameters = vec![
            TypedName::new(Name::Fixed("Source"), "buffer"),
            TypedName::new(Name::Fixed("Cursor"), "number"),
            TypedName::new(Name::Fixed("ByteCursor"), "number"),
        ];
        if takes_first_word {
            parameters.push(TypedName::new(Name::Fixed(GIVEN_FIRST_WORD), "number"));
        }
        if instances {
            parameters.push(TypedName::new(Name::Fixed("Instances"), "{ any }"));
            parameters.push(TypedName::new(Name::Fixed("InstanceCursor"), "number"));
        }
        if self.from == Side::Client {
            parameters.push(TypedName::new(Name::Fixed("Sender"), sender_type(self.mode)));
        }
        let name = reader_name(emitter, event);
        let function = Function::new(Compile::Native, parameters, Some("(number, number, number)".into()), body);
        Stmt::Function { name, function }
    }

    /// Reads a reply in the API and completes its call from inside the variant read, with the
    /// results as values.
    ///
    /// Measured: this takes 19 ns a reply; building the result's table and reading it back took
    /// 47 ns.
    fn read_reply(&self, event: &EventLayout, locals: &ReadLocals<'a>, out: &mut Block<'a>) {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let context = ReadContext::default();
        let vectors = self.read_head_of(context, event.node, locals, HeadCheck::Needed, true, out);
        let fields =
            self.field_values(event.node, &self.name_exprs(&locals.leaves), &self.name_exprs(&locals.tails), &vectors);
        let call_id = fields[0];
        let [Tail::Union { union, tag, ref variants, optional: false, .. }] = *emitter.layout.tails(event.node) else {
            panic!("a reply's one tail is its result union");
        };
        let tag = ast.name(locals.leaves[tag.index()]);
        let declared = emitter.schema.union(union);
        let mut branches = Vec::new();
        for (position, (variant, declared_variant)) in
            emitter.layout.variant_nodes(variants).iter().zip(&declared.variants).enumerate()
        {
            let mut body = Vec::new();
            let inner = ReadLocals::new(emitter, *variant);
            let vectors = self.read_into(context, *variant, &inner, HeadCheck::Needed, &mut body);
            let mut values = vec![call_id, ast.boolean(declared_variant.name == RESULT_OK)];
            values.extend(self.field_values(
                *variant,
                &self.name_exprs(&inner.leaves),
                &self.name_exprs(&inner.tails),
                &vectors,
            ));
            body.extend(self.refuse_failed_checks(&declared_variant.fields, &mut values[2..], &|| vec![self.refuse()]));
            body.extend(self.deliver(event, values, CallStyle::OneLine));
            branches.push(Branch { condition: ast.eq(tag, ast.number(variant_tag(false, position))), body });
        }
        out.push(Stmt::If { branches, otherwise: None });
    }

    /// Whether the node, or a node inside it, holds an Instance.
    pub(super) fn has_instances(&self, node: NodeId) -> bool {
        self.emitter.layout.any_tail(node, &|tail| matches!(tail, Tail::Instance { .. }))
    }
}
