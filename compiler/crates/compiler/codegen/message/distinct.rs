//! Distinct lists (`@distinct`) that are not sorted: the check that no item is held twice. A
//! writer raises an error when its list holds a repeat; a reader that checks values refuses the
//! frame. A sorted list rules repeats out by its order instead (`sorted.rs`).

use super::read::Reader;
use super::write::{Context, Writer};
use crate::codegen::emitter::Emitter;
use crate::codegen::pieces::Piece;
use crate::layout::{Encoding, Layout, LeafKind, NodeId, PathId, Tail};
use crate::luau::builtins::{BUFFER_CREATE, BUFFER_FILL, READU8, WRITEU8};
use crate::luau::{ExprId, Name, Stmt, TableStyle, assign, local, typed_local, when, when_else};

/// Largest bounded-integer span (inclusive) that uses the flat epoch-stamped `SEEN_BYTES` buffer
/// instead of allocating a per-call hash table (`u16` has span 65535 -> 65536 bytes).
const MAX_EPOCH_SPAN: u64 = 65_535;

/// If `element` is a single bounded integer whose span fits in `SEEN_BYTES`, returns `(min, span)`.
fn bounded_int_range(layout: &Layout, element: NodeId) -> Option<(i64, u64)> {
    if !layout.tails(element).is_empty() {
        return None;
    }
    let [leaf] = layout.leaves(element) else { return None };
    match leaf.kind {
        LeafKind::Value(Encoding::Int { min, span, .. }) if span <= MAX_EPOCH_SPAN => Some((min, span)),
        _ => None,
    }
}

/// Whether `element`, the item of a distinct list or the key of a map, is a float. A float may be
/// NaN, which a table cannot hold as a key and which is not `==` to itself, so a NaN never
/// counts as a repeat.
pub(super) fn can_be_nan(layout: &Layout, element: NodeId) -> bool {
    let float = |kind| matches!(kind, LeafKind::Value(Encoding::F32 | Encoding::F64 { .. }));
    matches!(layout.leaves(element).first(), Some(leaf) if float(leaf.kind))
}

/// Epoch-stamped flat buffer repeat check for bounded integers (`0..=span`). Allocates lazily on
/// first use, clears only once every 255 calls, and performs two buffer ops per item with zero
/// table allocation or hashing.
fn epoch_repeat_check<'a>(
    emitter: &Emitter<'_, 'a>,
    span: u64,
    total: ExprId,
    key: impl FnOnce(ExprId) -> ExprId,
    on_repeat: Stmt<'a>,
) -> Stmt<'a> {
    let ast = emitter.ast;
    let size = ast.number((span + 1) as f64);
    let (seen, epoch, position, item) = (emitter.temp('S'), emitter.temp('E'), emitter.temp('I'), emitter.temp('V'));
    let seen_piece = emitter.piece(Piece::SeenBytes);
    let len_piece = emitter.piece(Piece::SeenLen);
    let epoch_piece = emitter.piece(Piece::SeenEpoch);
    let grow = vec![
        assign(ast.name(seen), ast.invoke(BUFFER_CREATE, [size])),
        assign(seen_piece, ast.name(seen)),
        assign(len_piece, size),
        assign(ast.name(epoch), ast.number(1)),
    ];
    let wrap = vec![
        ast.run(ast.invoke(BUFFER_FILL, [ast.name(seen), ast.number(0), ast.number(0), len_piece])),
        assign(ast.name(epoch), ast.number(1)),
    ];
    let body = vec![
        local(item, key(ast.name(position))),
        when(ast.eq(ast.invoke(READU8, [ast.name(seen), ast.name(item)]), ast.name(epoch)), vec![on_repeat]),
        ast.run(ast.invoke(WRITEU8, [ast.name(seen), ast.name(item), ast.name(epoch)])),
    ];
    when(
        ast.gt(total, ast.number(1)),
        vec![
            local(seen, seen_piece),
            local(epoch, ast.add(epoch_piece, ast.number(1))),
            when_else(ast.lt(len_piece, size), grow, vec![when(ast.eq(ast.name(epoch), ast.number(256)), wrap)]),
            assign(epoch_piece, ast.name(epoch)),
            Stmt::For { variable: position, from: ast.number(1), to: total, body },
        ],
    )
}

