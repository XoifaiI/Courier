//! Maps: a count, then each entry's key and value one after another, in the order `next`
//! gives them.

use super::BITS_PAST_CURSOR;
use super::HeadCheck;
use super::distinct::can_be_nan;
use super::packed::{ItemPart, write_byte_stride_step};
use super::read::{ReadContext, ReadLocals, Reader};
use super::values::{Stores, limits_test};
use super::write::{Context, WriteLocals, Writer, local_number};
use crate::codegen::emitter::{Binding, WordLocal};
use crate::codegen::pieces::Piece;
use crate::layout::{Count, Encoding, Leaf, LeafKind, NodeId, PathId};
use crate::luau::builtins::{BAND, BOR, COUNTLZ, LSHIFT, MIN, READU8, READU16, READU32, RSHIFT, TABLE_CLONE, WRITEU8};
use crate::luau::{Block, Declaration, ExprId, Name, Stmt, TableStyle, assign, increase, local, when};

/// A new map is cloned from a template already sized for its count, so it does not grow as
/// entries arrive. Templates go up to `2 ^ MAP_POWER` entries, each made when a map first
/// needs it: all of them together are 65 KB.
const MAP_POWER: u32 = 10;

/// The exponent of the power of two at or above `value`, which must be at least 1.
fn ceil_log2(value: u32) -> u32 {
    32 - (value - 1).leading_zeros()
}

/// A map entry's two parts: their nodes, or their values as read.
#[derive(Debug, Clone, Copy)]
pub(super) struct MapEntry<T> {
    pub(super) key: T,
    pub(super) value: T,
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
            && let Some(block) =
                self.write_map_by_bytes(key, value, key_local, value_local, &values, key_context, value_context, total)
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
    /// byte-stride writes (`Byte`, `P`, `Carry`) and one hoisted room check.
    #[allow(clippy::too_many_arguments)]
    fn write_map_by_bytes(
        &self,
        key: NodeId,
        value: NodeId,
        key_local: Name<'a>,
        value_local: Name<'a>,
        values: &[ExprId],
        key_context: Context,
        value_context: Context,
        total: ExprId,
    ) -> Option<Block<'a>> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let layout = emitter.layout;
        let key_bits = layout.node(key).bits;
        let total_bits = key_bits + layout.node(value).bits;
        let plain = |node: NodeId| {
            layout.groups(node).is_empty()
                && layout.leaves(node).iter().all(|leaf| {
                    leaf.is_placed() && leaf.bits() > 0 && !matches!(leaf.kind, LeafKind::Value(Encoding::F64 { .. }))
                })
        };
        if !(8..=56).contains(&total_bits) || !total_bits.is_multiple_of(8) || !plain(key) || !plain(value) {
            return None;
        }
        let byte = emitter.temp('B');
        let p = emitter.temp('P');
        let carry = emitter.temp('Q');
        let m0 = emitter.temp('T');
        let m1 = emitter.temp('T');

        let mut body = Vec::new();
        let (key_locals, value_locals) = (WriteLocals::new(emitter, key), WriteLocals::new(emitter, value));
        body.extend(emitter.scope(layout.node(key).base, || {
            let mut out = self.early_values(key, &key_locals, key_context);
            out.extend(self.store_leaves(key, &key_locals, key_context, Stores::ALL));
            out
        }));
        body.extend(emitter.scope(layout.node(value).base, || {
            let mut out = self.early_values(value, &value_locals, value_context);
            out.extend(self.store_leaves(value, &value_locals, value_context, Stores::ALL));
            out
        }));

