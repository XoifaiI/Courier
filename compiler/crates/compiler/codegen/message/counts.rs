//! Counts: how many items a list, map, string or buffer has.
//!
//! A fixed count is not sent. Any other count with a known maximum is a leaf in the head. One
//! without is coded before the items as an Exp-Golomb code of order `k`: `n + 2^k` has its top
//! bit at `top`; the code is `top - k` zero bits, a one, then the `top` bits below the top one.
//! Small counts are short.

use super::BITS_PAST_CURSOR;
use super::accumulator::bits_below_cursor;
use super::columns::Columns;
use super::read::{ReadLocals, Reader};
use super::write::{Context, WriteLocals, Writer};
use crate::codegen::pieces::Piece;
use crate::layout::{BytesKind, Count, NodeId, PathId, Tail};
use crate::luau::builtins::{
    BAND, BUFFER_LEN, COUNTLZ, COUNTRZ, EXTRACT, LSHIFT, READU32, RSHIFT, STRING_LEN, WRITEU32,
};
use crate::luau::{BinOp, Block, Declaration, ExprId, Name, Stmt, assign, increase, local, when, when_else};
use crate::schema::ListForm;

impl<'a> Writer<'_, '_, 'a> {
    /// Stores each sent count in its local, and raises an error when a list, string or map
    /// has fewer items than its schema minimum or more than its maximum.
    pub(super) fn counts(&self, node: NodeId, locals: &WriteLocals<'a>, context: Context) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let mut out = Vec::new();
        for (index, tail) in emitter.layout.tails(node).iter().enumerate() {
            let (path, count, unit, total) = match *tail {
                Tail::Array { path, count, element, form, .. } => {
                    let list = emitter.read(path);
                    let list = match form {
                        ListForm::Columns { deep, .. } => Columns::first_path(emitter, element, deep)
                            .into_iter()
                            .fold(list, |expr, field| ast.field(expr, field)),
                        ListForm::Plain { .. } | ListForm::Sorted { .. } | ListForm::View => list,
                    };
                    (path, count, "items", ast.length(list))
                }
                Tail::Bytes { path, count, kind: BytesKind::String | BytesKind::Ascii } => {
                    (path, count, "bytes", ast.invoke(STRING_LEN, [emitter.read(path)]))
                }
                Tail::Bytes { path, count, kind: BytesKind::Buffer } => {
                    (path, count, "bytes", ast.invoke(BUFFER_LEN, [emitter.read(path)]))
                }
                Tail::Map { path, count, .. } => {
                    out.extend(self.map_count(path, count, locals.counts[index], context));
                    continue;
                }
                Tail::Optional { .. } | Tail::Union { .. } | Tail::Instance { .. } | Tail::Aligned { .. } => continue,
            };
            let total = match locals.counts[index] {
                Some(sent) => {
                    out.push(local(sent, total));
                    ast.name(sent)
                }
                None => total,
            };
            out.extend(self.check_count(context, total, count, path, unit));
        }
        out
    }

