//! Sorted lists (`@sorted`), and the check for repeats in a distinct list that is not sorted
//! (`@distinct`).
//!
//! A sorted list of ints is sent as its first item, then an order `k` in `SORTED_K_BITS`, then
//! each gap to the next item as an Exp-Golomb code of order `k`; a distinct one sends each gap
//! less 1, since no gap is 0. The writer takes `k` as the floor of the log of the mean gap, at
//! least 1, from the first and last items alone, so the codes of gaps near the mean are short.
//! Where a reader checks values (`checks_values`), it refuses a gap below 0 or one that takes an
//! item past the list's range, so a list cannot arrive out of order or with repeats where they
//! are ruled out.

use super::BITS_PAST_CURSOR;
use super::read::Reader;
use super::write::{Context, Writer};
use crate::codegen::pieces::Piece;
use crate::layout::{Codec, Layout, LeafKind, MAX_SORTED_K, NodeId, PathId, SORTED_K_BITS, bits_for, mask};
use crate::luau::builtins::{BAND, COUNTLZ, LSHIFT, MAX, MIN, RSHIFT, TABLE_CREATE};
use crate::luau::{
    BinOp, Block, Declaration, ExprId, Name, Stmt, TableStyle, assign, increase, local, typed_local, when,
};

/// Whether the item of a distinct list, or the key of a map, of `element` is a float. A float may
/// be NaN: a table cannot hold it as a key, and `==` finds it equal to nothing, so a NaN is never
/// a repeat.
pub(super) fn is_float_key(layout: &Layout, element: NodeId) -> bool {
    let float = |kind| matches!(kind, LeafKind::Value(Codec::F32 | Codec::F64 { .. }));
    matches!(layout.leaves(element).first(), Some(leaf) if float(leaf.kind))
}

/// The range of a sorted list's items, from its element's only leaf, an int: `min` to
/// `min + span`. The first item is sent less `min`, in `bits`.
struct ItemRange {
    min: i64,
    span: u64,
    bits: u32,
}

impl ItemRange {
    fn of(layout: &Layout, element: NodeId) -> ItemRange {
        let [leaf] = layout.leaves(element) else { panic!("a sorted list's element is one int") };
        let LeafKind::Value(Codec::Int { min, span, .. }) = leaf.kind else { panic!("a sorted list holds ints") };
        ItemRange { min, span, bits: bits_for(span) }
    }
}