/// The loop over `total` items that runs `on_repeat` when an item's key was seen before, with the
/// table of keys seen so far. `key` makes an item's key from its position. An item that can be NaN
/// is passed over.
fn repeat_check<'a>(
    emitter: &Emitter<'_, 'a>,
    element: NodeId,
    total: ExprId,
    key: impl FnOnce(ExprId) -> ExprId,
    on_repeat: Stmt<'a>,
) -> Stmt<'a> {
    let ast = emitter.ast;
    let (seen, position, item) = (emitter.temp('S'), emitter.temp('I'), emitter.temp('V'));
    let key = key(ast.name(position));
    let check = vec![
        when(ast.index(ast.name(seen), ast.name(item)), vec![on_repeat]),
        assign(ast.index(ast.name(seen), ast.name(item)), ast.boolean(true)),
    ];
    let mut each = vec![local(item, key)];
    if can_be_nan(emitter.layout, element) {
        each.push(when(ast.eq(ast.name(item), ast.name(item)), check));
    } else {
        each.extend(check);
    }
    Stmt::Do(vec![
        typed_local(seen, "{ [any]: boolean }", ast.table(Vec::new(), TableStyle::OneLine)),
        Stmt::For { variable: position, from: ast.number(1), to: total, body: each },
    ])
}

impl<'a> Writer<'_, '_, 'a> {
    /// What an item of a distinct list is sent as, so that two items its reader would see as
    /// one have the same key: an int or float as the number it is stored as, an f32 as its
    /// bits (with -0 as 0, which a reader sees as equal), and a string as itself, since one
    /// longer than its most bytes has already raised an error.
    fn sent_key(&self, element: NodeId, item: ExprId) -> ExprId {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let layout = emitter.layout;
        if let [Tail::Bytes { .. }] = layout.tails(element) {
            return item;
        }
        let leaf = match layout.leaves(element) {
            [leaf] => leaf,
            // An f64 is two leaves, the words of the one number.
            [leaf, _] if matches!(leaf.kind, LeafKind::Value(Encoding::F64 { .. })) => leaf,
            _ => panic!("a distinct list's item is one value, an f64 or a string"),
        };
        let LeafKind::Value(encoding) = leaf.kind else { panic!("a distinct list's item has a value") };
        match encoding {
            Encoding::Int { min, span, wraps } => self.stored_int(min, span, wraps, item),
            Encoding::Float { min, step, steps } => self.stored_float(min, step, steps, item),
            Encoding::F32 => {
                let bits = emitter.call(Piece::FloatToBits32, [item]);
                ast.if_else(ast.eq(item, ast.number(0)), ast.number(0), bits)
            }
            // A table keys -0 and 0 as one, as a reader compares them.
            Encoding::F64 { .. } | Encoding::Bool | Encoding::Enum { .. } => item,
        }
    }

    /// Raises an error when the distinct list at `path` holds an item twice among the `total`
    /// it sends, as its reader sees them, since a server refuses such a list from a client,
    /// dropping the whole frame. It runs after the items are written, so an item's own error
    /// comes first.
    pub(super) fn fail_repeats(&self, path: PathId, element: NodeId, total: ExprId, context: Context) -> Stmt<'a> {
        let ast = self.emitter.ast;
        let message = format!("Courier: {} must hold no item twice", self.place(context, path));
        let key = |position| self.sent_key(element, ast.index(self.emitter.read(path), position));
        if let Some((_, span)) = bounded_int_range(self.emitter.layout, element) {
            return epoch_repeat_check(self.emitter, span, total, key, self.fail(message));
        }
        repeat_check(self.emitter, element, total, key, self.fail(message))
    }
}

impl<'a> Reader<'_, '_, 'a> {
    /// Refuses a list with two equal items.
    pub(super) fn refuse_repeats(&self, element: NodeId, list: Name<'a>, total: ExprId) -> Stmt<'a> {
        let ast = self.emitter.ast;
        if let Some((min, span)) = bounded_int_range(self.emitter.layout, element) {
            let key = |position| ast.minus(ast.index(ast.name(list), position), min as f64);
            return epoch_repeat_check(self.emitter, span, total, key, self.refuse());
        }
        let key = |position| ast.index(ast.name(list), position);
        repeat_check(self.emitter, element, total, key, self.refuse())
    }
}
