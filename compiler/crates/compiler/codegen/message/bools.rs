//! Lists of bools, eight to a byte. The first bool is the lowest bit.

use super::HeadCheck;
use super::accumulator::Accumulator;
use super::read::{ReadContext, Reader, Start};
use super::write::{Writer, local_number};
use crate::codegen::pieces::Piece;
use crate::layout::{BOOLS_PER_BYTE, NodeId};
use crate::luau::builtins::{BAND, BTEST, READU8, READU32, RSHIFT, TABLE_CREATE, TABLE_MOVE, WRITEU8};
use crate::luau::{Block, ExprId, Name, Stmt, assign, increase, local, when, when_else};

impl<'a> Writer<'_, '_, 'a> {
    /// The byte of bools `8 * step - 7` to `8 * step`, in the local `byte_value`.
    fn bool_byte(&self, list: ExprId, step: Name<'a>, byte_value: Name<'a>) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let end = emitter.temp('E');
        let bools: Vec<Name<'a>> = (0..BOOLS_PER_BYTE).map(|_| emitter.temp('F')).collect();
        let mut out = vec![local(end, ast.mul(ast.name(step), ast.number(BOOLS_PER_BYTE)))];
        for (at, bool) in bools.iter().enumerate() {
            let back = f64::from(BOOLS_PER_BYTE - 1) - at as f64;
            let index = ast.minus(ast.name(end), back);
            out.push(local(*bool, ast.index(list, index)));
        }
        out.push(local_number(byte_value, ast.number(0)));
        for (at, bool) in bools.iter().enumerate() {
            out.push(when(ast.name(*bool), vec![increase(ast.name(byte_value), ast.hex(1 << at))]));
        }
        out
    }

    /// Bools at any bit: each byte's worth is added to a word.
    pub(super) fn write_bools(&self, list: ExprId, total: ExprId) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let word = Accumulator::new(self);
        let (step, byte_value, position) = (emitter.temp('P'), emitter.temp('V'), emitter.temp('I'));
        let mut eights = self.bool_byte(list, step, byte_value);
        let byte_room = ast.number((1u64 << BOOLS_PER_BYTE) as f64);
        eights.extend(word.add(self, ast.name(byte_value), byte_room, ast.number(BOOLS_PER_BYTE)));
        let bit = ast.if_else(ast.index(list, ast.name(position)), ast.number(1), ast.number(0));
        let single = word.add(self, bit, ast.number(2), ast.number(1));
        let whole_bytes = ast.floor_div(total, ast.number(BOOLS_PER_BYTE));
        let done = ast.mul(whole_bytes, ast.number(BOOLS_PER_BYTE));
        let mut block = word.open(self);
        block.extend([
            Stmt::For { variable: step, from: ast.number(1), to: whole_bytes, body: eights },
            Stmt::For { variable: position, from: ast.add(done, ast.number(1)), to: total, body: single },
            word.close(self),
        ]);
        vec![Stmt::Do(block), increase(self.cursor(), total)]
    }

    /// Bools in a padded list, which starts on a byte: eight bools become one
    /// byte, written with one buffer call.
    pub(super) fn write_bool_bytes(&self, list: ExprId, total: ExprId) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let (byte, step, byte_value) = (emitter.temp('B'), emitter.temp('P'), emitter.temp('V'));
        let (position, rest, bit) = (emitter.temp('I'), emitter.temp('Q'), emitter.temp('G'));
        let whole_bytes = ast.floor_div(total, ast.number(BOOLS_PER_BYTE));
        let done = ast.mul(whole_bytes, ast.number(BOOLS_PER_BYTE));
        let mut each = self.bool_byte(list, step, byte_value);
        let at = ast.add(ast.name(byte), ast.name(step));
        each.push(ast.run(ast.invoke(WRITEU8, [self.stream(), at, ast.name(byte_value)])));
        let single = vec![
            increase(ast.name(rest), ast.if_else(ast.index(list, ast.name(position)), ast.name(bit), ast.number(0))),
            // `bit` doubles: 1, 2, 4, ...
            increase(ast.name(bit), ast.name(bit)),
        ];
        // `byte` is one before the first, since `step` counts from 1.
        let last = ast.add(ast.name(byte), ast.add(whole_bytes, ast.number(1)));
        vec![
            Stmt::Do(vec![
                local(byte, ast.minus(ast.floor_div(self.cursor(), ast.number(8)), 1.0)),
                Stmt::For { variable: step, from: ast.number(1), to: whole_bytes, body: each },
                local(rest, ast.number(0)),
                local(bit, ast.number(1)),
                Stmt::For { variable: position, from: ast.add(done, ast.number(1)), to: total, body: single },
                ast.run(ast.invoke(WRITEU8, [self.stream(), last, ast.name(rest)])),
            ]),
            increase(self.cursor(), total),
        ]
    }
}