impl<'a> Writer<'_, '_, 'a> {
    /// Appends the first item, of `bits`, then the order, in as few writes as fit.
    fn append_head(&self, first: ExprId, order: ExprId, bits: u32) -> Block<'a> {
        let ast = self.emitter.ast;
        let append = |value: ExprId, width: u32| {
            assign(
                self.cursor(),
                self.emitter.call(Piece::AppendBits, [self.stream(), self.cursor(), value, ast.number(width)]),
            )
        };
        if bits + SORTED_K_BITS <= BITS_PAST_CURSOR {
            let joined = ast.add(first, ast.mul(order, ast.number(f64::from(1u32 << bits))));
            return vec![append(joined, bits + SORTED_K_BITS)];
        }
        let high = ast.invoke(RSHIFT, [first, ast.number(16)]);
        let joined = ast.add(high, ast.mul(order, ast.number(f64::from(1u32 << (bits - 16)))));
        vec![append(ast.invoke(BAND, [first, ast.hex(0xFFFF)]), 16), append(joined, bits - 16 + SORTED_K_BITS)]
    }

    /// Writes a sorted list of `total` items, raising an error on an item out of order or out
    /// of range.
    pub(super) fn write_sorted(
        &self,
        path: PathId,
        element: NodeId,
        distinct: bool,
        total: ExprId,
        context: Context,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let ItemRange { min, span, bits } = ItemRange::of(emitter.layout, element);
        let list = emitter.temp('L');
        let (previous, order, position, value, gap) =
            (emitter.temp('P'), emitter.temp('K'), emitter.temp('I'), emitter.temp('V'), emitter.temp('G'));
        let (shifted, top) = (emitter.temp('H'), emitter.temp('N'));
        // Dividing by 1 floors an item that is not a whole number.
        let item = |at: ExprId| ast.floor_div(ast.minus(ast.index(ast.name(list), at), min as f64), ast.number(1));
        let within = |low: ExprId, high: ExprId| {
            ast.binary(BinOp::And, ast.le(ast.number(0), low), ast.le(high, ast.number(span as f64)))
        };
        let between = if distinct { "above" } else { "at least" };
        let message = format!(
            "Courier: {} must be sorted, each item {between} the one before, within {min}..{}",
            self.place(context, path),
            min + span as i64
        );
        let fail = || vec![self.fail(message.clone())];

        // The mean gap, from the first and last items, sets the order: its log, but at least 1,
        // because `ReadCoded` takes the low bits with `bit32.extract`, which refuses a width of 0.
        let last = ast.invoke(MIN, [ast.number(span as f64), ast.invoke(MAX, [ast.number(0), item(total)])]);
        let spread = ast.sub(last, ast.name(previous));
        let mean = ast.floor_div(spread, ast.invoke(MAX, [ast.number(1), ast.sub(total, ast.number(1))]));
        let mean = if distinct { ast.sub(mean, ast.number(1)) } else { mean };
        let log = ast.sub(ast.number(31), ast.invoke(COUNTLZ, [ast.invoke(MAX, [ast.number(0), mean])]));

        let mut body = vec![
            local(list, emitter.read(path)),
            local(previous, item(ast.number(1))),
            when(ast.not(within(ast.name(previous), ast.name(previous))), fail()),
            local(order, ast.invoke(MAX, [ast.number(1), log])),
            self.room(Some(ast.number(bits + SORTED_K_BITS))),
        ];
        body.extend(self.append_head(ast.name(previous), ast.name(order), bits));

        let gap_value = ast.sub(ast.name(value), ast.name(previous));
        let gap_value = if distinct { ast.sub(gap_value, ast.number(1)) } else { gap_value };
        // An Exp-Golomb code of order `order` takes `2 * top - order + 1` bits, where `top` is the
        // highest set bit of `gap + 2^order`.
        let length = ast.add(ast.sub(ast.add(ast.name(top), ast.name(top)), ast.name(order)), ast.number(1));
        let write = emitter.call(Piece::WriteCoded, [self.stream(), self.cursor(), ast.name(gap), ast.name(order)]);
        let each = vec![
            local(value, item(ast.name(position))),
            local(gap, gap_value),
            when(ast.not(within(ast.name(gap), ast.name(value))), fail()),
            local(shifted, ast.add(ast.name(gap), ast.invoke(LSHIFT, [ast.number(1), ast.name(order)]))),
            local(top, ast.sub(ast.number(31), ast.invoke(COUNTLZ, [ast.name(shifted)]))),
            self.room(Some(length)),
            assign(self.cursor(), write),
            assign(ast.name(previous), ast.name(value)),
        ];
        body.push(Stmt::For { variable: position, from: ast.number(2), to: total, body: each });
        vec![when(ast.lt(ast.number(0), total), body)]
    }
}

