//! Delta events (`@delta`): each field that compares by value is sent only when it differs
//! from what the event's last message on the same stream held. Its `Changed` flag says
//! whether it was sent, as an optional's presence flag does, and a receiver that did not get
//! it keeps the value it had.
//!
//! Each side keeps the last values: a writer in `DELTA_SENT`, by stream, and a reader in
//! `DELTA_KEPT`, by sender. A stream goes to one receiver and frames arrive in order, over the
//! reliable remote only, so the two agree. A writer with nothing kept sends every field, and a
//! reader refuses a message that leaves out a field it holds nothing for.
//!
//! A list of values (`Schema::delta_lists`) is compared item by item. When it has the same
//! count as the last one sent and its items take more than one bit, it may be sent by item
//! (`LeafKind::ByItem`): one word of flags for each `FLAG_WORD` items, a flag set for each item
//! that changed, then only the changed items. The writer sends by item only when that takes
//! fewer bits than sending every item, counting each item at its minimum size, and builds the
//! flag words while comparing, in `DELTA_WORDS`. The receiver starts from its kept copy and
//! reads only the flagged items. Both sides keep a copy, since the game may change the list it
//! sent and a handler the one it was given.

use super::HeadCheck;
use super::read::{ReadContext, Reader, Start};
use super::write::{Context, Writer};
use crate::codegen::emitter::{Binding, Emitter};
use crate::codegen::pieces::Piece;
use crate::layout::{Encoding, Layout, LeafKind, NodeId, PathId, Tail};
use crate::luau::builtins::{BAND, COUNTRZ, LSHIFT, MIN, TABLE_CLONE};
use crate::luau::{Ast, BinOp, Block, ExprId, Name, Stmt, TableStyle, assign, increase, local, typed_local, when};
use crate::schema::Side;

/// The items a word of a by-item list's flags covers. `AppendBits` shifts a word up to 7 bits
/// into the 32 it writes, and `Peek` holds 25 bits past the cursor; 24 is within both limits.
///
/// Measured: a 32-item `u16` list with 2 changed wrote in 0.95 us and read in 0.50 interpreted
/// (0.31 and 0.19 native), against 2.2 and 1.4 (0.62 and 0.33) with a flag before each item.
const FLAG_WORD: u32 = 24;

/// The words of flags of a by-item list of `total` items, one loop turn each: `word` counts
/// from 0, and `first` is the number of items before the word's first item.
fn each_word<'a>(ast: &Ast<'a>, word: Name<'a>, first: Name<'a>, total: ExprId, body: Block<'a>) -> Stmt<'a> {
    let last_word = ast.floor_div(ast.sub(total, ast.number(1)), ast.number(FLAG_WORD));
    let mut turn = vec![local(first, ast.mul(ast.name(word), ast.number(FLAG_WORD)))];
    turn.extend(body);
    Stmt::For { variable: word, from: ast.number(0), to: last_word, body: turn }
}

/// The items word `first` covers: `math.min(FLAG_WORD, total - first)`.
fn word_items<'a>(ast: &Ast<'a>, first: Name<'a>, total: ExprId) -> ExprId {
    ast.invoke(MIN, [ast.number(FLAG_WORD), ast.sub(total, ast.name(first))])
}

/// Each item a word of flags `flags` sets, lowest first: `place` is the item's index in the
/// word, from 0, and the word is cleared as it goes.
fn each_flagged<'a>(ast: &Ast<'a>, flags: Name<'a>, place: Name<'a>, body: Block<'a>) -> Stmt<'a> {
    let mut turn = vec![
        local(place, ast.invoke(COUNTRZ, [ast.name(flags)])),
        assign(ast.name(flags), ast.invoke(BAND, [ast.name(flags), ast.sub(ast.name(flags), ast.number(1))])),
    ];
    turn.extend(body);
    Stmt::While { condition: ast.ne(ast.name(flags), ast.number(0)), body: turn }
}

/// A field a delta event may leave out: one of the optional tails of its event's node.
#[derive(Clone, Copy)]
pub(super) struct DeltaField<'a> {
    /// The field's place among the tails of its event's node.
    tail: usize,
    path: PathId,
    /// The node of the field's value.
    node: NodeId,
    name: &'a str,
}

