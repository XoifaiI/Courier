//! The reader of one event: a Luau function that reads a message from a frame and calls the
//! event's handler. It checks every value on the way, so a bad frame never reaches a handler;
//! it refuses by returning a cursor of -1.
//!
//! Bits are read from the front of the frame at `Cursor`, and string bytes from the back at
//! `ByteCursor`. Each kind of tail is read by the module named for it; `frame.rs` holds the
//! loop that reads a whole frame.

use crate::codegen::pieces::Piece;
use std::cell::Cell;
use std::ops::Range;

use super::HeadCheck;
use super::head::FirstWord;
use super::pieces::{HeadSize, reach, read_pieces};
use super::values::{Check, LimitRun, any_non_finite};
use super::whole::Direct;
use crate::codegen::emitter::Emitter;
use crate::codegen::luau_types::sender_type;
use crate::codegen::module::{Mode, Storage};
use crate::layout::{Codec, EventLayout, LeafKind, LeafSlot, NodeId, Shape, ShapeId, Tail};
use crate::luau::builtins::{BAND, CFRAME_NEW, ERROR, RSHIFT, VECTOR3_NEW};
use crate::luau::{Block, Compile, Entry, ExprId, Name, Parameter, Stmt, TableStyle, assign, increase, local, when};
use crate::schema::{RESULT_OK, Role, Side, UNION_TAG};

pub struct Reader<'f, 'e, 'a> {
    pub(super) emitter: &'f Emitter<'e, 'a>,
    /// The side that sent the frames.
    pub(super) from: Side,
    pub(super) mode: Mode,
    pub(super) storage: Storage,
    /// How many leaves the current reader function has read without a loop.
    pub(super) unrolled: Cell<u32>,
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

/// The locals that sum `x * 0` over a list's values, checked once after the list: 0 for a
/// finite `x` and NaN otherwise, so a sum stays 0 only if every value is finite.
#[derive(Clone, Copy, Default)]
pub(super) struct NonFiniteSums<'a> {
    /// Over the list's f32s.
    pub(super) floats: Option<Name<'a>>,
    /// Over its whole vectors.
    pub(super) vectors: Option<Name<'a>>,
}

/// Where a node is being read.
#[derive(Clone, Copy, Default)]
pub(super) struct ReadContext<'a> {
    pub(super) start: Start,
    /// In a list whose item heads are all read first, the byte where those heads end.
    pub(super) head_end: Option<Name<'a>>,
    /// The leaves' largest values and the strings' lengths were checked for every item at once.
    pub(super) checked: bool,
    /// The local a leaf's stored number goes in, for the caller to check.
    pub(super) raw: Option<Name<'a>>,
    pub(super) sums: NonFiniteSums<'a>,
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

/// Which axis a leaf is of a vector read directly, if it is one.
fn axis_of(vectors: &[[LeafSlot; 3]], slot: usize) -> Option<usize> {
    vectors.iter().find_map(|axes| axes.iter().position(|axis| axis.0 as usize == slot))
}

impl<'f, 'e, 'a> Reader<'f, 'e, 'a> {
    pub fn new(emitter: &'f Emitter<'e, 'a>, from: Side, mode: Mode, storage: Storage) -> Reader<'f, 'e, 'a> {
        Reader { emitter, from, mode, storage, unrolled: Cell::new(0), viewing: Cell::new(false) }
    }

    pub(super) fn cursor(&self) -> ExprId {
        self.emitter.fixed("Cursor")
    }

    pub(super) fn cursor_byte(&self) -> ExprId {
        let ast = self.emitter.ast;
        ast.invoke(RSHIFT, [self.cursor(), ast.number(3)])
    }

    pub(super) fn source(&self) -> ExprId {
        self.emitter.fixed("Source")
    }

    /// Where the bits end: the strings' bytes start at `ByteCursor`.
    pub(super) fn bit_limit(&self) -> ExprId {
        let ast = self.emitter.ast;
        ast.mul(ast.fixed("ByteCursor"), ast.number(8))
    }

    /// The bits left between the cursor and the strings.
    pub(super) fn room(&self) -> ExprId {
        self.emitter.ast.sub(self.bit_limit(), self.cursor())
    }

    /// Refuses the frame; inside a view's `Read`, raises an error instead.
    pub(super) fn refuse(&self) -> Stmt<'a> {
        let ast = self.emitter.ast;
        if self.viewing.get() {
            let message = ast.string("Courier: a view's item is damaged");
            return Stmt::Call(ast.invoke(ERROR, [message, ast.number(2)]));
        }
        Stmt::Return(vec![ast.number(-1), ast.number(0), ast.number(0)])
    }

