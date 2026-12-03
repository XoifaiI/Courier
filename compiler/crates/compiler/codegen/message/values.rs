//! Single values: how each leaf's value becomes the number stored in the head, and back.

use crate::codegen::pieces::Piece;
use std::borrow::Cow;

use super::read::{ReadContext, Reader};
use super::whole::{Direct, is_raw_int};
use super::write::{Context, WriteLocals, Writer, number};
use crate::codegen::luau_types::{enum_index_table, enum_names};
use crate::layout::{Codec, Layout, Leaf, LeafKind, NodeId, PathId, bits_for, mask};
use crate::luau::builtins::{ABS, BAND, MAX, MIN, ROUND};
use crate::luau::{Ast, Block, ExprId, Name, Stmt, assign, increase, local, when};
use crate::schema::{EnumId, Schema};

/// Enums and unions with at most this many names are matched by comparing names in turn;
/// larger ones look the name up in a table.
const MAX_CHAIN: usize = 8;

/// Whether `count` names are matched by comparing them in turn, rather than looked up.
pub fn is_matched_in_turn(count: usize) -> bool {
    count <= MAX_CHAIN
}

/// The smallest number that becomes infinity as an f32: halfway between the largest f32 and
/// 2^128. A finite number below it in size rounds to a finite f32.
pub(super) const F32_LIMIT: f64 = 340_282_356_779_733_661_637_539_395_458_142_568_448.0;

/// The exponent bits of an f32, and of the high word of an f64. All set means NaN or infinity.
pub(super) const F32_EXPONENT: u64 = 0x7F80_0000;
pub(super) const F64_EXPONENT: u64 = 0x7FF0_0000;

/// Which leaves `store_leaves` stores, and how.
#[derive(Clone, Copy)]
pub(super) struct Stores<'s> {
    /// Only the leaves whose slots this accepts.
    pub(super) include: &'s dyn Fn(usize) -> bool,
    /// See `Pieces::predeclared`; empty outside a wide head.
    pub(super) predeclared: &'s [bool],
    /// Keep full-width ints and f32s as plain numbers, for a direct buffer write.
    pub(super) raw: bool,
}

fn every(_: usize) -> bool {
    true
}

impl Stores<'static> {
    pub(super) const ALL: Stores<'static> = Stores { include: &every, predeclared: &[], raw: false };
}

pub(super) fn is_chained(schema: &Schema, id: EnumId) -> bool {
    is_matched_in_turn(schema.enumeration(id).values.len())
}

/// For each leaf that is a cframe's position axis, its rotation's first slot and which axis it is.
pub(super) fn cframe_axes(layout: &Layout, node: NodeId) -> Vec<Option<(usize, usize)>> {
    let leaves = layout.leaves(node);
    let mut axes = vec![None; leaves.len()];
    for (slot, leaf) in leaves.iter().enumerate() {
        if let LeafKind::Rotation { part: 0, .. } = leaf.kind {
            let position =
                leaves[..slot].iter().enumerate().filter(|(_, axis)| layout.path(axis.path).parent == Some(leaf.path));
            for (axis, (other, _)) in position.enumerate() {
                axes[other] = Some((slot, axis));
            }
        }
    }
    axes
}

