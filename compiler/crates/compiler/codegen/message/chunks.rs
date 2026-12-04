//! Chunked lists: a list of one small leaf, `size` items at a time summed as the digits of one
//! number in base `max + 1`. Ten values of 0..2 take 16 bits as a chunk, not 20 at 2 bits each.
//!
//! A last chunk of fewer items takes fewer bits; the `CHUNK_BITS_<base>` table holds how many
//! for each count.

use super::accumulator::Accumulator;
use super::arrays::Items;
use super::read::{ReadContext, Reader};
use super::values::Stores;
use super::write::{Context, WriteLocals, Writer, number};
use crate::codegen::emitter::Emitter;
use crate::layout::{Chunk, Count, NodeId, Tail, mask};
use crate::luau::builtins::{BAND, LSHIFT, READU8, READU32, RSHIFT, TABLE_CREATE, WRITEU32};
use crate::luau::{Ast, BinOp, Block, Entry, ExprId, Name, Stmt, TableStyle, assign, increase, local, when};

/// The name of the table of bits per count of a chunk with this base.
fn chunk_table<'a>(ast: &Ast<'a>, chunk: Chunk) -> Name<'a> {
    ast.symbol("chunk bits", format!("CHUNK_BITS_{}", chunk.base))
}

/// Whether a list with this count can hold a whole chunk. If not, its items are one partial
/// chunk.
fn fills_chunks(count: Count, chunk: Chunk) -> bool {
    count.max().is_none_or(|max| max >= chunk.size)
}

/// The locals a writer sums a chunk's digits in.
#[derive(Clone, Copy)]
struct SumLocals<'a> {
    /// The digits so far.
    sum: Name<'a>,
    /// The place value of the next digit.
    place: Name<'a>,
    /// How many digits the sum holds.
    filled: Name<'a>,
}

/// The locals a reader splits a chunk's digits with.
#[derive(Clone, Copy)]
struct SplitLocals<'a> {
    /// The list the digits are read into.
    list: Name<'a>,
    /// How many items the list holds before this chunk.
    filled: Name<'a>,
    /// The position in the chunk, from 1, of the digit being taken.
    digit_position: Name<'a>,
    /// The digits not yet taken.
    sum: Name<'a>,
    /// The sum without its lowest digit.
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
pub fn chunk_tables<'a>(emitter: &Emitter<'_, 'a>) -> Vec<Stmt<'a>> {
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
            Stmt::Local {
                name: chunk_table(ast, chunk),
                ty: Some("{ number }".into()),
                value: Some(ast.table(entries, TableStyle::OneLine)),
            }
        })
        .collect();
    if !out.is_empty() {
        out.push(Stmt::Blank);
    }
    out
}

