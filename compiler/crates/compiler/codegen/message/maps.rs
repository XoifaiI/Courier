//! Maps: a count, then each entry's key and value one after another, in the order `next`
//! gives them.

use super::BITS_PAST_CURSOR;
use super::HeadCheck;
use super::distinct::can_be_nan;
use super::packed::{ByteStrideWriter, ItemPart, WordPacker};
use super::read::{ReadContext, ReadLocals, Reader};
use super::values::{Stores, limits_test};
use super::write::{Context, WriteLocals, Writer, local_number};
use crate::codegen::emitter::{Binding, WordLocal};
use crate::codegen::pieces::Piece;
use crate::layout::{Count, Encoding, Leaf, LeafKind, NodeId, PathId};
use crate::luau::builtins::{BAND, BOR, COUNTLZ, LSHIFT, MIN, READU8, READU16, READU32, RSHIFT, TABLE_CLONE};
use crate::luau::{Block, Declaration, ExprId, Name, Stmt, TableStyle, assign, increase, local, when};

/// A new map is cloned from a template already sized for its count, so it does not grow as
/// entries arrive. Templates go up to `2 ^ MAP_POWER` entries, each made when a map first
/// needs it: all of them together are 65 KB.
const MAP_POWER: u32 = 10;

/// The exponent of the power of two at or above `value`, which must be at least 1.
fn ceil_log2(value: u32) -> u32 {
    32 - (value - 1).leading_zeros()
}

/// A map entry's two parts: their nodes, locals, contexts, or values as read.
#[derive(Debug, Clone, Copy)]
pub(super) struct MapEntry<T> {
    pub(super) key: T,
    pub(super) value: T,
}

/// Loop-invariant byte cursor and shift locals for fixed byte-stride map entry reads.
#[derive(Clone, Copy)]
struct ReadStride<'a> {
    byte: Name<'a>,
    shift: Name<'a>,
    back: Option<Name<'a>>,
}

/// The largest template a map with this count uses, as a power of two; 0 for none.
fn map_power(count: Count) -> u32 {
    match count.max() {
        Some(max) if max <= 1 => 0,
        Some(max) => ceil_log2(max).min(MAP_POWER),
        None => MAP_POWER,
    }
}

impl<'a> Writer<'_, '_, 'a> {
    /// Counts a map's entries into `count_local` (a new local if the count is not sent) and
    /// checks the count against the schema.
    pub(super) fn map_count(
        &self,
        path: PathId,
        count: Count,
        count_local: Option<Name<'a>>,
        context: Context,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let total = count_local.unwrap_or_else(|| emitter.temp('C'));
        let mut out = vec![
            local_number(total, ast.number(0)),
            Stmt::ForIn {
                names: vec![Name::Fixed("_")],
                values: vec![emitter.read(path)],
                body: vec![increase(ast.name(total), ast.number(1))],
            },
        ];
        out.extend(self.check_count(context, ast.name(total), count, path, "entries"));
        out
    }

    /// Writes each entry's key, then its value.
    pub(super) fn write_map(
        &self,
        path: PathId,
        key: NodeId,
        value: NodeId,
        total: ExprId,
        context: Context,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let (key_local, value_local) = (emitter.temp('K'), emitter.temp('X'));
        emitter.bind(emitter.layout.node(key).base, Binding::Local(key_local));
        emitter.bind(emitter.layout.node(value).base, Binding::Local(value_local));
        let values = vec![ast.cast(emitter.read(path), "any")];
        let key_prefix = self.inner_prefix(context, path, "[key].");
        let value_prefix = self.inner_prefix(context, path, "[value].");
        let key_context = Context { prefix: &key_prefix, ..context };
        let value_context = Context { prefix: &value_prefix, ..context };
        if self.packs_with_strings(&[key, value]) {
            let entries =
                [ItemPart { node: key, context: key_context }, ItemPart { node: value, context: value_context }];
            return self.write_packed_with_strings(&entries, total, None, |body| Stmt::ForIn {
                names: vec![key_local, value_local],
                values,
                body,
            });
        }
        let layout = emitter.layout;
        let tail_free = layout.tails(key).is_empty() && layout.tails(value).is_empty();
        if tail_free
            && let Some(block) = self.write_map_by_bytes(
                MapEntry { key, value },
                MapEntry { key: key_local, value: value_local },
                MapEntry { key: key_context, value: value_context },
                &values,
                total,
            )
        {
            return block;
        }
        let (mut out, head_check) = if tail_free {
            let entry_bits = layout.node(key).bits + layout.node(value).bits;
            let check =
                if entry_bits > 0 { vec![self.check_room(ast.mul(total, ast.number(entry_bits)))] } else { Vec::new() };
            (check, HeadCheck::Done)
        } else {
            (Vec::new(), HeadCheck::Needed)
        };
        let mut body = self.write_node(key, key_context, head_check);
        body.extend(self.write_node(value, value_context, head_check));
        out.push(Stmt::ForIn { names: vec![key_local, value_local], values, body });
        out
    }

