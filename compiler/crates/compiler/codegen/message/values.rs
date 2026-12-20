//! Single values: how each leaf's value becomes the number stored in the head, and back.

use std::borrow::Cow;

use super::read::{ReadContext, Reader};
use super::segments::Target;
use super::whole::{Direct, is_raw_int};
use super::write::{Context, WriteLocals, Writer, local_number};
use crate::codegen::declarations::{compares_names_in_turn, enum_names, index_table_name};
use crate::codegen::pieces::Piece;
use crate::layout::{ByteVector, Encoding, Layout, Leaf, LeafKind, NodeId, PathId, Shape, ShapeId};
use crate::luau::builtins::{BAND, FLOOR, MAX, MIN, READU32, WRITEVEC, WRITEVEC2};
use crate::luau::{Ast, Block, ExprId, Name, Stmt, assign, local, when};
use crate::schema::{EnumId, Schema};

/// The most arguments one `math.max` fast call takes natively before falling back to C.
pub(super) const MAX_FAST_ARGS: usize = 5;

/// Which leaves `store_leaves` stores, and how.
#[derive(Clone, Copy)]
pub(super) struct Stores<'s> {
    /// Only the leaves whose slots this accepts.
    pub(super) include: &'s dyn Fn(usize) -> bool,
    /// See `Segments::predeclared`; empty outside a wide head.
    pub(super) predeclared: &'s [bool],
    /// Keep full-width ints, f32s and f64s as plain numbers, for a direct buffer write.
    pub(super) raw: bool,
}

fn every(_: usize) -> bool {
    true
}

impl Stores<'static> {
    pub(super) const ALL: Stores<'static> = Stores { include: &every, predeclared: &[], raw: false };
}

/// A range check a read still needs: the local holding a stored value, and the largest the
/// value may be.
#[derive(Clone, Copy)]
pub(super) struct Limit<'a> {
    pub(super) stored: Name<'a>,
    pub(super) max: u64,
}

/// A placed leaf read into its local, and the range check it still needs.
pub(super) struct LeafRead<'a> {
    pub(super) statements: Block<'a>,
    pub(super) check: Option<Limit<'a>>,
}

/// Whether a writer works out a leaf's number before the stream is touched, in
/// `early_values`, rather than storing it while the head is written: flags, union tags, every
/// optional enum's index, and the index of an enum matched by comparing names.
pub(super) fn is_stored_early(schema: &Schema, kind: LeafKind) -> bool {
    match kind {
        LeafKind::Value(Encoding::Bool | Encoding::Enum { optional: true, .. })
        | LeafKind::Presence
        | LeafKind::Changed
        | LeafKind::ByItem
        | LeafKind::Tag { .. } => true,
        LeafKind::Value(Encoding::Enum { id, optional: false }) => {
            compares_names_in_turn(schema.enumeration(id).values.len())
        }
        LeafKind::Value(Encoding::Int { .. } | Encoding::Float { .. } | Encoding::F32 | Encoding::F64 { .. })
        | LeafKind::Count { .. }
        | LeafKind::Rotation { .. }
        | LeafKind::Unit { .. }
        | LeafKind::Group { .. } => false,
    }
}

/// A cframe's position axis: its rotation's first slot, and which axis it is, from 0.
#[derive(Debug, Clone, Copy)]
pub(super) struct CFrameAxis {
    pub(super) rotation: usize,
    pub(super) axis: usize,
}

/// For each leaf, the cframe position axis it is, if it is one. A cframe's position axes are the
/// leaves whose path has the rotation's path as parent, and they come before the rotation's first
/// part.
pub(super) fn cframe_axes(layout: &Layout, node: NodeId) -> Vec<Option<CFrameAxis>> {
    let leaves = layout.leaves(node);
    let mut axes = vec![None; leaves.len()];
    for (slot, leaf) in leaves.iter().enumerate() {
        if let LeafKind::Rotation { part: 0, .. } = leaf.kind {
            let position =
                leaves[..slot].iter().enumerate().filter(|(_, axis)| layout.path(axis.path).parent == Some(leaf.path));
            for (axis, (other, _)) in position.enumerate() {
                axes[other] = Some(CFrameAxis { rotation: slot, axis });
            }
        }
    }
    axes
}