impl<'a> Writer<'_, '_, 'a> {
    /// The values found before the stream is touched: flags, union tags, and enum indexes
    /// found by comparing names, which raise an error on a name the enum lacks.
    pub(super) fn early_values(&self, node: NodeId, locals: &WriteLocals<'a>, context: Context) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let mut out = self.union_tags(node, locals, context);
        for (slot, leaf) in emitter.layout.leaves(node).iter().enumerate() {
            let value = match leaf.kind {
                LeafKind::Value(Codec::Bool) => {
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
                LeafKind::Value(Codec::Enum { id, optional: true }) => {
                    let missing = ast.eq(emitter.read(leaf.path), ast.nil());
                    let index = self.enum_index(context, id, emitter.read(leaf.path), 1, leaf.path);
                    ast.if_else(missing, ast.number(0), index)
                }
                LeafKind::Value(Codec::Enum { id, optional: false }) => {
                    if !is_chained(emitter.schema, id) {
                        continue;
                    }
                    self.enum_index(context, id, emitter.read(leaf.path), 0, leaf.path)
                }
                LeafKind::Value(Codec::Int { .. } | Codec::Float { .. } | Codec::F32 | Codec::F64 { .. })
                | LeafKind::Count { .. }
                | LeafKind::Tag { .. }
                | LeafKind::Rotation { .. }
                | LeafKind::Unit { .. }
                | LeafKind::Group { .. } => continue,
            };
            out.push(number(locals.leaves[slot], value));
        }
        out
    }

    /// A flag's bit in its head word.
    fn flag_bit(&self, node: NodeId, slot: usize) -> ExprId {
        self.emitter.ast.hex(1 << (self.emitter.layout.leaves(node)[slot].position % 32))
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
            let mut targets: Vec<(Name<'a>, Option<usize>)> = position.iter().map(|name| (*name, None)).collect();
            targets.extend((rotation..rotation + 4).map(|slot| (locals.leaves[slot], Some(slot))));
            self.unpack(&targets, packed, &locals.leaves, stores.predeclared)
        };
        let mut out = Vec::new();
        // Floats in a row are checked together after the last of them.
        let mut floats = Vec::new();
        for (slot, leaf) in leaves.iter().enumerate() {
            if matches!(leaf.kind, LeafKind::Group { .. }) || !(stores.include)(slot) {
                continue;
            }
            if !matches!(leaf.kind, LeafKind::Value(Codec::F32 | Codec::F64 { .. })) {
                out.extend(self.finite_checks(context, &std::mem::take(&mut floats)));
            }
            let value = match axes[slot] {
                Some((rotation, axis)) => {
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
            let stored = match leaf.kind {
                LeafKind::Value(_) => {
                    out.extend(self.store_value(slot, leaf, value, &locals.leaves, context, stores, &mut floats));
                    continue;
                }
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
                    let targets = [(locals.leaves[slot], Some(slot)), (locals.leaves[slot + 1], Some(slot + 1))];
                    out.extend(self.unpack(&targets, packed, &locals.leaves, stores.predeclared));
                    out.push(self.direction_check(context, ast.name(locals.leaves[slot]), leaf.path));
                    continue;
                }
                LeafKind::Presence
                | LeafKind::Changed
                | LeafKind::Tag { .. }
                | LeafKind::Rotation { .. }
                | LeafKind::Unit { .. }
                | LeafKind::Group { .. } => {
                    continue;
                }
            };
            out.push(self.bind(slot, &locals.leaves, stored, stores.predeclared));
        }
        out.extend(self.finite_checks(context, &floats));
        out.extend(self.store_groups(node, &locals.leaves, stores.include, stores.predeclared));
        out
    }

    /// Fails unless every float in `floats`, stored in a row, is finite. Floats whose bits
    /// share an exponent are tested at once, by the largest of their exponents, and only when
    /// one is all set are they tested in turn to name it. In Roblox, Bench's Input, of six
    /// f32s, wrote in 52 ns rather than 63, and its State of 64 positions in 1579 rather than
    /// 1884. Floats apart are not: Wide's three f64s 20 fields apart, tested after the last,
    /// took 8.8% more native code to write.
    fn finite_checks(&self, context: Context, floats: &[FloatBits<'a>]) -> Block<'a> {
        let ast = self.emitter.ast;
        let mut out = Vec::new();
        for exponent in [F32_EXPONENT, F64_EXPONENT] {
            let shared: Vec<&FloatBits<'a>> = floats.iter().filter(|float| float.exponent == exponent).collect();
            let each: Block<'a> = shared
                .iter()
                .map(|float| self.finite_bits(context, ast.name(float.bits), exponent, float.path))
                .collect();
            match shared[..] {
                [] => {}
                [_] => out.extend(each),
                _ => {
                    let exponents =
                        shared.iter().map(|float| ast.invoke(BAND, [ast.name(float.bits), ast.hex(exponent)]));
                    out.push(when(ast.eq(largest(ast, exponents.collect()), ast.hex(exponent)), each));
                }
            }
        }
        out
    }

    /// Stores a value leaf's number in its local: declares it, or assigns it if predeclared.
    /// A float stored as its bits is added to `floats`, to be checked to be finite.
    #[allow(clippy::too_many_arguments)]
    fn store_value(
        &self,
        slot: usize,
        leaf: &Leaf,
        value: ExprId,
        locals: &[Name<'a>],
        context: Context,
        stores: Stores,
        floats: &mut Vec<FloatBits<'a>>,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let LeafKind::Value(codec) = leaf.kind else {
            panic!("only a value leaf has a codec");
        };
        let bind = |stored| vec![self.bind(slot, locals, stored, stores.predeclared)];
        match codec {
            Codec::Bool | Codec::Enum { optional: true, .. } | Codec::F64 { high: true } => Vec::new(),
            Codec::Int { min, wraps: true, .. } if stores.raw && is_raw_int(leaf) => bind(ast.minus(value, min as f64)),
            Codec::Int { min, span, wraps: true } => {
                bind(ast.invoke(BAND, [ast.minus(value, min as f64), ast.hex(span)]))
            }
            Codec::Int { min, span, wraps: false } => {
                let clamped = self.clamp(ast.minus(value, min as f64), span);
                bind(ast.invoke(BAND, [clamped, ast.hex(mask(bits_for(span)))]))
            }
            Codec::Float { min, step, steps } => {
                let scaled = ast.mul(ast.minus(value, min), ast.number(1.0 / step));
                // `math.round` rather than `math.floor(x + 0.5)`: the two took the same time
                // natively, and the floor 6% longer interpreted.
                bind(ast.invoke(ROUND, [self.clamp(scaled, steps)]))
            }
            Codec::Enum { id, optional: false } if is_chained(emitter.schema, id) => Vec::new(),
            Codec::Enum { id, optional: false } => bind(self.enum_index(context, id, value, 0, leaf.path)),
            Codec::F32 if stores.raw => vec![
                self.bind(slot, locals, value, stores.predeclared),
                self.finite_f32(context, ast.name(locals[slot]), leaf.path),
            ],
            Codec::F32 => {
                floats.push(FloatBits { bits: locals[slot], exponent: F32_EXPONENT, path: leaf.path });
                bind(self.emitter.call(Piece::F32Bits, [value]))
            }
            Codec::F64 { high: false } if stores.raw => vec![
                self.bind(slot, locals, value, stores.predeclared),
                self.finite_f64(context, ast.name(locals[slot]), leaf.path),
            ],
            Codec::F64 { high: false } => {
                floats.push(FloatBits { bits: locals[slot + 1], exponent: F64_EXPONENT, path: leaf.path });
                let targets = [(locals[slot], Some(slot)), (locals[slot + 1], Some(slot + 1))];
                self.unpack(&targets, self.emitter.call(Piece::F64Bits, [value]), locals, stores.predeclared)
            }
        }
    }

    fn clamp(&self, value: ExprId, max: u64) -> ExprId {
        let ast = self.emitter.ast;
        ast.invoke(MIN, [ast.invoke(MAX, [ast.number(0), value]), ast.number(max as f64)])
    }

    /// Fails unless the float whose bits are `bits` is finite.
    fn finite_bits(&self, context: Context, bits: ExprId, exponent: u64, path: PathId) -> Stmt<'a> {
        let ast = self.emitter.ast;
        let message = format!("Courier: {} must be a finite number, not NaN or infinity", self.place(context, path));
        when(ast.eq(ast.invoke(BAND, [bits, ast.hex(exponent)]), ast.hex(exponent)), vec![self.fail(message)])
    }

    /// Fails unless `value` stays finite as an f32. Written as `not (x < limit)` so NaN fails.
    pub(super) fn finite_f32(&self, context: Context, value: ExprId, path: PathId) -> Stmt<'a> {
        let ast = self.emitter.ast;
        let message = format!("Courier: {} must be a finite number, not NaN or infinity", self.place(context, path));
        when(ast.not(ast.lt(ast.invoke(ABS, [value]), ast.number(F32_LIMIT))), vec![self.fail(message)])
    }

    /// Fails if `PackUnit` found no direction, which it marks by a NaN `first` part.
    fn direction_check(&self, context: Context, first: ExprId, path: PathId) -> Stmt<'a> {
        let ast = self.emitter.ast;
        let message =
            format!("Courier: {} must be a direction: a finite vector that is not zero", self.place(context, path));
        when(ast.ne(first, first), vec![self.fail(message)])
    }

    /// Fails unless `value` is finite: `x - x` is NaN for NaN and infinity, and 0 otherwise.
    fn finite_f64(&self, context: Context, value: ExprId, path: PathId) -> Stmt<'a> {
        let ast = self.emitter.ast;
        let message = format!("Courier: {} must be a finite number, not NaN or infinity", self.place(context, path));
        when(ast.ne(ast.sub(value, value), ast.number(0)), vec![self.fail(message)])
    }

