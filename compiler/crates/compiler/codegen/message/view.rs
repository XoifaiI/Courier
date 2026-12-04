//! Views (`@view`): a list its receiver reads an item at a time, when it asks for one. The list
//! is sent as any other; the receiver gets `{ Count = n, Read = function(Index) ... end }`
//! instead of its items, and `Read` reads item `Index` from the bytes that arrived, returning
//! its fields, or the item itself when it is not a struct. Every item takes the same bits, so
//! item `Index` starts `(Index - 1)` items' bits after the first, and nothing is read until
//! asked for. A server still reads a client's view through once, to refuse a bad item before
//! the handler runs.

use super::HeadCheck;
use super::read::{ReadContext, ReadLocals, Reader};
use crate::layout::{NodeId, Shape};
use crate::luau::builtins::ERROR;
use crate::luau::{BinOp, Block, Compile, Entry, ExprId, Name, Stmt, TableStyle, TypedName, increase, local, when};
use crate::schema::Side;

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
        let item_context = ReadContext { head_end: None, checked: false, raw: None, ..context };
        out.extend(self.refuse_too_many(element, total));
        let start = emitter.temp('S');
        out.push(local(start, self.cursor()));
        if self.from == Side::Client {
            let mut each = Vec::new();
            self.read_into(item_context, element, &ReadLocals::unused(emitter, element), HeadCheck::Done, &mut each);
            out.push(Stmt::For { variable: emitter.temp('I'), from: ast.number(1), to: total, body: each });
        } else {
            out.push(increase(self.cursor(), ast.mul(total, ast.number(bits))));
        }

        // A damaged view reaches a client only from a damaged server, so inside `Read` a check
        // that would refuse the frame raises an error instead.
        let index = ast.fixed("Index");
        let whole = ast.eq(ast.floor_div(index, ast.number(1)), index);
        let within = ast.binary(BinOp::And, ast.le(ast.number(1), index), ast.le(index, total));
        let message = ast.string("Courier: a view's index must be a whole number from 1 to its Count");
        let mut body = vec![
            when(
                ast.not(ast.binary(BinOp::And, within, whole)),
                vec![Stmt::Call(ast.invoke(ERROR, [message, ast.number(2)]))],
            ),
            Stmt::Local {
                name: Name::Fixed("Cursor"),
                ty: Some("number".into()),
                value: Some(ast.add(ast.name(start), ast.mul(ast.sub(index, ast.number(1)), ast.number(bits)))),
            },
        ];
        let locals = ReadLocals::new(emitter, element);
        let vectors = self.in_view(|| self.read_into(item_context, element, &locals, HeadCheck::Done, &mut body));
        let (leaves, tails) = (self.names(&locals.leaves), self.names(&locals.tails));
        let values = match emitter.layout.shape(emitter.layout.node(element).shape) {
            Shape::Struct(_) => self.field_values(element, &leaves, &tails, &vectors),
            _ => vec![self.shape_value(emitter.layout.node(element).shape, &leaves, &tails, &vectors, None)],
        };
        body.push(Stmt::Return(values));
        let read = ast.function(
            Compile::Native,
            vec![TypedName::new(Name::Fixed("Index"), "number")],
            Some("...any".into()),
            body,
        );
        let entries =
            [Entry { key: Some("Count".into()), value: total }, Entry { key: Some("Read".into()), value: read }];
        out.push(local(list, ast.cast(ast.table(entries, TableStyle::OneLine), "any")));
    }
}
