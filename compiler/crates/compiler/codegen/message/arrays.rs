//! Lists. A list is its count, then its items one after another; this module picks how the
//! items are written and read, and the other modules hold each way:
//!
//! - `chunks`: items of one small leaf, several summed into one number per chunk. `read`
//!   reads a chunked list with `chunks` directly, not through this module.
//! - `bools`: bools, eight to a byte.
//! - `whole`: items of whole bytes in a padded list, written straight to the buffer.
//! - `packed`: small items, many to a word.
//! - otherwise each item is written as a node of its own.
//!
//! Some forms of list go elsewhere before this module sees them: `write` and `read` send a
//! sorted list (`@sorted`) to `sorted`, and `read` sends a view (`@view`) to `view`, which is
//! written here as any other list. A list held as columns (`@soa`) is written by `columns`,
//! and read here, each item's fields stored into the columns instead of an item table.
//!
//! A list whose items hold strings is read in two passes when it can be: first every item's
//! head, to check the strings fit, then the items. That way the per-item checks go.

use super::HeadCheck;
use super::columns::Columns;
use super::head::FirstWord;
use super::packed::ItemPart;
use super::read::{NonFiniteSums, ReadContext, Reader, Start};
use super::whole::Direct;
use super::write::{Context, Writer};
use crate::codegen::emitter::Binding;
use crate::layout::{BytesKind, Chunk, Codec, Count, Layout, Leaf, LeafKind, NodeId, PathId, Tail};
use crate::luau::builtins::{MAX, RSHIFT, TABLE_CREATE, VECTOR3_ZERO};
use crate::luau::{BinOp, Block, Entry, ExprId, Name, Stmt, TableStyle, assign, increase, local, when};
use crate::schema::Side;

/// A client's list whose items take no bits and hold no instances could claim any count and
/// cost nothing to send, so the server refuses one that claims more than this.
const MAX_ZERO_BIT_ITEMS: u32 = 1024;

/// The most leaves of a fixed-size list read without a loop.
const MAX_UNROLLED: u32 = 8;

/// The most leaves one reader function unrolls in all, to keep it short.
const MAX_UNROLLED_PER_READER: u32 = 32;

/// The list a writer is writing, item by item.
pub(super) struct Items<'a> {
    pub(super) path: PathId,
    pub(super) total: ExprId,
    /// The loop's index.
    pub(super) position: Name<'a>,
    /// The local that holds the item at `position`.
    pub(super) item: Name<'a>,
}

impl<'a> Items<'a> {
    /// `local item = list[position]`.
    pub(super) fn fetch(&self, writer: &Writer<'_, '_, 'a>) -> Stmt<'a> {
        let (emitter, ast) = (writer.emitter, writer.emitter.ast);
        local(self.item, ast.index(emitter.read(self.path), ast.name(self.position)))
    }
}

/// How a reader reads a list's or map's items once their table is made.
#[derive(Clone, Copy)]
pub(super) struct ItemReading<'a> {
    /// The context each item is read in.
    pub(super) context: ReadContext<'a>,
    /// Where the items' heads end, when this list hoisted them.
    pub(super) head_end: Option<Name<'a>>,
    /// The byte the items are indexed from, when a padded list's items are read by their
    /// position rather than at the cursor.
    pub(super) base: Option<Name<'a>>,
    /// Where the items' heads end, when their strings were read with no first pass to check
    /// they fit, so the caller checks after the items that the strings stopped there.
    pub(super) unchecked_bytes: Option<Name<'a>>,
}

/// Whether a node's every tail is a string or buffer with an uncoded length, so its head has
/// a fixed size and where the next item's head starts is known without reading this one.
/// Items with fixed heads can be packed with their strings, and read with every head first.
/// ASCII text is left out: its count is of characters, not bytes, and it is packed at 7 bits
/// a character rather than copied, so neither summing the counts as the bytes the strings take
/// nor copying or joining the strings as they are would be right.
pub(super) fn has_fixed_head(layout: &Layout, node: NodeId) -> bool {
    layout.tails(node).iter().all(|tail| match tail {
        Tail::Bytes { count, kind, .. } => *kind != BytesKind::Ascii && !matches!(count, Count::Coded { .. }),
        Tail::Optional { .. }
        | Tail::Array { .. }
        | Tail::Map { .. }
        | Tail::Instance { .. }
        | Tail::Aligned { .. }
        | Tail::Union { .. } => false,
    })
}

