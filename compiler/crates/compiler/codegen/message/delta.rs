//! Delta events (`@delta`): each field that compares by value is sent only when it differs
//! from what the event's last message on the same stream held. Its `Changed` flag says
//! whether it was sent, as an optional's presence flag does, and a receiver that did not get
//! it keeps the value it had.
//!
//! Each side keeps the last values: a writer in `DELTA_SENT`, by stream, and a reader in
//! `DELTA_KEPT`, by sender. A stream goes to one receiver and frames arrive in order, over the
//! reliable remote only, so the two agree. A writer with nothing kept sends every field, and a
//! reader refuses a message that leaves out a field it holds nothing for.

use super::read::Reader;
use super::write::Writer;
use crate::codegen::emitter::Emitter;
use crate::codegen::pieces::Piece;
use crate::layout::{Layout, NodeId, PathId, Tail};
use crate::luau::{BinOp, Block, ExprId, Name, Stmt, TableStyle, assign, local, when};
use crate::schema::Side;

/// A field a delta event may leave out: one of the optional tails of its event's node.
#[derive(Clone, Copy)]
pub(super) struct DeltaField<'a> {
    /// The field's place among the tails of its event's node.
    tail: usize,
    path: PathId,
    name: &'a str,
}

/// The name of the delta field at `path`.
fn field_name<'a>(layout: &Layout<'a>, path: PathId) -> &'a str {
    layout.path(path).field.expect("a delta field is a field of its event, so it has a name")
}

/// The fields the event whose node is `node` may leave out, in the order of its tails. Only a
/// delta event's optional tails are marked `delta`, so the list is empty for any other event.
pub(super) fn delta_fields<'a>(layout: &Layout<'a>, node: NodeId) -> Vec<DeltaField<'a>> {
    let mut fields = Vec::new();
    for (index, tail) in layout.tails(node).iter().enumerate() {
        if let Tail::Optional { path, delta: true, .. } = *tail {
            fields.push(DeltaField { tail: index, path, name: field_name(layout, path) });
        }
    }
    fields
}

/// A delta field as its writer holds it, with the local that says whether it changed since the
/// stream's last message of the event.
struct ChangedField<'a> {
    field: DeltaField<'a>,
    changed: Name<'a>,
}

/// The fields a delta event's writer may leave out: none when it is not a delta event.
pub(super) struct DeltaFields<'a> {
    fields: Vec<ChangedField<'a>>,
}

impl<'a> DeltaFields<'a> {
    /// The fields of the event whose node is `node`, each with a new local.
    pub(super) fn of(emitter: &Emitter<'_, 'a>, node: NodeId) -> DeltaFields<'a> {
        let mut fields = Vec::new();
        for field in delta_fields(emitter.layout, node) {
            fields.push(ChangedField { field, changed: emitter.temp('D') });
        }
        DeltaFields { fields }
    }

    /// The local that says whether the delta field at `path` changed.
    pub(super) fn changed(&self, path: PathId) -> Name<'a> {
        let found = self.fields.iter().find(|delta| delta.field.path == path);
        found.expect("only a delta field's tail and its Changed flag ask, and `of` gave each a local").changed
    }

    fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }
}

/// `local Kept = table[key]; local Previous = Kept and Kept.Event`.
fn previous<'a>(emitter: &Emitter<'_, 'a>, table: Piece, key: ExprId, event_name: &'a str) -> Block<'a> {
    let ast = emitter.ast;
    let kept = ast.fixed("Kept");
    vec![
        local(Name::Fixed("Kept"), ast.index(emitter.piece(table), key)),
        Stmt::Local {
            name: Name::Fixed("Previous"),
            ty: Some("{ [string]: any }?".into()),
            value: Some(ast.binary(BinOp::And, kept, ast.field(kept, event_name))),
        },
    ]
}