        let mut w0_terms = Vec::new();
        let mut w1_terms = Vec::new();
        let mut push_leaf = |leaf: &Leaf, local_name: Name<'a>, base_offset: u32| {
            let off = base_offset + leaf.position();
            let bits = leaf.bits();
            let val = ast.name(local_name);
            if leaf.is_flag() {
                // Early flag locals already hold `1 << leaf.offset_in_word()`; shift if moved.
                let orig = leaf.offset_in_word();
                if off < 32 {
                    let term = if off == orig {
                        val
                    } else if off > orig {
                        ast.mul(val, ast.number((1u64 << (off - orig)) as f64))
                    } else {
                        ast.invoke(RSHIFT, [val, ast.number(orig - off)])
                    };
                    w0_terms.push(term);
                } else {
                    let hi_off = off - 32;
                    let term = if hi_off == orig {
                        val
                    } else if hi_off > orig {
                        ast.mul(val, ast.number((1u64 << (hi_off - orig)) as f64))
                    } else {
                        ast.invoke(RSHIFT, [val, ast.number(orig - hi_off)])
                    };
                    w1_terms.push(term);
                }
                return;
            }
            if off + bits <= 32 {
                let term = if off == 0 { val } else { ast.mul(val, ast.number((1u64 << off) as f64)) };
                w0_terms.push(term);
            } else if off < 32 {
                w0_terms.push(ast.invoke(LSHIFT, [val, ast.number(off)]));
                w1_terms.push(ast.invoke(RSHIFT, [val, ast.number(32 - off)]));
            } else {
                let hi_off = off - 32;
                let term = if hi_off == 0 { val } else { ast.mul(val, ast.number((1u64 << hi_off) as f64)) };
                w1_terms.push(term);
            }
        };
        for (leaf, &name) in layout.leaves(key).iter().zip(&key_locals.leaves) {
            push_leaf(leaf, name, 0);
        }
        for (leaf, &name) in layout.leaves(value).iter().zip(&value_locals.leaves) {
            push_leaf(leaf, name, key_bits);
        }
        let w0 = ast.sum(w0_terms);
        let w1 = if w1_terms.is_empty() { None } else { Some(ast.sum(w1_terms)) };
        body.extend(write_byte_stride_step(ast, self.stream(), byte, p, carry, w0, w1, total_bits, m0, m1));

        let shift = ast.invoke(BAND, [self.cursor(), ast.number(7)]);
        let block = vec![
            local(byte, ast.floor_div(self.cursor(), ast.number(8))),
            local(p, ast.invoke(LSHIFT, [ast.number(1), shift])),
            local(
                carry,
                ast.invoke(
                    BAND,
                    [ast.invoke(READU8, [self.stream(), ast.name(byte)]), ast.sub(ast.name(p), ast.number(1))],
                ),
            ),
            Stmt::ForIn { names: vec![key_local, value_local], values: values.to_vec(), body },
            ast.run(ast.invoke(WRITEU8, [self.stream(), ast.name(byte), ast.name(carry)])),
        ];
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
    /// one contiguous window of raw words. When `byte_stride` is `Some((byte, shift, back))`,
    /// reuses loop-invariant byte/shift locals and advances `byte` by `bits / 8`.
    fn read_pair(
        &self,
        context: ReadContext<'a>,
        MapEntry { key, value }: MapEntry<NodeId>,
        byte_stride: Option<(Name<'a>, Name<'a>, Option<Name<'a>>)>,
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
        let (byte_expr, shift_expr, back_expr) = match byte_stride {
            Some((b, s, bk)) => (ast.name(b), ast.name(s), bk.map(|n| ast.name(n))),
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
        match byte_stride {
            Some((b, _, _)) => out.push(increase(ast.name(b), ast.number(bits / 8))),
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
        let byte_stride = if can_stride {
            let b = emitter.temp('B');
            let s = emitter.temp('S');
            let bk = (pair_bits > BITS_PAST_CURSOR).then(|| emitter.temp('K'));
            Some((b, s, bk))
        } else {
            None
        };
        let paired = if reading.heads.is_fixed() {
            self.read_pair(reading.context, entry_nodes, byte_stride, &mut body)
        } else {
            None
        };
        if paired.is_some()
            && let Some((b, s, bk)) = byte_stride
        {
            out.push(local(b, self.cursor_byte()));
            out.push(local(s, ast.invoke(BAND, [self.cursor(), ast.number(7)])));
            if let Some(bk) = bk {
                out.push(local(bk, ast.sub(ast.number(31), ast.name(s))));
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
        if paired.is_some() && byte_stride.is_some() {
            out.push(increase(self.cursor(), ast.mul(total, ast.number(pair_bits))));
        }
        out.extend(self.check_strings_end_at_heads(&reading));
    }
}