impl<'a> Writer<'_, '_, 'a> {
    pub(super) fn write_array(
        &self,
        path: PathId,
        count: Count,
        element: NodeId,
        chunk: Option<Chunk>,
        total: ExprId,
        context: Context,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let layout = emitter.layout;
        let items = Items { path, total, position: emitter.temp('I'), item: emitter.temp('X') };
        let element_node = layout.node(element);
        emitter.bind(element_node.base, Binding::Local(items.item));
        if let Some(chunk) = chunk {
            return self.write_chunked(element, chunk, count, &items, context);
        }
        let mut out = Vec::new();
        let flat = layout.tails(element).is_empty();
        if flat && element_node.bits > 0 {
            out.push(self.room(Some(ast.mul(total, ast.number(element_node.bits)))));
        }
        if layout.packs_bools(count, element) {
            out.extend(if context.aligned {
                self.write_bool_bytes(emitter.read(path), total)
            } else {
                self.write_bools(emitter.read(path), total)
            });
            return out;
        }
        if let Some(writes) = self.whole_writes(element, context) {
            if let [write @ (Direct::U8 | Direct::U16)] = writes[..] {
                out.extend(self.write_by_word(element, write, &items, context));
            } else {
                out.extend(self.write_whole(element, &writes, &items, context));
            }
            return out;
        }
        if flat && self.packs_items(element, context) {
            out.extend(self.write_packed(element, &items, context));
            return out;
        }
        if !flat && self.packs_with_strings(&[element]) {
            let fetch = items.fetch(self);
            out.extend(self.write_packed_with_strings(
                &[ItemPart { node: element, context }],
                total,
                Some(&items),
                |written| {
                    let mut each = vec![fetch];
                    each.extend(written);
                    Stmt::For { variable: items.position, from: ast.number(1), to: total, body: each }
                },
            ));
            return out;
        }
        let mut body = vec![items.fetch(self)];
        let check = if flat { HeadCheck::Done } else { HeadCheck::Needed };
        body.extend(self.write_node(element, context, check));
        out.push(Stmt::For { variable: items.position, from: ast.number(1), to: total, body });
        out
    }
}

