//! The head: every leaf of a node at a fixed bit position, written and read as 32-bit words.
//!
//! The cursor is rarely on a byte, so a writer multiplies each word by `2 ^ (cursor % 8)`
//! (`P`) and splits what overflows into the next word with `CARRY`; the bits already below
//! the cursor in its byte are kept. A reader loads the words and shifts them back down.

use std::ops::Range;

use super::read::{ReadContext, Reader, Start};
use super::values::Stores;
use super::whole::Direct;
use super::write::{Context, WriteLocals, Writer};
use super::{BITS_PAST_CURSOR, CARRY};
use crate::layout::{Leaf, NodeId, mask};
use crate::luau::builtins::{
    BAND, BOR, BTEST, EXTRACT, FLOOR, LSHIFT, READU8, READU32, RSHIFT, WRITEU8, WRITEU16, WRITEU32,
};
use crate::luau::{Ast, Block, ExprId, Name, Stmt, assign, increase, local};

/// How many scaled words a writer keeps at once; their names are reused in turn.
const SCALED: u32 = 3;

/// `Byte + offset`: a byte of the head, counted from the first.
pub(super) fn at_byte<'a>(ast: &Ast<'a>, offset: u32) -> ExprId {
    if offset == 0 { ast.fixed("Byte") } else { ast.add(ast.fixed("Byte"), ast.number(offset)) }
}

/// Whether a head's first word is still to be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FirstWord {
    Load,
    /// The caller read it as `A0`, with `Byte` and `Shift`, as the frame loop does to find
    /// the event id.
    Loaded,
}

