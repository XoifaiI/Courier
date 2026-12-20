//! Packed lists: items of a few bits each, added to a word accumulator one after another
//! instead of each written over the bytes at the cursor.

use super::CARRY;
use super::accumulator::Accumulator;
use super::arrays::{Items, has_fixed_head};
use super::values::Stores;
use super::write::{Context, WriteLocals, Writer, local_number};
use crate::codegen::emitter::Binding;
use crate::codegen::pieces::Piece;
use crate::layout::{BytesKind, Count, Encoding, LeafKind, MAX_ADDED_BITS, NodeId, Tail};
use crate::luau::builtins::{BAND, FLOOR, LSHIFT, READU8, RSHIFT, WRITEU8, WRITEU16, WRITEU32};
use crate::luau::{Ast, Block, ExprId, Name, Stmt, assign, decrease, increase, local, when};

/// Greatest common divisor of `a` and `b`.
const fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

/// Packs leaves spanning up to 56 bits into a low 32-bit word (`w0`) and optional upper word (`w1`).
#[derive(Default)]
pub(super) struct WordPacker<'a> {
    w0_terms: Vec<ExprId>,
    w1_terms: Vec<ExprId>,
    _marker: std::marker::PhantomData<&'a ()>,
}

impl<'a> WordPacker<'a> {
    /// Adds a non-flag value of `bits` bits starting at bit `offset`.
    pub(super) fn push(&mut self, ast: &Ast<'a>, val: ExprId, offset: u32, bits: u32) {
        if offset + bits <= 32 {
            let term = if offset == 0 { val } else { ast.mul(val, ast.number(power_of_two(offset))) };
            self.w0_terms.push(term);
        } else if offset < 32 {
            self.w0_terms.push(ast.invoke(LSHIFT, [val, ast.number(offset)]));
            self.w1_terms.push(ast.invoke(RSHIFT, [val, ast.number(32 - offset)]));
        } else {
            let hi_off = offset - 32;
            let term = if hi_off == 0 { val } else { ast.mul(val, ast.number(power_of_two(hi_off))) };
            self.w1_terms.push(term);
        }
    }

    /// Adds a pre-shifted flag (`1 << orig_bit`) moved to bit `offset`.
    pub(super) fn push_flag(&mut self, ast: &Ast<'a>, val: ExprId, offset: u32, orig_bit: u32) {
        let (target_off, terms) =
            if offset < 32 { (offset, &mut self.w0_terms) } else { (offset - 32, &mut self.w1_terms) };
        let term = if target_off == orig_bit {
            val
        } else if target_off > orig_bit {
            ast.mul(val, ast.number(power_of_two(target_off - orig_bit)))
        } else {
            ast.invoke(RSHIFT, [val, ast.number(orig_bit - target_off)])
        };
        terms.push(term);
    }

    pub(super) fn finish(self, ast: &Ast<'a>) -> (ExprId, Option<ExprId>) {
        let w0 = ast.sum(self.w0_terms);
        let w1 = (!self.w1_terms.is_empty()).then(|| ast.sum(self.w1_terms));
        (w0, w1)
    }
}

/// Writes repeated whole-byte packed chunks (`8..=56` bits, multiple of 8) at an arbitrary bit
/// offset using a loop-invariant shift multiplier `p`, running byte cursor `byte`, and bit carry
/// `carry` — eliminating per-iteration `if 32 <= F` accumulator branches.
pub(super) struct ByteStrideWriter<'a> {
    byte: Name<'a>,
    p: Name<'a>,
    carry: Name<'a>,
    m0: Name<'a>,
    m1: Name<'a>,
}