/// Keeps `values` as the event's last: the table under `key`, made the first time, holds them.
fn keep<'a>(
    emitter: &Emitter<'_, 'a>,
    table: Piece,
    key: ExprId,
    event_name: &'a str,
    values: impl IntoIterator<Item = (&'a str, ExprId)>,
) -> Block<'a> {
    let ast = emitter.ast;
    let (kept, previous, saved) = (ast.fixed("Kept"), ast.fixed("Previous"), ast.fixed("Saved"));
    let empty = || ast.table(Vec::new(), TableStyle::OneLine);
    let made = vec![
        when(ast.eq(kept, ast.nil()), vec![assign(kept, empty()), assign(ast.index(emitter.piece(table), key), kept)]),
        assign(ast.field(kept, event_name), saved),
    ];
    // Into a local that is never nil, which Luau's type checker follows where `Previous`,
    // set inside the `if`, would still be optional.
    let mut out = vec![
        Stmt::Local {
            name: Name::Fixed("Saved"),
            ty: Some("{ [string]: any }".into()),
            value: Some(ast.or(previous, empty())),
        },
        when(ast.eq(previous, ast.nil()), made),
    ];
    out.extend(values.into_iter().map(|(field, value)| assign(ast.field(saved, field), value)));
    out
}

impl<'a> Writer<'_, '_, 'a> {
    /// Finds what the stream last sent of the event, and whether each field changed since.
    pub(super) fn delta_start(&self) -> Block<'a> {
        if self.delta.is_empty() {
            return Vec::new();
        }
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let mut out = previous(emitter, Piece::DeltaSent, self.stream(), self.event_name);
        let previous = ast.fixed("Previous");
        for &ChangedField { field, changed } in &self.delta.fields {
            let differs = ast.ne(ast.field(previous, field.name), emitter.read(field.path));
            out.push(local(changed, ast.binary(BinOp::Or, ast.eq(previous, ast.nil()), differs)));
        }
        out
    }

    /// Keeps what the message sent, once it is written.
    pub(super) fn delta_end(&self) -> Block<'a> {
        if self.delta.is_empty() {
            return Vec::new();
        }
        let emitter = self.emitter;
        let values = self.delta.fields.iter().map(|delta| (delta.field.name, emitter.read(delta.field.path)));
        keep(emitter, Piece::DeltaSent, self.stream(), self.event_name, values)
    }
}

impl<'a> Reader<'_, '_, 'a> {
    /// What a delta event's last values are kept under: its sender on the server.
    fn delta_key(&self) -> ExprId {
        let ast = self.emitter.ast;
        match self.from {
            Side::Client => ast.fixed("Sender"),
            Side::Server => ast.boolean(true),
        }
    }

    /// Finds what the sender's last message of the event held; nothing when `fields` is empty.
    pub(super) fn delta_start(&self, event_name: &'a str, fields: &[DeltaField<'a>]) -> Block<'a> {
        if fields.is_empty() {
            return Vec::new();
        }
        previous(self.emitter, Piece::DeltaKept, self.delta_key(), event_name)
    }

    /// The statements that give the delta field at `path`, left out, its last value in the
    /// local `value`: refusing the frame when there is none.
    pub(super) fn kept_value(&self, path: PathId, value: Name<'a>) -> Block<'a> {
        let ast = self.emitter.ast;
        let previous = ast.fixed("Previous");
        vec![
            when(ast.eq(previous, ast.nil()), vec![self.refuse()]),
            assign(ast.name(value), ast.field(previous, field_name(self.emitter.layout, path))),
        ]
    }

    /// Keeps the message's values of `fields`, read into the event's tail locals `tails`,
    /// before its handler runs; nothing when `fields` is empty.
    pub(super) fn delta_end(&self, event_name: &'a str, fields: &[DeltaField<'a>], tails: &[Name<'a>]) -> Block<'a> {
        if fields.is_empty() {
            return Vec::new();
        }
        let ast = self.emitter.ast;
        let mut values = Vec::new();
        for field in fields {
            values.push((field.name, ast.name(tails[field.tail])));
        }
        keep(self.emitter, Piece::DeltaKept, self.delta_key(), event_name, values)
    }
}
