//! A 32-bit word filled a few bits at a time and written out each time it is full, for lists
//! whose items are smaller than a word.

use super::CARRY;
use super::write::Writer;
use crate::luau::builtins::{BAND, FLOOR, LSHIFT, READU8, WRITEU32};
use crate::luau::{BinOp, Block, ExprId, Name, Stmt, assign, decrease, increase, local, scale, when};

/// The bits already written below the cursor in its byte `byte`: that byte kept below `scale`,
/// which is `2 ^ (cursor bits into its byte)`. A word written from the cursor's byte starts
/// with them, so it does not erase them.
pub(super) fn bits_below_cursor<'a>(writer: &Writer<'_, '_, 'a>, byte: Name<'a>, scale: ExprId) -> ExprId {
    let ast = writer.emitter.ast;
    let written = ast.invoke(READU8, [writer.stream(), ast.name(byte)]);
    ast.invoke(BAND, [written, ast.sub(scale, ast.number(1))])
}

/// A 32-bit word filled a few bits at a time, held in four Luau locals.
#[derive(Clone, Copy)]
pub(super) struct Accumulator<'a> {
    /// Where the word is written.
    byte: Name<'a>,
    /// How many bits of the word are filled.
    fill: Name<'a>,
    /// `2 ^ fill`: what the next value is multiplied by to sit above the filled bits.
    scale: Name<'a>,
    /// The bits gathered for the word, which is written when 32 are filled.
    word: Name<'a>,
}

impl<'a> Accumulator<'a> {
    pub(super) fn new(writer: &Writer<'_, '_, 'a>) -> Accumulator<'a> {
        let emitter = writer.emitter;
        Accumulator {
            byte: emitter.temp('B'),
            fill: emitter.temp('F'),
            scale: emitter.temp('G'),
            word: emitter.temp('Q'),
        }
    }

    /// Declares the locals at the cursor. The bits below the cursor in its byte are already
    /// written, so the word starts with them.
    pub(super) fn open(&self, writer: &Writer<'_, '_, 'a>) -> Block<'a> {
        let ast = writer.emitter.ast;
        let below = bits_below_cursor(writer, self.byte, ast.name(self.scale));
        vec![
            local(self.byte, ast.floor_div(writer.cursor(), ast.number(8))),
            local(self.fill, ast.invoke(BAND, [writer.cursor(), ast.number(7)])),
            local(self.scale, ast.invoke(LSHIFT, [ast.number(1), ast.name(self.fill)])),
            local(self.word, below),
        ]
    }

    /// Adds `value`, which is `bits` wide; `room` is `2 ^ bits`.
    pub(super) fn add(&self, writer: &Writer<'_, '_, 'a>, value: ExprId, room: ExprId, bits: ExprId) -> Block<'a> {
        let ast = writer.emitter.ast;
        let full = vec![
            ast.run(ast.invoke(WRITEU32, [writer.stream(), ast.name(self.byte), ast.name(self.word)])),
            increase(ast.name(self.byte), ast.number(4)),
            // What did not fit in the word just written starts the next one.
            assign(ast.name(self.word), ast.invoke(FLOOR, [ast.mul(ast.name(self.word), ast.number(CARRY))])),
            scale(ast.name(self.scale), ast.number(CARRY)),
            decrease(ast.name(self.fill), ast.number(32)),
        ];
        vec![
            increase(ast.name(self.word), ast.mul(value, ast.name(self.scale))),
            scale(ast.name(self.scale), room),
            increase(ast.name(self.fill), bits),
            when(ast.binary(BinOp::Le, ast.number(32), ast.name(self.fill)), full),
        ]
    }

    /// Writes the last word, partly filled. It may reach past the cursor; what follows
    /// overwrites that.
    pub(super) fn close(&self, writer: &Writer<'_, '_, 'a>) -> Stmt<'a> {
        let ast = writer.emitter.ast;
        ast.run(ast.invoke(WRITEU32, [writer.stream(), ast.name(self.byte), ast.name(self.word)]))
    }
}