impl<'a> ByteStrideWriter<'a> {
    pub(super) fn new(writer: &Writer<'_, '_, 'a>) -> ByteStrideWriter<'a> {
        let emitter = writer.emitter;
        ByteStrideWriter {
            byte: emitter.temp('B'),
            p: emitter.temp('P'),
            carry: emitter.temp('Q'),
            m0: emitter.temp('T'),
            m1: emitter.temp('T'),
        }
    }

    /// Initializes `byte`, `p = 1 << (Cursor & 7)`, and `carry = Stream[byte] & (p - 1)`.
    pub(super) fn open(&self, writer: &Writer<'_, '_, 'a>) -> Block<'a> {
        let ast = writer.emitter.ast;
        let shift = ast.invoke(BAND, [writer.cursor(), ast.number(7)]);
        vec![
            local(self.byte, ast.floor_div(writer.cursor(), ast.number(8))),
            local(self.p, ast.invoke(LSHIFT, [ast.number(1), shift])),
            local(
                self.carry,
                ast.invoke(
                    BAND,
                    [
                        ast.invoke(READU8, [writer.stream(), ast.name(self.byte)]),
                        ast.sub(ast.name(self.p), ast.number(1)),
                    ],
                ),
            ),
        ]
    }

    /// Writes `total_bits` (8, 16, 24, 32, 40, 48, or 56) from `(w0, w1)` and advances `byte`.
    pub(super) fn write(
        &self,
        writer: &Writer<'_, '_, 'a>,
        words: (ExprId, Option<ExprId>),
        total_bits: u32,
    ) -> Block<'a> {
        debug_assert!(total_bits.is_multiple_of(8) && (8..=56).contains(&total_bits));
        let ast = writer.emitter.ast;
        let stream = writer.stream();
        let (w0, w1) = words;
        let bytes = total_bits / 8;
        let mut out = vec![local(self.m0, ast.add(ast.mul(w0, ast.name(self.p)), ast.name(self.carry)))];
        if total_bits <= 32 {
            let write = match bytes {
                1 => WRITEU8,
                2 => WRITEU16,
                _ => WRITEU32,
            };
            out.push(ast.run(ast.invoke(write, [stream, ast.name(self.byte), ast.name(self.m0)])));
            let shift_down = 1.0 / power_of_two(total_bits);
            out.push(assign(
                ast.name(self.carry),
                ast.invoke(FLOOR, [ast.mul(ast.name(self.m0), ast.number(shift_down))]),
            ));
        } else {
            out.push(ast.run(ast.invoke(WRITEU32, [stream, ast.name(self.byte), ast.name(self.m0)])));
            let rem_bits = total_bits - 32;
            let low_carry = ast.invoke(FLOOR, [ast.mul(ast.name(self.m0), ast.number(CARRY))]);
            let w1 = w1.expect("total_bits > 32 requires w1");
            out.push(local(self.m1, ast.add(ast.mul(w1, ast.name(self.p)), low_carry)));
            let write = match rem_bits {
                8 => WRITEU8,
                16 => WRITEU16,
                _ => WRITEU32,
            };
            out.push(
                ast.run(ast.invoke(write, [stream, ast.add(ast.name(self.byte), ast.number(4)), ast.name(self.m1)])),
            );
            let shift_down = 1.0 / power_of_two(rem_bits);
            out.push(assign(
                ast.name(self.carry),
                ast.invoke(FLOOR, [ast.mul(ast.name(self.m1), ast.number(shift_down))]),
            ));
        }
        out.push(increase(ast.name(self.byte), ast.number(bytes)));
        out
    }

    /// Flushes the remaining carry bits to the final byte.
    pub(super) fn close(&self, writer: &Writer<'_, '_, 'a>) -> Stmt<'a> {
        let ast = writer.emitter.ast;
        ast.run(ast.invoke(WRITEU8, [writer.stream(), ast.name(self.byte), ast.name(self.carry)]))
    }
}

/// One of the nodes side by side in a packed item, such as a map entry's key, and where it is
/// written.
#[derive(Clone, Copy)]
pub(super) struct ItemPart<'c> {
    pub(super) node: NodeId,
    pub(super) context: Context<'c>,
}

/// One packed item's statements, the terms whose sum is its packed value, and the strings and
/// buffers it left for its loop step to copy.
struct PackedItem<'a> {
    statements: Block<'a>,
    terms: Vec<ExprId>,
    bytes: Vec<ItemBytes>,
}