    /// Makes the code `make` makes read an item of a view.
    pub(super) fn in_view<T>(&self, make: impl FnOnce() -> T) -> T {
        self.viewing.set(true);
        let made = make();
        self.viewing.set(false);
        made
    }

    /// Moves the cursor up to the next byte, where a padded list starts.
    fn align_cursor(&self) -> Stmt<'a> {
        let ast = self.emitter.ast;
        let past = ast.add(self.cursor(), ast.number(7));
        assign(self.cursor(), ast.invoke(BAND, [past, ast.hex(0xFFFF_FFF8)]))
    }

    pub(super) fn names(&self, names: &[Name<'a>]) -> Vec<ExprId> {
        names.iter().map(|name| self.emitter.ast.name(*name)).collect()
    }

    /// The Luau value of a shape, from its leaves' and tails' values. `vectors` are read
    /// whole into their first axis; `tag` is a union variant's name.
    pub(super) fn shape_value(
        &self,
        shape: ShapeId,
        leaves: &[ExprId],
        tails: &[ExprId],
        vectors: &[[LeafSlot; 3]],
        tag: Option<&'a str>,
    ) -> ExprId {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        match emitter.layout.shape(shape) {
            Shape::Leaf(slot) => leaves[slot.0 as usize],
            Shape::Vector(axes) if vectors.contains(axes) => leaves[axes[0].0 as usize],
            Shape::Vector([x, y, z]) => {
                ast.invoke(VECTOR3_NEW, [leaves[x.0 as usize], leaves[y.0 as usize], leaves[z.0 as usize]])
            }
            Shape::Rotation { parts, position, steps } => {
                let mut arguments: Vec<ExprId> = match position {
                    Some(axes) => axes.iter().map(|axis| leaves[axis.0 as usize]).collect(),
                    None => vec![ast.number(0), ast.number(0), ast.number(0)],
                };
                let mut rotation: Vec<ExprId> = parts.iter().map(|part| leaves[part.0 as usize]).collect();
                rotation.push(ast.number(*steps));
                arguments.push(self.emitter.call(Piece::UnpackRotation, rotation));
                ast.invoke(CFRAME_NEW, arguments)
            }
            Shape::Unit { parts: [a, b], steps } => {
                let parts = [leaves[a.0 as usize], leaves[b.0 as usize], ast.number(steps / 2)];
                self.emitter.call(Piece::UnpackUnit, parts)
            }
            Shape::Tail(slot) => tails[slot.0 as usize],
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

    /// The values of an event's fields, in order: the arguments of its handler.
    pub(super) fn field_values(
        &self,
        node: NodeId,
        leaves: &[ExprId],
        tails: &[ExprId],
        vectors: &[[LeafSlot; 3]],
    ) -> Vec<ExprId> {
        let layout = self.emitter.layout;
        let Shape::Struct(fields) = layout.shape(layout.node(node).shape) else {
            panic!("an event's shape is its fields");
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
        self.shape_value(shape, &self.names(&locals.leaves), &self.names(&locals.tails), &vectors, tag)
    }

    /// Reads a node's leaves and tails into its locals. Returns the vectors read whole.
    pub(super) fn read_into(
        &self,
        context: ReadContext<'a>,
        node: NodeId,
        locals: &ReadLocals<'a>,
        check: HeadCheck,
        out: &mut Block<'a>,
    ) -> Vec<[LeafSlot; 3]> {
        let vectors = self.read_head_of(context, node, locals, check, out);
        self.read_tails(context, node, locals, out);
        vectors
    }

    /// Reads a node's leaves into its locals and moves the cursor past its head. Returns the
    /// vectors read whole.
    fn read_head_of(
        &self,
        context: ReadContext<'a>,
        node: NodeId,
        locals: &ReadLocals<'a>,
        check: HeadCheck,
        out: &mut Block<'a>,
    ) -> Vec<[LeafSlot; 3]> {
        let ast = self.emitter.ast;
        let bits = self.emitter.layout.node(node).bits;
        if check == HeadCheck::Needed && bits > 0 {
            out.push(when(ast.gt(ast.add(self.cursor(), ast.number(bits)), self.bit_limit()), vec![self.refuse()]));
        }
        let vectors = self.byte_vectors(context, node);
        if !self.emitter.layout.leaves(node).is_empty() {
            self.read_head(context, node, locals, &vectors, out);
        }
        if bits > 0 && !matches!(context.start, Start::ItemByte(_)) {
            out.push(increase(self.cursor(), ast.number(bits)));
        }
        vectors
    }

    /// Reads a node's head into its leaves' locals, a piece at a time if it is wide.
    fn read_head(
        &self,
        context: ReadContext<'a>,
        node: NodeId,
        locals: &ReadLocals<'a>,
        vectors: &[[LeafSlot; 3]],
        out: &mut Block<'a>,
    ) {
        out.push(self.declare_leaves(context, node, locals, vectors));
        let pieces = read_pieces(self.emitter.layout, node);
        let size = if pieces.len() > 1 { HeadSize::Pieces } else { HeadSize::Whole };
        let mut blocks: Vec<Block<'a>> =
            pieces.into_iter().map(|words| self.read_piece(context, node, locals, vectors, words, size)).collect();
        blocks.extend(self.read_groups(context, node, &locals.leaves, size));
        match size {
            HeadSize::Pieces => out.extend(blocks.into_iter().map(Stmt::Do)),
            HeadSize::Whole => out.push(Stmt::Do(blocks.into_iter().flatten().collect())),
        }
    }

    /// Declares the locals of a node's leaves. A vector read directly has one local, of its
    /// first axis, and a double read directly one, of its high word.
    fn declare_leaves(
        &self,
        context: ReadContext<'a>,
        node: NodeId,
        locals: &ReadLocals<'a>,
        vectors: &[[LeafSlot; 3]],
    ) -> Stmt<'a> {
        let leaves = self.emitter.layout.leaves(node);
        let declared = leaves.iter().zip(&locals.leaves).enumerate().filter_map(|(slot, (leaf, name))| {
            match axis_of(vectors, slot) {
                Some(0) => Some((*name, "Vector3".into())),
                Some(_) => None,
                None if self.direct(context, leaf) == Some(Direct::F64) => None,
                None => Some((*name, self.leaf_type(leaf))),
            }
        });
        Stmt::Declare(declared.collect())
    }

    /// Reads the leaves that start in some words of a node's head. In a head read in pieces,
    /// a leaf's statements get their own block, so their locals end there.
    fn read_piece(
        &self,
        context: ReadContext<'a>,
        node: NodeId,
        locals: &ReadLocals<'a>,
        vectors: &[[LeafSlot; 3]],
        words: Range<u32>,
        size: HeadSize,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let layout = emitter.layout;
        let add = |body: &mut Block<'a>, statements: Block<'a>| {
            if size == HeadSize::Pieces && statements.len() > 1 {
                body.push(Stmt::Do(statements));
            } else {
                body.extend(statements);
            }
        };
        // Leaves in a row with the same largest value are read, then checked at once, and so
        // are floats in a row.
        let mut run = LimitRun::default();
        let mut floats = Vec::new();
        let mut run_reads = Vec::new();
        let end_run = |body: &mut Block<'a>, run: &mut LimitRun<'a>, reads: &mut Block<'a>| {
            if let Some(test) = run.take(ast) {
                reads.push(when(test, vec![self.refuse()]));
                add(body, std::mem::take(reads));
            }
        };
        let leaves = layout.leaves(node);
        let read_float = |slot: usize| {
            let leaf = &leaves[slot];
            matches!(leaf.kind, LeafKind::Value(Codec::F32))
                && leaf.is_placed()
                && words.contains(&(leaf.position / 32))
                && axis_of(vectors, slot).is_none()
        };
        let float_alone = |slot: usize| {
            read_float(slot)
                && !(slot > 0 && read_float(slot - 1))
                && !(slot + 1 < leaves.len() && read_float(slot + 1))
        };
        let mut body = self.load_words(context, node, FirstWord::Load, reach(layout, node, &words));
        for (slot, (leaf, name)) in leaves.iter().zip(&locals.leaves).enumerate() {
            if !words.contains(&(leaf.position / 32)) {
                continue;
            }
            if !matches!(leaf.kind, LeafKind::Value(Codec::F32)) && !floats.is_empty() {
                body.push(when(any_non_finite(ast, &std::mem::take(&mut floats)), vec![self.refuse()]));
            }
            if float_alone(slot) && context.sums.floats.is_none() {
                end_run(&mut body, &mut run, &mut run_reads);
                add(&mut body, self.lone_float_assign(context, leaf, *name));
                continue;
            }
            let read = match axis_of(vectors, slot) {
                // A double read whole is read at its high word, whose local holds its value.
                None if self.direct(context, leaf) == Some(Direct::F64) => None,
                None if self.direct(context, leaf) == Some(Direct::F64High) => {
                    Some(self.leaf_read(context, &leaves[slot - 1], *name))
                }
                None if leaf.is_placed() && !matches!(leaf.kind, LeafKind::Value(Codec::F64 { high: true })) => {
                    Some(self.leaf_read(context, leaf, *name))
                }
                _ => None,
            };
            if let Some((statements, Some(Check::Limit(limit)))) = read {
                if !run.joins(limit) {
                    end_run(&mut body, &mut run, &mut run_reads);
                }
                run.push(limit);
                run_reads.extend(statements);
                continue;
            }
            end_run(&mut body, &mut run, &mut run_reads);
            if let Some((statements, check)) = read {
                if let Some(Check::Finite(float)) = check {
                    floats.push(float);
                }
                add(&mut body, statements);
                continue;
            }
            match axis_of(vectors, slot) {
                Some(0) => add(&mut body, self.vector_assign(context, leaf, *name)),
                Some(_) => {}
                None if matches!(leaf.kind, LeafKind::Value(Codec::F64 { high: true })) => {
                    // The low word is already in the previous leaf's local.
                    let low = ast.name(locals.leaves[slot - 1]);
                    let high = emitter.temp('S');
                    body.push(local(high, self.extract(context, leaf)));
                    let refused = self.non_finite_double(ast.name(high));
                    body.push(when(refused, vec![self.refuse()]));
                    body.push(assign(ast.name(*name), self.emitter.call(Piece::BitsF64, [low, ast.name(high)])));
                }
                None => {}
            }
        }
        end_run(&mut body, &mut run, &mut run_reads);
        if !floats.is_empty() {
            body.push(when(any_non_finite(ast, &floats), vec![self.refuse()]));
        }
        body
    }

    /// Reads each tail into its local.
    pub(super) fn read_tails(
        &self,
        context: ReadContext<'a>,
        node: NodeId,
        locals: &ReadLocals<'a>,
        out: &mut Block<'a>,
    ) {
        let ast = self.emitter.ast;
        for (tail, value) in self.emitter.layout.tails(node).iter().zip(&locals.tails) {
            let value = *value;
            match tail {
                Tail::Optional { path, present, node: inner, delta } => {
                    out.push(local(value, ast.nil()));
                    let mut body = Vec::new();
                    let read = self.node_read(context, *inner, HeadCheck::Needed, None, &mut body);
                    body.push(assign(ast.name(value), read));
                    let present = ast.name(locals.leaves[present.0 as usize]);
                    if *delta {
                        let field = self.emitter.layout.path(*path).field.expect("a delta event's field has a name");
                        out.push(Stmt::If(vec![(present, body)], Some(self.kept_value(field, value))));
                    } else {
                        out.push(when(present, body));
                    }
                }
                Tail::Map { count, key, value: entry, .. } => {
                    let total = self.count_read(*count, locals, out);
                    self.read_map(context, *count, (*key, *entry), total, value, out);
                }
                Tail::Array { count, element, form, .. } if form.view => {
                    let total = self.count_read(*count, locals, out);
                    self.read_view(ReadContext { start: Start::Bit, ..context }, *element, total, value, out);
                }
                Tail::Array { count, element, form, .. } if form.sorted => {
                    let total = self.count_read(*count, locals, out);
                    self.read_sorted(*element, form.distinct, total, value, out);
                }
                Tail::Array { count, element, chunk: Some(chunk), form, .. } => {
                    let total = self.count_read(*count, locals, out);
                    out.extend(self.read_chunked(context, *element, *chunk, *count, total, value));
                    if form.distinct && self.from == Side::Client {
                        out.push(self.refuse_repeats(value, total));
                    }
                }
                Tail::Array { count, chunk: None, padded, form, .. } => {
                    let total = self.count_read(*count, locals, out);
                    if *padded {
                        out.push(self.align_cursor());
                    }
                    let start = if *padded { Start::Byte } else { Start::Bit };
                    let list = ReadContext { start, ..context };
                    self.read_array(list, tail, total, value, out);
                    if form.distinct && self.from == Side::Client {
                        out.push(self.refuse_repeats(value, total));
                    }
                }
                Tail::Bytes { count, kind, .. } => {
                    let total = self.count_read(*count, locals, out);
                    self.read_bytes(context, *kind, total, value, out);
                }
                Tail::Instance { kind, .. } => self.read_instance(*kind, value, out),
                Tail::Union { union, tag, variants, optional, .. } => {
                    let tag = locals.leaves[tag.0 as usize];
                    out.extend(self.read_union(context, *union, tag, variants, *optional, value));
                }
            }
        }
    }

    /// The reader function of an event too large to read inline in the frame loop.
    pub(super) fn event_reader(&self, event: &EventLayout) -> Stmt<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        emitter.begin_function();
        self.unrolled.set(0);
        let instances = self.has_instances(event.node);
        let mut body = Vec::new();
        let locals = ReadLocals::new(emitter, event.node);
        match (self.mode, event.role) {
            (Mode::Api, Role::Reply(_)) => self.read_reply(event, &locals, &mut body),
            _ => {
                let declared = &emitter.schema.events[event.event];
                if declared.delta {
                    body.extend(self.delta_start(&declared.name));
                }
                let context = ReadContext::default();
                let vectors = self.read_into(context, event.node, &locals, HeadCheck::Needed, &mut body);
                let leaves = self.names(&locals.leaves);
                let values = self.field_values(event.node, &leaves, &self.names(&locals.tails), &vectors);
                if declared.delta {
                    let kept =
                        emitter.layout.tails(event.node).iter().zip(&locals.tails).filter_map(|(tail, value)| {
                            let Tail::Optional { path, delta: true, .. } = *tail else { return None };
                            Some((
                                emitter.layout.path(path).field.expect("a delta event's field has a name"),
                                ast.name(*value),
                            ))
                        });
                    body.extend(self.delta_end(&declared.name, kept.collect()));
                }
                body.extend(self.deliver(event, values, Stmt::Call));
            }
        }
        let instance_cursor = if instances { ast.fixed("InstanceCursor") } else { ast.number(0) };
        body.push(Stmt::Return(vec![self.cursor(), ast.fixed("ByteCursor"), instance_cursor]));

        let mut parameters = vec![
            Parameter::new(Name::Fixed("Source"), "buffer"),
            Parameter::new(Name::Fixed("Cursor"), "number"),
            Parameter::new(Name::Fixed("ByteCursor"), "number"),
        ];
        if instances {
            parameters.push(Parameter::new(Name::Fixed("Instances"), "{ any }"));
            parameters.push(Parameter::new(Name::Fixed("InstanceCursor"), "number"));
        }
        if self.from == Side::Client {
            parameters.push(Parameter::new(Name::Fixed("Sender"), sender_type(self.mode)));
        }
        let name = reader_name(emitter, event);
        Stmt::Function { compile: Compile::Native, name, parameters, returns: "(number, number, number)".into(), body }
    }

    /// Reads a reply in the API and completes its call from inside the variant read, with the
    /// results as values: building the result's table and reading it back took 47 ns a reply, this 19.
    fn read_reply(&self, event: &EventLayout, locals: &ReadLocals<'a>, out: &mut Block<'a>) {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let context = ReadContext::default();
        let vectors = self.read_head_of(context, event.node, locals, HeadCheck::Needed, out);
        let fields = self.field_values(event.node, &self.names(&locals.leaves), &self.names(&locals.tails), &vectors);
        let call_id = fields[0];
        let [Tail::Union { union, tag, ref variants, optional: false, .. }] = *emitter.layout.tails(event.node) else {
            panic!("a reply's one tail is its result union");
        };
        let tag = ast.name(locals.leaves[tag.0 as usize]);
        let declared = emitter.schema.union(union);
        let branches = emitter
            .layout
            .variant_nodes(variants)
            .iter()
            .zip(&declared.variants)
            .enumerate()
            .map(|(position, (variant, declared))| {
                let mut body = Vec::new();
                let inner = ReadLocals::new(emitter, *variant);
                let vectors = self.read_into(context, *variant, &inner, HeadCheck::Needed, &mut body);
                let mut values = vec![call_id, ast.boolean(declared.name == RESULT_OK)];
                values.extend(self.field_values(
                    *variant,
                    &self.names(&inner.leaves),
                    &self.names(&inner.tails),
                    &vectors,
                ));
                body.extend(self.deliver(event, values, Stmt::Call));
                (ast.eq(tag, ast.number(position as u32)), body)
            })
            .collect();
        out.push(Stmt::If(branches, None));
    }

    pub(super) fn has_instances(&self, node: NodeId) -> bool {
        self.emitter.layout.any_tail(node, &|tail| matches!(tail, Tail::Instance { .. }))
    }
}

pub(super) fn reader_name<'a>(emitter: &Emitter<'_, 'a>, event: &EventLayout) -> Name<'a> {
    emitter.ast.symbol("reader", format!("Read{}", emitter.schema.events[event.event].name))
}
