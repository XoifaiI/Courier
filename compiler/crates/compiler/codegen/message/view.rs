//! Views (`@view`): a list its receiver reads an item at a time, when it asks for one. The list
//! is sent as any other; the receiver gets `{ Count = n, Read = function(Index) ... end }`
//! instead of its items, and `Read` reads item `Index` from the bytes that arrived, returning
//! its fields, or the item itself when it is not a struct. Every item takes the same bits, so
//! item `Index` starts `(Index - 1)` items' bits after the first, and nothing is read until
//! asked for. The view holds a copy of its own bytes, so it can be kept past its handler. A reader
//! that checks values (`checks_values`) reads each view through once, to refuse a bad item before
//! the handler runs; inside `Read`, a bad item raises an error instead.

use super::HeadCheck;
use super::read::{ReadContext, ReadLocals, Reader};
use crate::codegen::luau_types::{VIEW_COUNT, VIEW_INDEX, VIEW_READ};
use crate::codegen::pieces::Piece;
use crate::layout::{NodeId, Shape};
use crate::luau::builtins::{BAND, BUFFER_COPY, BUFFER_CREATE, ERROR, RSHIFT};
use crate::luau::{
    BinOp, Block, Compile, Entry, ExprId, Name, Stmt, TableStyle, TypedName, increase, local, typed_local, when,
};

impl<'a> Reader<'_, '_, 'a> {
    /// Reads a view of `total` items into the local `list`.
    pub(super) fn read_view(
        &self,
        context: ReadContext<'a>,
        element: NodeId,
        total: ExprId,
        list: Name<'a>,
        out: &mut Block<'a>,
    ) {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let bits = emitter.layout.node(element).bits;
        let item_context = ReadContext { head_end: None, checked: false, ..context };
        out.extend(self.refuse_too_many(element, total));
        let (first_byte, start) = (emitter.temp('B'), emitter.temp('S'));
        out.push(local(first_byte, ast.invoke(RSHIFT, [self.cursor(), ast.number(3)])));
        out.push(local(start, ast.invoke(BAND, [self.cursor(), ast.number(7)])));
        if self.checks_values() {
            let mut each = Vec::new();
            self.read_into(item_context, element, &ReadLocals::unused(emitter, element), HeadCheck::Done, &mut each);
            out.push(Stmt::For { variable: emitter.temp('I'), from: ast.number(1), to: total, body: each });
        } else {
            out.push(increase(self.cursor(), ast.mul(total, ast.number(bits))));
        }
        // The view keeps its own copy of its bytes, padded as the frame is: the frame's buffer
        // is reused for the next frame, and a view kept that long must not see it.
        let (length, bytes) = (emitter.temp('L'), emitter.temp('V'));
        let end_byte = ast.invoke(RSHIFT, [ast.add(self.cursor(), ast.number(7)), ast.number(3)]);
        out.push(local(length, ast.sub(end_byte, ast.name(first_byte))));
        let padded = ast.add(ast.name(length), emitter.piece(Piece::ReadPad));
        out.push(local(bytes, ast.invoke(BUFFER_CREATE, [padded])));
        let copied = [ast.name(bytes), ast.number(0), self.source(), ast.name(first_byte), ast.name(length)];
        out.push(ast.run(ast.invoke(BUFFER_COPY, copied)));

        let index = ast.fixed(VIEW_INDEX);
        let whole = ast.eq(ast.floor_div(index, ast.number(1)), index);
        let within = ast.binary(BinOp::And, ast.le(ast.number(1), index), ast.le(index, total));
        let message = ast.string("Courier: a view's index must be a whole number from 1 to its Count");
        let mut body = vec![
            when(
                ast.not(ast.binary(BinOp::And, within, whole)),
                vec![ast.run(ast.invoke(ERROR, [message, ast.number(2)]))],
            ),
            local(Name::Fixed("Source"), ast.name(bytes)),
            typed_local(
                Name::Fixed("Cursor"),
                "number",
                ast.add(ast.name(start), ast.mul(ast.sub(index, ast.number(1)), ast.number(bits))),
            ),
        ];
        let locals = ReadLocals::new(emitter, element);
        // Inside `Read` a check that would refuse the frame raises an error instead: a damaged view
        // reaches a client only from a damaged server.
        let vectors = self.in_view(|| self.read_into(item_context, element, &locals, HeadCheck::Done, &mut body));
        let (leaves, tails) = (self.name_exprs(&locals.leaves), self.name_exprs(&locals.tails));
        let values = match emitter.layout.shape(emitter.layout.node(element).shape) {
            Shape::Struct(_) => self.field_values(element, &leaves, &tails, &vectors),
            _ => vec![self.shape_value(emitter.layout.node(element).shape, &leaves, &tails, &vectors, None)],
        };
        body.push(Stmt::Return(values));
        let read = ast.function(
            Compile::Native,
            vec![TypedName::new(Name::Fixed(VIEW_INDEX), "number")],
            Some("...any".into()),
            body,
        );
        let entries =
            [Entry { key: Some(VIEW_COUNT.into()), value: total }, Entry { key: Some(VIEW_READ.into()), value: read }];
        out.push(local(list, ast.cast(ast.table(entries, TableStyle::OneLine), "any")));
    }
}