/// All `Shape::Vector` / `Shape::Vec2` leaves of `node` whose axes are raw `f32` leaves (not
/// CFrame positions), so a writer can pack them via `buffer.writevectorf32x3`/`x2(FLOAT_BITS, 0, v)`
/// and read their `u32` words directly instead of per-axis `FloatToBits32` calls.
fn real_vectors(layout: &Layout, node: NodeId) -> Vec<ByteVector> {
    let leaves = layout.leaves(node);
    let mut out = Vec::new();
    fn visit(layout: &Layout, leaves: &[Leaf], shape: ShapeId, out: &mut Vec<ByteVector>) {
        match layout.shape(shape) {
            Shape::Vector(axes)
                if axes.iter().all(|axis| matches!(leaves[axis.index()].kind, LeafKind::Value(Encoding::F32))) =>
            {
                out.push(ByteVector::Vec3(*axes));
            }
            Shape::Vec2(axes)
                if axes.iter().all(|axis| matches!(leaves[axis.index()].kind, LeafKind::Value(Encoding::F32))) =>
            {
                out.push(ByteVector::Vec2(*axes));
            }
            Shape::Struct(fields) => {
                for field in layout.fields(fields) {
                    visit(layout, leaves, field.shape, out);
                }
            }
            Shape::Leaf(_)
            | Shape::Vector(_)
            | Shape::Vec2(_)
            | Shape::Rotation { .. }
            | Shape::Unit { .. }
            | Shape::Tail(_) => {}
        }
    }
    visit(layout, leaves, layout.node(node).shape, &mut out);
    out
}

/// The largest of `terms`, nesting `math.max` at `MAX_FAST_ARGS` so every call stays on the
/// native fastcall path. `terms` must not be empty.
pub(super) fn max_tree(ast: &Ast<'_>, mut terms: Vec<ExprId>) -> ExprId {
    debug_assert!(!terms.is_empty(), "max_tree needs at least one term");
    while terms.len() > 1 {
        let mut next = Vec::with_capacity(terms.len().div_ceil(MAX_FAST_ARGS));
        let mut iter = terms.into_iter();
        loop {
            let chunk: Vec<ExprId> = iter.by_ref().take(MAX_FAST_ARGS).collect();
            if chunk.is_empty() {
                break;
            }
            next.push(match chunk[..] {
                [one] => one,
                _ => ast.invoke(MAX, chunk),
            });
        }
        terms = next;
    }
    terms[0]
}

/// Whether any of `stored`, which share a largest value, is above it. Several are checked with
/// `math.max`.
pub(super) fn limit_exceeded<'a>(ast: &Ast<'a>, stored: &[Name<'a>], max: u64) -> ExprId {
    let terms = stored.iter().map(|name| ast.name(*name)).collect();
    ast.gt(max_tree(ast, terms), ast.number(max as f64))
}