/// A string or buffer of a packed item, `length` bytes of it to copy. `value` is read when
/// the item is, as the item's local is bound to the next item's by the time it is copied.
struct ItemBytes {
    value: ExprId,
    kind: BytesKind,
    length: ExprId,
}

/// The items of a packed list being written.
struct Packing<'n, 'a> {
    /// The nodes side by side in each item.
    parts: &'n [ItemPart<'n>],
    /// The local holding the lowest `Top` the list's bits leave room for: a string whose
    /// bytes would start below it does not fit.
    lowest_top: Name<'a>,
}

/// Whether a string or buffer of this length can hold bytes: a fixed length of 0 holds none.
fn can_hold_bytes(count: Count) -> bool {
    !matches!(count, Count::Fixed(0))
}

/// Whether any of `tails` is a string or buffer that can hold bytes.
fn has_strings(tails: &[Tail]) -> bool {
    tails.iter().any(|tail| matches!(tail, Tail::Bytes { count, .. } if can_hold_bytes(*count)))
}

/// `2^bits`, the weight of the bit past `bits` bits.
fn power_of_two(bits: u32) -> f64 {
    (1u64 << bits) as f64
}

/// Where a packed item's strings are copied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Strings {
    /// In the item's own statements.
    CopyHere,
    /// Left in the item for its caller to copy.
    LeaveToCaller,
}

/// How many items of `bits` each a packed list adds to its word in one loop step: as many as
/// fit in `MAX_ADDED_BITS` bits together.
fn items_per_step(bits: u32) -> u32 {
    MAX_ADDED_BITS / bits
}

impl<'a> Writer<'_, '_, 'a> {
    /// Whether a list of items with no tails is packed.
    pub(super) fn packs_items(&self, element: NodeId, context: Context) -> bool {
        let bits = self.emitter.layout.node(element).bits;
        bits > 0 && bits <= MAX_ADDED_BITS && !context.aligned
    }

    /// Whether items made of these nodes are packed although they hold strings: they are
    /// small, with no groups, and have fixed heads (`has_fixed_head`).
    pub(super) fn packs_with_strings(&self, nodes: &[NodeId]) -> bool {
        let layout = self.emitter.layout;
        let bits: u32 = nodes.iter().map(|node| layout.node(*node).bits).sum();
        bits <= MAX_ADDED_BITS
            && nodes.iter().all(|node| layout.groups(*node).is_empty() && has_fixed_head(layout, *node))
    }