    /// Raises an error when `total`, the number of `unit` in the value at `path`, is outside
    /// the bounds of its `count`. A fixed count is compared once, so `total` is read once.
    pub(super) fn check_count(
        &self,
        context: Context,
        total: ExprId,
        count: Count,
        path: PathId,
        unit: &str,
    ) -> Block<'a> {
        let ast = self.emitter.ast;
        let place = self.place(context, path);
        let (min, max) = match count {
            Count::Fixed(fixed) => {
                let message = format!("Courier: {place} must have exactly {fixed} {unit}");
                return vec![when(ast.ne(total, ast.number(fixed)), vec![self.fail(message)])];
            }
            Count::Head { min, max, .. } => (min, Some(max)),
            Count::Coded { .. } => (0, None),
        };
        let mut out = Vec::new();
        if min > 0 {
            let message = format!("Courier: {place} has fewer {unit} than its schema minimum of {min}");
            out.push(when(ast.lt(total, ast.number(min)), vec![self.fail(message)]));
        }
        if let Some(max) = max {
            let message = format!("Courier: {place} has more {unit} than its schema maximum of {max}");
            out.push(when(ast.gt(total, ast.number(max)), vec![self.fail(message)]));
        }
        out
    }

    /// The local holding the count stored in head leaf `slot` of `node`.
    pub(super) fn count_local(&self, node: NodeId, slot: usize, locals: &WriteLocals<'a>) -> Name<'a> {
        let tails = self.emitter.layout.tails(node);
        let index = tails
            .iter()
            .position(|tail| {
                let count = match tail {
                    Tail::Array { count, .. } | Tail::Map { count, .. } | Tail::Bytes { count, .. } => count,
                    Tail::Optional { .. } | Tail::Instance { .. } | Tail::Aligned { .. } | Tail::Union { .. } => {
                        return false;
                    }
                };
                matches!(count, Count::Head { leaf, .. } if leaf.index() == slot)
            })
            .expect("a count leaf belongs to a counted tail");
        locals.counts[index].expect("a head count has a local")
    }

    /// Writes a coded count at the cursor; nothing for any other count.
    pub(super) fn write_coded_count(&self, count: Count, count_local: Option<Name<'a>>) -> Block<'a> {
        let Count::Coded { k } = count else { return Vec::new() };
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let value = count_local.expect("a coded count has a local");
        let (shifted, top, byte) = (emitter.temp('H'), emitter.temp('N'), emitter.temp('B'));
        let length = || ast.sub(ast.add(ast.name(top), ast.name(top)), ast.number(k - 1));
        let low = || ast.invoke(BAND, [self.cursor(), ast.number(7)]);
        // `shifted` without its top bit, then the terminating one: `2 * shifted + 1 - 2^(top + 1)`.
        // `scale` moves it up past the `top - k` zeros.
        let code = ast.sub(
            ast.add(ast.add(ast.name(shifted), ast.name(shifted)), ast.number(1)),
            ast.invoke(LSHIFT, [ast.number(2), ast.name(top)]),
        );
        let scale = ast.invoke(LSHIFT, [ast.number(1), ast.sub(ast.add(low(), ast.name(top)), ast.number(k))]);
        let below = bits_below_cursor(self, byte, ast.invoke(LSHIFT, [ast.number(1), low()]));
        let short = vec![
            local(byte, ast.floor_div(self.cursor(), ast.number(8))),
            ast.run(ast.invoke(WRITEU32, [self.stream(), ast.name(byte), ast.add(ast.mul(code, scale), below)])),
            increase(self.cursor(), length()),
        ];
        let long = vec![assign(
            self.cursor(),
            self.emitter.call(Piece::WriteCoded, [self.stream(), self.cursor(), ast.name(value), ast.number(k)]),
        )];
        // `2 * top - k + 1` bits fit in one write when they are at most `BITS_PAST_CURSOR`.
        let fits = ast.lt(ast.add(ast.name(top), ast.name(top)), ast.number(BITS_PAST_CURSOR + k));
        vec![Stmt::Do(vec![
            local(shifted, ast.add(ast.name(value), ast.number(1u32 << k))),
            local(top, ast.sub(ast.number(31), ast.invoke(COUNTLZ, [ast.name(shifted)]))),
            self.check_room(length()),
            when_else(fits, short, long),
        ])]
    }
}

impl<'a> Reader<'_, '_, 'a> {
    /// The count of a tail: a number, a head leaf's local, or a coded count read here.
    pub(super) fn count_read(&self, count: Count, locals: &ReadLocals<'a>, out: &mut Block<'a>) -> ExprId {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let k = match count {
            Count::Fixed(fixed) => return ast.number(fixed),
            Count::Head { leaf, .. } => return ast.name(locals.leaves[leaf.index()]),
            Count::Coded { k } => k,
        };
        assert!(k > 0, "a coded count has low bits for bit32.extract to take");
        let (value, window, zeros, top) = (emitter.temp('C'), emitter.temp('H'), emitter.temp('Z'), emitter.temp('N'));
        out.push(Stmt::Declare(vec![Declaration::typed(value, "number")]));
        let read = ast.invoke(READU32, [self.source(), self.cursor_byte()]);
        let low = ast.invoke(EXTRACT, [ast.name(window), ast.add(ast.name(zeros), ast.number(1)), ast.name(top)]);
        let decoded = ast.sub(ast.add(low, ast.invoke(LSHIFT, [ast.number(1), ast.name(top)])), ast.number(1u32 << k));
        let short = vec![
            assign(ast.name(value), decoded),
            increase(self.cursor(), ast.add(ast.add(ast.name(zeros), ast.number(1)), ast.name(top))),
        ];
        let long = vec![Stmt::Assign(
            vec![ast.name(value), self.cursor()],
            vec![self.emitter.call(Piece::ReadCoded, [self.source(), self.cursor(), ast.number(k)])],
        )];
        // The zeros, the one and the `top` bits are all in the window.
        let fits = ast.binary(BinOp::Le, ast.add(ast.name(zeros), ast.name(top)), ast.number(BITS_PAST_CURSOR - 1));
        out.push(Stmt::Do(vec![
            local(window, ast.invoke(RSHIFT, [read, ast.invoke(BAND, [self.cursor(), ast.number(7)])])),
            local(zeros, ast.invoke(COUNTRZ, [ast.name(window)])),
            local(top, ast.add(ast.name(zeros), ast.number(k))),
            when_else(fits, short, long),
        ]));
        // ReadCoded returns a negative count for a code that runs past 32 bits.
        out.push(when(ast.lt(ast.name(value), ast.number(0)), vec![self.refuse()]));
        ast.name(value)
    }
}