/// Groups `limits` by equal `max`, preserving first-seen order.
fn group_limits<'a>(limits: &[Limit<'a>]) -> Vec<(u64, Vec<Name<'a>>)> {
    let mut grouped: Vec<(u64, Vec<Name<'a>>)> = Vec::new();
    for &limit in limits {
        if let Some((_, names)) = grouped.iter_mut().find(|(max, _)| *max == limit.max) {
            names.push(limit.stored);
        } else {
            grouped.push((limit.max, vec![limit.stored]));
        }
    }
    grouped
}

/// Excess terms `max_tree(V_i) - max` for each distinct `max` in `limits`. Positive iff some
/// limit was exceeded.
pub(super) fn limit_excess_terms<'a>(ast: &Ast<'a>, limits: &[Limit<'a>]) -> Vec<ExprId> {
    group_limits(limits)
        .into_iter()
        .map(|(max, names)| {
            let terms = names.into_iter().map(|name| ast.name(name)).collect();
            ast.sub(max_tree(ast, terms), ast.number(max as f64))
        })
        .collect()
}

/// One branchless boolean expression that is true iff any limit in `limits` is exceeded.
pub(super) fn limits_test<'a>(ast: &Ast<'a>, limits: &[Limit<'a>]) -> Option<ExprId> {
    if limits.is_empty() {
        return None;
    }
    let grouped = group_limits(limits);
    if let [(max, names)] = &grouped[..] {
        return Some(limit_exceeded(ast, names, *max));
    }
    let excesses: Vec<ExprId> = grouped
        .into_iter()
        .map(|(max, names)| {
            let terms = names.into_iter().map(|name| ast.name(name)).collect();
            ast.sub(max_tree(ast, terms), ast.number(max as f64))
        })
        .collect();
    Some(ast.gt(max_tree(ast, excesses), ast.number(0)))
}

/// Updates `bad = math.max(bad, ...)` with all excess terms of `limits`.
pub(super) fn accumulate_bad<'a>(ast: &Ast<'a>, bad: Name<'a>, limits: &[Limit<'a>]) -> Option<Stmt<'a>> {
    if limits.is_empty() {
        return None;
    }
    let mut terms = vec![ast.name(bad)];
    terms.extend(limit_excess_terms(ast, limits));
    Some(assign(ast.name(bad), max_tree(ast, terms)))
}

impl<'a> Writer<'_, '_, 'a> {
    /// The numbers of the leaves `is_stored_early` picks, worked out before the stream is
    /// touched. An enum's index raises an error on a name the enum lacks.
    pub(super) fn early_values(&self, node: NodeId, locals: &WriteLocals<'a>, context: Context) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let mut out = self.union_tags(node, locals, context);
        for (slot, leaf) in emitter.layout.leaves(node).iter().enumerate() {
            if !is_stored_early(emitter.schema, leaf.kind) {
                continue;
            }
            if let Some(id) = leaf.constant_enum() {
                out.push(self.check_only_name(context, id, leaf.path));
                continue;
            }
            let value = match leaf.kind {
                LeafKind::Value(Encoding::Bool) => {
                    ast.if_else(emitter.read(leaf.path), self.flag_bit(node, slot), ast.number(0))
                }
                LeafKind::Presence => {
                    let present = ast.ne(emitter.read(leaf.path), ast.nil());
                    ast.if_else(present, self.flag_bit(node, slot), ast.number(0))
                }
                LeafKind::Changed => {
                    let changed = ast.name(self.delta.changed(leaf.path));
                    ast.if_else(changed, self.flag_bit(node, slot), ast.number(0))
                }
                LeafKind::ByItem => {
                    let by_item = ast.name(self.delta.by_item(leaf.path));
                    ast.if_else(by_item, self.flag_bit(node, slot), ast.number(0))
                }
                LeafKind::Value(Encoding::Enum { id, optional: true }) => {
                    let missing = ast.eq(emitter.read(leaf.path), ast.nil());
                    let index = self.enum_index(context, id, emitter.read(leaf.path), 1, leaf.path);
                    ast.if_else(missing, ast.number(0), index)
                }
                LeafKind::Value(Encoding::Enum { id, optional: false }) => {
                    self.enum_index(context, id, emitter.read(leaf.path), 0, leaf.path)
                }
                // `union_tags` stored it, above.
                LeafKind::Tag { .. } => continue,
                LeafKind::Value(
                    Encoding::Int { .. } | Encoding::Float { .. } | Encoding::F32 | Encoding::F64 { .. },
                )
                | LeafKind::Count { .. }
                | LeafKind::Rotation { .. }
                | LeafKind::Unit { .. }
                | LeafKind::Group { .. } => unreachable!("is_stored_early leaves these to the head"),
            };
            out.push(local_number(locals.leaves[slot], value));
        }
        out
    }