    /// A list of items with no tails, written via a branchless byte-stride unroll when
    /// `k = 8 / gcd(bits, 8)` fits in `2..=4` items (`<= 56` bits), or else via `Accumulator`.
    pub(super) fn write_packed(&self, element: NodeId, count: Count, items: &Items<'a>, context: Context) -> Block<'a> {
        if let Some(block) = self.write_packed_by_bytes(element, count, items, context) {
            return block;
        }
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let bits = emitter.layout.node(element).bits;
        let word = Accumulator::new(self);
        let mut body = vec![items.fetch(self)];
        body.extend(emitter.scope(emitter.layout.node(element).base, || {
            let locals = WriteLocals::new(emitter, element);
            let mut out = self.early_values(element, &locals, context);
            out.extend(self.store_leaves(element, &locals, context, Stores::ALL));
            let value = self.word_values(element, &locals, None).swap_remove(0);
            out.extend(word.add(self, value, ast.number(power_of_two(bits)), ast.number(bits)));
            out
        }));
        let mut block = word.open(self);
        block.push(Stmt::For { variable: items.position, from: ast.number(1), to: items.total, body });
        block.push(word.close(self));
        vec![Stmt::Do(block), increase(self.cursor(), ast.mul(items.total, ast.number(bits)))]
    }

    /// Branchless byte-stride unroll for single-leaf tail-free packed lists where
    /// `k = 8 / gcd(bits, 8)` is in `2..=4` and `k * bits <= 56` (e.g. 14-bit heights: 4 items =
    /// 7 exact bytes, eliminating the per-item `if 32 <= F` branch misprediction).
    fn write_packed_by_bytes(
        &self,
        element: NodeId,
        count: Count,
        items: &Items<'a>,
        context: Context,
    ) -> Option<Block<'a>> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let layout = emitter.layout;
        let bits = layout.node(element).bits;
        let k = 8 / gcd(bits, 8);
        let total_bits = k * bits;
        if !(2..=4).contains(&k) || total_bits > 56 || !layout.groups(element).is_empty() {
            return None;
        }
        let [leaf] = layout.leaves(element) else { return None };
        if !leaf.is_placed()
            || leaf.bits() != bits
            || leaf.is_flag()
            || matches!(leaf.kind, LeafKind::Value(Encoding::F32 | Encoding::F64 { .. } | Encoding::Enum { .. }))
        {
            return None;
        }
        let LeafKind::Value(encoding) = leaf.kind else { return None };
        let (groups, has_tail) = match count {
            Count::Fixed(fixed) if fixed >= k => (ast.number(fixed / k), !fixed.is_multiple_of(k)),
            Count::Fixed(_) => return None,
            _ => (ast.floor_div(items.total, ast.number(k)), true),
        };
        let stride = ByteStrideWriter::new(self);
        let group_idx = emitter.temp('G');
        let list_expr = emitter.read(items.path);

        let mut body = Vec::new();
        let mut packer = WordPacker::default();
        let base_pos = ast.mul(ast.name(group_idx), ast.number(k));
        for j in 0..k {
            let back = k - 1 - j;
            let idx = if back == 0 { base_pos } else { ast.sub(base_pos, ast.number(back)) };
            let raw_item = ast.index(list_expr, idx);
            let stored = match encoding {
                Encoding::Int { min, span, wraps } => self.stored_int(min, span, wraps, raw_item),
                Encoding::Float { min, step, steps } => self.stored_float(min, step, steps, raw_item),
                _ => return None,
            };
            let v = emitter.temp('V');
            body.push(local_number(v, stored));
            packer.push(ast, ast.name(v), j * bits, bits);
        }
        body.extend(stride.write(self, packer.finish(ast), total_bits));

        let mut block = stride.open(self);
        block.push(Stmt::For { variable: group_idx, from: ast.number(1), to: groups, body });
        block.push(stride.close(self));
        let done_items = ast.mul(groups, ast.number(k));
        let mut out = vec![Stmt::Do(block), increase(self.cursor(), ast.mul(done_items, ast.number(bits)))];
        if has_tail {
            let word = Accumulator::new(self);
            let mut tail_body = vec![items.fetch(self)];
            tail_body.extend(emitter.scope(layout.node(element).base, || {
                let locals = WriteLocals::new(emitter, element);
                let mut inner = self.early_values(element, &locals, context);
                inner.extend(self.store_leaves(element, &locals, context, Stores::ALL));
                let value = self.word_values(element, &locals, None).swap_remove(0);
                inner.extend(word.add(self, value, ast.number(power_of_two(bits)), ast.number(bits)));
                inner
            }));
            let mut tail_block = word.open(self);
            tail_block.push(Stmt::For {
                variable: items.position,
                from: ast.add(done_items, ast.number(1)),
                to: items.total,
                body: tail_body,
            });
            tail_block.push(word.close(self));
            let rem_items = ast.sub(items.total, done_items);
            out.push(when(
                ast.gt(rem_items, ast.number(0)),
                vec![Stmt::Do(tail_block), increase(self.cursor(), ast.mul(rem_items, ast.number(bits)))],
            ));
        }
        Some(out)
    }

