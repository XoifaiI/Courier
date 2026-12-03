//! Strings and buffers. Their bytes fill the stream from the back: `Top` is where the last
//! ones start, and `Limit` is how far the bits from the front may go.

use super::read::{ReadContext, Reader};
use super::write::Writer;
use crate::codegen::pieces::Piece;
use crate::layout::{BytesKind, Count, PathId};
use crate::luau::builtins::{COPY, CREATE, READSTRING, RSHIFT, WRITESTRING};
use crate::luau::{Block, ExprId, Name, Stmt, assign, decrease, local, when};

impl<'a> Writer<'_, '_, 'a> {
    /// `count_local` holds the length when it is sent.
    pub(super) fn write_bytes(
        &self,
        path: PathId,
        count: Count,
        kind: BytesKind,
        total: ExprId,
        count_local: Option<Name<'a>>,
    ) -> Block<'a> {
        let ast = self.emitter.ast;
        let mut out = Vec::new();
        match count {
            Count::Fixed(0) => {}
            Count::Fixed(_) => out.extend(self.lower_top(total)),
            Count::Head { .. } | Count::Coded { .. } => {
                out.push(when(ast.gt(total, ast.number(0)), self.lower_top(total)))
            }
        }
        if matches!(count, Count::Coded { .. }) {
            out.extend(self.write_coded_count(count, count_local));
        } else {
            out.push(self.room(None));
        }
        out.push(self.copy_bytes(path, kind, total));
        out
    }

    /// Makes room for `length` bytes at the back.
    pub(super) fn lower_top(&self, length: ExprId) -> Block<'a> {
        let mut out = vec![decrease(self.emitter.ast.fixed("Top"), length)];
        out.extend(self.limit_at_top());
        out
    }

    /// Moves `Limit` down to `Top`, less `GAP`: a word written at the front may reach a
    /// few bytes past the cursor, and must not touch the strings.
    pub(super) fn limit_at_top(&self) -> Block<'a> {
        let ast = self.emitter.ast;
        vec![assign(
            ast.fixed("Limit"),
            ast.sub(ast.mul(ast.fixed("Top"), ast.number(8)), self.emitter.piece(Piece::Gap)),
        )]
    }

    /// Copies the string or buffer at `path` to `Top`.
    pub(super) fn copy_bytes(&self, path: PathId, kind: BytesKind, length: ExprId) -> Stmt<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let copy = match kind {
            BytesKind::Text => ast.invoke(WRITESTRING, [self.stream(), ast.fixed("Top"), emitter.read(path), length]),
            BytesKind::Buffer => {
                ast.invoke(COPY, [self.stream(), ast.fixed("Top"), emitter.read(path), ast.number(0), length])
            }
        };
        Stmt::Call(copy)
    }
}

impl<'a> Reader<'_, '_, 'a> {
    /// Reads `total` bytes from the back into the local `value`.
    pub(super) fn read_bytes(
        &self,
        context: ReadContext<'a>,
        kind: BytesKind,
        total: ExprId,
        value: Name<'a>,
        out: &mut Block<'a>,
    ) {
        let ast = self.emitter.ast;
        // Already checked for every item at once when the list was validated.
        if !context.checked {
            let front = match context.head_end {
                Some(end) => ast.name(end),
                None => ast.invoke(RSHIFT, [ast.add(self.cursor(), ast.number(7)), ast.number(3)]),
            };
            let room = ast.sub(ast.fixed("ByteCursor"), front);
            out.push(when(ast.gt(total, room), vec![self.refuse()]));
        }
        out.push(decrease(ast.fixed("ByteCursor"), total));
        match kind {
            BytesKind::Text => {
                out.push(local(value, ast.invoke(READSTRING, [self.source(), ast.fixed("ByteCursor"), total])));
            }
            BytesKind::Buffer => {
                out.push(local(value, ast.invoke(CREATE, [total])));
                let copy =
                    ast.invoke(COPY, [ast.name(value), ast.number(0), self.source(), ast.fixed("ByteCursor"), total]);
                out.push(Stmt::Call(copy));
            }
        }
    }
}
