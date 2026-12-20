//! Chunked lists: a list of one small leaf, `size` items at a time packed as the digits of one
//! number in base `max + 1`. Ten values from 0 to 2 take 16 bits as one chunk (base 3), not 20
//! at 2 bits each.
//!
//! A last chunk of fewer items takes fewer bits; the `CHUNK_BITS_<base>` table holds how many
//! for each count.

use super::accumulator::{Accumulator, bits_below_cursor};
use super::arrays::Items;
use super::groups::magic_div;
use super::read::{ReadContext, Reader};
use super::values::Stores;
use super::write::{Context, WriteLocals, Writer, local_number};
use crate::codegen::emitter::Emitter;
use crate::layout::{Chunk, Count, NodeId, Tail, mask};
use crate::luau::builtins::{BAND, LSHIFT, READU32, RSHIFT, TABLE_CREATE, WRITEU32};
use crate::luau::{
    Ast, Block, Entry, ExprId, Name, Stmt, TableStyle, assign, increase, local, scale, typed_local, when,
};

/// The name of the table of bits per count of a chunk with this base.
fn chunk_table<'a>(ast: &Ast<'a>, chunk: Chunk) -> Name<'a> {
    ast.symbol("chunk bits", format!("CHUNK_BITS_{}", chunk.base))
}

/// Whether a list with this count can hold a whole chunk. If not, its items are one partial
/// chunk.
fn fills_chunks(count: Count, chunk: Chunk) -> bool {
    count.max().is_none_or(|max| max >= chunk.size)
}

/// The locals a writer packs a chunk's digits in.
#[derive(Clone, Copy)]
struct ChunkWriteLocals<'a> {
    /// The number packed so far.
    value: Name<'a>,
    /// The place value of the next digit.
    place: Name<'a>,
    /// How many digits `value` holds.
    digits: Name<'a>,
}

/// The locals a reader splits a chunk's digits with.
#[derive(Clone, Copy)]
struct SplitLocals<'a> {
    /// The list the digits are read into.
    list: Name<'a>,
    /// How many items the list holds before this chunk.
    items_before: Name<'a>,
    /// The position in the chunk, from 1, of the digit being taken.
    digit_position: Name<'a>,
    /// The digits not yet taken, packed as one number.
    value: Name<'a>,
    /// `value` without its lowest digit.
    rest: Name<'a>,
}

/// The items after the `whole` chunks of `total`.
fn left_over(ast: &Ast, chunk: Chunk, total: ExprId, whole: ExprId) -> ExprId {
    ast.sub(total, ast.mul(whole, ast.number(chunk.size)))
}

/// The bits `total` items take: `whole` chunks, then a partial one of the items left.
fn chunk_bits(ast: &Ast, chunk: Chunk, total: ExprId, whole: ExprId) -> ExprId {
    let table = ast.name(chunk_table(ast, chunk));
    let rest = ast.add(left_over(ast, chunk, total, whole), ast.number(1));
    ast.add(ast.mul(whole, ast.number(chunk.bits)), ast.index(table, rest))
}

/// The bits-per-count table of every chunk the module uses, declared once each.
pub(crate) fn chunk_tables<'a>(emitter: &Emitter<'_, 'a>) -> Vec<Stmt<'a>> {
    let ast = emitter.ast;
    let mut chunks: Vec<Chunk> = emitter
        .layout
        .tails
        .iter()
        .filter_map(|tail| match tail {
            Tail::Array { chunk, .. } => *chunk,
            Tail::Optional { .. }
            | Tail::Map { .. }
            | Tail::Bytes { .. }
            | Tail::Instance { .. }
            | Tail::Aligned { .. }
            | Tail::Union { .. } => None,
        })
        .collect();
    chunks.sort_by_key(|chunk| chunk.base);
    chunks.dedup();
    let mut out: Vec<Stmt<'a>> = chunks
        .into_iter()
        .map(|chunk| {
            let entries: Vec<Entry> = (0..chunk.size)
                .map(|count| Entry { key: None, value: ast.number(chunk.partial_bits(count)) })
                .collect();
            typed_local(chunk_table(ast, chunk), "{ number }", ast.table(entries, TableStyle::OneLine))
        })
        .collect();
    if !out.is_empty() {
        out.push(Stmt::Blank);
    }
    out
}

