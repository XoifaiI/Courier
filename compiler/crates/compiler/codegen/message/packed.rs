//! Packed lists: items of a few bits each, added to a word accumulator one after another
//! instead of each written over the bytes at the cursor.

use super::accumulator::Accumulator;
use super::arrays::{Items, has_fixed_head};
use super::values::Stores;
use super::write::{Context, WriteLocals, Writer, local_number};
use crate::codegen::emitter::Binding;
use crate::codegen::pieces::Piece;
use crate::layout::{BytesKind, Count, MAX_ADDED_BITS, NodeId, Tail};
use crate::luau::{Block, ExprId, Name, Stmt, assign, decrease, increase, local, when};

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

    /// A list of items with no tails, each added to the word accumulator in turn.
    pub(super) fn write_packed(&self, element: NodeId, items: &Items<'a>, context: Context) -> Block<'a> {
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