/// The element node of the delta list whose field's node is `node`.
fn list_element(layout: &Layout, node: NodeId) -> NodeId {
    let [Tail::Array { element, .. }] = *layout.tails(node) else { panic!("a delta list's node holds the list") };
    element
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
        if let Tail::Optional { path, node, delta: true, .. } = *tail {
            fields.push(DeltaField { tail: index, path, node, name: field_name(layout, path) });
        }
    }
    fields
}

impl DeltaField<'_> {
    /// Whether the field is a list, compared item by item: its node holds only the list.
    fn is_list(&self, layout: &Layout) -> bool {
        matches!(layout.tails(self.node), [Tail::Array { .. }])
    }

    /// Whether the field is a list that may be sent by item: its node holds a `ByItem` flag.
    fn goes_by_item(&self, layout: &Layout) -> bool {
        layout.leaves(self.node).iter().any(|leaf| leaf.kind == LeafKind::ByItem)
    }
}

/// A delta field as its writer holds it, with the local that says whether it changed since the
/// stream's last message of the event, and the local holding what is compared and kept.
struct ChangedField<'a> {
    field: DeltaField<'a>,
    changed: Name<'a>,
    compared: Name<'a>,
    list: Option<ListDelta<'a>>,
}

/// The locals of a delta list's writer: `previous` holds the list the stream last sent, nil when
/// there is none, and `by_item` the locals for sending by item, if the list may be.
#[derive(Clone, Copy)]
pub(super) struct ListDelta<'a> {
    pub(super) by_item: Option<ByItem<'a>>,
    pub(super) previous: Name<'a>,
}

/// The locals of a delta list that may be sent by item: whether it is, how many words of
/// `DELTA_WORDS` the event's lists before it took, and `words`, which counts the words the
/// event's lists have taken so far and is shared by all its lists that may go by item.
#[derive(Clone, Copy)]
pub(super) struct ByItem<'a> {
    pub(super) flag: Name<'a>,
    pub(super) words_before: Name<'a>,
    words: Name<'a>,
}

/// The fields a delta event's writer may leave out: none when it is not a delta event.
pub(super) struct DeltaFields<'a> {
    fields: Vec<ChangedField<'a>>,
}

impl<'a> DeltaFields<'a> {
    /// The fields of the event whose node is `node`, each with a new local.
    pub(super) fn of(emitter: &Emitter<'_, 'a>, node: NodeId) -> DeltaFields<'a> {
        let layout = emitter.layout;
        let fields = delta_fields(layout, node);
        let words = if fields.iter().any(|field| field.goes_by_item(layout)) { Some(emitter.temp('C')) } else { None };
        let mut changed_fields = Vec::new();
        for field in fields {
            let mut list = None;
            if field.is_list(layout) {
                let mut by_item = None;
                if let Some(words) = words.filter(|_| field.goes_by_item(layout)) {
                    by_item = Some(ByItem { flag: emitter.temp('Y'), words_before: emitter.temp('D'), words });
                }
                list = Some(ListDelta { by_item, previous: emitter.temp('P') });
            }
            changed_fields.push(ChangedField { field, changed: emitter.temp('D'), compared: emitter.temp('K'), list });
        }
        DeltaFields { fields: changed_fields }
    }

    /// The field at `path`.
    fn field_at(&self, path: PathId) -> Option<&ChangedField<'a>> {
        self.fields.iter().find(|delta| delta.field.path == path)
    }

    /// The word counter shared by the event's lists that may go by item, if it has one.
    fn words(&self) -> Option<Name<'a>> {
        self.fields.iter().find_map(|delta| delta.list?.by_item).map(|by_item| by_item.words)
    }

    /// The local that says whether the delta field at `path` changed.
    pub(super) fn changed(&self, path: PathId) -> Name<'a> {
        let found = self.field_at(path);
        found.expect("only a delta field's tail and its Changed flag ask, and `of` gave each a local").changed
    }

    /// The locals of the delta list at `path`, if it is one.
    pub(super) fn list(&self, path: PathId) -> Option<ListDelta<'a>> {
        self.field_at(path).and_then(|delta| delta.list)
    }

    /// The local that says whether the delta list at `path` is sent by item.
    pub(super) fn by_item(&self, path: PathId) -> Name<'a> {
        let list = self.list(path).and_then(|list| list.by_item);
        list.expect("only a delta list's ByItem flag asks, and `of` gave each such list a local").flag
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
        typed_local(Name::Fixed("Kept"), "{ [string]: { [string]: any } }", ast.index(emitter.piece(table), key)),
        typed_local(
            Name::Fixed("Previous"),
            "{ [string]: any }?",
            ast.binary(BinOp::And, kept, ast.field(kept, event_name)),
        ),
    ]
}