    /// Writes a tail-free, group-free map whose `key_bits + value_bits` is an exact multiple of 8
    /// in `8..=56` (e.g. `map(u32, u8)` = 40b, `map(u8, u16)` = 24b) using loop-invariant
    /// byte-stride writes (`ByteStrideWriter`) and one hoisted room check.
    fn write_map_by_bytes(
        &self,
        nodes: MapEntry<NodeId>,
        locals: MapEntry<Name<'a>>,
        contexts: MapEntry<Context>,
        values: &[ExprId],
        total: ExprId,
    ) -> Option<Block<'a>> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let layout = emitter.layout;
        let key_bits = layout.node(nodes.key).bits;
        let total_bits = key_bits + layout.node(nodes.value).bits;
        let plain = |node: NodeId| {
            layout.groups(node).is_empty()
                && layout.leaves(node).iter().all(|leaf| {
                    leaf.is_placed() && leaf.bits() > 0 && !matches!(leaf.kind, LeafKind::Value(Encoding::F64 { .. }))
                })
        };
        if !(8..=56).contains(&total_bits) || !total_bits.is_multiple_of(8) || !plain(nodes.key) || !plain(nodes.value)
        {
            return None;
        }
        let stride = ByteStrideWriter::new(self);

        let mut body = Vec::new();
        let (key_locals, value_locals) = (WriteLocals::new(emitter, nodes.key), WriteLocals::new(emitter, nodes.value));
        body.extend(emitter.scope(layout.node(nodes.key).base, || {
            let mut out = self.early_values(nodes.key, &key_locals, contexts.key);
            out.extend(self.store_leaves(nodes.key, &key_locals, contexts.key, Stores::ALL));
            out
        }));
        body.extend(emitter.scope(layout.node(nodes.value).base, || {
            let mut out = self.early_values(nodes.value, &value_locals, contexts.value);
            out.extend(self.store_leaves(nodes.value, &value_locals, contexts.value, Stores::ALL));
            out
        }));

        let mut packer = WordPacker::default();
        let mut pack_node = |node: NodeId, node_locals: &WriteLocals<'a>, base_offset: u32| {
            for (leaf, &name) in layout.leaves(node).iter().zip(&node_locals.leaves) {
                let offset = base_offset + leaf.position();
                if leaf.is_flag() {
                    packer.push_flag(ast, ast.name(name), offset, leaf.offset_in_word());
                } else {
                    packer.push(ast, ast.name(name), offset, leaf.bits());
                }
            }
        };
        pack_node(nodes.key, &key_locals, 0);
        pack_node(nodes.value, &value_locals, key_bits);
        body.extend(stride.write(self, packer.finish(ast), total_bits));

        let mut block = stride.open(self);
        block.push(Stmt::ForIn { names: vec![locals.key, locals.value], values: values.to_vec(), body });
        block.push(stride.close(self));
        Some(vec![
            self.check_room(ast.mul(total, ast.number(total_bits))),
            Stmt::Do(block),
            increase(self.cursor(), ast.mul(total, ast.number(total_bits))),
        ])
    }
}

impl<'a> Reader<'_, '_, 'a> {
    /// The new table a map is read into.
    fn map_table(&self, count: Count, total: ExprId) -> ExprId {
        let ast = self.emitter.ast;
        let power = map_power(count);
        if power == 0 {
            return ast.table([], TableStyle::OneLine);
        }
        let template = |index: ExprId| ast.invoke(TABLE_CLONE, [self.emitter.call(Piece::MapTemplate, [index])]);
        if let Count::Fixed(fixed) = count {
            return template(ast.number(power.min(ceil_log2(fixed))));
        }
        // `32 - countlz(total - 1)` is the exponent of the power of two at or above `total`.
        let mut index = ast.sub(ast.number(32), ast.invoke(COUNTLZ, [ast.sub(total, ast.number(1))]));
        if count.max().is_none_or(|max| max > 1 << power) {
            index = ast.invoke(MIN, [index, ast.number(power)]);
        }
        ast.if_else(ast.gt(total, ast.number(1)), template(index), ast.table([], TableStyle::OneLine))
    }

