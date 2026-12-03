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
use crate::layout::{EventLayout, PathId, Tail};
use crate::luau::{BinOp, Block, ExprId, Name, Stmt, TableStyle, assign, local, when};
use crate::schema::Side;

/// The fields a delta event may leave out, each with the local that says whether it changed.
pub(super) struct DeltaFields<'a> {
    fields: Vec<(PathId, &'a str, Name<'a>)>,
}

impl<'a> DeltaFields<'a> {
    /// The fields of `event`, or none when it is not a delta event.
    pub(super) fn of(emitter: &Emitter<'_, 'a>, event: &EventLayout) -> DeltaFields<'a> {
        let layout = emitter.layout;
        let fields = layout
            .tails(event.node)
            .iter()
            .filter_map(|tail| match *tail {
                Tail::Optional { path, delta: true, .. } => {
                    let name = layout.path(path).field.expect("a delta event's field has a name");
                    Some((path, name, emitter.temp('D')))
                }
                _ => None,
            })
            .collect();
        DeltaFields { fields }
    }

    /// The local that says whether the field at `path` changed.
    pub(super) fn changed(&self, path: PathId) -> Name<'a> {
        self.fields.iter().find(|(field, ..)| *field == path).map(|(.., changed)| *changed).expect("a delta field")
    }

    fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }
}

/// `local Kept = table[key]; local Previous = Kept and Kept.Event`.
fn previous<'a>(emitter: &Emitter<'_, 'a>, table: Piece, key: ExprId, event: &'a str) -> Block<'a> {
    let ast = emitter.ast;
    let kept = ast.fixed("Kept");
    vec![
        local(Name::Fixed("Kept"), ast.index(emitter.piece(table), key)),
        Stmt::Local(
            Name::Fixed("Previous"),
            Some("{ [string]: any }?".into()),
            Some(ast.binary(BinOp::And, kept, ast.field(kept, event))),
        ),
    ]
}

/// Keeps `values` as the event's last: the table under `key`, made the first time, holds them.
fn keep<'a>(
    emitter: &Emitter<'_, 'a>,
    table: Piece,
    key: ExprId,
    event: &'a str,
    values: impl IntoIterator<Item = (&'a str, ExprId)>,
) -> Block<'a> {
    let ast = emitter.ast;
    let (kept, previous, saved) = (ast.fixed("Kept"), ast.fixed("Previous"), ast.fixed("Saved"));
    let empty = || ast.table(Vec::new(), TableStyle::OneLine);
    let made = vec![
        when(ast.eq(kept, ast.nil()), vec![assign(kept, empty()), assign(ast.index(emitter.piece(table), key), kept)]),
        assign(ast.field(kept, event), saved),
    ];
    // Into a local that is never nil, which Luau's type checker follows where `Previous`,
    // set inside the `if`, would still be optional.
    let mut out = vec![
        Stmt::Local(Name::Fixed("Saved"), Some("{ [string]: any }".into()), Some(ast.or(previous, empty()))),
        when(ast.eq(previous, ast.nil()), made),
    ];
    out.extend(values.into_iter().map(|(field, value)| assign(ast.field(saved, field), value)));
    out
}

impl<'a> Writer<'_, '_, 'a> {
    /// Finds what the stream last sent of the event, and whether each field changed since.
    pub(super) fn delta_start(&self, fields: &DeltaFields<'a>) -> Block<'a> {
        if fields.is_empty() {
            return Vec::new();
        }
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let mut out = previous(emitter, Piece::DeltaSent, self.stream(), self.event);
        let previous = ast.fixed("Previous");
        for &(path, field, changed) in &fields.fields {
            let differs = ast.ne(ast.field(previous, field), emitter.read(path));
            out.push(local(changed, ast.binary(BinOp::Or, ast.eq(previous, ast.nil()), differs)));
        }
        out
    }

    /// Keeps what the message sent, once it is written.
    pub(super) fn delta_end(&self, fields: &DeltaFields<'a>) -> Block<'a> {
        if fields.is_empty() {
            return Vec::new();
        }
        let emitter = self.emitter;
        let values = fields.fields.iter().map(|&(path, field, _)| (field, emitter.read(path)));
        keep(emitter, Piece::DeltaSent, self.stream(), self.event, values)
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

    /// Finds what the sender's last message of the event held.
    pub(super) fn delta_start(&self, event: &'a str) -> Block<'a> {
        previous(self.emitter, Piece::DeltaKept, self.delta_key(), event)
    }

    /// The statements that give a field left out its last value: refusing the frame when there
    /// is none.
    pub(super) fn kept_value(&self, field: &'a str, value: Name<'a>) -> Block<'a> {
        let ast = self.emitter.ast;
        let previous = ast.fixed("Previous");
        vec![
            when(ast.eq(previous, ast.nil()), vec![self.refuse()]),
            assign(ast.name(value), ast.field(previous, field)),
        ]
    }

    /// Keeps the message's values of the fields it may leave out, before its handler runs.
    pub(super) fn delta_end(&self, event: &'a str, values: Vec<(&'a str, ExprId)>) -> Block<'a> {
        keep(self.emitter, Piece::DeltaKept, self.delta_key(), event, values)
    }
}
