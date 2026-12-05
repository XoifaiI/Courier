//! The head: every leaf of a node at a fixed bit position, written and read as 32-bit words.
//!
//! The cursor is rarely on a byte, so a writer multiplies each word by `2 ^ (cursor % 8)`
//! (`P`) and splits what overflows into the next word with `CARRY`; the bits already below
//! the cursor in its byte are kept. A reader loads the words and shifts them back down. A leaf
//! that lies across two words, up to 24 bits into the first, is read from the two raw words with
//! one shift of `Shift` and its offset together (`O<offset>`) rather than from the two words
//! shifted down.
//!
//! Measured: for a head of a few flags then six floats, this took 18 fewer bit32 calls and 7
//! fewer live words.

use std::ops::Range;

use super::read::{ReadContext, Reader, Start};
use super::values::Stores;
use super::whole::{Direct, DirectLeaf};
use super::write::{Context, WriteLocals, Writer};
use super::{BITS_PAST_CURSOR, CARRY};
use crate::codegen::emitter::WordLocal;
use crate::layout::{Leaf, NodeId, WORD_BITS, mask};
use crate::luau::builtins::{
    BAND, BOR, BTEST, EXTRACT, FLOOR, LSHIFT, READU8, READU32, RSHIFT, WRITEU8, WRITEU16, WRITEU32,
};
use crate::luau::{Ast, Block, Declaration, ExprId, Name, Stmt, assign, local};

/// How many scaled words a writer keeps at once; their names are reused in turn.
const SCALED: u32 = 2;

/// `byte + offset`, a place in the buffer counted from the byte held in the local `byte`.
pub(super) fn byte_plus<'a>(ast: &Ast<'a>, byte: Name<'a>, offset: u32) -> ExprId {
    ast.plus(ast.name(byte), f64::from(offset))
}

/// `Byte + offset`: a byte of the head, counted from the first.
pub(super) fn at_byte<'a>(ast: &Ast<'a>, offset: u32) -> ExprId {
    byte_plus(ast, Name::Fixed("Byte"), offset)
}

/// The parameter an event's reader is handed its head's first word in, shifted down, by the
/// frame loop that read it to find the event id (`Reader::takes_first_word`).
pub(super) const GIVEN_FIRST_WORD: &str = "Head";

/// Whether a head's first word is still to be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FirstWord {
    Load,
    /// The caller read it as `A0`, with `Byte` and `Shift`, and shifted it down as `W0`, as
    /// the frame loop does to find the event id.
    Loaded,
}