    /// A flag's bit in its head word.
    fn flag_bit(&self, node: NodeId, slot: usize) -> ExprId {
        self.emitter.ast.hex(1 << self.emitter.layout.leaves(node)[slot].offset_in_word())
    }

    /// The stored number of each leaf `stores` includes, in its local.
    pub(super) fn store_leaves(
        &self,
        node: NodeId,
        locals: &WriteLocals<'a>,
        context: Context,
        stores: Stores,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let leaves = emitter.layout.leaves(node);
        let axes = cframe_axes(emitter.layout, node);
        let vectors: Vec<ByteVector> = if stores.raw {
            Vec::new()
        } else {
            real_vectors(emitter.layout, node)
                .into_iter()
                .filter(|vec| vec.axes().iter().all(|a| (stores.include)(a.index()) && axes[a.index()].is_none()))
                .collect()
        };
        let mut positions: Vec<Option<[Name<'a>; 3]>> = vec![None; leaves.len()];
        // PackCFrame returns a cframe's position and its rotation's four parts at once.
        let pack = |rotation: usize, position: [Name<'a>; 3]| {
            let LeafKind::Rotation { steps, .. } = leaves[rotation].kind else {
                panic!("a rotation starts at its first part");
            };
            let packed = self.emitter.call(Piece::PackCFrame, [emitter.read(leaves[rotation].path), ast.number(steps)]);
            let mut targets: Vec<Target<'a>> = position.iter().map(|name| Target { name: *name, slot: None }).collect();
            targets.extend((rotation..rotation + 4).map(|slot| Target { name: locals.leaves[slot], slot: Some(slot) }));
            self.unpack(&targets, packed, &locals.leaves, stores.predeclared)
        };
        let mut out = Vec::new();
        for (slot, leaf) in leaves.iter().enumerate() {
            if matches!(leaf.kind, LeafKind::Group { .. }) || !(stores.include)(slot) {
                continue;
            }
            if let Some(vec) = vectors.iter().find(|v| v.axes().iter().any(|a| a.index() == slot)) {
                if vec.first().index() == slot {
                    let vec_path = emitter.layout.path(leaf.path).parent.expect("an axis is a field of its vector");
                    let scratch = emitter.piece(Piece::FloatBits);
                    let write = if vec.is_vec2() { WRITEVEC2 } else { WRITEVEC };
                    out.push(ast.run(ast.invoke(write, [scratch, ast.number(0), emitter.read(vec_path)])));
                    for (axis_idx, &axis_slot) in vec.axes().iter().enumerate() {
                        let word = ast.invoke(READU32, [scratch, ast.number((axis_idx * 4) as u32)]);
                        out.push(self.bind(axis_slot.index(), &locals.leaves, word, stores.predeclared));
                    }
                }
                continue;
            }
            let value = match axes[slot] {
                Some(CFrameAxis { rotation, axis }) => {
                    if axis == 0 {
                        let position = [emitter.temp('K'), emitter.temp('K'), emitter.temp('K')];
                        out.extend(pack(rotation, position));
                        positions[rotation] = Some(position);
                    }
                    let position = positions[rotation].expect("a position is packed at its first axis");
                    ast.name(position[axis])
                }
                None => emitter.read(leaf.path),
            };
            if is_stored_early(emitter.schema, leaf.kind) {
                // `early_values` stored it. The read above is still made: it counts as the second
                // read of the field, so `hoist` puts the field in a local, and an enum's chain of
                // comparisons reads that local rather than the field each time.
                continue;
            }
            let stored = match leaf.kind {
                LeafKind::Value(_) => {
                    out.extend(self.store_value(slot, leaf, value, &locals.leaves, context, stores));
                    continue;
                }
                LeafKind::Count { .. } if locals.is_count(slot) => continue,
                LeafKind::Count { min } => {
                    let count = self.count_local(node, slot, locals);
                    ast.minus(ast.name(count), f64::from(min))
                }
                LeafKind::Rotation { part: 0, .. } if positions[slot].is_none() => {
                    // A rotation with no position.
                    out.extend(pack(slot, [Name::Fixed("_"); 3]));
                    continue;
                }
                LeafKind::Unit { part: 0, steps } => {
                    let packed = self.emitter.call(Piece::PackUnit, [value, ast.number(steps / 2)]);
                    let targets = [Target::leaf(&locals.leaves, slot), Target::leaf(&locals.leaves, slot + 1)];
                    out.extend(self.unpack(&targets, packed, &locals.leaves, stores.predeclared));
                    out.push(self.direction_check(context, ast.name(locals.leaves[slot]), leaf.path));
                    continue;
                }
                // The other parts come from the call at the first part.
                LeafKind::Rotation { .. } | LeafKind::Unit { .. } | LeafKind::Group { .. } => continue,
                LeafKind::Presence | LeafKind::Changed | LeafKind::ByItem | LeafKind::Tag { .. } => {
                    unreachable!("is_stored_early leaves flags and tags to early_values")
                }
            };
            out.push(self.bind(slot, &locals.leaves, stored, stores.predeclared));
        }
        out.extend(self.store_groups(node, &locals.leaves, stores.include, stores.predeclared));
        out
    }

    /// Stores a value leaf's number in its local: declares it, or assigns it if predeclared.
    /// An `f32` or `f64` goes as it is, NaN and infinity included: a game may send `math.huge`.
    fn store_value(
        &self,
        slot: usize,
        leaf: &Leaf,
        value: ExprId,
        locals: &[Name<'a>],
        context: Context,
        stores: Stores,
    ) -> Block<'a> {
        let ast = self.emitter.ast;
        let LeafKind::Value(encoding) = leaf.kind else {
            panic!("only a value leaf has an encoding");
        };
        let bind = |stored| vec![self.bind(slot, locals, stored, stores.predeclared)];
        match encoding {
            // Stored with its low word.
            Encoding::F64 { high: true } => Vec::new(),
            Encoding::Bool | Encoding::Enum { optional: true, .. } => {
                unreachable!("is_stored_early leaves flags and optional enums to early_values")
            }
            Encoding::Int { min, wraps: true, .. } if stores.raw && is_raw_int(leaf) => {
                bind(ast.minus(value, min as f64))
            }
            Encoding::Int { min, span, wraps } => bind(self.stored_int(min, span, wraps, value)),
            Encoding::Float { min, step, steps } => bind(self.stored_float(min, step, steps, value)),
            // An enum matched by comparing names is stored early, so this one is looked up.
            Encoding::Enum { id, optional: false } => bind(self.enum_index(context, id, value, 0, leaf.path)),
            Encoding::F32 | Encoding::F64 { high: false } if stores.raw => bind(value),
            Encoding::F32 => bind(self.emitter.call(Piece::FloatToBits32, [value])),
            Encoding::F64 { high: false } => {
                let targets = [Target::leaf(locals, slot), Target::leaf(locals, slot + 1)];
                self.unpack(&targets, self.emitter.call(Piece::FloatToBits64, [value]), locals, stores.predeclared)
            }
        }
    }

    fn clamp(&self, value: ExprId, max: u64) -> ExprId {
        let ast = self.emitter.ast;
        ast.invoke(MIN, [ast.invoke(MAX, [ast.number(0), value]), ast.number(max as f64)])
    }

    /// The number an int is stored as: less `min`, then wrapped to its width or clamped to its
    /// range and floored (stays in doubles: 1 `vroundsd` vs `bit32.band` f2i+and+i2f).
    pub(super) fn stored_int(&self, min: i64, span: u64, wraps: bool, value: ExprId) -> ExprId {
        let ast = self.emitter.ast;
        let offset = ast.minus(value, min as f64);
        if wraps {
            return ast.invoke(BAND, [offset, ast.hex(span)]);
        }
        ast.invoke(FLOOR, [self.clamp(offset, span)])
    }

    /// The number a float is stored as: its step from `min`, clamped to its range, rounded via
    /// `math.floor(... + 0.5)` (1 x64 insn vs 5 for `math.round`). When `min` is not huge
    /// relative to the range, `-min * inv + 0.5` folds into one constant add, eliminating both
    /// `- min` and `+ 0.5`.
    pub(super) fn stored_float(&self, min: f64, step: f64, steps: u64, value: ExprId) -> ExprId {
        let ast = self.emitter.ast;
        let inv = 1.0 / step;
        let shifted = if min == 0.0 {
            ast.plus(ast.mul(value, ast.number(inv)), 0.5)
        } else if min.abs() <= (steps as f64) * step * 2.0 {
            ast.plus(ast.mul(value, ast.number(inv)), -min * inv + 0.5)
        } else {
            ast.plus(ast.mul(ast.minus(value, min), ast.number(inv)), 0.5)
        };
        ast.invoke(FLOOR, [self.clamp(shifted, steps)])
    }

    /// Fails if `PackUnit` found no direction, which it marks by a NaN `first` part.
    fn direction_check(&self, context: Context, first: ExprId, path: PathId) -> Stmt<'a> {
        let ast = self.emitter.ast;
        let message =
            format!("Courier: {} must be a direction: a finite vector that is not zero", self.place(context, path));
        when(ast.ne(first, first), vec![self.fail(message)])
    }

