//! Lists of structs held as a struct of lists (`@soa`): `{ X = { 1, 2 }, Y = { 3, 4 } }` for
//! the items `{ X = 1, Y = 3 }` and `{ X = 2, Y = 4 }`. They are sent as any list of structs,
//! item by item, so only where an item's fields come from and go to differs: the writer reads
//! item `I`'s field `X` as `X[I]`, from a local per column, and the reader stores it there,
//! making no table per item. Each column holds no nil, so the first one's length is the list's.

use super::HeadCheck;
use super::read::{ReadContext, ReadLocals, Reader};
use super::write::{Context, Writer};
use crate::codegen::emitter::{Binding, Emitter};
use crate::layout::{NodeId, PathId, Shape, ShapeField};
use crate::luau::builtins::TABLE_CREATE;
use crate::luau::{BinOp, Block, Entry, ExprId, Name, Stmt, TableStyle, assign, local, when};

/// The fields of a list's struct element, each with the local that holds its column.
pub(super) struct Columns<'a> {
    columns: Vec<Column<'a>>,
}

/// One field of a list's struct element, and the local that holds its column.
#[derive(Clone, Copy)]
struct Column<'a> {
    field: &'a str,
    local: Name<'a>,
}

/// The fields of a list's struct element, in order.
fn element_fields<'e, 'a>(emitter: &Emitter<'e, 'a>, element: NodeId) -> &'e [ShapeField<'a>] {
    let layout = emitter.layout;
    let Shape::Struct(fields) = layout.shape(layout.node(element).shape) else {
        panic!("a list held as columns holds structs");
    };
    layout.fields(fields)
}

impl<'a> Columns<'a> {
    /// A new local for each field's column.
    pub(super) fn new(emitter: &Emitter<'_, 'a>, element: NodeId) -> Columns<'a> {
        let columns = element_fields(emitter, element)
            .iter()
            .map(|field| Column { field: field.name, local: emitter.temp('C') })
            .collect();
        Columns { columns }
    }

    /// The name of the field whose column's length is the list's.
    pub(super) fn first(emitter: &Emitter<'_, 'a>, element: NodeId) -> &'a str {
        element_fields(emitter, element)[0].name
    }
}

impl<'a> Writer<'_, '_, 'a> {
    /// Writes the `total` items of the struct of lists at `path`, raising an error when its
    /// columns differ in length. `outer` is the list's context and `inner` its items'.
    pub(super) fn write_columns(
        &self,
        path: PathId,
        element: NodeId,
        total: ExprId,
        outer: Context,
        inner: Context,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let layout = emitter.layout;
        let (list, position) = (emitter.temp('L'), emitter.temp('I'));
        let columns = Columns::new(emitter, element);
        let mut out = vec![local(list, emitter.read(path))];
        let base = layout.node(element).base;
        for &Column { field, local: column } in &columns.columns {
            out.push(local(column, ast.field(ast.name(list), field)));
            emitter.bind(layout.child(base, field), Binding::Column { column, position });
        }

        let (first, rest) = columns.columns.split_first().expect("a list held as columns has a field");
        let length = |column: Name<'a>| ast.length(ast.name(column));
        let ragged = rest
            .iter()
            .map(|column| ast.ne(length(column.local), length(first.local)))
            .reduce(|a, b| ast.binary(BinOp::Or, a, b));
        if let Some(ragged) = ragged {
            let names: Vec<&str> = columns.columns.iter().map(|column| column.field).collect();
            let message = format!(
                "Courier: {} must hold its columns at one length: {} each as long",
                self.place(outer, path),
                names.join(", ")
            );
            out.push(when(ragged, vec![self.fail(message)]));
        }

        let flat = layout.tails(element).is_empty();
        let bits = layout.node(element).bits;
        if flat && bits > 0 {
            out.push(self.room(Some(ast.mul(total, ast.number(bits)))));
        }
        let check = if flat { HeadCheck::Done } else { HeadCheck::Needed };
        out.push(Stmt::For {
            variable: position,
            from: ast.number(1),
            to: total,
            body: self.write_node(element, inner, check),
        });
        out
    }
}

impl<'a> Reader<'_, '_, 'a> {
    /// Declares a column of `total` slots for each of the element's fields.
    pub(super) fn create_columns(&self, columns: &Columns<'a>, total: ExprId) -> Block<'a> {
        let ast = self.emitter.ast;
        let create = || ast.cast(ast.invoke(TABLE_CREATE, [total]), "any");
        columns.columns.iter().map(|column| local(column.local, create())).collect()
    }

    /// Reads one item and stores each of its fields at `position` in its column.
    pub(super) fn read_into_columns(
        &self,
        context: ReadContext<'a>,
        element: NodeId,
        check: HeadCheck,
        columns: &Columns<'a>,
        position: Name<'a>,
        out: &mut Block<'a>,
    ) {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let locals = ReadLocals::new(emitter, element);
        let vectors = self.read_into(context, element, &locals, check, out);
        let (leaves, tails) = (self.names(&locals.leaves), self.names(&locals.tails));
        for (field, column) in element_fields(emitter, element).iter().zip(&columns.columns) {
            let value = self.shape_value(field.shape, &leaves, &tails, &vectors, None);
            out.push(assign(ast.index(ast.name(column.local), ast.name(position)), value));
        }
    }

    /// `local list = { Field = Column, ... }`.
    pub(super) fn columns_table(&self, columns: &Columns<'a>, list: Name<'a>) -> Stmt<'a> {
        let ast = self.emitter.ast;
        let entries = columns
            .columns
            .iter()
            .map(|column| Entry { key: Some(column.field.into()), value: ast.name(column.local) });
        local(list, ast.cast(ast.table(entries, TableStyle::OneLine), "any"))
    }
}
