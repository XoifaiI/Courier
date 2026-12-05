//! Single values: how each leaf's value becomes the number stored in the head, and back.

use std::borrow::Cow;

use super::read::{ReadContext, Reader};
use super::segments::Target;
use super::whole::{Direct, is_raw_int};
use super::write::{Context, WriteLocals, Writer, local_number};
use crate::codegen::declarations::{compares_names_in_turn, enum_names, index_table_name};
use crate::codegen::pieces::Piece;
use crate::layout::{Encoding, Layout, Leaf, LeafKind, NodeId, PathId, bits_for, mask};
use crate::luau::builtins::{BAND, MAX, MIN, ROUND};
use crate::luau::{Ast, Block, ExprId, Name, Stmt, assign, local, when};
use crate::schema::{EnumId, Schema};

/// The most stored values one range check gathers, so its `math.max` stays a fast call, which
/// takes up to three arguments.
pub(super) const LIMITS_TOGETHER: usize = 3;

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

/// Range checks gathered in order, so that up to `LIMITS_TOGETHER` in a row with the same
/// largest value are made at once.
#[derive(Default)]
pub(super) struct LimitRun<'a> {
    max: u64,
    stored: Vec<Name<'a>>,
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

/// The largest of `terms`, in one `math.max` call. `terms` must not be empty.
///
/// Measured: Bench's strings, four heads checked at once, read 7% faster interpreted and 8%
/// native with one call than with a call of three inside another.
pub(super) fn largest(ast: &Ast<'_>, terms: Vec<ExprId>) -> ExprId {
    match terms[..] {
        [one] => one,
        _ => ast.invoke(MAX, terms),
    }
}

/// Whether any of `stored`, which share a largest value, is above it. Several are checked with
/// one `math.max`.
///
/// Measured: a message of two rotations and a cframe took 4 to 6 ns less to read, of 255, with
/// one `math.max`.
pub(super) fn limit_exceeded<'a>(ast: &Ast<'a>, stored: &[Name<'a>], max: u64) -> ExprId {
    ast.gt(largest(ast, stored.iter().map(|name| ast.name(*name)).collect()), ast.number(max as f64))
}

impl<'a> LimitRun<'a> {
    /// Whether `limit` can join the checks gathered so far.
    pub(super) fn joins(&self, limit: Limit<'a>) -> bool {
        !self.stored.is_empty() && self.max == limit.max && self.stored.len() < LIMITS_TOGETHER
    }

    /// Adds `limit` to the run. The run must be empty or `joins` must accept it.
    pub(super) fn push(&mut self, limit: Limit<'a>) {
        debug_assert!(
            self.stored.is_empty() || self.joins(limit),
            "a limit that cannot join the run, for its largest value or a full run, waits for `take` to end it"
        );
        self.max = limit.max;
        self.stored.push(limit.stored);
    }

    /// The test for the checks gathered, if any, leaving none.
    pub(super) fn take(&mut self, ast: &Ast<'a>) -> Option<ExprId> {
        if self.stored.is_empty() {
            return None;
        }
        let test = limit_exceeded(ast, &self.stored, self.max);
        self.stored.clear();
        Some(test)
    }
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
    /// range.
    pub(super) fn stored_int(&self, min: i64, span: u64, wraps: bool, value: ExprId) -> ExprId {
        let ast = self.emitter.ast;
        let offset = ast.minus(value, min as f64);
        if wraps {
            return ast.invoke(BAND, [offset, ast.hex(span)]);
        }
        ast.invoke(BAND, [self.clamp(offset, span), ast.hex(mask(bits_for(span)))])
    }

    /// The number a float is stored as: its step from `min`, clamped to its range.
    ///
    /// Measured: `math.round` and `math.floor(x + 0.5)` took the same time natively, and the
    /// floor 6% longer interpreted.
    pub(super) fn stored_float(&self, min: f64, step: f64, steps: u64, value: ExprId) -> ExprId {
        let ast = self.emitter.ast;
        let scaled = ast.mul(ast.minus(value, min), ast.number(1.0 / step));
        ast.invoke(ROUND, [self.clamp(scaled, steps)])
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

    /// Reads a placed leaf into its local, refusing a value out of range.
    pub(super) fn leaf_assign(&self, context: ReadContext<'a>, leaf: &Leaf, name: Name<'a>) -> Block<'a> {
        let ast = self.emitter.ast;
        let LeafRead { mut statements, check } = self.leaf_read(context, leaf, name);
        if let Some(limit) = check {
            statements.push(when(limit_exceeded(ast, &[limit.stored], limit.max), vec![self.refuse()]));
        }
        statements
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