/// Stores `values` as the event's last message: creates the record under `key` the first time,
/// then sets each field.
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
        typed_local(Name::Fixed("Saved"), "{ [string]: any }", ast.or(previous, empty())),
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
        out.extend(self.delta.words().map(|words| local(words, ast.number(0))));
        let previous = ast.fixed("Previous");
        for &ChangedField { field, changed, compared, list } in &self.delta.fields {
            out.push(local(compared, self.compared(field)));
            if let Some(list) = list {
                out.extend(self.list_changes(field, changed, compared, list));
                continue;
            }
            let differs = ast.ne(ast.field(previous, field.name), ast.name(compared));
            out.push(local(changed, ast.binary(BinOp::Or, ast.eq(previous, ast.nil()), differs)));
        }
        out
    }

    /// Sets `changed` for the delta list `compared` and, when it may go by item, `by_item`. By
    /// item needs the same count as the list last sent, and the flags plus the changed items
    /// must take fewer bits than every item: `count < unchanged * item bits`.
    fn list_changes(
        &self,
        field: DeltaField<'a>,
        changed: Name<'a>,
        compared: Name<'a>,
        list: ListDelta<'a>,
    ) -> Block<'a> {
        let ast = self.emitter.ast;
        let previous = ast.fixed("Previous");
        let last = ast.binary(BinOp::And, previous, ast.field(previous, field.name));
        let count = ast.length(ast.name(compared));
        let kept = ast.name(list.previous);
        let boolean = |name, value| typed_local(name, "boolean", value);
        let mut out = vec![typed_local(list.previous, "{ any }?", last), boolean(changed, ast.boolean(true))];
        let found = match list.by_item {
            Some(by_item) => {
                out.push(boolean(by_item.flag, ast.boolean(false)));
                out.push(local(by_item.words_before, ast.name(by_item.words)));
                self.flag_changes(field, changed, compared, list.previous, by_item.flag, by_item.words)
            }
            None => self.count_changes(changed, compared, list.previous),
        };
        out.push(when(ast.binary(BinOp::And, ast.ne(kept, ast.nil()), ast.eq(ast.length(kept), count)), found));
        out
    }

    /// Whether the list `compared` differs from `previous`, of the same count, at any place.
    fn count_changes(&self, changed: Name<'a>, compared: Name<'a>, previous: Name<'a>) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let (same, position) = (emitter.temp('S'), emitter.temp('I'));
        let count = ast.length(ast.name(compared));
        let at = |list: Name<'a>| ast.index(ast.name(list), ast.name(position));
        let compare = Stmt::For {
            variable: position,
            from: ast.number(1),
            to: count,
            body: vec![when(ast.eq(at(compared), at(previous)), vec![increase(ast.name(same), ast.number(1))])],
        };
        vec![local(same, ast.number(0)), compare, assign(ast.name(changed), ast.lt(ast.name(same), count))]
    }

    /// Compares the list `compared` with `previous`, of the same count, one word of flags at a
    /// time. Each word is kept in `DELTA_WORDS` after the `words` before it. Then it sets
    /// `changed`, and `by_item` when sending by item takes fewer bits.
    fn flag_changes(
        &self,
        field: DeltaField<'a>,
        changed: Name<'a>,
        compared: Name<'a>,
        previous: Name<'a>,
        by_item: Name<'a>,
        words: Name<'a>,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let (total, differing) = (emitter.temp('C'), emitter.temp('H'));
        let (word, first, flags, place) = (emitter.temp('Q'), emitter.temp('B'), emitter.temp('F'), emitter.temp('J'));
        let at = |list: Name<'a>| ast.index(ast.name(list), ast.add(ast.name(first), ast.name(place)));
        let mark = vec![
            increase(ast.name(flags), ast.invoke(LSHIFT, [ast.number(1), ast.sub(ast.name(place), ast.number(1))])),
            increase(ast.name(differing), ast.number(1)),
        ];
        let compare = Stmt::For {
            variable: place,
            from: ast.number(1),
            to: word_items(ast, first, ast.name(total)),
            body: vec![when(ast.ne(at(compared), at(previous)), mark)],
        };
        let keep = vec![
            local(flags, ast.number(0)),
            compare,
            increase(ast.name(words), ast.number(1)),
            assign(ast.index(emitter.piece(Piece::DeltaWords), ast.name(words)), ast.name(flags)),
        ];
        let item_bits = emitter.layout.node(list_element(emitter.layout, field.node)).min_bits;
        let unchanged = ast.sub(ast.name(total), ast.name(differing));
        let worth = ast.gt(ast.mul(unchanged, ast.number(item_bits)), ast.name(total));
        vec![
            local(total, ast.length(ast.name(compared))),
            local(differing, ast.number(0)),
            each_word(ast, word, first, ast.name(total), keep),
            assign(ast.name(changed), ast.gt(ast.name(differing), ast.number(0))),
            assign(ast.name(by_item), ast.binary(BinOp::And, ast.name(changed), worth)),
        ]
    }

    /// Writes the delta list at `path`, of `total` items, by item: each word of flags
    /// `flag_changes` kept, after the event's lists' `words_before`, then the items it flags.
    /// The room for each word of flags is checked when the word is written, just as each item's
    /// room is checked when the item is.
    pub(super) fn write_changed_items(
        &self,
        path: PathId,
        element: NodeId,
        total: ExprId,
        words_before: Name<'a>,
        context: Context,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let (word, first, count, flags) = (emitter.temp('Q'), emitter.temp('B'), emitter.temp('N'), emitter.temp('F'));
        let (place, item) = (emitter.temp('J'), emitter.temp('X'));
        emitter.bind(emitter.layout.node(element).base, Binding::Local(item));
        let stored = ast.add(ast.add(ast.name(words_before), ast.name(word)), ast.number(1));
        let position = ast.add(ast.add(ast.name(first), ast.name(place)), ast.number(1));
        let mut write_item = vec![local(item, ast.index(emitter.read(path), position))];
        write_item.extend(self.write_node(element, Context { aligned: false, ..context }, HeadCheck::Needed));
        let append = emitter.call(Piece::AppendBits, [self.stream(), self.cursor(), ast.name(flags), ast.name(count)]);
        let body = vec![
            local(count, word_items(ast, first, total)),
            local(flags, ast.index(emitter.piece(Piece::DeltaWords), stored)),
            self.check_room(ast.name(count)),
            assign(self.cursor(), append),
            each_flagged(ast, flags, place, write_item),
        ];
        vec![each_word(ast, word, first, total, body)]
    }

    /// What a delta field is compared by: a float as the step it is sent as, so a change too
    /// small to reach the receiver sends nothing; anything else as it is.
    fn compared(&self, field: DeltaField<'a>) -> ExprId {
        let layout = self.emitter.layout;
        let value = self.emitter.read(field.path);
        match (layout.leaves(field.node), layout.tails(field.node)) {
            ([leaf], []) => match leaf.kind {
                LeafKind::Value(Encoding::Float { min, step, steps }) => self.stored_float(min, step, steps, value),
                _ => value,
            },
            _ => value,
        }
    }

    /// Keeps what the message sent, once it is written.
    pub(super) fn delta_end(&self) -> Block<'a> {
        if self.delta.is_empty() {
            return Vec::new();
        }
        let ast = self.emitter.ast;
        // A list is kept as a copy when it changed, and as the copy kept before when not.
        let values = self.delta.fields.iter().map(|delta| {
            let value = match delta.list {
                Some(list) => ast.if_else(
                    ast.name(delta.changed),
                    ast.invoke(TABLE_CLONE, [ast.name(delta.compared)]),
                    ast.name(list.previous),
                ),
                None => ast.name(delta.compared),
            };
            (delta.field.name, value)
        });
        keep(self.emitter, Piece::DeltaSent, self.stream(), self.event_name, values)
    }
}