impl<'a> Writer<'_, '_, 'a> {
    /// Stores a node's leaves and writes its head. `id` is an event id written in the first
    /// word; `before` runs after the leaves are stored and before the words are written.
    pub(super) fn head(
        &self,
        node: NodeId,
        locals: &WriteLocals<'a>,
        context: Context,
        id: Option<u32>,
        before: Option<Stmt<'a>>,
    ) -> Block<'a> {
        let ast = self.emitter.ast;
        let bits = self.emitter.layout.node(node).bits;
        let pieces = self.pieces(node);
        if pieces.words.len() == 1 {
            let mut out = self.store_leaves(node, locals, context, Stores::ALL);
            out.extend(before);
            if bits > 0 {
                let words = self.emitter.layout.node(node).words();
                out.push(Stmt::Do(self.write_words(node, locals, context, id, 0..words)));
                out.push(increase(self.cursor(), ast.number(bits)));
            }
            return out;
        }
        let predeclared: Vec<(Name<'a>, std::borrow::Cow<'a, str>)> = (0..pieces.predeclared.len())
            .filter(|slot| pieces.predeclared[*slot])
            .map(|slot| (locals.leaves[slot], "number".into()))
            .collect();
        let mut out: Block<'a> = before.into_iter().collect();
        if !predeclared.is_empty() {
            out.push(Stmt::Declare(predeclared));
        }
        for (index, words) in pieces.words.into_iter().enumerate() {
            let include = |slot: usize| pieces.owner[slot] == index;
            let stores = Stores { include: &include, predeclared: &pieces.predeclared, raw: false };
            let mut body = self.store_leaves(node, locals, context, stores);
            body.extend(self.write_words(node, locals, context, id, words));
            out.push(Stmt::Do(body));
        }
        out.push(increase(self.cursor(), ast.number(bits)));
        out
    }

    /// The value of each head word: its leaves shifted to their positions and summed.
    pub(super) fn word_values(&self, node: NodeId, locals: &WriteLocals<'a>, id: Option<u32>) -> Vec<ExprId> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let mut parts: Vec<Vec<ExprId>> = vec![Vec::new(); emitter.layout.node(node).words() as usize];
        if let Some(id) = id {
            parts[0].push(ast.number(id));
        }
        for (slot, leaf) in emitter.layout.leaves(node).iter().enumerate() {
            if !leaf.is_placed() {
                continue;
            }
            let at = (leaf.position / 32) as usize;
            let offset = leaf.position % 32;
            let value = ast.name(locals.leaves[slot]);
            // A flag's value is already its bit.
            if leaf.is_flag() || offset == 0 && leaf.bits <= 32 {
                parts[at].push(value);
            } else if offset + leaf.bits <= 32 {
                parts[at].push(ast.mul(value, ast.number((1u64 << offset) as f64)));
            } else {
                parts[at].push(ast.invoke(LSHIFT, [value, ast.number(offset)]));
            }
            if !leaf.is_flag() && offset + leaf.bits > 32 {
                parts[at + 1].push(ast.invoke(RSHIFT, [ast.name(locals.leaves[slot]), ast.number(32 - offset)]));
            }
        }
        parts.into_iter().map(|terms| ast.sum(terms)).collect()
    }

    /// Writes head words `words` at the cursor.
    fn write_words(
        &self,
        node: NodeId,
        locals: &WriteLocals<'a>,
        context: Context,
        id: Option<u32>,
        words: Range<u32>,
    ) -> Block<'a> {
        let values = self.word_values(node, locals, id);
        if context.aligned {
            return self.write_aligned_words(node, &values, words);
        }
        self.write_scaled_words(node, &values, words)
    }

    /// Writes each word straight to its bytes, as the cursor is on a byte.
    fn write_aligned_words(&self, node: NodeId, values: &[ExprId], words: Range<u32>) -> Block<'a> {
        let ast = self.emitter.ast;
        let bits = self.emitter.layout.node(node).bits;
        let mut body: Block<'a> = vec![local(Name::Fixed("Byte"), ast.floor_div(self.cursor(), ast.number(8)))];
        for at in words {
            let write = match bits - at * 32 {
                8 => WRITEU8,
                16 => WRITEU16,
                _ => WRITEU32,
            };
            body.push(Stmt::Call(ast.invoke(write, [self.stream(), at_byte(ast, at * 4), values[at as usize]])));
        }
        body
    }

    /// Writes each word scaled by `P` plus what overflowed from the word below. Going from
    /// the top down, at most three scaled words are live at once.
    fn write_scaled_words(&self, node: NodeId, values: &[ExprId], words: Range<u32>) -> Block<'a> {
        let ast = self.emitter.ast;
        let bits = self.emitter.layout.node(node).bits;
        let count = self.emitter.layout.node(node).words();
        let scaled = |at: u32| Name::Temp('M', at % SCALED);
        let carry = |at: u32| ast.invoke(FLOOR, [ast.mul(ast.name(scaled(at)), ast.number(CARRY))]);
        let shift = ast.invoke(BAND, [self.cursor(), ast.number(7)]);
        let mut body: Block<'a> = vec![
            local(Name::Fixed("P"), ast.invoke(LSHIFT, [ast.number(1), shift])),
            local(Name::Fixed("Byte"), ast.floor_div(self.cursor(), ast.number(8))),
        ];
        let mut declared = [false; SCALED as usize];
        let mut scale = |at: u32| {
            let first = !declared[(at % SCALED) as usize];
            declared[(at % SCALED) as usize] = true;
            let value = ast.mul(values[at as usize], ast.fixed("P"));
            if first { local(scaled(at), value) } else { assign(ast.name(scaled(at)), value) }
        };
        let (start, end) = (words.start, words.end);
        let top = end - 1;
        body.push(scale(top));
        if top > start {
            body.push(scale(top - 1));
        }
        // The top word's overflow goes in the byte above it, unless the next piece writes it.
        if end < count || bits + 7 > count * 32 {
            body.push(Stmt::Call(ast.invoke(WRITEU8, [self.stream(), at_byte(ast, end * 4), carry(top)])));
        }
        for at in (start + 1..end).rev() {
            if at < top {
                body.push(scale(at - 1));
            }
            let value = ast.add(ast.name(scaled(at)), carry(at - 1));
            body.push(Stmt::Call(ast.invoke(WRITEU32, [self.stream(), at_byte(ast, at * 4), value])));
        }
        let below = ast.invoke(
            BAND,
            [ast.invoke(READU8, [self.stream(), at_byte(ast, start * 4)]), ast.sub(ast.fixed("P"), ast.number(1))],
        );
        let first = ast.add(ast.name(scaled(start)), below);
        body.push(Stmt::Call(ast.invoke(WRITEU32, [self.stream(), at_byte(ast, start * 4), first])));
        body
    }

    /// Writes an aligned event's id at `Start`, before the padding up to its head.
    pub(super) fn aligned_id(&self, code: u32) -> Stmt<'a> {
        let ast = self.emitter.ast;
        let start = ast.fixed("Start");
        let scale = ast.invoke(LSHIFT, [ast.number(1), ast.invoke(BAND, [start, ast.number(7)])]);
        let byte = ast.floor_div(start, ast.number(8));
        let below = ast.invoke(BAND, [ast.invoke(READU8, [self.stream(), byte]), ast.sub(scale, ast.number(1))]);
        let value = ast.add(ast.mul(ast.number(code), scale), below);
        Stmt::Call(ast.invoke(WRITEU32, [self.stream(), byte, value]))
    }
}

