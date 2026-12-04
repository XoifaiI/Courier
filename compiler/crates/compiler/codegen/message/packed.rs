//! Packed lists: items of a few bits each, added to a word accumulator one after another
//! instead of each written over the bytes at the cursor.

use super::accumulator::Accumulator;
use super::arrays::{Items, has_fixed_head};
use super::values::Stores;
use super::write::{Context, WriteLocals, Writer, number};
use crate::codegen::emitter::Binding;
use crate::codegen::pieces::Piece;
use crate::layout::{BytesKind, Count, MAX_ADDED_BITS, NodeId, Tail};
use crate::luau::builtins::{STRING_LEN, STRING_SUB, TABLE_CONCAT, TABLE_CREATE, WRITESTRING};
use crate::luau::{Block, ExprId, Name, Stmt, assign, decrease, increase, local, when};

/// The most strings a list gathers in the shared scratch table, which keeps them alive until
/// a later list writes over them. A longer list gathers in a table of its own, so its strings
/// go when the writer returns or errors: 2,000 strings of a kilobyte stayed alive otherwise.
const SHARED_SCRATCH_STRINGS: u32 = 256;

/// Where a packed list's strings go.
#[derive(Clone, Copy)]
enum Strings<'a> {
    /// Into the table `scratch`, from slot `slot` down, to be written with one `table.concat`
    /// after the loop; `top` holds where `Top` was before.
    Gathered { slot: Name<'a>, top: Name<'a>, scratch: Name<'a> },
    /// Each copied to the stream as it comes, as when an item also holds a buffer.
    Copied,
}

/// One of the nodes side by side in a packed item, such as a map entry's key, and where it is
/// written.
#[derive(Clone, Copy)]
pub(super) struct ItemPart<'c> {
    pub(super) node: NodeId,
    pub(super) context: Context<'c>,
}

/// One packed item's statements, and the terms whose sum is its packed value.
struct PackedItem<'a> {
    statements: Block<'a>,
    terms: Vec<ExprId>,
}

/// The items of a packed list being written.
struct Packing<'n, 'a> {
    /// The nodes side by side in each item.
    parts: &'n [ItemPart<'n>],
    strings: Strings<'a>,
    /// The local holding where the list's bits end.
    end: Name<'a>,
}

/// How many strings with a length each item of these tails has.
fn string_count(tails: &[Tail]) -> u32 {
    tails.iter().filter(|tail| matches!(tail, Tail::Bytes { count, .. } if !matches!(count, Count::Fixed(0)))).count()
        as u32
}