    /// Reads a fixed-head map entry (key and value side by side, up to 192 bits / 6 words) from
    /// one contiguous window of raw words. When `stride` is `Some`, reuses loop-invariant
    /// byte/shift locals and advances `stride.byte` by `bits / 8`.
    fn read_pair(
        &self,
        context: ReadContext<'a>,
        MapEntry { key, value }: MapEntry<NodeId>,
        stride: Option<ReadStride<'a>>,
        out: &mut Block<'a>,
    ) -> Option<MapEntry<ExprId>> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let layout = emitter.layout;
        let key_bits = layout.node(key).bits;
        let bits = key_bits + layout.node(value).bits;
        let plain = |node: NodeId| {
            layout.groups(node).is_empty()
                && layout.leaves(node).iter().all(|leaf| {
                    leaf.is_placed() && leaf.bits() > 0 && !matches!(leaf.kind, LeafKind::Value(Encoding::F64 { .. }))
                })
        };
        if bits == 0 || bits > 192 || !plain(key) || !plain(value) {
            return None;
        }
        let (key_locals, value_locals) = (ReadLocals::new(emitter, key), ReadLocals::new(emitter, value));
        let pairs = |node: NodeId, locals: &ReadLocals<'a>| {
            layout.leaves(node).iter().copied().zip(locals.leaves.iter().copied()).collect::<Vec<_>>()
        };
        let (key_leaves, value_leaves) = (pairs(key, &key_locals), pairs(value, &value_locals));
        let shifted_value_leaves: Vec<(Leaf, Name<'a>)> =
            value_leaves.into_iter().map(|(leaf, name)| (leaf.moved_up(key_bits), name)).collect();
        let all_leaves: Vec<(Leaf, Name<'a>)> =
            key_leaves.iter().copied().chain(shifted_value_leaves.iter().copied()).collect();
        // Leaves crossing a 32-bit word boundary with offset < 25 use `reads_raw_pair` in `extract`,
        // which expects both `A_w` and `A_{w+1}` as full u32s and `WordLocal::OffsetShift` locals.
        let mut raw_pair_offsets: Vec<u32> = Vec::new();
        let mut raw_pair_high_words: Vec<u32> = Vec::new();
        for (leaf, _) in &all_leaves {
            let off = leaf.offset_in_word();
            if !context.start.is_aligned() && off + leaf.bits() > 32 && off + 7 < 32 {
                raw_pair_offsets.push(off);
                raw_pair_high_words.push(leaf.word() + 1);
            }
        }
        raw_pair_offsets.sort_unstable();
        raw_pair_offsets.dedup();
        if !raw_pair_offsets.is_empty() && bits <= BITS_PAST_CURSOR {
            return None;
        }

        let declared = all_leaves.iter().map(|(leaf, name)| Declaration::typed(*name, self.leaf_type(leaf)));
        out.push(Stmt::Declare(declared.collect()));

        let mut body = Vec::new();
        let (byte_expr, shift_expr, back_expr) = match stride {
            Some(stride) => (ast.name(stride.byte), ast.name(stride.shift), stride.back.map(|n| ast.name(n))),
            None => {
                body.push(local(Name::Fixed("Byte"), self.cursor_byte()));
                body.push(local(Name::Fixed("Shift"), ast.invoke(BAND, [self.cursor(), ast.number(7)])));
                (ast.fixed("Byte"), ast.fixed("Shift"), None)
            }
        };
        if bits <= BITS_PAST_CURSOR {
            let first_word = ast.invoke(RSHIFT, [ast.invoke(READU32, [self.source(), byte_expr]), shift_expr]);
            body.push(local(WordLocal::Shifted.name(0), first_word));
        } else {
            let shifted_words = bits.div_ceil(32);
            let last_bits = bits - (shifted_words - 1) * 32;
            let last_needs_high = last_bits > BITS_PAST_CURSOR;
            let raw_words = shifted_words + u32::from(last_needs_high);
            for w in 0..raw_words {
                let offset = if w == 0 { byte_expr } else { ast.add(byte_expr, ast.number(w * 4)) };
                let read = if w + 1 < raw_words {
                    READU32
                } else if last_needs_high {
                    READU8
                } else if last_bits <= 8 && !raw_pair_high_words.contains(&w) {
                    READU16
                } else {
                    READU32
                };
                body.push(local(WordLocal::Raw.name(w), ast.invoke(read, [self.source(), offset])));
            }
            let back = match back_expr {
                Some(bk) => bk,
                None => {
                    body.push(local(Name::Fixed("Back"), ast.sub(ast.number(31), shift_expr)));
                    ast.fixed("Back")
                }
            };
            for w in 0..shifted_words {
                let lo = ast.invoke(RSHIFT, [ast.name(WordLocal::Raw.name(w)), shift_expr]);
                let needs_high = w + 1 < shifted_words || last_needs_high;
                let word = if needs_high {
                    let hi = ast.invoke(
                        LSHIFT,
                        [ast.invoke(LSHIFT, [ast.name(WordLocal::Raw.name(w + 1)), back]), ast.number(1)],
                    );
                    ast.invoke(BOR, [lo, hi])
                } else {
                    lo
                };
                body.push(local(WordLocal::Shifted.name(w), word));
            }
            for offset in raw_pair_offsets {
                body.push(local(WordLocal::OffsetShift.name(offset), ast.add(shift_expr, ast.number(offset))));
            }
        }

        let mut limits = Vec::new();
        for (leaf, name) in all_leaves {
            let read = self.leaf_read(context, &leaf, name);
            body.extend(read.statements);
            if let Some(limit) = read.check {
                limits.push(limit);
            }
        }
        if let Some(test) = limits_test(ast, &limits) {
            body.push(when(test, vec![self.refuse()]));
        }
        out.push(Stmt::Do(body));
        match stride {
            Some(stride) => out.push(increase(ast.name(stride.byte), ast.number(bits / 8))),
            None => out.push(increase(self.cursor(), ast.number(bits))),
        }
        self.read_tails(context, key, &key_locals, 0, out);
        self.read_tails(context, value, &value_locals, 0, out);
        let shape = |node: NodeId, locals: &ReadLocals<'a>| {
            let leaves = self.name_exprs(&locals.leaves);
            let tails = self.name_exprs(&locals.tails);
            self.shape_value(layout.node(node).shape, &leaves, &tails, &[], None)
        };
        Some(MapEntry { key: shape(key, &key_locals), value: shape(value, &value_locals) })
    }

    /// Reads a map into the local `map`.
    pub(super) fn read_map(
        &self,
        context: ReadContext<'a>,
        count: Count,
        entry_nodes: MapEntry<NodeId>,
        total: ExprId,
        map: Name<'a>,
        out: &mut Block<'a>,
    ) {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let layout = emitter.layout;
        let MapEntry { key, value } = entry_nodes;
        let entry_bits = layout.node(key).min_bits + layout.node(value).min_bits;
        out.push(when(ast.gt(ast.mul(total, ast.number(entry_bits)), self.bits_left()), vec![self.refuse()]));
        let create = || vec![local(map, ast.cast(self.map_table(count, total), "any"))];
        let reading = self.create_table_and_plan_reads(context, &[key, value], total, create, out);
        let mut body = Vec::new();
        let key_local = emitter.temp('K');
        let tail_free = layout.tails(key).is_empty() && layout.tails(value).is_empty();
        let pair_bits = layout.node(key).bits + layout.node(value).bits;
        let can_stride =
            reading.heads.is_fixed() && tail_free && pair_bits > 0 && pair_bits <= 192 && pair_bits.is_multiple_of(8);
        let stride = can_stride.then(|| ReadStride {
            byte: emitter.temp('B'),
            shift: emitter.temp('S'),
            back: (pair_bits > BITS_PAST_CURSOR).then(|| emitter.temp('K')),
        });
        let paired = if reading.heads.is_fixed() {
            self.read_pair(reading.context, entry_nodes, stride, &mut body)
        } else {
            None
        };
        if paired.is_some()
            && let Some(stride) = stride
        {
            out.push(local(stride.byte, self.cursor_byte()));
            out.push(local(stride.shift, ast.invoke(BAND, [self.cursor(), ast.number(7)])));
            if let Some(back) = stride.back {
                out.push(local(back, ast.sub(ast.number(31), ast.name(stride.shift))));
            }
        }
        let read_value = match paired {
            Some(read) => {
                body.push(local(key_local, read.key));
                read.value
            }
            None => {
                let read_key = self.node_read(reading.context, key, reading.heads.check(), None, &mut body);
                body.push(local(key_local, read_key));
                self.node_read(reading.context, value, reading.heads.check(), None, &mut body)
            }
        };
        if self.checks_values() && can_be_nan(layout, key) {
            // A NaN key, which no table can hold.
            body.push(when(ast.ne(ast.name(key_local), ast.name(key_local)), vec![self.refuse()]));
        }
        let target = ast.index(ast.name(map), ast.name(key_local));
        body.extend(self.store_if_arrived(value, read_value, vec![assign(target, read_value)]));
        out.push(Stmt::For { variable: emitter.temp('I'), from: ast.number(1), to: total, body });
        if paired.is_some() && stride.is_some() {
            out.push(increase(self.cursor(), ast.mul(total, ast.number(pair_bits))));
        }
        out.extend(self.check_strings_end_at_heads(&reading));
    }
}
