//! Lists. A list is its count, then its items one after another; this module picks how the
//! items are written and read, and the other modules hold each way:
//!
//! - `chunks`: items of one small leaf, several packed as digits of one number per chunk. `read`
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
//! A list's table is made before its items are read. Items are checked as they are read. A reader
//! that trusts its frames checks no item; it checks only that the strings stopped where the
//! heads end (`create_table_and_plan_reads`).

use super::columns::Columns;
use super::head::FirstWord;
use super::packed::ItemPart;
use super::read::{ReadContext, Reader, Start};
use super::values::limit_exceeded;
use super::whole::{Direct, DirectLeaf};
use super::write::{Context, Writer};
use super::{BITS_PAST_CURSOR, HeadCheck};
use crate::codegen::emitter::Binding;
use crate::layout::{BytesKind, Chunk, Count, Encoding, Layout, LeafKind, NodeId, PathId, Tail};
use crate::luau::builtins::{RSHIFT, TABLE_CREATE};
use crate::luau::{BinOp, Block, Entry, ExprId, Name, Stmt, TableStyle, assign, increase, local, when};
use crate::schema::{ListForm, Side};

/// A client's list whose items take no bits and hold no instances could claim any count and
/// cost nothing to send, so the server refuses one that claims more than this.
const MAX_ZERO_BIT_ITEMS: u32 = 1024;

/// The most items whose heads one word read at a time holds.
const MAX_ITEMS_PER_WORD: u32 = 4;

/// The most leaves of a fixed-size list read without a loop.
const MAX_UNROLLED: u32 = 8;

/// The most leaves one reader function unrolls in all, to keep it short.
const MAX_UNROLLED_PER_READER: u32 = 32;

/// The list a reader is reading: the node of its items, how many there are, and the local it
/// is read into.
#[derive(Clone, Copy)]
pub(super) struct ListRead<'a> {
    pub(super) element: NodeId,
    pub(super) total: ExprId,
    pub(super) list: Name<'a>,
}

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

/// Where the heads of a list's or map's items end.
#[derive(Clone, Copy)]
pub(super) enum HeadEnd<'a> {
    /// An item's head can vary in size, so each item checks its own head.
    Unfixed,
    /// Every head has a fixed size and no item has a string, so nothing needs the end of the
    /// heads: the list's one check covers them.
    Fixed,
    /// Every head has a fixed size, and the local holds the byte where the heads end, which
    /// bounds the items' strings.
    Hoisted(Name<'a>),
}

impl<'a> HeadEnd<'a> {
    /// Whether each item still checks that its head fits.
    pub(super) fn check(self) -> HeadCheck {
        match self {
            HeadEnd::Unfixed => HeadCheck::Needed,
            HeadEnd::Fixed | HeadEnd::Hoisted(_) => HeadCheck::Done,
        }
    }

    /// Whether every head has a fixed size.
    pub(super) fn is_fixed(self) -> bool {
        !matches!(self, HeadEnd::Unfixed)
    }

    /// The local that holds where the heads end, when they were hoisted.
    fn local(self) -> Option<Name<'a>> {
        match self {
            HeadEnd::Hoisted(end) => Some(end),
            HeadEnd::Unfixed | HeadEnd::Fixed => None,
        }
    }
}

/// How a reader reads a list's or map's items once their table is made.
#[derive(Clone, Copy)]
pub(super) struct ItemReading<'a> {
    /// The context each item is read in.
    pub(super) context: ReadContext<'a>,
    /// Where the items' heads end.
    pub(super) heads: HeadEnd<'a>,
    /// The byte the items are indexed from, when a padded list's items are read by their
    /// position rather than at the cursor.
    pub(super) base: Option<Name<'a>>,
    /// Where the items' heads end, when their strings were read unchecked, so the caller checks
    /// after the items that the strings stopped there.
    pub(super) unchecked_bytes: Option<Name<'a>>,
}