impl<'a> Reader<'_, '_, 'a> {
    /// How a leaf is read with one buffer call, inside a padded list.
    pub(super) fn direct(&self, context: ReadContext<'a>, leaf: &Leaf) -> Option<Direct> {
        if !context.start.is_aligned() {
            return None;
        }
        Direct::of(leaf)
    }

    /// Loads the head words of a whole node.
    pub(super) fn load_head(&self, context: ReadContext<'a>, node: NodeId, first: FirstWord) -> Block<'a> {
        self.load_words(context, node, first, 0..self.emitter.layout.node(node).words())
    }

    /// Loads head words `words` as locals `W0`, `W1`, ..., each shifted down to start at
    /// the cursor's bit.
    pub(super) fn load_words(
        &self,
        context: ReadContext<'a>,
        node: NodeId,
        first: FirstWord,
        words: Range<u32>,
    ) -> Block<'a> {
        let in_piece = |needed: Vec<bool>| -> Vec<bool> {
            needed.into_iter().enumerate().map(|(at, needed)| needed && words.contains(&(at as u32))).collect()
        };
        let used = in_piece(self.used_words(context, node));
        if context.start.is_aligned() {
            return self.load_aligned_words(context, node, &words, &used);
        }
        if !used.iter().any(|&is_used| is_used) {
            return Vec::new();
        }
        let high = in_piece(self.high_parts(context, node));
        let mut out = self.read_raw_words(node, first, &words, &used, &high);
        out.extend(self.join_words(node, &used, &high));
        out
    }

