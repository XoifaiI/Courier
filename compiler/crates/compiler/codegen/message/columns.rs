//! Lists of structs held as a struct of lists (`@soa`): `{ X = { 1, 2 }, Y = { 3, 4 } }` for
//! the items `{ X = 1, Y = 3 }` and `{ X = 2, Y = 4 }`. With `@deep`, nested structs are turned
//! into nested structs of lists too (`{ Id = { 1, 2 }, Vitals = { Hp = { 10, 20 } } }`), so no
//! table is made per item at any struct depth. They are sent as any list of structs, item by item,
//! so only where an item's fields come from and go to differs: the writer reads item `I`'s field
//! `X` as `X[I]`, from a local per leaf column, and the reader stores it there. Each column holds
//! no nil, so the first leaf column's length is the list's.

use super::HeadCheck;
use super::read::{ReadContext, ReadLocals, Reader};
use super::write::{Context, Writer};
use crate::codegen::emitter::{Binding, Emitter};
use crate::layout::{ByteVector, NodeId, PathId, Shape, ShapeField, ShapeId};
use crate::luau::builtins::TABLE_CREATE;
use crate::luau::{BinOp, Block, Entry, ExprId, Name, Stmt, TableStyle, assign, local, when};

/// The column tree of a list's struct element, holding a local for every leaf column.
pub(super) struct Columns<'a> {
    fields: Vec<ColumnField<'a>>,
}

/// One field of a column struct: either a leaf column array, or a nested struct of columns (`@deep`).
struct ColumnField<'a> {
    field: &'a str,
    kind: ColumnKind<'a>,
}

enum ColumnKind<'a> {
    Leaf(Name<'a>),
    Nested(Vec<ColumnField<'a>>),
}

/// The fields of a struct shape, in order.
fn struct_fields<'e, 'a>(emitter: &Emitter<'e, 'a>, shape: ShapeId) -> &'e [ShapeField<'a>] {
    let layout = emitter.layout;
    let Shape::Struct(fields) = layout.shape(shape) else {
        panic!("a list held as columns holds structs");
    };
    layout.fields(fields)
}

/// Builds the column tree for `shape`, recursing into nested structs when `deep` is true.
fn build_fields<'a>(emitter: &Emitter<'_, 'a>, shape: ShapeId, deep: bool) -> Vec<ColumnField<'a>> {
    struct_fields(emitter, shape)
        .iter()
        .map(|field| {
            let kind = if deep && matches!(emitter.layout.shape(field.shape), Shape::Struct(_)) {
                ColumnKind::Nested(build_fields(emitter, field.shape, true))
            } else {
                ColumnKind::Leaf(emitter.temp('C'))
            };
            ColumnField { field: field.name, kind }
        })
        .collect()
}

impl<'a> Columns<'a> {
    /// A new local for each leaf column of `element` (recursing into nested structs when `deep`).
    pub(super) fn new(emitter: &Emitter<'_, 'a>, element: NodeId, deep: bool) -> Columns<'a> {
        Columns { fields: build_fields(emitter, emitter.layout.node(element).shape, deep) }
    }

    /// The field path to the first leaf column, whose length is the list's.
    pub(super) fn first_path(emitter: &Emitter<'_, 'a>, element: NodeId, deep: bool) -> Vec<&'a str> {
        let mut path = Vec::new();
        let mut shape = emitter.layout.node(element).shape;
        loop {
            let first = &struct_fields(emitter, shape)[0];
            path.push(first.name);
            if deep && matches!(emitter.layout.shape(first.shape), Shape::Struct(_)) {
                shape = first.shape;
            } else {
                return path;
            }
        }
    }
}

/// Walks a `@soa` column tree during writing, binding each leaf's `PathId` to `Binding::Column`
/// and collecting `(dotted_name, local)` for the equal-length check.
struct ColumnBinder<'b, 'e, 'a> {
    emitter: &'b Emitter<'e, 'a>,
    position: Name<'a>,
    out: &'b mut Block<'a>,
    leaves: Vec<(String, Name<'a>)>,
}

impl<'a> ColumnBinder<'_, '_, 'a> {
    fn bind(&mut self, parent_expr: ExprId, parent_path: PathId, prefix: &str, fields: &[ColumnField<'a>]) {
        let (ast, layout) = (self.emitter.ast, self.emitter.layout);
        for entry in fields {
            let child_path = layout.child(parent_path, entry.field);
            let dotted = if prefix.is_empty() { entry.field.to_string() } else { format!("{prefix}.{}", entry.field) };
            match &entry.kind {
                ColumnKind::Leaf(column) => {
                    self.out.push(local(*column, ast.field(parent_expr, entry.field)));
                    self.emitter.bind(child_path, Binding::Column { column: *column, position: self.position });
                    self.leaves.push((dotted, *column));
                }
                ColumnKind::Nested(sub) => {
                    let table = self.emitter.temp('L');
                    self.out.push(local(table, ast.field(parent_expr, entry.field)));
                    self.bind(ast.name(table), child_path, &dotted, sub);
                }
            }
        }
    }
}

/// Appends a `local C = table.create(total) :: any` for every leaf column in `fields`.
fn create_column_locals<'a>(emitter: &Emitter<'_, 'a>, fields: &[ColumnField<'a>], total: ExprId, out: &mut Block<'a>) {
    let ast = emitter.ast;
    for entry in fields {
        match &entry.kind {
            ColumnKind::Leaf(column) => {
                out.push(local(*column, ast.cast(ast.invoke(TABLE_CREATE, [total]), "any")));
            }
            ColumnKind::Nested(sub) => create_column_locals(emitter, sub, total, out),
        }
    }
}

