//! Strings and buffers. Their bytes fill the stream from the back: `Top` is where the last
//! ones start, and `Limit` is how far the bits from the front may go.

use super::read::{ReadContext, Reader};
use super::write::{Context, Writer};
use crate::codegen::pieces::Piece;
use crate::layout::{BytesKind, Count, PathId, ascii_bytes};
use crate::luau::builtins::{BUFFER_COPY, BUFFER_CREATE, READSTRING, RSHIFT, UTF8_LEN, WRITESTRING};
use crate::luau::{Ast, Block, ExprId, Name, Stmt, assign, decrease, local, when};
use crate::schema::Side;

/// The bytes `characters` of ASCII take, as Luau: `ascii_bytes` at run time.
fn ascii_length(ast: &Ast, characters: ExprId) -> ExprId {
    ast.floor_div(ast.add(ast.mul(characters, ast.number(7)), ast.number(7)), ast.number(8))
}

impl<'a> Writer<'_, '_, 'a> {
    /// Moves `Limit` down to `Top`, less `GAP`: a word written at the front may reach a
    /// few bytes past the cursor, and must not touch the strings.
    pub(super) fn limit_at_top(&self) -> Block<'a> {
        let ast = self.emitter.ast;
        vec![assign(
            ast.fixed("Limit"),
            ast.sub(ast.mul(ast.fixed("Top"), ast.number(8)), self.emitter.piece(Piece::Gap)),
        )]
    }

    /// Makes room for `length` bytes at the back.
    pub(super) fn lower_top(&self, length: ExprId) -> Block<'a> {
        let mut out = vec![decrease(self.emitter.ast.fixed("Top"), length)];
        out.extend(self.limit_at_top());
        out
    }

    /// Copies the string or buffer at `path` to `Top`.
    pub(super) fn copy_bytes(&self, path: PathId, kind: BytesKind, length: ExprId) -> Stmt<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let copy = match kind {
            BytesKind::String => ast.invoke(WRITESTRING, [self.stream(), ast.fixed("Top"), emitter.read(path), length]),
            BytesKind::Buffer => {
                ast.invoke(BUFFER_COPY, [self.stream(), ast.fixed("Top"), emitter.read(path), ast.number(0), length])
            }
            BytesKind::Ascii => panic!("ASCII is packed by `write_bytes`"),
        };
        Stmt::Call(copy)
    }

    /// Writes the string, ASCII or buffer at `path`, `total` long, to the back of the stream,
    /// with its length at the front if the length is coded. `count_local` holds the length
    /// when it is sent.
    pub(super) fn write_bytes(
        &self,
        path: PathId,
        count: Count,
        kind: BytesKind,
        total: ExprId,
        count_local: Option<Name<'a>>,
        context: Context,
    ) -> Block<'a> {
        let ast = self.emitter.ast;
        let mut out = Vec::new();
        let length = match (kind, count) {
            (BytesKind::Ascii, Count::Fixed(fixed)) => ast.number(ascii_bytes(fixed)),
            (BytesKind::Ascii, _) => ascii_length(ast, total),
            (BytesKind::String | BytesKind::Buffer, _) => total,
        };
        match count {
            Count::Fixed(0) => {}
            Count::Fixed(_) => out.extend(self.lower_top(length)),
            Count::Head { .. } | Count::Coded { .. } => {
                out.push(when(ast.gt(total, ast.number(0)), self.lower_top(length)))
            }
        }
        if matches!(count, Count::Coded { .. }) {
            out.extend(self.write_coded_count(count, count_local));
        } else {
            out.push(self.room(None));
        }
        if kind == BytesKind::Ascii {
            let packed =
                self.emitter.call(Piece::PackAscii, [self.stream(), ast.fixed("Top"), self.emitter.read(path), total]);
            let message = format!("Courier: {} must be ASCII, every byte below 128", self.place(context, path));
            out.push(when(ast.not(packed), vec![self.fail(message)]));
        } else {
            out.push(self.copy_bytes(path, kind, total));
        }
        out
    }
}

impl<'a> Reader<'_, '_, 'a> {
    /// Reads a string or buffer of `length` from the back into the local `value`: `length`
    /// characters of ASCII, or else `length` bytes.
    pub(super) fn read_bytes(
        &self,
        context: ReadContext<'a>,
        kind: BytesKind,
        length: ExprId,
        value: Name<'a>,
        out: &mut Block<'a>,
    ) {
        let ast = self.emitter.ast;
        let bytes = if kind == BytesKind::Ascii {
            let byte_count = self.emitter.temp('B');
            out.push(local(byte_count, ascii_length(ast, length)));
            ast.name(byte_count)
        } else {
            length
        };
        // Already checked for every item at once when the list was validated.
        if !context.checked {
            let front = match context.head_end {
                Some(end) => ast.name(end),
                None => ast.invoke(RSHIFT, [ast.add(self.cursor(), ast.number(7)), ast.number(3)]),
            };
            let room = ast.sub(ast.fixed("ByteCursor"), front);
            out.push(when(ast.gt(bytes, room), vec![self.refuse()]));
        }
        out.push(decrease(ast.fixed("ByteCursor"), bytes));
        match kind {
            BytesKind::String => {
                out.push(local(value, ast.invoke(READSTRING, [self.source(), ast.fixed("ByteCursor"), bytes])));
                // A server refuses a client's string that is not UTF-8, which Roblox's text
                // services and data stores do not take. `utf8.len` reads each byte: Bench's 500
                // strings took 15 µs more to read, 22 µs before. Testing for bytes past ASCII
                // first, or one `utf8.len` over a message's bytes with each string starting a
                // character, took as long or longer.
                if self.from == Side::Client {
                    let invalid = ast.eq(ast.invoke(UTF8_LEN, [ast.name(value)]), ast.nil());
                    out.push(when(invalid, vec![self.refuse()]));
                }
            }
            BytesKind::Ascii => {
                let unpacked = self.emitter.call(Piece::UnpackAscii, [self.source(), ast.fixed("ByteCursor"), length]);
                out.push(local(value, unpacked));
            }
            BytesKind::Buffer => {
                out.push(local(value, ast.invoke(BUFFER_CREATE, [bytes])));
                let copy = ast.invoke(
                    BUFFER_COPY,
                    [ast.name(value), ast.number(0), self.source(), ast.fixed("ByteCursor"), bytes],
                );
                out.push(Stmt::Call(copy));
            }
        }
    }
}