/// Whether every tail of the node is a string or buffer with an uncoded length, so its head has
/// a fixed size and the next item's head starts at a known place. Items with fixed heads can be
/// packed with their strings, and their strings bounded by where the heads end.
///
/// ASCII is excluded: its count is of characters, and it is packed at 7 bits a character, so
/// the counts are not byte counts.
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
    /// Pushes the one room check for the `total` items of a list whose items have heads only,
    /// and says whether each item must still check its own: not when the list's check covers
    /// it, which it does for exactly those items. Items with tails check their own.
    pub(super) fn room_for_items(&self, element: NodeId, total: ExprId, out: &mut Block<'a>) -> HeadCheck {
        let ast = self.emitter.ast;
        let bits = self.emitter.layout.node(element).bits;
        if !self.emitter.layout.tails(element).is_empty() {
            return HeadCheck::Needed;
        }
        if bits > 0 {
            out.push(self.check_room(ast.mul(total, ast.number(bits))));
        }
        HeadCheck::Done
    }

    /// Writes a list's items. The first form that fits is used: chunked, bools, whole bytes,
    /// packed, packed with their strings, then each item as a node of its own.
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
        let check = self.room_for_items(element, total, &mut out);
        let flat = check == HeadCheck::Done;
        if layout.packs_bools(count, element) {
            out.extend(if context.aligned {
                self.write_bool_bytes(emitter.read(path), total)
            } else {
                self.write_bools(emitter.read(path), total)
            });
            return out;
        }
        if let Some(writes) = self.whole_writes(element, context) {
            if let [DirectLeaf::Call(write @ (Direct::U8 | Direct::U16))] = writes[..] {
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
        body.extend(self.write_node(element, context, check));
        out.push(Stmt::For { variable: items.position, from: ast.number(1), to: total, body });
        out
    }
}

impl<'a> Reader<'_, '_, 'a> {
    /// Refuses, before anything is allocated, a list whose count could not fit in what is
    /// left of the frame. Items that take no bits are counted instead against the instances
    /// a client sent, or, holding none, against `MAX_ZERO_BIT_ITEMS`. Frames from the server are
    /// not checked against the instances: its list can be longer than the instances that
    /// arrived, because instances that did not replicate arrive as nil.
    pub(super) fn refuse_too_many(&self, element: NodeId, total: ExprId) -> Option<Stmt<'a>> {
        let (layout, ast) = (self.emitter.layout, self.emitter.ast);
        let min_bits = layout.node(element).min_bits;
        if min_bits > 0 {
            return Some(when(ast.gt(ast.mul(total, ast.number(min_bits)), self.bits_left()), vec![self.refuse()]));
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
        // The room check above needs items with bits. Here the strings already read may have
        // used up the room, which shows as a negative room.
        let overran = ast.lt(self.bits_left(), ast.number(0));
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

    /// Prepares a padded list of tail-free items to be read by position instead of at the
    /// cursor: item `position` is at `base + position * bytes`.
    fn index_items(
        &self,
        context: ReadContext<'a>,
        element: NodeId,
        position: Name<'a>,
        out: &mut Block<'a>,
    ) -> ItemReading<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let base = emitter.temp('B');
        let bytes = emitter.layout.node(element).bits / 8;
        out.push(local(base, ast.sub(self.cursor_byte(), ast.number(bytes))));
        let step = if bytes == 1 { ast.name(position) } else { ast.mul(ast.name(position), ast.number(bytes)) };
        let start = Start::ItemByte(ast.add(ast.name(base), step));
        ItemReading {
            context: ReadContext { start, ..context },
            heads: HeadEnd::Fixed,
            base: Some(base),
            unchecked_bytes: None,
        }
    }

