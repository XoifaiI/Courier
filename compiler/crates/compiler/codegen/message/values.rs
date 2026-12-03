//! Single values: how each leaf's value becomes the number stored in the head, and back.

use crate::codegen::pieces::Piece;
use std::borrow::Cow;

use super::read::{ReadContext, Reader};
use super::whole::{Direct, is_raw_int};
use super::write::{Context, WriteLocals, Writer, number};
use crate::codegen::luau_types::{enum_index_table, enum_names};
use crate::layout::{Codec, Layout, Leaf, LeafKind, NodeId, PathId, bits_for, mask};
use crate::luau::builtins::{ABS, BAND, MAX, MIN, ROUND};
use crate::luau::{Block, ExprId, Name, Stmt, assign, increase, local, when};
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
        for (slot, leaf) in leaves.iter().enumerate() {
            if matches!(leaf.kind, LeafKind::Group { .. }) || !(stores.include)(slot) {
                continue;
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
                    out.extend(self.store_value(slot, leaf, value, &locals.leaves, context, stores));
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
                LeafKind::Presence | LeafKind::Tag { .. } | LeafKind::Rotation { .. } | LeafKind::Group { .. } => {
                    continue;
                }
            };
            out.push(self.bind(slot, &locals.leaves, stored, stores.predeclared));
        }
        out.extend(self.store_groups(node, &locals.leaves, stores.include, stores.predeclared));
        out
    }

    /// Stores a value leaf's number in its local: declares it, or assigns it if predeclared.
    /// A float is checked to be finite as it is stored.
    fn store_value(
        &self,
        slot: usize,
        leaf: &Leaf,
        value: ExprId,
        locals: &[Name<'a>],
        context: Context,
        stores: Stores,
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
                bind(ast.invoke(ROUND, [self.clamp(scaled, steps)]))
            }
            Codec::Enum { id, optional: false } if is_chained(emitter.schema, id) => Vec::new(),
            Codec::Enum { id, optional: false } => bind(self.enum_index(context, id, value, 0, leaf.path)),
            Codec::F32 if stores.raw => vec![
                self.bind(slot, locals, value, stores.predeclared),
                self.finite_f32(context, ast.name(locals[slot]), leaf.path),
            ],
            Codec::F32 => vec![
                self.bind(slot, locals, self.emitter.call(Piece::F32Bits, [value]), stores.predeclared),
                self.finite_bits(context, ast.name(locals[slot]), F32_EXPONENT, leaf.path),
            ],
            Codec::F64 { high: false } => {
                let targets = [(locals[slot], Some(slot)), (locals[slot + 1], Some(slot + 1))];
                let mut out =
                    self.unpack(&targets, self.emitter.call(Piece::F64Bits, [value]), locals, stores.predeclared);
                out.push(self.finite_bits(context, ast.name(locals[slot + 1]), F64_EXPONENT, leaf.path));
                out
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
            LeafKind::Presence | LeafKind::Value(Codec::Bool) => "boolean".into(),
            LeafKind::Value(Codec::Enum { id, optional }) => {
                let name: &'a str = &self.emitter.schema.enumeration(id).name;
                if optional { format!("{name}?").into() } else { name.into() }
            }
            LeafKind::Value(Codec::Int { .. } | Codec::Float { .. } | Codec::F32 | Codec::F64 { .. })
            | LeafKind::Count { .. }
            | LeafKind::Tag { .. }
            | LeafKind::Rotation { .. }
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
            | LeafKind::Group { .. }
            | LeafKind::Value(Codec::F64 { high: false }) => stored,
            LeafKind::Value(Codec::F64 { high: true }) => panic!("a double's high word is read with its low word"),
            LeafKind::Presence | LeafKind::Value(Codec::Bool) => panic!("flags are read with flag_value"),
        }
    }

    fn enum_names(&self, id: EnumId) -> ExprId {
        let ast = self.emitter.ast;
        ast.name(enum_names(ast, self.emitter.schema.enumeration(id)))
    }

    /// The test that refuses a float leaf whose stored form is `stored`: NaN or infinity.
    /// None for a leaf that is not a float, or is a double's low word.
    pub(super) fn non_finite(&self, context: ReadContext<'a>, leaf: &Leaf, stored: ExprId) -> Option<ExprId> {
        let ast = self.emitter.ast;
        if self.direct(context, leaf) == Some(Direct::F32) {
            return Some(ast.not(ast.lt(ast.invoke(ABS, [stored]), ast.number(F32_LIMIT))));
        }
        let exponent = match leaf.kind {
            LeafKind::Value(Codec::F32) => F32_EXPONENT,
            LeafKind::Value(Codec::F64 { high: true }) => F64_EXPONENT,
            LeafKind::Value(_)
            | LeafKind::Presence
            | LeafKind::Count { .. }
            | LeafKind::Tag { .. }
            | LeafKind::Rotation { .. }
            | LeafKind::Group { .. } => return None,
        };
        Some(ast.eq(ast.invoke(BAND, [stored, ast.hex(exponent)]), ast.hex(exponent)))
    }

    /// Reads a placed leaf into its local, refusing a value out of range.
    pub(super) fn leaf_assign(&self, context: ReadContext<'a>, leaf: &Leaf, name: Name<'a>) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let target = ast.name(name);
        if leaf.is_flag() {
            return vec![assign(target, self.flag_value(leaf))];
        }
        let stored = emitter.temp('S');
        if let Some(sum) = context.sums.floats
            && self.direct(context, leaf) == Some(Direct::F32)
        {
            // `x * 0` is 0 for a finite x and NaN otherwise, so the sum stays 0 only if every
            // float in the list is finite: one check after the loop.
            return vec![
                local(stored, self.extract(context, leaf)),
                increase(ast.name(sum), ast.mul(ast.name(stored), ast.number(0))),
                assign(target, self.leaf_value(context, leaf, ast.name(stored))),
            ];
        }
        if let Some(refused) = self.non_finite(context, leaf, ast.name(stored)) {
            return vec![
                local(stored, self.extract(context, leaf)),
                when(refused, vec![self.refuse()]),
                assign(target, self.leaf_value(context, leaf, ast.name(stored))),
            ];
        }
        if let (Some(raw), Some(_)) = (context.raw, leaf.check_max) {
            // The caller checks the largest of several raw values at once.
            return vec![
                assign(ast.name(raw), self.extract(context, leaf)),
                assign(target, self.leaf_value(context, leaf, ast.name(raw))),
            ];
        }
        if context.checked && leaf.check_max.is_some() {
            return vec![assign(target, self.leaf_value(context, leaf, self.extract(context, leaf)))];
        }
        match leaf.check_max {
            Some(max) => vec![
                local(stored, self.extract(context, leaf)),
                when(ast.gt(ast.name(stored), ast.number(max as f64)), vec![self.refuse()]),
                assign(target, self.leaf_value(context, leaf, ast.name(stored))),
            ],
            None => vec![assign(target, self.leaf_value(context, leaf, self.extract(context, leaf)))],
        }
    }
}