impl<'a> Writer<'_, '_, 'a> {
    /// The loop body that adds an item to the chunk being summed and, when chunks are whole,
    /// writes the chunk once it is full.
    fn add_digit(
        &self,
        element: NodeId,
        chunk: Chunk,
        items: &Items<'a>,
        context: Context,
        sum: SumLocals<'a>,
        word: Option<Accumulator<'a>>,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let mut body = vec![items.fetch(self)];
        body.extend(emitter.scope(emitter.layout.node(element).base, || {
            let locals = WriteLocals::new(emitter, element);
            let mut out = self.early_values(element, &locals, context);
            out.extend(self.store_leaves(element, &locals, context, Stores::ALL));
            let digit = ast.name(locals.leaves[0]);
            out.push(increase(ast.name(sum.sum), ast.mul(digit, ast.name(sum.place))));
            out.push(Stmt::Compound(ast.name(sum.place), BinOp::Mul, ast.number(chunk.base as f64)));
            if let Some(word) = word {
                out.push(increase(ast.name(sum.filled), ast.number(1)));
                let room = ast.number((1u64 << chunk.bits) as f64);
                let mut full = word.add(self, ast.name(sum.sum), room, ast.number(chunk.bits));
                full.extend([
                    assign(ast.name(sum.sum), ast.number(0)),
                    assign(ast.name(sum.place), ast.number(1)),
                    assign(ast.name(sum.filled), ast.number(0)),
                ]);
                out.push(when(ast.eq(ast.name(sum.filled), ast.number(chunk.size)), full));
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
        sum: SumLocals<'a>,
        width: Name<'a>,
        body: Block<'a>,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let table = ast.name(chunk_table(ast, chunk));
        let byte = emitter.temp('B');
        let low = || ast.invoke(BAND, [self.cursor(), ast.number(7)]);
        let scale = || ast.invoke(LSHIFT, [ast.number(1), low()]);
        let written = ast.invoke(READU8, [self.stream(), ast.name(byte)]);
        let below = ast.invoke(BAND, [written, ast.sub(scale(), ast.number(1))]);
        let scaled = ast.mul(ast.name(sum.sum), scale());
        vec![
            number(width, ast.index(table, ast.add(items.total, ast.number(1)))),
            self.room(Some(ast.name(width))),
            Stmt::Do(vec![
                local(sum.sum, ast.number(0)),
                local(sum.place, ast.number(1)),
                Stmt::For { variable: items.position, from: ast.number(1), to: items.total, body },
                local(byte, ast.floor_div(self.cursor(), ast.number(8))),
                Stmt::Call(ast.invoke(WRITEU32, [self.stream(), ast.name(byte), ast.add(scaled, below)])),
            ]),
            increase(self.cursor(), ast.name(width)),
        ]
    }

    /// Writes whole chunks through the accumulator as they fill, then any partial chunk left.
    fn write_whole_chunks(
        &self,
        chunk: Chunk,
        items: &Items<'a>,
        sum: SumLocals<'a>,
        width: Name<'a>,
        word: Accumulator<'a>,
        body: Block<'a>,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let table = ast.name(chunk_table(ast, chunk));
        let partial_width = ast.index(table, ast.add(ast.name(sum.filled), ast.number(1)));
        let mut partial = vec![Stmt::Local { name: width, ty: Some("number".into()), value: Some(partial_width) }];
        let room = ast.invoke(LSHIFT, [ast.number(1), ast.name(width)]);
        partial.extend(word.add(self, ast.name(sum.sum), room, ast.name(width)));
        let (chunks, all) = (emitter.temp('K'), emitter.temp('W'));
        let mut block = word.open(self);
        block.extend([
            local(sum.sum, ast.number(0)),
            local(sum.place, ast.number(1)),
            local(sum.filled, ast.number(0)),
            Stmt::For { variable: items.position, from: ast.number(1), to: items.total, body },
            when(ast.gt(ast.name(sum.filled), ast.number(0)), partial),
            word.close(self),
        ]);
        vec![
            number(chunks, ast.floor_div(items.total, ast.number(chunk.size))),
            number(all, chunk_bits(ast, chunk, items.total, ast.name(chunks))),
            self.room(Some(ast.name(all))),
            Stmt::Do(block),
            increase(self.cursor(), ast.name(all)),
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
        let word = fills_chunks(count, chunk).then(|| Accumulator::new(self));
        let sum = SumLocals { sum: emitter.temp('R'), place: emitter.temp('L'), filled: emitter.temp('N') };
        let width = emitter.temp('W');
        let body = self.add_digit(element, chunk, items, context, sum, word);
        match word {
            None => self.write_partial_chunk(chunk, items, sum, width, body),
            Some(word) => self.write_whole_chunks(chunk, items, sum, width, word, body),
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

    /// Takes `count` digits off the sum, lowest first, into the list.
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
        let digit = ast.sub(ast.name(split.sum), ast.mul(ast.name(split.rest), base));
        let value = self.shape_value(shape, &[self.leaf_value(context, leaf, digit)], &[], &[], None);
        let target = ast.index(ast.name(split.list), ast.add(ast.name(split.filled), ast.name(split.digit_position)));
        let mut out = vec![Stmt::For {
            variable: split.digit_position,
            from: ast.number(1),
            to: count,
            body: vec![
                local(split.rest, ast.floor_div(ast.name(split.sum), ast.number(chunk.base as f64))),
                assign(target, value),
                assign(ast.name(split.sum), ast.name(split.rest)),
            ],
        }];
        if self.checks_values() {
            // A sum too large for its digits is not one a writer made.
            out.push(when(ast.ne(ast.name(split.sum), ast.number(0)), vec![self.refuse()]));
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
        let (rest, width) = (emitter.temp('N'), emitter.temp('W'));
        let partial_mask = ast.sub(ast.invoke(LSHIFT, [ast.number(1), ast.name(width)]), ast.number(1));
        let mut last = vec![
            Stmt::Local {
                name: width,
                ty: Some("number".into()),
                value: Some(ast.index(table, ast.add(ast.name(rest), ast.number(1)))),
            },
            Stmt::Local {
                name: split.sum,
                ty: Some("number".into()),
                value: Some(ast.invoke(BAND, [self.window(), partial_mask])),
            },
            increase(self.cursor(), ast.name(width)),
        ];
        last.extend(self.take_digits(context, element, chunk, split, ast.name(rest)));
        vec![local(rest, left), when(ast.gt(ast.name(rest), ast.number(0)), last)]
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
        let chunks = fills_chunks(count, chunk).then(|| emitter.temp('K'));
        let whole = chunks.map(|chunks| ast.name(chunks));
        let needed = match whole {
            Some(whole) => chunk_bits(ast, chunk, total, whole),
            None => ast.index(table, ast.add(total, ast.number(1))),
        };
        let width = emitter.temp('W');
        let split = SplitLocals {
            list,
            filled: emitter.temp('I'),
            digit_position: emitter.temp('J'),
            sum: emitter.temp('R'),
            rest: emitter.temp('Q'),
        };
        let mut out = Vec::new();
        if let Some(chunks) = chunks {
            out.push(number(chunks, ast.floor_div(total, ast.number(chunk.size))));
        }
        out.extend([
            number(width, needed),
            when(ast.gt(ast.name(width), self.room()), vec![self.refuse()]),
            local(list, ast.cast(ast.invoke(TABLE_CREATE, [total]), "any")),
            local(split.filled, ast.number(0)),
        ]);
        let left = match whole {
            Some(whole) => {
                let mut each = vec![
                    number(split.sum, ast.invoke(BAND, [self.window(), ast.hex(mask(chunk.bits))])),
                    increase(self.cursor(), ast.number(chunk.bits)),
                ];
                each.extend(self.take_digits(context, element, chunk, split, ast.number(chunk.size)));
                each.push(increase(ast.name(split.filled), ast.number(chunk.size)));
                out.push(Stmt::For { variable: emitter.temp('C'), from: ast.number(1), to: whole, body: each });
                left_over(ast, chunk, total, whole)
            }
            None => total,
        };
        out.extend(self.read_partial_chunk(context, element, chunk, split, left));
        out
    }
}