impl<'a> Writer<'_, '_, 'a> {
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
            let at = leaf.word() as usize;
            let offset = leaf.offset_in_word();
            let value = ast.name(locals.leaves[slot]);
            // A flag's value is already its bit.
            if leaf.is_flag() || offset == 0 && leaf.bits() <= WORD_BITS {
                parts[at].push(value);
            } else if offset + leaf.bits() <= WORD_BITS {
                parts[at].push(ast.mul(value, ast.number((1u64 << offset) as f64)));
            } else {
                parts[at].push(ast.invoke(LSHIFT, [value, ast.number(offset)]));
            }
            if !leaf.is_flag() && offset + leaf.bits() > WORD_BITS {
                parts[at + 1].push(ast.invoke(RSHIFT, [ast.name(locals.leaves[slot]), ast.number(WORD_BITS - offset)]));
            }
        }
        parts.into_iter().map(|terms| ast.sum(terms)).collect()
    }

    /// Writes each word straight to its bytes, as the cursor is on a byte.
    fn write_aligned_words(&self, node: NodeId, values: &[ExprId], words: Range<u32>) -> Block<'a> {
        let ast = self.emitter.ast;
        let bits = self.emitter.layout.node(node).bits;
        let mut body: Block<'a> = vec![local(Name::Fixed("Byte"), ast.floor_div(self.cursor(), ast.number(8)))];
        for at in words {
            let write = match bits - at * WORD_BITS {
                8 => WRITEU8,
                16 => WRITEU16,
                _ => WRITEU32,
            };
            body.push(ast.run(ast.invoke(write, [self.stream(), at_byte(ast, at * 4), values[at as usize]])));
        }
        body
    }

    /// Writes each word scaled by `P` plus what overflowed from the word below. Going from
    /// the bottom up, only a word and the one below it are scaled at once.
    ///
    /// Measured: going from the top down took three scaled words at once, and KitchenSink's
    /// native code was 0.4% larger, Wide's 1.1% with 3 more spills.
    fn write_scaled_words(&self, node: NodeId, values: &[ExprId], words: Range<u32>) -> Block<'a> {
        let ast = self.emitter.ast;
        let bits = self.emitter.layout.node(node).bits;
        let count = self.emitter.layout.node(node).words();
        let scaled = |at: u32| WordLocal::Scaled.name(at % SCALED);
        let carry = |at: u32| ast.invoke(FLOOR, [ast.mul(ast.name(scaled(at)), ast.number(CARRY))]);
        let shift = ast.invoke(BAND, [self.cursor(), ast.number(7)]);
        let mut body: Block<'a> = vec![
            local(Name::Fixed("P"), ast.invoke(LSHIFT, [ast.number(1), shift])),
            // `// 8` rather than `bit32.rshift`. Measured: writers that shifted had more bytecode
            // and spills, and Bench's events wrote 1 to 2% slower.
            local(Name::Fixed("Byte"), ast.floor_div(self.cursor(), ast.number(8))),
        ];
        let (start, end) = (words.start, words.end);
        for at in words {
            let value = ast.mul(values[at as usize], ast.fixed("P"));
            body.push(if at < start + SCALED { local(scaled(at), value) } else { assign(ast.name(scaled(at)), value) });
            let below = if at == start {
                ast.invoke(
                    BAND,
                    [ast.invoke(READU8, [self.stream(), at_byte(ast, at * 4)]), ast.sub(ast.fixed("P"), ast.number(1))],
                )
            } else {
                carry(at - 1)
            };
            let word = ast.add(ast.name(scaled(at)), below);
            body.push(ast.run(ast.invoke(WRITEU32, [self.stream(), at_byte(ast, at * 4), word])));
        }
        // The top word's overflow goes in the byte above it, unless the next segment writes it.
        if end < count || bits + 7 > count * WORD_BITS {
            body.push(ast.run(ast.invoke(WRITEU8, [self.stream(), at_byte(ast, end * 4), carry(end - 1)])));
        }
        body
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

    /// Stores a node's leaves and writes its head, leaving the cursor where the head starts
    /// for `tails` to move. `id` is an event id written in the first word.
    pub(super) fn head(&self, node: NodeId, locals: &WriteLocals<'a>, context: Context, id: Option<u32>) -> Block<'a> {
        let bits = self.emitter.layout.node(node).bits;
        let segments = self.segments(node);
        if segments.words.len() == 1 {
            let mut out = self.store_leaves(node, locals, context, Stores::ALL);
            if bits > 0 {
                let words = self.emitter.layout.node(node).words();
                out.push(Stmt::Do(self.write_words(node, locals, context, id, 0..words)));
            }
            return out;
        }
        let predeclared: Vec<Declaration<'a>> = (0..segments.predeclared.len())
            .filter(|slot| segments.predeclared[*slot] && !locals.is_count(*slot))
            .map(|slot| Declaration::typed(locals.leaves[slot], "number"))
            .collect();
        let mut out = Vec::new();
        if !predeclared.is_empty() {
            out.push(Stmt::Declare(predeclared));
        }
        for (index, words) in segments.words.into_iter().enumerate() {
            let include = |slot: usize| segments.owners[slot] == index;
            let stores = Stores { include: &include, predeclared: &segments.predeclared, raw: false };
            let mut body = self.store_leaves(node, locals, context, stores);
            body.extend(self.write_words(node, locals, context, id, words));
            out.push(Stmt::Do(body));
        }
        out
    }
}

impl<'a> Reader<'_, '_, 'a> {
    /// How a leaf is read directly, inside a padded list.
    pub(super) fn direct_leaf(&self, context: ReadContext<'a>, leaf: &Leaf) -> Option<DirectLeaf> {
        if !context.start.is_aligned() {
            return None;
        }
        DirectLeaf::of(leaf)
    }

    /// The buffer call that reads a leaf, inside a padded list.
    pub(super) fn direct(&self, context: ReadContext<'a>, leaf: &Leaf) -> Option<Direct> {
        self.direct_leaf(context, leaf)?.call()
    }

    /// Whether `leaf` is read from the two raw words it lies across rather than from two
    /// shifted words: `Shift` plus its offset is then under 32, so one shift takes it down.
    fn reads_raw_pair(&self, context: ReadContext<'a>, leaf: &Leaf) -> bool {
        let offset = leaf.offset_in_word();
        !context.start.is_aligned() && offset + leaf.bits() > WORD_BITS && offset + 7 < WORD_BITS
    }

    /// The leaves of `node` read from raw pairs that lie wholly in `words`.
    fn raw_pairs(&self, context: ReadContext<'a>, node: NodeId, words: &Range<u32>) -> Vec<Leaf> {
        let leaves = self.emitter.layout.leaves(node).iter().copied();
        let in_words = |leaf: &Leaf| words.contains(&leaf.word()) && words.contains(&(leaf.word() + 1));
        leaves.filter(|leaf| leaf.is_placed() && self.reads_raw_pair(context, leaf)).filter(in_words).collect()
    }