    /// The index of an enum value, plus `offset`.
    fn enum_index(&self, context: Context, id: EnumId, value: ExprId, offset: u32, path: PathId) -> ExprId {
        let declared = self.emitter.schema.enumeration(id);
        let message = format!("Courier: {} is not a name of enum {}", self.place(context, path), declared.name);
        if !compares_names_in_turn(declared.values.len()) {
            return self.look_up(index_table_name(self.emitter.ast, &declared.name), value, offset, message);
        }
        let names: Vec<&str> = declared.values.iter().map(|name| name.as_ref()).collect();
        self.chain(&names, value, offset, message)
    }

    /// Raises an error unless the value at `path` is the name of an enum's only value.
    fn check_only_name(&self, context: Context, id: EnumId, path: PathId) -> Stmt<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let declared = emitter.schema.enumeration(id);
        let message = format!("Courier: {} is not a name of enum {}", self.place(context, path), declared.name);
        let only = ast.string(declared.values[0].to_string());
        when(ast.ne(emitter.read(path), only), vec![self.fail(message)])
    }

    /// `(table[key] or error(message)) + offset`: the index of a name in a large enum or union.
    pub(super) fn look_up(&self, table: Name<'a>, key: ExprId, offset: u32, message: String) -> ExprId {
        let ast = self.emitter.ast;
        let found = ast.or(ast.index(ast.name(table), key), self.error(message));
        if offset == 0 { found } else { ast.add(found, ast.number(offset)) }
    }

    /// `if value == names[1] then offset elseif value == names[2] then offset + 1 ... else
    /// error(message)`, as nested if-expressions: the index of a name in a small enum or union.
    pub(super) fn chain(&self, names: &[&str], value: ExprId, offset: u32, message: String) -> ExprId {
        let ast = self.emitter.ast;
        let mut out = self.error(message);
        for (index, name) in names.iter().enumerate().rev() {
            out = ast.if_else(ast.eq(value, ast.string((*name).to_string())), ast.number(offset + index as u32), out);
        }
        out
    }
}