    /// The statements that put an item read into the list. A list of instances skips those
    /// that did not arrive, so it stays a list: it is filled by a count of arrived items, which
    /// this declares in `out`.
    fn store_item(
        &self,
        element: NodeId,
        value: ExprId,
        list: Name<'a>,
        position: Name<'a>,
        out: &mut Block<'a>,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let store = if self.is_bare_instance(element) {
            let arrived = emitter.temp('K');
            out.push(local(arrived, ast.number(0)));
            let slot = ast.index(ast.name(list), ast.name(arrived));
            vec![increase(ast.name(arrived), ast.number(1)), assign(slot, value)]
        } else {
            vec![assign(ast.index(ast.name(list), ast.name(position)), value)]
        };
        self.store_if_arrived(element, value, store)
    }

    /// If a fixed list is small enough to read without a loop, spends the reader's unroll
    /// budget on it and returns its item count.
    fn try_unroll(&self, count: Count, element: NodeId) -> Option<u32> {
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

    /// Whether a reader that trusts its frames can leave the items unchecked and check once,
    /// after them, that their strings stopped where the heads end. That holds when every item
    /// has a fixed head, no floats and no groups.
    fn can_check_after(&self, nodes: &[NodeId]) -> bool {
        let layout = self.emitter.layout;
        nodes.iter().all(|node| {
            has_fixed_head(layout, *node)
                && layout.groups(*node).is_empty()
                && layout.leaves(*node).iter().all(|leaf| {
                    leaf.is_placed() && !matches!(leaf.kind, LeafKind::Value(Encoding::F32 | Encoding::F64 { .. }))
                })
        })
    }

    /// Whether any of `nodes` has a string or buffer of its own.
    fn has_strings_or_buffers(&self, nodes: &[NodeId]) -> bool {
        let layout = self.emitter.layout;
        nodes.iter().any(|node| layout.tails(*node).iter().any(|tail| matches!(tail, Tail::Bytes { .. })))
    }

    /// Finds where the heads of `total` items of `nodes` end, which bounds the strings' bytes.
    /// The byte is declared as a local only for items with strings or buffers, the only reads
    /// of it.
    fn hoist_heads(&self, nodes: &[NodeId], total: ExprId, out: &mut Block<'a>) -> HeadEnd<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        if !nodes.iter().all(|node| has_fixed_head(emitter.layout, *node)) {
            return HeadEnd::Unfixed;
        }
        let end = emitter.temp('H');
        if !self.has_strings_or_buffers(nodes) {
            return HeadEnd::Fixed;
        }
        let bits: u32 = nodes.iter().map(|node| emitter.layout.node(*node).bits).sum();
        let past = ast.add(self.cursor(), ast.add(ast.mul(total, ast.number(bits)), ast.number(7)));
        out.push(local(end, ast.invoke(RSHIFT, [past, ast.number(3)])));
        HeadEnd::Hoisted(end)
    }

    /// How many items' heads are read from one word: several when an item's head is a single
    /// leaf and that many fit the `BITS_PAST_CURSOR` bits a word read at any bit offset holds,
    /// at most `MAX_ITEMS_PER_WORD`.
    fn items_per_word(&self, nodes: &[NodeId]) -> u32 {
        let layout = self.emitter.layout;
        let [node] = nodes else { return 1 };
        let [leaf] = layout.leaves(*node) else { return 1 };
        if leaf.bits() == 0 || layout.node(*node).bits != leaf.bits() {
            return 1;
        }
        (BITS_PAST_CURSOR / leaf.bits()).clamp(1, MAX_ITEMS_PER_WORD)
    }

    /// Makes the table that a list's or a map's `total` items, each of `nodes` side by side,
    /// are read into, with `create`, and says how the items are read. A reader that checks
    /// values checks each item as it reads it: `refuse_too_many` has bounded the count by the
    /// bits left, so a bad message makes the server allocate no more than a good one could. A
    /// reader that trusts its frames checks only that the strings stopped where the heads end,
    /// after the items.
    ///
    /// Measured: checking every head in a first pass before the table read Bench's Dict 19% and
    /// its Strings 9% slower interpreted, 7% and 1.5% natively.
    pub(super) fn create_table_and_plan_reads(
        &self,
        context: ReadContext<'a>,
        nodes: &[NodeId],
        total: ExprId,
        create: impl Fn() -> Block<'a>,
        out: &mut Block<'a>,
    ) -> ItemReading<'a> {
        out.extend(create());
        let heads = self.hoist_heads(nodes, total, out);
        let trusted = !self.checks_values() && self.can_check_after(nodes);
        let unchecked_bytes = if trusted { heads.local() } else { None };
        let items = ReadContext { head_end: heads.local().or(context.head_end), checked: trusted, ..context };
        ItemReading { context: items, heads, base: None, unchecked_bytes }
    }

    /// Refuses the frame if the strings of items read unchecked ran past where their heads end,
    /// into the bits.
    pub(super) fn check_strings_end_at_heads(&self, reading: &ItemReading<'a>) -> Option<Stmt<'a>> {
        let ast = self.emitter.ast;
        let end = reading.unchecked_bytes?;
        Some(when(ast.lt(ast.fixed("ByteCursor"), ast.name(end)), vec![self.refuse()]))
    }

    /// Reads the strings or buffers of the first `total // per_word * per_word` items of a list
    /// with a loop of one turn per word. It applies when an item is only a string or buffer and
    /// its length is the one leaf of its head, and the reader has the heads' end. Each turn reads
    /// `per_word` lengths from one word, checks them at once against their largest and the room
    /// left where the reader checks values, then reads their bytes. Returns the loop and how
    /// many items it reads, or None for any other item.
    fn read_bytes_by_word(
        &self,
        items: ReadContext<'a>,
        element: NodeId,
        total: ExprId,
        list: Name<'a>,
    ) -> Option<(Stmt<'a>, ExprId)> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let per_word = self.items_per_word(&[element]);
        let [Tail::Bytes { path, count: Count::Head { leaf: slot, .. }, kind }] = emitter.layout.tails(element) else {
            return None;
        };
        // An item that is a struct of one string is a table, not the string.
        let is_bytes = *path == emitter.layout.node(element).base;
        let head_end = items.head_end.filter(|_| is_bytes && per_word > 1 && slot.0 == 0)?;
        let leaf = emitter.layout.leaves(element)[0];
        let word = emitter.temp('I');
        let mut body = self.load_head(items, element, FirstWord::Load);
        let (mut stored, mut lengths) = (Vec::new(), Vec::new());
        for index in 0..per_word {
            let moved = leaf.moved_up(index * leaf.bits());
            let length = emitter.temp('S');
            body.push(local(length, self.extract(items, &moved)));
            stored.push(length);
            lengths.push(self.leaf_value(items, &leaf, ast.name(length)));
        }
        body.push(increase(self.cursor(), ast.number(per_word * leaf.bits())));
        if !items.checked {
            let room = ast.sub(ast.fixed("ByteCursor"), ast.name(head_end));
            let mut refused = ast.gt(ast.sum(lengths.iter().copied()), room);
            if let Some(max) = leaf.check_max() {
                refused = ast.binary(BinOp::Or, limit_exceeded(ast, &stored, max), refused);
            }
            body.push(when(refused, vec![self.refuse()]));
        }
        // Checked above, for the word's items at once.
        let each = ReadContext { checked: true, ..items };
        for (index, length) in (0..per_word).zip(lengths) {
            let value = emitter.temp('V');
            self.read_bytes(each, *kind, length, value, &mut body);
            let last = ast.mul(ast.name(word), ast.number(per_word));
            let before_last = per_word - 1 - index;
            let position = if before_last == 0 { last } else { ast.sub(last, ast.number(before_last)) };
            body.push(assign(ast.index(ast.name(list), position), ast.name(value)));
        }
        let words = ast.floor_div(total, ast.number(per_word));
        let read = ast.mul(words, ast.number(per_word));
        Some((Stmt::For { variable: word, from: ast.number(1), to: words, body }, read))
    }

    /// Reads the `total` items of a list into the local `list`. A context starting on a byte
    /// says the list is padded.
    pub(super) fn read_array(
        &self,
        context: ReadContext<'a>,
        count: Count,
        form: ListForm,
        target: ListRead<'a>,
        out: &mut Block<'a>,
    ) {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let ListRead { element, total, list } = target;
        out.extend(self.refuse_too_many(element, total));
        if emitter.layout.packs_bools(count, element) {
            self.read_bool_bytes(context, element, total, list, out);
            return;
        }
        let columns = if form.columns { Some(Columns::new(emitter, element)) } else { None };
        if columns.is_none()
            && let Some(fixed) = self.try_unroll(count, element)
        {
            self.read_unrolled(context, element, fixed, list, out);
            return;
        }

        let position = emitter.temp('I');
        let reading = self.create_items(context, target, columns.as_ref(), position, out);
        let body = self.read_item(&reading, element, columns.as_ref(), list, position, out);
        let from = match self.read_leading_items(context, &reading, target, columns.is_some(), out) {
            Some(done) => ast.add(done, ast.number(1)),
            None => ast.number(1),
        };
        out.push(Stmt::For { variable: position, from, to: total, body });
        out.extend(self.check_strings_end_at_heads(&reading));
        if reading.base.is_some() {
            out.push(increase(self.cursor(), ast.mul(total, ast.number(emitter.layout.node(element).bits))));
        }
        if let Some(columns) = &columns {
            out.push(self.columns_table(columns, list));
        }
    }

    /// Makes the table the items are read into, then says how they are read.
    fn create_items(
        &self,
        context: ReadContext<'a>,
        target: ListRead<'a>,
        columns: Option<&Columns<'a>>,
        position: Name<'a>,
        out: &mut Block<'a>,
    ) -> ItemReading<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let ListRead { element, total, list } = target;
        let create = || match columns {
            Some(columns) => self.create_columns(columns, total),
            None => vec![local(list, ast.cast(ast.invoke(TABLE_CREATE, [total]), "any"))],
        };
        if !emitter.layout.tails(element).is_empty() {
            return self.create_table_and_plan_reads(context, &[element], total, create, out);
        }
        // Items without strings are checked as they are read, after the list is allocated. A
        // client can make the server allocate as much with a valid list.
        // Measured: a first pass to refuse a bad item before `table.create` read a valid
        // message of 270 ranged ints in 1630 ns against 1080.
        out.extend(create());
        let items = ReadContext { checked: false, ..context };
        if context.start.is_aligned() {
            self.index_items(items, element, position, out)
        } else {
            ItemReading { context: items, heads: HeadEnd::Fixed, base: None, unchecked_bytes: None }
        }
    }

    /// The body of the loop that reads one item and stores it into the list or its columns.
    fn read_item(
        &self,
        reading: &ItemReading<'a>,
        element: NodeId,
        columns: Option<&Columns<'a>>,
        list: Name<'a>,
        position: Name<'a>,
        out: &mut Block<'a>,
    ) -> Block<'a> {
        let check = reading.heads.check();
        let mut body = Vec::new();
        let context =
            ReadContext { only_head_in_block: self.emitter.layout.tails(element).is_empty(), ..reading.context };
        if let Some(columns) = columns {
            self.read_into_columns(context, element, check, columns, position, &mut body);
        } else {
            let value = self.node_read(context, element, check, None, &mut body);
            body.extend(self.store_item(element, value, list, position, out));
        }
        body
    }

    /// Reads the first items of a list a word at a time, in a loop pushed to `out`, when its
    /// items allow it. Returns how many items it read, which the loop over the rest skips.
    fn read_leading_items(
        &self,
        context: ReadContext<'a>,
        reading: &ItemReading<'a>,
        target: ListRead<'a>,
        has_columns: bool,
        out: &mut Block<'a>,
    ) -> Option<ExprId> {
        let ListRead { element, total, list } = target;
        if has_columns {
            return None;
        }
        if let Some((words, read)) = self.read_bytes_by_word(reading.context, element, total, list) {
            out.push(words);
            return Some(read);
        }
        let base = reading.base?;
        let [leaf] = self.emitter.layout.leaves(element) else { return None };
        if !matches!(self.direct(context, leaf), Some(Direct::U8 | Direct::U16)) {
            return None;
        }
        let words = self.read_by_word(reading.context, element, total, base, list);
        out.push(words.body);
        Some(words.done)
    }
}