    /// Which head words some leaf is extracted from. A leaf read directly or from a raw pair
    /// needs none.
    fn used_words(&self, context: ReadContext<'a>, node: NodeId) -> Vec<bool> {
        let layout = self.emitter.layout;
        let mut used = vec![false; layout.node(node).words() as usize];
        let shifted = |leaf: &&Leaf| {
            leaf.is_placed() && self.direct_leaf(context, leaf).is_none() && !self.reads_raw_pair(context, leaf)
        };
        for leaf in layout.leaves(node).iter().filter(shifted) {
            let word = leaf.word() as usize;
            used[word] = true;
            if leaf.offset_in_word() + leaf.bits() > WORD_BITS {
                used[word + 1] = true;
            }
        }
        used
    }

    /// Which head words need bits from the raw word above them. A word does when a leaf takes
    /// more than `BITS_PAST_CURSOR` bits of it, which shifting the word down leaves short.
    fn high_parts(&self, context: ReadContext<'a>, node: NodeId) -> Vec<bool> {
        let layout = self.emitter.layout;
        let mut high = vec![false; layout.node(node).words() as usize];
        if context.start.is_aligned() {
            return high;
        }
        for leaf in layout.leaves(node).iter().filter(|leaf| leaf.is_placed() && !self.reads_raw_pair(context, leaf)) {
            let end = leaf.position() + leaf.bits();
            for word in leaf.word()..end.div_ceil(WORD_BITS) {
                if end.min(WORD_BITS * (word + 1)) - WORD_BITS * word > BITS_PAST_CURSOR {
                    high[word as usize] = true;
                }
            }
        }
        high
    }