/// Builds the nested table expression `{ Field = ..., ... }` from `fields`.
fn build_columns_expr<'a>(emitter: &Emitter<'_, 'a>, fields: &[ColumnField<'a>]) -> ExprId {
    let ast = emitter.ast;
    let entries: Vec<Entry<'a>> = fields
        .iter()
        .map(|entry| {
            let value = match &entry.kind {
                ColumnKind::Leaf(column) => ast.name(*column),
                ColumnKind::Nested(sub) => build_columns_expr(emitter, sub),
            };
            Entry { key: Some(entry.field.into()), value }
        })
        .collect();
    ast.table(entries, TableStyle::OneLine)
}

impl<'a> Writer<'_, '_, 'a> {
    /// Writes the `total` items of the struct of lists at `path`, raising an error when its
    /// columns differ in length. `outer` is the list's context and `inner` its items'.
    pub(super) fn write_columns(
        &self,
        path: PathId,
        element: NodeId,
        total: ExprId,
        deep: bool,
        outer: Context,
        inner: Context,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let layout = emitter.layout;
        let (list, position) = (emitter.temp('L'), emitter.temp('I'));
        let columns = Columns::new(emitter, element, deep);
        let mut out = vec![local(list, emitter.read(path))];
        let base = layout.node(element).base;
        let mut binder = ColumnBinder { emitter, position, out: &mut out, leaves: Vec::new() };
        binder.bind(ast.name(list), base, "", &columns.fields);
        let leaves = binder.leaves;

        let (first, rest) = leaves.split_first().expect("a list held as columns has a field");
        let length = |column: Name<'a>| ast.length(ast.name(column));
        let ragged = rest
            .iter()
            .map(|(_, column)| ast.ne(length(*column), length(first.1)))
            .reduce(|a, b| ast.binary(BinOp::Or, a, b));
        if let Some(ragged) = ragged {
            let names: Vec<&str> = leaves.iter().map(|(name, _)| name.as_str()).collect();
            let message = format!(
                "Courier: {} must hold its columns at one length: {} each as long",
                self.place(outer, path),
                names.join(", ")
            );
            out.push(when(ragged, vec![self.fail(message)]));
        }

        let check = self.room_for_items(element, total, &mut out);
        if let Some(writes) = self.whole_writes(element, inner) {
            out.extend(self.write_whole(element, &writes, position, total, None, inner));
            return out;
        }
        out.push(Stmt::For {
            variable: position,
            from: ast.number(1),
            to: total,
            body: self.write_node(element, inner, check),
        });
        out
    }
}

/// Decoded values of one item's node, ready to store into columns.
struct ReadValues<'r> {
    leaves: &'r [ExprId],
    tails: &'r [ExprId],
    vectors: &'r [ByteVector],
}

impl<'a> Reader<'_, '_, 'a> {
    /// Declares a column of `total` slots for each leaf column of the element.
    pub(super) fn create_columns(&self, columns: &Columns<'a>, total: ExprId) -> Block<'a> {
        let mut out = Vec::new();
        create_column_locals(self.emitter, &columns.fields, total, &mut out);
        out
    }

    /// Recursively stores each leaf field of `shape` at `position` in its column.
    fn store_column_fields(
        &self,
        shape: ShapeId,
        columns: &[ColumnField<'a>],
        values: &ReadValues<'_>,
        position: Name<'a>,
        out: &mut Block<'a>,
    ) {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        for (field, column) in struct_fields(emitter, shape).iter().zip(columns) {
            match &column.kind {
                ColumnKind::Leaf(name) => {
                    let value = self.shape_value(field.shape, values.leaves, values.tails, values.vectors, None);
                    out.push(assign(ast.index(ast.name(*name), ast.name(position)), value));
                }
                ColumnKind::Nested(sub) => {
                    self.store_column_fields(field.shape, sub, values, position, out);
                }
            }
        }
    }

    /// Reads one item and stores each of its leaf fields at `position` in its column.
    pub(super) fn read_into_columns(
        &self,
        context: ReadContext<'a>,
        element: NodeId,
        check: HeadCheck,
        columns: &Columns<'a>,
        position: Name<'a>,
        out: &mut Block<'a>,
    ) {
        let emitter = self.emitter;
        let locals = ReadLocals::new(emitter, element);
        let vectors = self.read_into(context, element, &locals, check, out);
        let (leaves, tails) = (self.name_exprs(&locals.leaves), self.name_exprs(&locals.tails));
        let values = ReadValues { leaves: &leaves, tails: &tails, vectors: &vectors };
        self.store_column_fields(emitter.layout.node(element).shape, &columns.fields, &values, position, out);
    }

    /// `local list = { Field = Column, ... }` (nested for `@deep`).
    pub(super) fn columns_table(&self, columns: &Columns<'a>, list: Name<'a>) -> Stmt<'a> {
        let ast = self.emitter.ast;
        local(list, ast.cast(build_columns_expr(self.emitter, &columns.fields), "any"))
    }
}