    /// The index of an enum value, plus `offset`.
    fn enum_index(&self, context: Context, id: EnumId, value: ExprId, offset: u32, path: PathId) -> ExprId {
        let declared = self.emitter.schema.enumeration(id);
        let message = format!("Courier: {} is not a name of enum {}", self.place(context, path), declared.name);
        if !is_chained(self.emitter.schema, id) {
            return self.look_up(enum_index_table(self.emitter.ast, declared), value, offset, message);
        }
        let names: Vec<&str> = declared.values.iter().map(|name| name.as_ref()).collect();
        self.chain(&names, value, offset, message)
    }

    /// `(table[key] or error(message)) + offset`: the index of a name in a large enum or union.
    pub(super) fn look_up(&self, table: Name<'a>, key: ExprId, offset: u32, message: String) -> ExprId {
        let ast = self.emitter.ast;
        let found = ast.or(ast.index(ast.name(table), key), self.error(message));
        if offset == 0 { found } else { ast.add(found, ast.number(offset)) }
    }

    /// `value == names[1] and offset + 1 or value == names[2] and ... or error(message)`,
    /// written as nested if-expressions.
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
            LeafKind::Presence | LeafKind::Changed | LeafKind::Value(Codec::Bool) => "boolean".into(),
            LeafKind::Value(Codec::Enum { id, optional }) => {
                let name: &'a str = &self.emitter.schema.enumeration(id).name;
                if optional { format!("{name}?").into() } else { name.into() }
            }
            LeafKind::Value(Codec::Int { .. } | Codec::Float { .. } | Codec::F32 | Codec::F64 { .. })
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
            LeafKind::Count { min } => ast.minus(stored, -f64::from(min)),
            LeafKind::Value(Codec::Int { min, .. }) => ast.minus(stored, -(min as f64)),
            LeafKind::Value(Codec::Float { min, step, .. }) => ast.minus(ast.mul(stored, ast.number(step)), -min),
            LeafKind::Value(Codec::Enum { id, optional: false }) => {
                ast.index(self.enum_names(id), ast.add(stored, ast.number(1)))
            }
            LeafKind::Value(Codec::Enum { id, optional: true }) => {
                let value =
                    ast.if_else(ast.eq(stored, ast.number(0)), ast.nil(), ast.index(self.enum_names(id), stored));
                ast.cast(value, format!("{}?", self.emitter.schema.enumeration(id).name))
            }
            LeafKind::Value(Codec::F32) if self.direct(context, leaf).is_some() => stored,
            LeafKind::Value(Codec::F32) => self.emitter.call(Piece::BitsF32, [stored]),
            LeafKind::Tag { .. }
            | LeafKind::Rotation { .. }
            | LeafKind::Unit { .. }
            | LeafKind::Group { .. }
            | LeafKind::Value(Codec::F64 { high: false }) => stored,
            LeafKind::Value(Codec::F64 { high: true }) => panic!("a double's high word is read with its low word"),
            LeafKind::Presence | LeafKind::Changed | LeafKind::Value(Codec::Bool) => {
                panic!("flags are read with flag_value")
            }
        }
    }

    fn enum_names(&self, id: EnumId) -> ExprId {
        let ast = self.emitter.ast;
        ast.name(enum_names(ast, self.emitter.schema.enumeration(id)))
    }

    /// The test that refuses an f32 read alone, stored as `stored`: NaN or infinity. Its bits
    /// are tested before they become a number, which took 248 bytes less native code than
    /// testing the number; floats in a row are tested as numbers, at once.
    pub(super) fn lone_non_finite(&self, context: ReadContext<'a>, leaf: &Leaf, stored: ExprId) -> ExprId {
        let ast = self.emitter.ast;
        if self.direct(context, leaf) == Some(Direct::F32) {
            return ast.not(ast.lt(ast.invoke(ABS, [stored]), ast.number(F32_LIMIT)));
        }
        ast.eq(ast.invoke(BAND, [stored, ast.hex(F32_EXPONENT)]), ast.hex(F32_EXPONENT))
    }

    /// Reads an f32 with no f32 read beside it into its local, refusing NaN or infinity.
    pub(super) fn lone_float_assign(&self, context: ReadContext<'a>, leaf: &Leaf, name: Name<'a>) -> Block<'a> {
        let ast = self.emitter.ast;
        let stored = self.emitter.temp('S');
        vec![
            local(stored, self.extract(context, leaf)),
            when(self.lone_non_finite(context, leaf, ast.name(stored)), vec![self.refuse()]),
            assign(ast.name(name), self.leaf_value(context, leaf, ast.name(stored))),
        ]
    }

    /// The test that refuses a double whose high word is `high`: NaN or infinity.
    pub(super) fn non_finite_double(&self, high: ExprId) -> ExprId {
        let ast = self.emitter.ast;
        ast.eq(ast.invoke(BAND, [high, ast.hex(F64_EXPONENT)]), ast.hex(F64_EXPONENT))
    }

    /// Reads a placed leaf into its local, refusing a value out of range.
    pub(super) fn leaf_assign(&self, context: ReadContext<'a>, leaf: &Leaf, name: Name<'a>) -> Block<'a> {
        let ast = self.emitter.ast;
        if matches!(leaf.kind, LeafKind::Value(Codec::F32)) && context.sums.floats.is_none() {
            return self.lone_float_assign(context, leaf, name);
        }
        let (mut statements, check) = self.leaf_read(context, leaf, name);
        let refused = match check {
            Some(Check::Limit(limit)) => limit_exceeded(ast, &[limit.stored], limit.max),
            Some(Check::Finite(float)) => any_non_finite(ast, &[float]),
            None => return statements,
        };
        statements.push(when(refused, vec![self.refuse()]));
        statements
    }

    /// Reads a placed leaf into its local, and returns the check it still needs, which the
    /// caller may make together with its neighbours'.
    pub(super) fn leaf_read(
        &self,
        context: ReadContext<'a>,
        leaf: &Leaf,
        name: Name<'a>,
    ) -> (Block<'a>, Option<Check<'a>>) {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let target = ast.name(name);
        if leaf.is_flag() {
            return (vec![assign(target, self.flag_value(leaf))], None);
        }
        let whole_double = self.direct(context, leaf) == Some(Direct::F64);
        if matches!(leaf.kind, LeafKind::Value(Codec::F32)) || whole_double {
            let read = assign(target, self.leaf_value(context, leaf, self.extract(context, leaf)));
            return match context.sums.floats {
                // One check after the list's loop.
                Some(sum) => (vec![read, increase(ast.name(sum), ast.mul(target, ast.number(0)))], None),
                None => (vec![read], Some(Check::Finite(name))),
            };
        }
        let stored = emitter.temp('S');
        if let (Some(raw), Some(_)) = (context.raw, leaf.check_max) {
            // The caller checks the largest of several raw values at once.
            let statements = vec![
                assign(ast.name(raw), self.extract(context, leaf)),
                assign(target, self.leaf_value(context, leaf, ast.name(raw))),
            ];
            return (statements, None);
        }
        if context.checked && leaf.check_max.is_some() {
            return (vec![assign(target, self.leaf_value(context, leaf, self.extract(context, leaf)))], None);
        }
        match leaf.check_max {
            Some(max) => {
                let statements = vec![
                    local(stored, self.extract(context, leaf)),
                    assign(target, self.leaf_value(context, leaf, ast.name(stored))),
                ];
                (statements, Some(Check::Limit(Limit { stored, max })))
            }
            None => (vec![assign(target, self.leaf_value(context, leaf, self.extract(context, leaf)))], None),
        }
    }
}