/// How many items of `bits` each a packed list adds to its word in one loop step: as many as
/// stay within `MAX_ADDED_BITS` summed.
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
            out.extend(word.add(self, value, ast.number((1u64 << bits) as f64), ast.number(bits)));
            out
        }));
        let mut block = word.open(self);
        block.push(Stmt::For { variable: items.position, from: ast.number(1), to: items.total, body });
        block.push(word.close(self));
        vec![Stmt::Do(block), increase(self.cursor(), ast.mul(items.total, ast.number(bits)))]
    }

    /// Strings are gathered for one `table.concat` unless an item also holds a buffer.
    fn where_strings_go(&self, parts: &[ItemPart], string_count: u32) -> Strings<'a> {
        let emitter = self.emitter;
        let holds_buffer = parts.iter().any(|part| {
            emitter
                .layout
                .tails(part.node)
                .iter()
                .any(|tail| matches!(tail, Tail::Bytes { kind: BytesKind::Buffer, .. }))
        });
        if string_count == 0 || holds_buffer {
            return Strings::Copied;
        }
        Strings::Gathered { slot: emitter.temp('J'), top: emitter.temp('T'), scratch: emitter.temp('Z') }
    }

    /// A node's strings in a packed item: gathered, or each copied below `Top`.
    fn item_strings(&self, packing: &Packing<'_, 'a>, node: NodeId, locals: &WriteLocals<'a>) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let mut out = Vec::new();
        for (index, tail) in emitter.layout.tails(node).iter().enumerate() {
            let Tail::Bytes { path, count, kind } = *tail else { continue };
            if matches!(count, Count::Fixed(0)) {
                continue;
            }
            let length = locals.count(emitter, index, count);
            match packing.strings {
                Strings::Gathered { slot, scratch, .. } => {
                    // Gathered last first, since the bytes fill from the back.
                    out.push(decrease(ast.fixed("Top"), length));
                    out.push(assign(ast.index(ast.name(scratch), ast.name(slot)), emitter.read(path)));
                    out.push(decrease(ast.name(slot), ast.number(1)));
                }
                Strings::Copied => {
                    let lower = self.lower_top(length);
                    match count {
                        Count::Fixed(_) => out.extend(lower),
                        Count::Head { .. } | Count::Coded { .. } => {
                            out.push(when(ast.gt(length, ast.number(0)), lower));
                        }
                    }
                    out.push(when(ast.gt(ast.name(packing.end), ast.fixed("Limit")), self.overflow()));
                    out.push(self.copy_bytes(path, kind, length));
                }
            }
        }
        out
    }

    /// One item's statements, and the terms whose sum is its packed value.
    fn packed_item(&self, packing: &Packing<'_, 'a>) -> PackedItem<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let mut item = Vec::new();
        let mut terms = Vec::new();
        let mut shift = 0;
        for &ItemPart { node, context } in packing.parts {
            let node_bits = emitter.layout.node(node).bits;
            item.extend(emitter.scope(emitter.layout.node(node).base, || {
                let locals = WriteLocals::new(emitter, node);
                let mut out = self.early_values(node, &locals, context);
                out.extend(self.counts(node, &locals, context));
                out.extend(self.store_leaves(node, &locals, context, Stores::ALL));
                if node_bits > 0 {
                    let value = emitter.temp('W');
                    out.push(number(value, self.word_values(node, &locals, None).swap_remove(0)));
                    let weight = (1u64 << shift) as f64;
                    terms.push(if shift == 0 { ast.name(value) } else { ast.mul(ast.name(value), ast.number(weight)) });
                }
                out.extend(self.item_strings(packing, node, &locals));
                out
            }));
            shift += node_bits;
        }
        PackedItem { statements: item, terms }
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
        for at in 0..factor {
            let each = emitter.temp('X');
            emitter.bind(base, Binding::Local(each));
            let back = f64::from(factor - 1 - at);
            let last = ast.mul(ast.name(step), ast.number(factor));
            let index = if back == 0.0 { last } else { ast.minus(last, back) };
            body.push(local(each, ast.index(emitter.read(items.path), index)));
            let item = self.packed_item(packing);
            body.extend(item.statements);
            let value = ast.sum(item.terms);
            let weight = (1u64 << (at * bits)) as f64;
            words.push(if at == 0 { value } else { ast.mul(value, ast.number(weight)) });
        }
        emitter.bind(base, Binding::Local(items.item));
        let span = factor * bits;
        body.extend(word.add(self, ast.sum(words), ast.number((1u64 << span) as f64), ast.number(span)));

        let steps = ast.floor_div(total, ast.number(factor));
        let mut one_at_a_time = vec![items.fetch(self)];
        one_at_a_time.extend(single);
        let done = ast.mul(steps, ast.number(factor));
        vec![
            Stmt::For { variable: step, from: ast.number(1), to: steps, body },
            Stmt::For { variable: items.position, from: ast.add(done, ast.number(1)), to: total, body: one_at_a_time },
        ]
    }

    /// Writes the gathered strings, `strings` per item and `all_strings` in all, as one. A string
    /// longer than its schema maximum was counted at the maximum, so if the joined length
    /// differs, each is cut first.
    fn write_joined(&self, packing: &Packing<'_, 'a>, total: ExprId, strings: u32, all_strings: ExprId) -> Stmt<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let Strings::Gathered { top, scratch, .. } = packing.strings else {
            panic!("only gathered strings are joined");
        };
        let concat =
            || ast.invoke(TABLE_CONCAT, [ast.name(scratch), ast.string(String::new()), ast.number(1), all_strings]);
        let used = || ast.sub(ast.name(top), ast.fixed("Top"));
        let maxima: Vec<u32> = packing
            .parts
            .iter()
            .flat_map(|part| emitter.layout.tails(part.node))
            .filter_map(|tail| match tail {
                Tail::Bytes { count, .. } if !matches!(count, Count::Fixed(0)) => count.max(),
                Tail::Bytes { .. }
                | Tail::Optional { .. }
                | Tail::Array { .. }
                | Tail::Map { .. }
                | Tail::Instance { .. }
                | Tail::Union { .. } => None,
            })
            .collect();
        let (joined, item_index, first) = (emitter.temp('S'), emitter.temp('I'), emitter.temp('K'));
        let item_first =
            ast.sub(all_strings, ast.mul(ast.sub(ast.name(item_index), ast.number(1)), ast.number(strings)));
        let mut cuts = vec![local(first, item_first)];
        for (offset, max) in maxima.iter().enumerate() {
            let at = if offset == 0 { ast.name(first) } else { ast.minus(ast.name(first), offset as f64) };
            let cut = ast.invoke(STRING_SUB, [ast.index(ast.name(scratch), at), ast.number(1), ast.number(*max)]);
            cuts.push(assign(ast.index(ast.name(scratch), at), cut));
        }
        let mut written = self.limit_at_top();
        written.extend([
            when(ast.gt(ast.name(packing.end), ast.fixed("Limit")), self.overflow()),
            local(joined, concat()),
            when(
                ast.ne(ast.invoke(STRING_LEN, [ast.name(joined)]), used()),
                vec![
                    Stmt::For { variable: item_index, from: ast.number(1), to: total, body: cuts },
                    assign(ast.name(joined), concat()),
                ],
            ),
            Stmt::Call(ast.invoke(WRITESTRING, [self.stream(), ast.fixed("Top"), ast.name(joined), used()])),
        ]);
        when(ast.lt(ast.fixed("Top"), ast.name(top)), written)
    }

    /// Writes `total` items, each made of `parts` side by side (a map entry is its key and
    /// value), packed, with their strings. `iterate` wraps one item's statements in the loop
    /// over the items. A list (`items`) of very small items packs several per loop step.
    ///
    /// Strings, when there are no buffers, are gathered in a table and written with one
    /// `table.concat` after the loop.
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
        let string_count: u32 = parts.iter().map(|part| string_count(emitter.layout.tails(part.node))).sum();
        let packing = Packing { parts, strings: self.where_strings_go(parts, string_count), end };
        let PackedItem { statements: mut item, terms } = self.packed_item(&packing);

        let mut out = vec![
            local(end, ast.add(self.cursor(), ast.mul(total, ast.number(bits)))),
            when(ast.gt(ast.name(end), ast.fixed("Limit")), self.overflow()),
        ];
        let all_strings = if string_count == 1 { total } else { ast.mul(total, ast.number(string_count)) };
        let mut finish = Vec::new();
        if let Strings::Gathered { slot, top, scratch } = packing.strings {
            out.push(local(slot, all_strings));
            out.push(local(top, ast.fixed("Top")));
            let own = ast.invoke(TABLE_CREATE, [all_strings, ast.string(String::new())]);
            let shared = self.emitter.piece(Piece::StringScratch);
            let large = ast.gt(all_strings, ast.number(SHARED_SCRATCH_STRINGS));
            out.push(local(scratch, ast.if_else(large, own, shared)));
            finish.push(self.write_joined(&packing, total, string_count, all_strings));
        }
        if bits == 0 {
            out.push(iterate(item));
            out.extend(finish);
            return out;
        }

        item.extend(word.add(self, ast.sum(terms), ast.number((1u64 << bits) as f64), ast.number(bits)));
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