    /// Reads the raw words `A<n>` the piece's words are shifted out of: the words it uses,
    /// and the word above each that has a high part.
    fn read_raw_words(
        &self,
        node: NodeId,
        first: FirstWord,
        words: &Range<u32>,
        used: &[bool],
        high: &[bool],
    ) -> Block<'a> {
        let ast = self.emitter.ast;
        let count = self.emitter.layout.node(node).words();
        let start = words.start;
        let mut out = Vec::new();
        match first {
            FirstWord::Load => {
                out.push(local(Name::Fixed("Byte"), self.cursor_byte()));
                out.push(local(Name::Fixed("Shift"), ast.invoke(BAND, [self.cursor(), ast.number(7)])));
                out.push(local(Name::Temp('A', start), ast.invoke(READU32, [self.source(), at_byte(ast, start * 4)])));
            }
            FirstWord::Loaded => {}
        }
        if high.iter().any(|&needed| needed) {
            out.push(local(Name::Fixed("Back"), ast.sub(ast.number(31), ast.fixed("Shift"))));
        }
        for at in start + 1..=words.end.min(count) {
            if high[at as usize - 1] || (at < count && used[at as usize]) {
                // Past the last word only its top byte is needed, and the frame may end there.
                let read = if at == count { READU8 } else { READU32 };
                let offset = ast.add(ast.fixed("Byte"), ast.number(at * 4));
                out.push(local(Name::Temp('A', at), ast.invoke(read, [self.source(), offset])));
            }
        }
        out
    }

    /// Shifts each used word `W<n>` out of its raw word and, if it has a high part, the raw
    /// word above.
    fn join_words(&self, node: NodeId, used: &[bool], high: &[bool]) -> Block<'a> {
        let ast = self.emitter.ast;
        let raw = |at: u32| ast.name(Name::Temp('A', at));
        let mut out = Vec::new();
        for at in (0..self.emitter.layout.node(node).words()).filter(|at| used[*at as usize]) {
            let low = ast.invoke(RSHIFT, [raw(at), ast.fixed("Shift")]);
            let value = if high[at as usize] {
                // `<< Back << 1` is `<< (32 - Shift)` without the shift of 32 that Luau's
                // lshift would turn into a shift of 0.
                let shifted = ast.invoke(LSHIFT, [raw(at + 1), ast.fixed("Back")]);
                ast.invoke(BOR, [low, ast.invoke(LSHIFT, [shifted, ast.number(1)])])
            } else {
                low
            };
            out.push(local(Name::Temp('W', at), value));
        }
        out
    }

    /// In a padded list the head starts on a byte, so its words are loaded as they are.
    fn load_aligned_words(
        &self,
        context: ReadContext<'a>,
        node: NodeId,
        words: &Range<u32>,
        used: &[bool],
    ) -> Block<'a> {
        let ast = self.emitter.ast;
        let direct = self
            .emitter
            .layout
            .leaves(node)
            .iter()
            .any(|leaf| self.direct(context, leaf).is_some() && words.contains(&(leaf.position / 32)));
        if !direct && !used.iter().any(|&is_used| is_used) {
            return Vec::new();
        }
        let byte = match context.start {
            Start::ItemByte(byte) => byte,
            Start::Bit | Start::Byte => self.cursor_byte(),
        };
        let mut out = vec![local(Name::Fixed("Byte"), byte)];
        for (at, &is_used) in used.iter().enumerate() {
            if is_used {
                let offset = at_byte(ast, at as u32 * 4);
                out.push(local(Name::Temp('W', at as u32), ast.invoke(READU32, [self.source(), offset])));
            }
        }
        out
    }

    /// Which head words some leaf is extracted from. A leaf read directly needs none.
    fn used_words(&self, context: ReadContext<'a>, node: NodeId) -> Vec<bool> {
        let layout = self.emitter.layout;
        let mut used = vec![false; layout.node(node).words() as usize];
        for leaf in layout.leaves(node).iter().filter(|leaf| leaf.is_placed() && self.direct(context, leaf).is_none()) {
            let word = (leaf.position / 32) as usize;
            used[word] = true;
            if leaf.position % 32 + leaf.bits > 32 {
                used[word + 1] = true;
            }
        }
        used
    }

    /// Which head words need bits from the raw word above them: those with a leaf reaching
    /// past `BITS_PAST_CURSOR`, which the shift down may take from the raw word above.
    fn high_parts(&self, context: ReadContext<'a>, node: NodeId) -> Vec<bool> {
        let layout = self.emitter.layout;
        let mut high = vec![false; layout.node(node).words() as usize];
        if context.start.is_aligned() {
            return high;
        }
        for leaf in layout.leaves(node).iter().filter(|leaf| leaf.is_placed()) {
            let end = leaf.position + leaf.bits;
            for word in leaf.position / 32..end.div_ceil(32) {
                if end.min(32 * (word + 1)) - 32 * word > BITS_PAST_CURSOR {
                    high[word as usize] = true;
                }
            }
        }
        high
    }

    /// A placed leaf's stored number, from the loaded head words or straight from the buffer.
    pub(super) fn extract(&self, context: ReadContext<'a>, leaf: &Leaf) -> ExprId {
        let ast = self.emitter.ast;
        if let Some(direct) = self.direct(context, leaf) {
            return ast.invoke(direct.read(), [self.source(), at_byte(ast, leaf.position / 8)]);
        }
        let word = |at: u32| ast.name(Name::Temp('W', at));
        let at = leaf.position / 32;
        let offset = leaf.position % 32;
        if offset + leaf.bits > 32 {
            let low_bits = 32 - offset;
            let high = ast.invoke(BAND, [word(at + 1), ast.hex(mask(leaf.bits - low_bits))]);
            let low = ast.invoke(RSHIFT, [word(at), ast.number(offset)]);
            return ast.invoke(BOR, [low, ast.invoke(LSHIFT, [high, ast.number(low_bits)])]);
        }
        if offset == 0 && leaf.bits == 32 {
            word(at)
        } else if offset == 0 {
            ast.invoke(BAND, [word(at), ast.hex(mask(leaf.bits))])
        } else if offset + leaf.bits == 32 {
            ast.invoke(RSHIFT, [word(at), ast.number(offset)])
        } else {
            ast.invoke(EXTRACT, [word(at), ast.number(offset), ast.number(leaf.bits)])
        }
    }

    pub(super) fn flag_value(&self, leaf: &Leaf) -> ExprId {
        let ast = self.emitter.ast;
        let word = ast.name(Name::Temp('W', leaf.position / 32));
        ast.invoke(BTEST, [word, ast.hex(1 << (leaf.position % 32))])
    }
}