impl<'a> Writer<'_, '_, 'a> {
    /// The loop body that adds an item to the chunk being packed and, when `word` is given
    /// (the list can hold whole chunks), writes the chunk through it once it is full.
    fn add_digit(
        &self,
        element: NodeId,
        chunk: Chunk,
        items: &Items<'a>,
        context: Context,
        write: ChunkWriteLocals<'a>,
        word: Option<Accumulator<'a>>,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let mut body = vec![items.fetch(self)];
        body.extend(emitter.scope(emitter.layout.node(element).base, || {
            let locals = WriteLocals::new(emitter, element);
            let mut out = self.early_values(element, &locals, context);
            out.extend(self.store_leaves(element, &locals, context, Stores::ALL));
            let digit = ast.name(locals.leaves[0]);
            out.push(increase(ast.name(write.value), ast.mul(digit, ast.name(write.place))));
            out.push(scale(ast.name(write.place), ast.number(chunk.base as f64)));
            if let Some(word) = word {
                out.push(increase(ast.name(write.digits), ast.number(1)));
                let room = ast.number((1u64 << chunk.bits) as f64);
                let mut full = word.add(self, ast.name(write.value), room, ast.number(chunk.bits));
                full.extend([
                    assign(ast.name(write.value), ast.number(0)),
                    assign(ast.name(write.place), ast.number(1)),
                    assign(ast.name(write.digits), ast.number(0)),
                ]);
                out.push(when(ast.eq(ast.name(write.digits), ast.number(chunk.size)), full));
            }
            out
        }));
        body
    }

    /// Writes a list too short for a whole chunk as one partial chunk, at the cursor over the
    /// bits already below it.
    fn write_partial_chunk(
        &self,
        chunk: Chunk,
        items: &Items<'a>,
        write: ChunkWriteLocals<'a>,
        width: Name<'a>,
        body: Block<'a>,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let table = ast.name(chunk_table(ast, chunk));
        let byte = emitter.temp('B');
        let scale = emitter.temp('P');
        let low = ast.invoke(BAND, [self.cursor(), ast.number(7)]);
        let below = bits_below_cursor(self, byte, ast.name(scale));
        let scaled = ast.mul(ast.name(write.value), ast.name(scale));
        vec![
            local_number(width, ast.index(table, ast.add(items.total, ast.number(1)))),
            self.check_room(ast.name(width)),
            Stmt::Do(vec![
                local(write.value, ast.number(0)),
                local(write.place, ast.number(1)),
                Stmt::For { variable: items.position, from: ast.number(1), to: items.total, body },
                local(byte, ast.floor_div(self.cursor(), ast.number(8))),
                local(scale, ast.invoke(LSHIFT, [ast.number(1), low])),
                ast.run(ast.invoke(WRITEU32, [self.stream(), ast.name(byte), ast.add(scaled, below)])),
            ]),
            increase(self.cursor(), ast.name(width)),
        ]
    }

    /// Writes whole chunks through the accumulator as they fill, then any partial chunk left.
    fn write_whole_chunks(
        &self,
        chunk: Chunk,
        items: &Items<'a>,
        write: ChunkWriteLocals<'a>,
        width: Name<'a>,
        word: Accumulator<'a>,
        body: Block<'a>,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let table = ast.name(chunk_table(ast, chunk));
        let partial_width = ast.index(table, ast.add(ast.name(write.digits), ast.number(1)));
        let mut partial = vec![local_number(width, partial_width)];
        let room = ast.invoke(LSHIFT, [ast.number(1), ast.name(width)]);
        partial.extend(word.add(self, ast.name(write.value), room, ast.name(width)));
        let (chunks, total_bits) = (emitter.temp('K'), emitter.temp('T'));
        let mut block = word.open(self);
        block.extend([
            local(write.value, ast.number(0)),
            local(write.place, ast.number(1)),
            local(write.digits, ast.number(0)),
            Stmt::For { variable: items.position, from: ast.number(1), to: items.total, body },
            when(ast.gt(ast.name(write.digits), ast.number(0)), partial),
            word.close(self),
        ]);
        vec![
            local_number(chunks, ast.floor_div(items.total, ast.number(chunk.size))),
            local_number(total_bits, chunk_bits(ast, chunk, items.total, ast.name(chunks))),
            self.check_room(ast.name(total_bits)),
            Stmt::Do(block),
            increase(self.cursor(), ast.name(total_bits)),
        ]
    }

    /// Writes the list's items a chunk at a time through an accumulator; a list too short for
    /// a whole chunk is one partial chunk, written at the cursor.
    pub(super) fn write_chunked(
        &self,
        element: NodeId,
        chunk: Chunk,
        count: Count,
        items: &Items<'a>,
        context: Context,
    ) -> Block<'a> {
        let emitter = self.emitter;
        let word = if fills_chunks(count, chunk) { Some(Accumulator::new(self)) } else { None };
        let write = ChunkWriteLocals { value: emitter.temp('R'), place: emitter.temp('L'), digits: emitter.temp('N') };
        let width = emitter.temp('H');
        let body = self.add_digit(element, chunk, items, context, write, word);
        match word {
            None => self.write_partial_chunk(chunk, items, write, width, body),
            Some(word) => self.write_whole_chunks(chunk, items, write, width, word, body),
        }
    }
}

impl<'a> Reader<'_, '_, 'a> {
    /// The 32 bits at the cursor, shifted so the cursor's bit is the lowest.
    fn window(&self) -> ExprId {
        let ast = self.emitter.ast;
        let word = ast.invoke(READU32, [self.source(), self.cursor_byte()]);
        ast.invoke(RSHIFT, [word, ast.invoke(BAND, [self.cursor(), ast.number(7)])])
    }