impl<'a> Reader<'_, '_, 'a> {
    /// What a delta event's last values are kept under: its sender on the server, and the single
    /// key `true` on a client.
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

    /// Sets `value` to the last value kept for the delta field at `path`, which the message left
    /// out; refuses the frame if nothing is kept.
    pub(super) fn kept_value(&self, path: PathId, value: Name<'a>) -> Block<'a> {
        let ast = self.emitter.ast;
        let previous = ast.fixed("Previous");
        vec![
            when(ast.eq(previous, ast.nil()), vec![self.refuse()]),
            assign(ast.name(value), ast.field(previous, field_name(self.emitter.layout, path))),
        ]
    }

    /// Keeps the message's values of `fields`, read into the event's tail locals `tails`, before
    /// its handler runs. A list is kept as a copy. Nothing when `fields` is empty.
    pub(super) fn delta_end(&self, event_name: &'a str, fields: &[DeltaField<'a>], tails: &[Name<'a>]) -> Block<'a> {
        if fields.is_empty() {
            return Vec::new();
        }
        let (layout, ast) = (self.emitter.layout, self.emitter.ast);
        let mut values = Vec::new();
        for field in fields {
            let value = ast.name(tails[field.tail]);
            let kept = if field.is_list(layout) { ast.invoke(TABLE_CLONE, [value]) } else { value };
            values.push((field.name, kept));
        }
        keep(self.emitter, Piece::DeltaKept, self.delta_key(), event_name, values)
    }

    /// Reads the delta list at `path`, of `total` items, by item into the local `list`: refuses
    /// the frame unless the sender's last message left a list of `total` items, then starts
    /// from a copy of it and reads each word of flags and the items it flags.
    pub(super) fn read_changed_items(
        &self,
        context: ReadContext<'a>,
        path: PathId,
        element: NodeId,
        total: ExprId,
        list: Name<'a>,
        out: &mut Block<'a>,
    ) {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let previous = ast.fixed("Previous");
        let last = emitter.temp('P');
        let field = ast.field(previous, field_name(emitter.layout, path));
        let value = ast.binary(BinOp::And, previous, field);
        out.push(typed_local(last, "{ any }?", value));
        let kept = ast.cast(ast.name(last), "{ any }");
        let missing = ast.binary(BinOp::Or, ast.eq(ast.name(last), ast.nil()), ast.ne(ast.length(kept), total));
        out.push(when(missing, vec![self.refuse()]));
        out.push(assign(ast.name(list), ast.invoke(TABLE_CLONE, [kept])));
        let (word, first, count, flags) = (emitter.temp('Q'), emitter.temp('B'), emitter.temp('N'), emitter.temp('F'));
        let place = emitter.temp('J');
        let mut read_item = Vec::new();
        let item = ReadContext { start: Start::Bit, ..context };
        let read = self.node_read(item, element, HeadCheck::Needed, None, &mut read_item);
        let position = ast.add(ast.add(ast.name(first), ast.name(place)), ast.number(1));
        read_item.push(assign(ast.index(ast.name(list), position), read));
        let peeked = emitter.call(Piece::Peek, [self.source(), self.cursor()]);
        let mask = ast.sub(ast.invoke(LSHIFT, [ast.number(1), ast.name(count)]), ast.number(1));
        let body = vec![
            local(count, word_items(ast, first, total)),
            when(ast.gt(ast.add(self.cursor(), ast.name(count)), self.bit_limit()), vec![self.refuse()]),
            local(flags, ast.invoke(BAND, [peeked, mask])),
            increase(self.cursor(), ast.name(count)),
            each_flagged(ast, flags, place, read_item),
        ];
        out.push(each_word(ast, word, first, total, body));
    }
}