impl<'a> Reader<'_, '_, 'a> {
    /// Refuses, before anything is allocated, a list whose count could not fit in what is
    /// left of the frame. Items that take no bits are counted instead against the instances
    /// a client sent, or, holding none, against `MAX_ZERO_BIT_ITEMS`. A client trusts the
    /// server's count of them: instances that did not replicate arrive as nil, so the server's
    /// list may be longer than what arrived.
    pub(super) fn refuse_too_many(&self, element: NodeId, total: ExprId) -> Option<Stmt<'a>> {
        let (layout, ast) = (self.emitter.layout, self.emitter.ast);
        let min_bits = layout.node(element).min_bits;
        if min_bits > 0 {
            return Some(when(ast.gt(ast.mul(total, ast.number(min_bits)), self.room()), vec![self.refuse()]));
        }
        if self.from == Side::Server {
            return None;
        }
        let instances = layout.tails(element).iter().filter(|tail| matches!(tail, Tail::Instance { .. })).count();
        let refused = if instances == 0 {
            ast.gt(total, ast.number(MAX_ZERO_BIT_ITEMS))
        } else {
            let left = ast.sub(ast.length(ast.fixed("Instances")), ast.fixed("InstanceCursor"));
            let needed = if instances == 1 { total } else { ast.mul(total, ast.number(instances as u32)) };
            ast.gt(needed, left)
        };
        // With items of no bits, the room check above is not made, so a count read past the
        // bits, from the frame's strings, is refused here.
        let overran = ast.lt(self.room(), ast.number(0));
        Some(when(ast.binary(BinOp::Or, refused, overran), vec![self.refuse()]))
    }

    /// Reads a small fixed list item by item, with no loop.
    fn read_unrolled(
        &self,
        context: ReadContext<'a>,
        element: NodeId,
        fixed: u32,
        list: Name<'a>,
        out: &mut Block<'a>,
    ) {
        let ast = self.emitter.ast;
        let values: Vec<ExprId> =
            (0..fixed).map(|_| self.node_read(context, element, HeadCheck::Done, None, out)).collect();
        let entries = values.into_iter().map(|value| Entry { key: None, value });
        out.push(local(list, ast.cast(ast.table(entries, TableStyle::OneLine), "any")));
    }

    /// Declares the sums that check an indexed list's floats and vectors are finite, where it
    /// has any.
    fn nonfinite_sums(&self, context: ReadContext<'a>, element: NodeId, out: &mut Block<'a>) -> NonFiniteSums<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        if !self.checks_values() {
            return NonFiniteSums::default();
        }
        let vectors = self.byte_vectors(context, element);
        let in_vector = |slot: usize| vectors.iter().any(|axes| axes.iter().any(|axis| axis.0 as usize == slot));
        let has_floats = emitter.layout.leaves(element).iter().enumerate().any(|(slot, leaf)| {
            let float = matches!(leaf.kind, LeafKind::Value(Codec::F32)) || Direct::of(leaf) == Some(Direct::F64);
            float && !in_vector(slot)
        });
        let mut sums = NonFiniteSums::default();
        if has_floats {
            let sum = emitter.temp('U');
            out.push(local(sum, ast.number(0)));
            sums.floats = Some(sum);
        }
        if !vectors.is_empty() {
            let sum = emitter.temp('U');
            out.push(Stmt::Local { name: sum, ty: Some("Vector3".into()), value: Some(ast.fixed(VECTOR3_ZERO)) });
            sums.vectors = Some(sum);
        }
        sums
    }

    /// Sets a padded list of items with no tails to be read at a byte per item, with no
    /// cursor: each item at `base` plus its position times its bytes.
    fn index_items(
        &self,
        context: ReadContext<'a>,
        element: NodeId,
        position: Name<'a>,
        out: &mut Block<'a>,
    ) -> ItemReading<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let sums = self.nonfinite_sums(context, element, out);
        let base = emitter.temp('B');
        let bytes = emitter.layout.node(element).bits / 8;
        out.push(local(base, ast.sub(self.cursor_byte(), ast.number(bytes))));
        let step = if bytes == 1 { ast.name(position) } else { ast.mul(ast.name(position), ast.number(bytes)) };
        let start = Start::ItemByte(ast.add(ast.name(base), step));
        ItemReading {
            context: ReadContext { sums, start, ..context },
            head_end: None,
            base: Some(base),
            unchecked_bytes: None,
        }
    }

    /// Refuses the frame unless every value the sums cover was finite.
    fn check_sums(&self, sums: NonFiniteSums<'a>) -> Block<'a> {
        let ast = self.emitter.ast;
        let mut out = Vec::new();
        if let Some(sum) = sums.floats {
            let nonfinite = ast.ne(ast.sub(ast.name(sum), ast.name(sum)), ast.number(0));
            out.push(when(nonfinite, vec![self.refuse()]));
        }
        if let Some(sum) = sums.vectors {
            out.push(when(ast.ne(ast.name(sum), ast.fixed(VECTOR3_ZERO)), vec![self.refuse()]));
        }
        out
    }

    /// Puts an item read into the list. A list of instances skips those that did not
    /// arrive, so it stays a list; its count of arrived items is declared in `out`.
    fn store_item(
        &self,
        element: NodeId,
        value: ExprId,
        list: Name<'a>,
        position: Name<'a>,
        out: &mut Block<'a>,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        if !self.is_bare_instance(element) {
            return vec![assign(ast.index(ast.name(list), ast.name(position)), value)];
        }
        let arrived = emitter.temp('K');
        out.push(local(arrived, ast.number(0)));
        vec![when(
            value,
            vec![
                increase(ast.name(arrived), ast.number(1)),
                assign(ast.index(ast.name(list), ast.name(arrived)), value),
            ],
        )]
    }

    /// If a fixed list is small enough to read without a loop, spends the reader's unroll
    /// budget on it and returns its item count.
    fn take_unroll(&self, count: Count, element: NodeId) -> Option<u32> {
        let layout = self.emitter.layout;
        let Count::Fixed(fixed) = count else { return None };
        let cost = fixed * layout.leaves(element).len().max(1) as u32;
        let fits = fixed > 0
            && cost <= MAX_UNROLLED
            && self.unrolled.get() + cost <= MAX_UNROLLED_PER_READER
            && layout.tails(element).is_empty();
        if !fits {
            return None;
        }
        self.unrolled.set(self.unrolled.get() + cost);
        Some(fixed)
    }

    /// Whether every item's head has a fixed size and holds every check, so all heads can be
    /// checked in a first pass: strings with uncoded lengths, no floats or groups.
    fn validatable(&self, nodes: &[NodeId]) -> bool {
        let layout = self.emitter.layout;
        nodes.iter().all(|node| {
            has_fixed_head(layout, *node)
                && layout.groups(*node).is_empty()
                && layout.leaves(*node).iter().all(|leaf| {
                    leaf.is_placed() && !matches!(leaf.kind, LeafKind::Value(Codec::F32 | Codec::F64 { .. }))
                })
        })
    }

    /// Whether any of the items' nodes has a string or buffer of its own.
    fn hold_bytes(&self, nodes: &[NodeId]) -> bool {
        let layout = self.emitter.layout;
        nodes.iter().any(|node| layout.tails(*node).iter().any(|tail| matches!(tail, Tail::Bytes { .. })))
    }

    /// For items with fixed heads, finds the byte where the heads end, which bounds the
    /// strings' bytes, and returns its local; else None. The local is declared only for items
    /// with strings or buffers, the only reads of it.
    fn hoist_heads(&self, nodes: &[NodeId], total: ExprId, out: &mut Block<'a>) -> Option<Name<'a>> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        if !nodes.iter().all(|node| has_fixed_head(emitter.layout, *node)) {
            return None;
        }
        let end = emitter.temp('H');
        if !self.hold_bytes(nodes) {
            return Some(end);
        }
        let bits: u32 = nodes.iter().map(|node| emitter.layout.node(*node).bits).sum();
        let past = ast.add(self.cursor(), ast.add(ast.mul(total, ast.number(bits)), ast.number(7)));
        out.push(local(end, ast.invoke(RSHIFT, [past, ast.number(3)])));
        Some(end)
    }

    /// How many items the first pass checks from one word: several when an item's head is a
    /// single leaf and that many fit the 25 bits a word read at any bit offset holds. Four at
    /// most, so the running maximum takes them in one `math.max`, which is inline up to five
    /// arguments.
    fn items_per_word(&self, nodes: &[NodeId]) -> u32 {
        let layout = self.emitter.layout;
        let [node] = nodes else { return 1 };
        let [leaf] = layout.leaves(*node) else { return 1 };
        if leaf.bits == 0 || layout.node(*node).bits != leaf.bits {
            return 1;
        }
        (25 / leaf.bits).clamp(1, 4)
    }

    /// The first pass's step over `count` items whose head is the one leaf of `node`: one word
    /// read, each item's leaf taken from it, the lengths summed and the largest kept at once.
    fn check_word(
        &self,
        context: ReadContext<'a>,
        node: NodeId,
        count: u32,
        lengths: Option<Name<'a>>,
        largest: Option<Name<'a>>,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let leaf = emitter.layout.leaves(node)[0];
        let mut item = self.load_head(context, node, FirstWord::Load);
        let mut stored = Vec::new();
        for index in 0..count {
            let moved = Leaf { position: leaf.position + index * leaf.bits, ..leaf };
            let name = emitter.temp('S');
            item.push(local(name, self.extract(context, &moved)));
            stored.push(ast.name(name));
        }
        if let Some(lengths) = lengths {
            let values = stored.iter().map(|value| self.leaf_value(context, &leaf, *value));
            item.push(increase(ast.name(lengths), ast.sum(values)));
        }
        if let Some(largest) = largest {
            let arguments = std::iter::once(ast.name(largest)).chain(stored.iter().copied());
            item.push(assign(ast.name(largest), ast.invoke(MAX, arguments)));
        }
        vec![Stmt::Do(item), increase(self.cursor(), ast.number(count * leaf.bits))]
    }

    /// The first pass over items with fixed heads: checks every leaf against its largest
    /// value and the strings' total length against the bytes left, then rewinds the cursor.
    /// Only the heads that hold a check are loaded, a leaf both checked and a length is extracted
    /// once, and items with nothing to check get no pass: reading a map of 500 u16 to u8 took
    /// 11.3 to 9.8 us, and of 500 strings to bytes 66 to 57 us when interpreted. Items of one
    /// small leaf are checked several from each word read, the rest one by one after.
    fn validate(
        &self,
        context: ReadContext<'a>,
        nodes: &[NodeId],
        total: ExprId,
        head_end: Name<'a>,
        out: &mut Block<'a>,
    ) {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let lengths = emitter.temp('L');
        // One running maximum per distinct largest value, checked once after the loop.
        let mut largest: Vec<(u64, Name<'a>)> = Vec::new();
        let mut fixed = 0;
        let mut measured = false;
        let mut body = Vec::new();
        // The bits of the heads passed since the cursor last moved.
        let mut passed = 0;
        for &node in nodes {
            let leaves = emitter.layout.leaves(node);
            let mut length_slots = Vec::new();
            for tail in emitter.layout.tails(node) {
                let Tail::Bytes { count, .. } = tail else { continue };
                match *count {
                    Count::Fixed(bytes) => fixed += bytes,
                    Count::Head { leaf, .. } => length_slots.push(leaf.0 as usize),
                    Count::Coded { .. } => unreachable!("a fixed head's strings have uncoded lengths"),
                }
            }
            let checked = |slot: usize| length_slots.contains(&slot) || leaves[slot].check_max.is_some();
            if !(0..leaves.len()).any(checked) {
                passed += emitter.layout.node(node).bits;
                continue;
            }
            if passed > 0 {
                body.push(increase(self.cursor(), ast.number(passed)));
            }
            let mut item = self.load_head(context, node, FirstWord::Load);
            for (slot, leaf) in leaves.iter().enumerate().filter(|(slot, _)| checked(*slot)) {
                let is_length = length_slots.contains(&slot);
                let stored = match (is_length, leaf.check_max) {
                    (true, Some(_)) => {
                        let stored = emitter.temp('S');
                        item.push(local(stored, self.extract(context, leaf)));
                        ast.name(stored)
                    }
                    _ => self.extract(context, leaf),
                };
                if is_length {
                    measured = true;
                    item.push(increase(ast.name(lengths), self.leaf_value(context, leaf, stored)));
                }
                let Some(max) = leaf.check_max else { continue };
                let name = match largest.iter().find(|(seen, _)| *seen == max) {
                    Some((_, name)) => *name,
                    None => {
                        let name = emitter.temp('L');
                        largest.push((max, name));
                        name
                    }
                };
                item.push(assign(ast.name(name), ast.invoke(MAX, [ast.name(name), stored])));
            }
            body.push(Stmt::Do(item));
            passed = emitter.layout.node(node).bits;
        }
        if !body.is_empty() {
            body.push(increase(self.cursor(), ast.number(passed)));
            let start = emitter.temp('A');
            out.push(local(start, self.cursor()));
            if measured {
                out.push(local(lengths, ast.number(0)));
            }
            for (_, name) in &largest {
                out.push(local(*name, ast.number(0)));
            }
            let per_word = self.items_per_word(nodes);
            let mut from = ast.number(1);
            if per_word > 1 {
                let lengths = measured.then_some(lengths);
                let largest = largest.first().map(|(_, name)| *name);
                let words = ast.floor_div(total, ast.number(per_word));
                let word_body = self.check_word(context, nodes[0], per_word, lengths, largest);
                out.push(Stmt::For { variable: emitter.temp('I'), from, to: words, body: word_body });
                from = ast.add(ast.mul(words, ast.number(per_word)), ast.number(1));
            }
            out.push(Stmt::For { variable: emitter.temp('I'), from, to: total, body });
            out.push(assign(self.cursor(), ast.name(start)));
            for (max, name) in &largest {
                out.push(when(ast.gt(ast.name(*name), ast.number(*max as f64)), vec![self.refuse()]));
            }
        }
        let mut all_lengths = Vec::new();
        if measured {
            all_lengths.push(ast.name(lengths));
        }
        if fixed > 0 {
            all_lengths.push(ast.mul(total, ast.number(fixed)));
        }
        let Some(first) = all_lengths.pop() else { return };
        let summed = all_lengths.into_iter().fold(first, |sum, length| ast.add(length, sum));
        let bytes_left = ast.sub(ast.fixed("ByteCursor"), ast.name(head_end));
        out.push(when(ast.gt(summed, bytes_left), vec![self.refuse()]));
    }

    /// Makes the table that a list's or a map's `total` items, each of `nodes` side by side,
    /// are read into, with `create`. Where every item's head can be checked in a first pass,
    /// the pass runs first, so a bad message cannot make the server allocate the table. A
    /// reader that does not check values has no first pass and reads the items as if it had.
    pub(super) fn check_and_create(
        &self,
        context: ReadContext<'a>,
        nodes: &[NodeId],
        total: ExprId,
        create: impl Fn() -> Block<'a>,
        out: &mut Block<'a>,
    ) -> ItemReading<'a> {
        let validated = self.validatable(nodes);
        let first_pass = validated && self.checks_values();
        if !first_pass {
            out.extend(create());
        }
        let head_end = self.hoist_heads(nodes, total, out);
        if first_pass {
            let end = head_end.expect("validatable items have fixed heads, so their heads are hoisted");
            self.validate(context, nodes, total, end, out);
            out.extend(create());
        }
        let unchecked_bytes = if validated && !first_pass && self.hold_bytes(nodes) { head_end } else { None };
        let items = ReadContext { head_end: head_end.or(context.head_end), checked: validated, ..context };
        ItemReading { context: items, head_end, base: None, unchecked_bytes }
    }

    /// Refuses the frame if the strings of items read with no first pass ran past where their
    /// heads end, into the bits.
    pub(super) fn check_unchecked_bytes(&self, reading: &ItemReading<'a>) -> Option<Stmt<'a>> {
        let ast = self.emitter.ast;
        let end = reading.unchecked_bytes?;
        Some(when(ast.lt(ast.fixed("ByteCursor"), ast.name(end)), vec![self.refuse()]))
    }

    /// The loop that reads the strings or buffers of a list's first `total // per_word * per_word`
    /// items, when each item is only that and its length, the one leaf of its head, and the
    /// first pass checked the lengths: `per_word` lengths from each word read, then their bytes.
    /// Returns the loop and how many items it reads, or None for any other item.
    fn read_bytes_by_word(
        &self,
        items: ReadContext<'a>,
        element: NodeId,
        total: ExprId,
        list: Name<'a>,
    ) -> Option<(Stmt<'a>, ExprId)> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let per_word = self.items_per_word(&[element]);
        let [Tail::Bytes { count: Count::Head { leaf: slot, .. }, kind, .. }] = emitter.layout.tails(element) else {
            return None;
        };
        if !items.checked || per_word == 1 || slot.0 != 0 {
            return None;
        }
        let leaf = emitter.layout.leaves(element)[0];
        let word = emitter.temp('I');
        let mut body = self.load_head(items, element, FirstWord::Load);
        let mut lengths = Vec::new();
        for index in 0..per_word {
            let moved = Leaf { position: leaf.position + index * leaf.bits, ..leaf };
            let length = emitter.temp('S');
            body.push(local(length, self.extract(items, &moved)));
            lengths.push(self.leaf_value(items, &leaf, ast.name(length)));
        }
        body.push(increase(self.cursor(), ast.number(per_word * leaf.bits)));
        for (index, length) in (0..per_word).zip(lengths) {
            let value = emitter.temp('V');
            self.read_bytes(items, *kind, length, value, &mut body);
            let last = ast.mul(ast.name(word), ast.number(per_word));
            let before_last = per_word - 1 - index;
            let position = if before_last == 0 { last } else { ast.sub(last, ast.number(before_last)) };
            body.push(assign(ast.index(ast.name(list), position), ast.name(value)));
        }
        let words = ast.floor_div(total, ast.number(per_word));
        let read = ast.mul(words, ast.number(per_word));
        Some((Stmt::For { variable: word, from: ast.number(1), to: words, body }, read))
    }

    /// Reads the list `array`, a `Tail::Array` of `total` items, into the local `list`. A
    /// context starting on a byte says the list is padded.
    pub(super) fn read_array(
        &self,
        context: ReadContext<'a>,
        array: &Tail,
        total: ExprId,
        list: Name<'a>,
        out: &mut Block<'a>,
    ) {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let layout = emitter.layout;
        let Tail::Array { count, element, form, .. } = *array else { panic!("a list is read from its tail") };
        out.extend(self.refuse_too_many(element, total));
        if layout.packs_bools(count, element) {
            self.read_bool_bytes(context, element, total, list, out);
            return;
        }
        let columns = form.columns.then(|| Columns::new(emitter, element));
        if columns.is_none()
            && let Some(fixed) = self.take_unroll(count, element)
        {
            self.read_unrolled(context, element, fixed, list, out);
            return;
        }

        let create = || match &columns {
            Some(columns) => self.create_columns(columns, total),
            None => vec![local(list, ast.cast(ast.invoke(TABLE_CREATE, [total]), "any"))],
        };
        let has_tails = !layout.tails(element).is_empty();
        let position = emitter.temp('I');
        let reading = if has_tails {
            self.check_and_create(context, &[element], total, create, out)
        } else {
            // Items without strings are checked as they are read, after the list is allocated. A
            // first pass to refuse a bad item before `table.create` read a valid message of 270
            // ranged ints in 1630 ns against 1080, and a client can make the server allocate as
            // much with a valid list.
            out.extend(create());
            let items = ReadContext { checked: false, ..context };
            if context.start.is_aligned() {
                self.index_items(items, element, position, out)
            } else {
                ItemReading { context: items, head_end: None, base: None, unchecked_bytes: None }
            }
        };
        let items = reading.context;
        let check = if has_tails && reading.head_end.is_none() { HeadCheck::Needed } else { HeadCheck::Done };
        let mut body = Vec::new();
        if let Some(columns) = &columns {
            self.read_into_columns(items, element, check, columns, position, &mut body);
        } else {
            let value = self.node_read(items, element, check, None, &mut body);
            body.extend(self.store_item(element, value, list, position, out));
        }

        let small = |leaf: &Leaf| matches!(self.direct(context, leaf), Some(Direct::U8 | Direct::U16));
        let by_word = if columns.is_none() { self.read_bytes_by_word(items, element, total, list) } else { None };
        if let Some((words, read)) = by_word {
            out.push(words);
            out.push(Stmt::For { variable: position, from: ast.add(read, ast.number(1)), to: total, body });
            out.extend(self.check_sums(items.sums));
            out.extend(self.check_unchecked_bytes(&reading));
            return;
        }
        match reading.base {
            Some(base) if columns.is_none() && matches!(layout.leaves(element), [leaf] if small(leaf)) => {
                let words = self.read_by_word(items, element, total, base, list);
                out.push(words.body);
                out.push(Stmt::For { variable: position, from: ast.add(words.done, ast.number(1)), to: total, body });
            }
            Some(_) | None => out.push(Stmt::For { variable: position, from: ast.number(1), to: total, body }),
        }
        out.extend(self.check_sums(items.sums));
        out.extend(self.check_unchecked_bytes(&reading));
        if reading.base.is_some() {
            out.push(increase(self.cursor(), ast.mul(total, ast.number(layout.node(element).bits))));
        }
        if let Some(columns) = &columns {
            out.push(self.columns_table(columns, list));
        }
    }
}