impl<'a> Reader<'_, '_, 'a> {
    /// Reads whole bytes of bools, by the `BOOL_ROWS` table when the module's timing at load
    /// chose it (`Piece::BoolRows`) and else bit by bit, then the few left over one at a time.
    pub(super) fn read_bool_bytes(
        &self,
        context: ReadContext<'a>,
        element: NodeId,
        total: ExprId,
        list: Name<'a>,
        out: &mut Block<'a>,
    ) {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        out.push(local(list, ast.cast(ast.invoke(TABLE_CREATE, [total]), "any")));
        let (bytes, base, shift, bits, end, position) = (
            emitter.temp('N'),
            emitter.temp('B'),
            emitter.temp('F'),
            emitter.temp('R'),
            emitter.temp('E'),
            emitter.temp('P'),
        );
        out.push(local(bytes, ast.floor_div(total, ast.number(BOOLS_PER_BYTE))));
        let at = ast.add(ast.name(base), ast.name(position));
        let byte = if context.start.is_aligned() {
            ast.invoke(READU8, [self.source(), at])
        } else {
            ast.invoke(RSHIFT, [ast.invoke(READU32, [self.source(), at]), ast.name(shift)])
        };
        let mut body = vec![local(bits, byte), local(end, ast.mul(ast.name(position), ast.number(BOOLS_PER_BYTE)))];
        for bit in 0..BOOLS_PER_BYTE {
            let target = ast.index(ast.name(list), ast.minus(ast.name(end), f64::from(BOOLS_PER_BYTE - 1 - bit)));
            body.push(assign(target, ast.invoke(BTEST, [ast.name(bits), ast.hex(1 << bit)])));
        }
        let rows = emitter.temp('R');
        // A byte read at any bit has the bits above it too.
        let row_byte = if context.start.is_aligned() { byte } else { ast.invoke(BAND, [byte, ast.hex(0xFF)]) };
        let first = ast.minus(ast.mul(ast.name(position), ast.number(BOOLS_PER_BYTE)), f64::from(BOOLS_PER_BYTE - 1));
        let copy = ast.invoke(
            TABLE_MOVE,
            [ast.index(ast.name(rows), row_byte), ast.number(1), ast.number(BOOLS_PER_BYTE), first, ast.name(list)],
        );
        let by_rows =
            vec![Stmt::For { variable: position, from: ast.number(1), to: ast.name(bytes), body: vec![ast.run(copy)] }];
        let by_bits = vec![Stmt::For { variable: position, from: ast.number(1), to: ast.name(bytes), body }];
        let mut walk = vec![local(base, ast.sub(self.cursor_byte(), ast.number(1)))];
        if !context.start.is_aligned() {
            walk.push(local(shift, ast.invoke(BAND, [self.cursor(), ast.number(7)])));
        }
        walk.push(local(rows, emitter.piece(Piece::BoolRows)));
        walk.push(when_else(ast.name(rows), by_rows, by_bits));
        out.push(Stmt::Do(walk));
        let whole = ast.mul(ast.name(bytes), ast.number(BOOLS_PER_BYTE));
        out.push(increase(self.cursor(), whole));
        // The bools left over are at a bit, not a byte.
        let index = emitter.temp('I');
        let mut rest = Vec::new();
        let value =
            self.node_read(ReadContext { start: Start::Bit, ..context }, element, HeadCheck::Done, None, &mut rest);
        rest.push(assign(ast.index(ast.name(list), ast.name(index)), value));
        out.push(Stmt::For { variable: index, from: ast.add(whole, ast.number(1)), to: total, body: rest });
    }
}