/// A check a read still needs.
#[derive(Clone, Copy)]
pub(super) enum Check<'a> {
    Limit(Limit<'a>),
    /// That the float read into this local is finite.
    Finite(Name<'a>),
}

/// A range check a read still needs: the local holding a stored value, and the largest the
/// value may be.
#[derive(Clone, Copy)]
pub(super) struct Limit<'a> {
    pub(super) stored: Name<'a>,
    pub(super) max: u64,
}

/// The most stored values one range check takes: `math.max` is a fast call up to three
/// arguments.
pub(super) const LIMITS_TOGETHER: usize = 3;

/// A float a writer stored as its bits, in `bits`: the f32's, or the high word of the f64's.
pub(super) struct FloatBits<'a> {
    bits: Name<'a>,
    exponent: u64,
    path: PathId,
}

/// The largest of `terms`, in calls to `math.max` of at most three arguments, its fast calls.
pub(super) fn largest(ast: &Ast<'_>, mut terms: Vec<ExprId>) -> ExprId {
    while terms.len() > LIMITS_TOGETHER {
        terms = terms.chunks(LIMITS_TOGETHER).map(|chunk| largest(ast, chunk.to_vec())).collect();
    }
    match terms[..] {
        [one] => one,
        _ => ast.invoke(MAX, terms),
    }
}