    /// Takes `count` digits off `split.value`, lowest first, into the list.
    fn take_digits(
        &self,
        context: ReadContext<'a>,
        element: NodeId,
        chunk: Chunk,
        split: SplitLocals<'a>,
        count: ExprId,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let leaf = &emitter.layout.leaves(element)[0];
        let shape = emitter.layout.node(element).shape;
        let base = ast.number(chunk.base as f64);
        let digit = ast.sub(ast.name(split.value), ast.mul(ast.name(split.rest), base));
        let value = self.shape_value(shape, &[self.leaf_value(context, leaf, digit)], &[], &[], None);
        let target =
            ast.index(ast.name(split.list), ast.add(ast.name(split.items_before), ast.name(split.digit_position)));
        let max_dividend = if chunk.bits < 32 { (1u64 << chunk.bits) - 1 } else { u64::from(u32::MAX) };
        let next_rest = match magic_div(chunk.base, max_dividend) {
            Some((1, shift)) => ast.invoke(RSHIFT, [ast.name(split.value), ast.number(shift)]),
            Some((magic, shift)) => {
                ast.invoke(RSHIFT, [ast.mul(ast.name(split.value), ast.number(magic as f64)), ast.number(shift)])
            }
            None => ast.floor_div(ast.name(split.value), base),
        };
        let mut out = vec![Stmt::For {
            variable: split.digit_position,
            from: ast.number(1),
            to: count,
            body: vec![
                local(split.rest, next_rest),
                assign(target, value),
                assign(ast.name(split.value), ast.name(split.rest)),
            ],
        }];
        if self.checks_values() {
            // Digits left over mean the chunk was not made by a writer.
            out.push(when(ast.ne(ast.name(split.value), ast.number(0)), vec![self.refuse()]));
        }
        out
    }

    /// Reads the chunk of the `left` items after the whole chunks, if any are left.
    fn read_partial_chunk(
        &self,
        context: ReadContext<'a>,
        element: NodeId,
        chunk: Chunk,
        split: SplitLocals<'a>,
        left: ExprId,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let table = ast.name(chunk_table(ast, chunk));
        let (remaining, width) = (emitter.temp('N'), emitter.temp('H'));
        let partial_mask = ast.sub(ast.invoke(LSHIFT, [ast.number(1), ast.name(width)]), ast.number(1));
        let mut last = vec![
            local_number(width, ast.index(table, ast.add(ast.name(remaining), ast.number(1)))),
            local_number(split.value, ast.invoke(BAND, [self.window(), partial_mask])),
            increase(self.cursor(), ast.name(width)),
        ];
        last.extend(self.take_digits(context, element, chunk, split, ast.name(remaining)));
        vec![local(remaining, left), when(ast.gt(ast.name(remaining), ast.number(0)), last)]
    }

    /// Reads `total` items into the local `list`, a chunk at a time, then the partial chunk.
    pub(super) fn read_chunked(
        &self,
        context: ReadContext<'a>,
        element: NodeId,
        chunk: Chunk,
        count: Count,
        total: ExprId,
        list: Name<'a>,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let table = ast.name(chunk_table(ast, chunk));
        let chunks = if fills_chunks(count, chunk) { Some(emitter.temp('K')) } else { None };
        let whole = chunks.map(|chunks| ast.name(chunks));
        let needed = match whole {
            Some(whole) => chunk_bits(ast, chunk, total, whole),
            None => ast.index(table, ast.add(total, ast.number(1))),
        };
        let width = emitter.temp('H');
        let split = SplitLocals {
            list,
            items_before: emitter.temp('I'),
            digit_position: emitter.temp('J'),
            value: emitter.temp('R'),
            rest: emitter.temp('Q'),
        };
        let mut out = Vec::new();
        if let Some(chunks) = chunks {
            out.push(local_number(chunks, ast.floor_div(total, ast.number(chunk.size))));
        }
        out.extend([
            local_number(width, needed),
            when(ast.gt(ast.name(width), self.bits_left()), vec![self.refuse()]),
            local(list, ast.cast(ast.invoke(TABLE_CREATE, [total]), "any")),
            local(split.items_before, ast.number(0)),
        ]);
        let left = match whole {
            Some(whole) => {
                let mut each = vec![
                    local_number(split.value, ast.invoke(BAND, [self.window(), ast.hex(mask(chunk.bits))])),
                    increase(self.cursor(), ast.number(chunk.bits)),
                ];
                each.extend(self.take_digits(context, element, chunk, split, ast.number(chunk.size)));
                each.push(increase(ast.name(split.items_before), ast.number(chunk.size)));
                out.push(Stmt::For { variable: emitter.temp('C'), from: ast.number(1), to: whole, body: each });
                left_over(ast, chunk, total, whole)
            }
            None => total,
        };
        out.extend(self.read_partial_chunk(context, element, chunk, split, left));
        out
    }
}