impl<'a> Reader<'_, '_, 'a> {
    /// Reads a sorted list of `total` items into the local `list`, refusing one whose items
    /// leave the range or whose codes run past the bits: after each code where the reader checks
    /// values, else once after the last.
    pub(super) fn read_sorted(
        &self,
        element: NodeId,
        distinct: bool,
        total: ExprId,
        list: Name<'a>,
        out: &mut Block<'a>,
    ) {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let ItemRange { min, span, bits } = ItemRange::of(emitter.layout, element);
        let (previous, order, position, gap) =
            (emitter.temp('P'), emitter.temp('K'), emitter.temp('I'), emitter.temp('G'));
        let peek = |at: ExprId| self.emitter.call(Piece::Peek, [self.source(), at]);
        let first = if bits <= BITS_PAST_CURSOR {
            ast.invoke(BAND, [peek(self.cursor()), ast.hex(mask(bits))])
        } else {
            let high = ast.invoke(BAND, [peek(ast.add(self.cursor(), ast.number(16))), ast.hex(mask(bits - 16))]);
            ast.add(
                ast.invoke(BAND, [peek(self.cursor()), ast.hex(0xFFFF)]),
                ast.invoke(LSHIFT, [high, ast.number(16)]),
            )
        };
        let stored = |value: ExprId| ast.plus(value, min as f64);
        let next = if distinct { ast.add(ast.name(gap), ast.number(1)) } else { ast.name(gap) };
        let bad = ast.binary(
            BinOp::Or,
            ast.binary(
                BinOp::Or,
                ast.lt(ast.name(gap), ast.number(0)),
                ast.gt(ast.name(previous), ast.number(span as f64)),
            ),
            ast.gt(self.cursor(), self.bit_limit()),
        );
        let mut each = vec![
            Stmt::Declare(vec![Declaration::untyped(gap)]),
            Stmt::Assign(
                vec![ast.name(gap), self.cursor()],
                vec![emitter.call(Piece::ReadCoded, [self.source(), self.cursor(), ast.name(order)])],
            ),
            assign(ast.name(previous), ast.add(ast.name(previous), next)),
        ];
        if self.checks_values() {
            each.push(when(bad, vec![self.refuse()]));
        }
        each.push(assign(ast.index(ast.name(list), ast.name(position)), stored(ast.name(previous))));
        // A bit at least for each gap after the first item and the order.
        let least = ast.add(total, ast.number(f64::from(bits + SORTED_K_BITS - 1)));
        let order_bad = ast.binary(
            BinOp::Or,
            ast.lt(ast.name(order), ast.number(1)),
            ast.gt(ast.name(order), ast.number(MAX_SORTED_K)),
        );
        let head_bad = ast.binary(BinOp::Or, ast.gt(ast.name(previous), ast.number(span as f64)), order_bad);
        // Checked before the table is made, so a short frame cannot make the server allocate.
        let too_many = ast.binary(BinOp::And, ast.lt(ast.number(0), total), ast.gt(least, self.room()));
        out.push(when(too_many, vec![self.refuse()]));
        let mut body = vec![
            local(previous, first),
            increase(self.cursor(), ast.number(bits)),
            local(order, ast.invoke(BAND, [peek(self.cursor()), ast.number(mask(SORTED_K_BITS) as f64)])),
            increase(self.cursor(), ast.number(SORTED_K_BITS)),
        ];
        if self.checks_values() {
            body.push(when(head_bad, vec![self.refuse()]));
        }
        body.push(assign(ast.index(ast.name(list), ast.number(1)), stored(ast.name(previous))));
        body.push(Stmt::For { variable: position, from: ast.number(2), to: total, body: each });
        if !self.checks_values() {
            body.push(when(ast.gt(self.cursor(), self.bit_limit()), vec![self.refuse()]));
        }
        out.push(local(list, ast.cast(ast.invoke(TABLE_CREATE, [total]), "any")));
        out.push(when(ast.lt(ast.number(0), total), body));
    }

    /// Refuses a list with two equal items. A NaN item is passed over.
    pub(super) fn refuse_repeats(&self, element: NodeId, list: Name<'a>, total: ExprId) -> Stmt<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let (seen, position, value) = (emitter.temp('S'), emitter.temp('I'), emitter.temp('V'));
        let check = vec![
            when(ast.index(ast.name(seen), ast.name(value)), vec![self.refuse()]),
            assign(ast.index(ast.name(seen), ast.name(value)), ast.boolean(true)),
        ];
        let mut each = vec![local(value, ast.index(ast.name(list), ast.name(position)))];
        if is_float_key(emitter.layout, element) {
            each.push(when(ast.eq(ast.name(value), ast.name(value)), check));
        } else {
            each.extend(check);
        }
        Stmt::Do(vec![
            typed_local(seen, "{ [any]: boolean }", ast.table(Vec::new(), TableStyle::OneLine)),
            Stmt::For { variable: position, from: ast.number(1), to: total, body: each },
        ])
    }
}