/// Whether any of `floats` is NaN or infinite: `x * 0` is 0 for a finite x and NaN otherwise,
/// and a sum of finite f32s stays finite. Testing Bench's Input once, rather than each float's
/// bits, read a message in 64 ns rather than 66 in Roblox.
pub(super) fn any_non_finite<'a>(ast: &Ast<'a>, floats: &[Name<'a>]) -> ExprId {
    let sum = ast.sum(floats.iter().map(|float| ast.name(*float)));
    ast.ne(ast.mul(sum, ast.number(0)), ast.number(0))
}

/// Whether any of `stored`, which share a largest value, is above it. Several are checked with
/// one `math.max`: a message of two rotations and a cframe took 4 to 6 ns less to read, of 255.
pub(super) fn limit_exceeded<'a>(ast: &Ast<'a>, stored: &[Name<'a>], max: u64) -> ExprId {
    ast.gt(largest(ast, stored.iter().map(|name| ast.name(*name)).collect()), ast.number(max as f64))
}

/// Range checks gathered in order, so that up to `LIMITS_TOGETHER` in a row with the same
/// largest value are made at once.
#[derive(Default)]
pub(super) struct LimitRun<'a> {
    max: u64,
    stored: Vec<Name<'a>>,
}

impl<'a> LimitRun<'a> {
    /// Whether `limit` can join the checks gathered so far.
    pub(super) fn joins(&self, limit: Limit<'a>) -> bool {
        !self.stored.is_empty() && self.max == limit.max && self.stored.len() < LIMITS_TOGETHER
    }

    pub(super) fn push(&mut self, limit: Limit<'a>) {
        debug_assert!(self.stored.is_empty() || self.joins(limit));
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