    /// A node's strings and buffers in a packed item.
    fn item_bytes(&self, node: NodeId, locals: &WriteLocals<'a>) -> Vec<ItemBytes> {
        let emitter = self.emitter;
        let mut out = Vec::new();
        for (index, tail) in emitter.layout.tails(node).iter().enumerate() {
            let Tail::Bytes { path, count, kind } = *tail else { continue };
            if can_hold_bytes(count) {
                out.push(ItemBytes { value: emitter.read(path), kind, length: locals.count(emitter, index, count) });
            }
        }
        out
    }

    /// Copies `bytes` below `Top`, the first highest, checking once that they all fit.
    ///
    /// Measured: Copying each string as it came, with one more check per string, wrote Bench's
    /// 500 strings in 26.8 µs against 25.7 interpreted, and the same natively. Gathering the
    /// strings for one `table.concat` ran Bench's Strings 17% slower in Studio and allocated
    /// 15 KB a message.
    fn copy_strings(&self, packing: &Packing<'_, 'a>, bytes: &[ItemBytes]) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let Some((last, earlier)) = bytes.split_last() else { return Vec::new() };
        let top = ast.fixed("Top");
        let fits = when(ast.lt(top, ast.name(packing.lowest_top)), self.overflow());
        let copy_last = self.copy_bytes_at(last.value, last.kind, last.length, top);
        if earlier.is_empty() {
            return vec![decrease(top, last.length), fits, copy_last];
        }
        let at = emitter.temp('E');
        let mut out = vec![local(at, top), decrease(top, ast.sum(bytes.iter().map(|each| each.length))), fits];
        for each in earlier {
            out.push(decrease(ast.name(at), each.length));
            out.push(self.copy_bytes_at(each.value, each.kind, each.length, ast.name(at)));
        }
        out.push(copy_last);
        out
    }

    /// One item's statements, and the terms whose sum is its packed value. Its strings are
    /// copied in its statements unless `strings` leaves them to the caller.
    fn packed_item(&self, packing: &Packing<'_, 'a>, strings: Strings) -> PackedItem<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let mut item = Vec::new();
        let mut terms = Vec::new();
        let mut bytes = Vec::new();
        let mut shift = 0;
        for &ItemPart { node, context } in packing.parts {
            let node_bits = emitter.layout.node(node).bits;
            item.extend(emitter.scope(emitter.layout.node(node).base, || {
                let locals = WriteLocals::new(emitter, node);
                let mut out = self.early_values(node, &locals, context);
                out.extend(self.counts(node, &locals, context));
                out.extend(self.store_leaves(node, &locals, context, Stores::ALL));
                if node_bits > 0 {
                    let value = emitter.temp('V');
                    out.push(local_number(value, self.word_values(node, &locals, None).swap_remove(0)));
                    let weight = power_of_two(shift);
                    terms.push(if shift == 0 { ast.name(value) } else { ast.mul(ast.name(value), ast.number(weight)) });
                }
                bytes.extend(self.item_bytes(node, &locals));
                out
            }));
            shift += node_bits;
        }
        if strings == Strings::CopyHere {
            item.extend(self.copy_strings(packing, &bytes));
            bytes.clear();
        }
        PackedItem { statements: item, terms, bytes }
    }

    /// A list of items of `bits` each, `items_per_step` of them per loop step, summed before they
    /// are added to the word; then the items left over one at a time (`single` is one item).
    fn several_per_step(
        &self,
        packing: &Packing<'_, 'a>,
        items: &Items<'a>,
        total: ExprId,
        bits: u32,
        single: Block<'a>,
        word: Accumulator<'a>,
    ) -> Block<'a> {
        let factor = items_per_step(bits);
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let base = emitter.layout.node(packing.parts[0].node).base;
        let step = emitter.temp('P');
        let mut body = Vec::new();
        let mut words = Vec::new();
        let mut bytes = Vec::new();
        for at in 0..factor {
            let each = emitter.temp('X');
            emitter.bind(base, Binding::Local(each));
            let back = f64::from(factor - 1 - at);
            let last = ast.mul(ast.name(step), ast.number(factor));
            let index = ast.minus(last, back);
            body.push(local(each, ast.index(emitter.read(items.path), index)));
            let item = self.packed_item(packing, Strings::LeaveToCaller);
            body.extend(item.statements);
            bytes.extend(item.bytes);
            let value = ast.sum(item.terms);
            let weight = power_of_two(at * bits);
            words.push(if at == 0 { value } else { ast.mul(value, ast.number(weight)) });
        }
        body.extend(self.copy_strings(packing, &bytes));
        emitter.bind(base, Binding::Local(items.item));
        let span = factor * bits;
        body.extend(word.add(self, ast.sum(words), ast.number(power_of_two(span)), ast.number(span)));

        let steps = ast.floor_div(total, ast.number(factor));
        let mut one_at_a_time = vec![items.fetch(self)];
        one_at_a_time.extend(single);
        let done = ast.mul(steps, ast.number(factor));
        vec![
            Stmt::For { variable: step, from: ast.number(1), to: steps, body },
            Stmt::For { variable: items.position, from: ast.add(done, ast.number(1)), to: total, body: one_at_a_time },
        ]
    }

    /// Writes `total` items, each made of `parts` side by side (a map entry is its key and
    /// value), packed, with their strings. `iterate` wraps one item's statements in the loop
    /// over the items. A list (`items`) of very small items packs several per loop step.
    ///
    /// `Limit` moves down to the strings once, after the loop. `lowest_top` is worked out once,
    /// before the loop, and each string is checked against it.
    pub(super) fn write_packed_with_strings(
        &self,
        parts: &[ItemPart],
        total: ExprId,
        items: Option<&Items<'a>>,
        iterate: impl FnOnce(Block<'a>) -> Stmt<'a>,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let bits: u32 = parts.iter().map(|part| emitter.layout.node(part.node).bits).sum();
        let end = emitter.temp('H');
        let word = Accumulator::new(self);
        let packing = Packing { parts, lowest_top: emitter.temp('F') };
        let PackedItem { statements: mut item, terms, .. } = self.packed_item(&packing, Strings::CopyHere);

        let mut out = vec![
            local(end, ast.add(self.cursor(), ast.mul(total, ast.number(bits)))),
            when(ast.gt(ast.name(end), ast.fixed("Limit")), self.overflow()),
        ];
        let mut finish = Vec::new();
        if parts.iter().any(|part| has_strings(emitter.layout.tails(part.node))) {
            // The bits end at `end`, and `Limit` stays `GAP` below the strings, so a string may
            // start no lower than `(end + GAP) / 8`, rounded up.
            let gap = emitter.piece(Piece::Gap);
            let lowest = ast.floor_div(ast.add(ast.add(ast.name(end), gap), ast.number(7)), ast.number(8));
            let top_before = emitter.temp('T');
            out.push(local(packing.lowest_top, lowest));
            out.push(local(top_before, ast.fixed("Top")));
            finish.push(when(ast.lt(ast.fixed("Top"), ast.name(top_before)), self.limit_at_top()));
        }
        if bits == 0 {
            out.push(iterate(item));
            out.extend(finish);
            return out;
        }

        item.extend(word.add(self, ast.sum(terms), ast.number(power_of_two(bits)), ast.number(bits)));
        let mut block = word.open(self);
        match items {
            Some(items) if items_per_step(bits) >= 2 && parts.len() == 1 => {
                block.extend(self.several_per_step(&packing, items, total, bits, item, word));
            }
            Some(_) | None => block.push(iterate(item)),
        }
        block.push(word.close(self));
        out.push(Stmt::Do(block));
        out.extend(finish);
        out.push(assign(self.cursor(), ast.name(end)));
        out
    }
}