impl<'a> Reader<'_, '_, 'a> {
    /// The Luau type of a leaf's local.
    pub(super) fn leaf_type(&self, leaf: &Leaf) -> Cow<'a, str> {
        match leaf.kind {
            LeafKind::Presence | LeafKind::Changed | LeafKind::ByItem | LeafKind::Value(Encoding::Bool) => {
                "boolean".into()
            }
            LeafKind::Value(Encoding::Enum { id, optional }) => {
                let name: &'a str = &self.emitter.schema.enumeration(id).name;
                if optional { format!("{name}?").into() } else { name.into() }
            }
            LeafKind::Value(Encoding::Int { .. } | Encoding::Float { .. } | Encoding::F32 | Encoding::F64 { .. })
            | LeafKind::Count { .. }
            | LeafKind::Tag { .. }
            | LeafKind::Rotation { .. }
            | LeafKind::Unit { .. }
            | LeafKind::Group { .. } => "number".into(),
        }
    }

    /// The value a leaf's stored number stands for.
    pub(super) fn leaf_value(&self, context: ReadContext<'a>, leaf: &Leaf, stored: ExprId) -> ExprId {
        let ast = self.emitter.ast;
        match leaf.kind {
            LeafKind::Count { min } => ast.plus(stored, f64::from(min)),
            LeafKind::Value(Encoding::Int { min, .. }) => ast.plus(stored, min as f64),
            LeafKind::Value(Encoding::Float { min, step, .. }) => ast.plus(ast.mul(stored, ast.number(step)), min),
            LeafKind::Value(Encoding::Enum { id, optional: false }) => {
                ast.index(self.enum_names(id), ast.add(stored, ast.number(1)))
            }
            LeafKind::Value(Encoding::Enum { id, optional: true }) => {
                let value =
                    ast.if_else(ast.eq(stored, ast.number(0)), ast.nil(), ast.index(self.enum_names(id), stored));
                ast.cast(value, format!("{}?", self.emitter.schema.enumeration(id).name))
            }
            LeafKind::Value(Encoding::F32) if self.direct(context, leaf).is_some() => stored,
            LeafKind::Value(Encoding::F32) => self.emitter.call(Piece::BitsToFloat32, [stored]),
            LeafKind::Tag { .. }
            | LeafKind::Rotation { .. }
            | LeafKind::Unit { .. }
            | LeafKind::Group { .. }
            | LeafKind::Value(Encoding::F64 { high: false }) => stored,
            LeafKind::Value(Encoding::F64 { high: true }) => panic!("a double's high word is read with its low word"),
            LeafKind::Presence | LeafKind::Changed | LeafKind::ByItem | LeafKind::Value(Encoding::Bool) => {
                panic!("flags are read with flag_value")
            }
        }
    }

    fn enum_names(&self, id: EnumId) -> ExprId {
        let ast = self.emitter.ast;
        ast.name(enum_names(ast, self.emitter.schema.enumeration(id)))
    }

    /// Reads a placed leaf into its local, and returns the check it still needs, which the
    /// caller may make together with its neighbours'.
    pub(super) fn leaf_read(&self, context: ReadContext<'a>, leaf: &Leaf, name: Name<'a>) -> LeafRead<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let target = ast.name(name);
        if leaf.is_flag() {
            return LeafRead { statements: vec![assign(target, self.flag_value(leaf))], check: None };
        }
        let whole_double = self.direct(context, leaf) == Some(Direct::F64);
        if matches!(leaf.kind, LeafKind::Value(Encoding::F32)) || whole_double {
            let read = assign(target, self.leaf_value(context, leaf, self.extract(context, leaf)));
            return LeafRead { statements: vec![read], check: None };
        }
        let stored = emitter.temp('S');
        let unchecked = || LeafRead {
            statements: vec![assign(target, self.leaf_value(context, leaf, self.extract(context, leaf)))],
            check: None,
        };
        if (context.checked || !self.checks_values()) && leaf.check_max().is_some() {
            return unchecked();
        }
        match leaf.check_max() {
            Some(max) => {
                let stored_value = ast.name(stored);
                let value = self.leaf_value(context, leaf, stored_value);
                if value == stored_value {
                    let statements = vec![assign(target, self.extract(context, leaf))];
                    return LeafRead { statements, check: Some(Limit { stored: name, max }) };
                }
                let statements = vec![local(stored, self.extract(context, leaf)), assign(target, value)];
                LeafRead { statements, check: Some(Limit { stored, max }) }
            }
            None => unchecked(),
        }
    }
}