    /// Reads the raw words `A<n>` the segment's words are shifted out of: the words it uses,
    /// the word above each that has a high part, and the `raw` words leaves are read from.
    fn read_raw_words(
        &self,
        node: NodeId,
        first: FirstWord,
        words: &Range<u32>,
        used: &[bool],
        high: &[bool],
        raw: &[bool],
    ) -> Block<'a> {
        let ast = self.emitter.ast;
        let count = self.emitter.layout.node(node).words();
        let start = words.start;
        let mut out = Vec::new();
        match first {
            FirstWord::Load => {
                out.push(local(Name::Fixed("Byte"), self.cursor_byte()));
                out.push(local(Name::Fixed("Shift"), ast.invoke(BAND, [self.cursor(), ast.number(7)])));
                out.push(local(
                    WordLocal::Raw.name(start),
                    ast.invoke(READU32, [self.source(), at_byte(ast, start * 4)]),
                ));
            }
            FirstWord::Loaded => {}
        }
        if high.iter().any(|&needed| needed) {
            out.push(local(Name::Fixed("Back"), ast.sub(ast.number(31), ast.fixed("Shift"))));
        }
        for at in start + 1..=words.end.min(count) {
            if high[at as usize - 1] || (at < count && (used[at as usize] || raw[at as usize])) {
                // Past the last word only its top byte is needed, and the frame may end there.
                let read = if at == count { READU8 } else { READU32 };
                let offset = ast.add(ast.fixed("Byte"), ast.number(at * 4));
                out.push(local(WordLocal::Raw.name(at), ast.invoke(read, [self.source(), offset])));
            }
        }
        out
    }

    /// Shifts each used word `W<n>` out of its raw word and, if it has a high part, the raw
    /// word above.
    fn join_words(&self, node: NodeId, first: FirstWord, used: &[bool], high: &[bool]) -> Block<'a> {
        let ast = self.emitter.ast;
        let raw = |at: u32| ast.name(WordLocal::Raw.name(at));
        let mut out = Vec::new();
        for at in (0..self.emitter.layout.node(node).words()).filter(|at| used[*at as usize]) {
            // A loaded first word is `A0 >> Shift` already, and gains its high part in place.
            let loaded = at == 0 && first == FirstWord::Loaded;
            let low = if loaded {
                ast.name(WordLocal::Shifted.name(0))
            } else {
                ast.invoke(RSHIFT, [raw(at), ast.fixed("Shift")])
            };
            let value = if high[at as usize] {
                // `<< Back << 1` is `<< (32 - Shift)` without the shift of 32 that Luau's
                // lshift would turn into a shift of 0.
                let shifted = ast.invoke(LSHIFT, [raw(at + 1), ast.fixed("Back")]);
                ast.invoke(BOR, [low, ast.invoke(LSHIFT, [shifted, ast.number(1)])])
            } else {
                low
            };
            out.push(if loaded {
                assign(ast.name(WordLocal::Shifted.name(0)), value)
            } else {
                local(WordLocal::Shifted.name(at), value)
            });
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
            .any(|leaf| self.direct_leaf(context, leaf).is_some() && words.contains(&leaf.word()));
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
                out.push(local(WordLocal::Shifted.name(at as u32), ast.invoke(READU32, [self.source(), offset])));
            }
        }
        out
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
        let in_segment = |needed: Vec<bool>| -> Vec<bool> {
            needed.into_iter().enumerate().map(|(at, needed)| needed && words.contains(&(at as u32))).collect()
        };
        let used = in_segment(self.used_words(context, node));
        if first == FirstWord::Load && self.given_first_word.get() == Some(node) {
            // The first word arrives as a parameter, which the head words of lists read inside
            // this block would shadow. Copying it into a local of the block costs one move.
            let ast = self.emitter.ast;
            return if used[0] {
                vec![local(WordLocal::Shifted.name(0), ast.fixed(GIVEN_FIRST_WORD))]
            } else {
                Vec::new()
            };
        }
        if context.start.is_aligned() {
            return self.load_aligned_words(context, node, &words, &used);
        }
        let pairs = self.raw_pairs(context, node, &words);
        let mut raw = vec![false; used.len()];
        for leaf in &pairs {
            raw[leaf.word() as usize] = true;
            raw[(leaf.word() + 1) as usize] = true;
        }
        if !used.iter().chain(&raw).any(|&is_used| is_used) {
            return Vec::new();
        }
        let high = in_segment(self.high_parts(context, node));
        let mut out = self.read_raw_words(node, first, &words, &used, &high, &raw);
        // A loaded first word with no high part is already shifted down, so it is not joined.
        let mut joined = used.clone();
        if first == FirstWord::Loaded && !high[0] {
            joined[0] = false;
        }
        out.extend(self.join_words(node, first, &joined, &high));
        let mut offsets: Vec<u32> = pairs.iter().map(|leaf| leaf.offset_in_word()).collect();
        offsets.sort_unstable();
        offsets.dedup();
        let ast = self.emitter.ast;
        for offset in offsets {
            out.push(local(WordLocal::OffsetShift.name(offset), ast.add(ast.fixed("Shift"), ast.number(offset))));
        }
        out
    }

    /// Loads the head words of a whole node.
    pub(super) fn load_head(&self, context: ReadContext<'a>, node: NodeId, first: FirstWord) -> Block<'a> {
        self.load_words(context, node, first, 0..self.emitter.layout.node(node).words())
    }

    /// A placed leaf's stored number, from the loaded head words or straight from the buffer.
    pub(super) fn extract(&self, context: ReadContext<'a>, leaf: &Leaf) -> ExprId {
        let ast = self.emitter.ast;
        if let Some(direct) = self.direct(context, leaf) {
            return ast.invoke(direct.read(), [self.source(), at_byte(ast, leaf.position() / 8)]);
        }
        let word = |at: u32| ast.name(WordLocal::Shifted.name(at));
        let at = leaf.word();
        let offset = leaf.offset_in_word();
        if self.reads_raw_pair(context, leaf) {
            let shift = ast.name(WordLocal::OffsetShift.name(offset));
            let low = ast.invoke(RSHIFT, [ast.name(WordLocal::Raw.name(at)), shift]);
            let high =
                ast.invoke(LSHIFT, [ast.name(WordLocal::Raw.name(at + 1)), ast.sub(ast.number(WORD_BITS), shift)]);
            let joined = ast.invoke(BOR, [low, high]);
            return if leaf.bits() == WORD_BITS {
                joined
            } else {
                ast.invoke(BAND, [joined, ast.hex(mask(leaf.bits()))])
            };
        }
        if offset + leaf.bits() > WORD_BITS {
            let low_bits = WORD_BITS - offset;
            let high = ast.invoke(BAND, [word(at + 1), ast.hex(mask(leaf.bits() - low_bits))]);
            let low = ast.invoke(RSHIFT, [word(at), ast.number(offset)]);
            return ast.invoke(BOR, [low, ast.invoke(LSHIFT, [high, ast.number(low_bits)])]);
        }
        if offset == 0 && leaf.bits() == WORD_BITS {
            word(at)
        } else if offset == 0 {
            ast.invoke(BAND, [word(at), ast.hex(mask(leaf.bits()))])
        } else if offset + leaf.bits() == WORD_BITS {
            ast.invoke(RSHIFT, [word(at), ast.number(offset)])
        } else {
            ast.invoke(EXTRACT, [word(at), ast.number(offset), ast.number(leaf.bits())])
        }
    }

    /// Whether a flag's bit is set, in its loaded head word.
    pub(super) fn flag_value(&self, leaf: &Leaf) -> ExprId {
        let ast = self.emitter.ast;
        let word = ast.name(WordLocal::Shifted.name(leaf.word()));
        ast.invoke(BTEST, [word, ast.hex(1 << leaf.offset_in_word())])
    }
}
