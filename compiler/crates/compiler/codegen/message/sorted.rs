//! Sorted lists (`@sorted`).
//!
//! A sorted list of ints is sent as its first item, then an order `k` in `SORTED_K_BITS`, then
//! each gap to the next item as an Exp-Golomb code of order `k`; a distinct one sends each gap
//! less 1, since no gap is 0. The writer takes `k` as the floor of the log of the mean gap, at
//! least 1, from the first and last items alone, so the codes of gaps near the mean are short.
//!
//! A distinct list whose last item less its first is below `MASK_BITS_PER_ITEM` bits for each
//! item after the first is sent as a bitmask instead: the order `MASK_ORDER`, then a bit for each
//! value from the first item's next up to the last item, set where the list holds it. The reader
//! takes set bits until it has the count, so the bits end at the last item.
//!
//! Where a reader checks values (`checks_values`), it refuses a gap below 0 or an item past the
//! list's range, so a list cannot arrive out of order or with repeats where they are ruled out.
//! Every reader refuses a bitmask that runs past the frame's bits.

use super::BITS_PAST_CURSOR;
use super::read::Reader;
use super::write::{Context, Writer};
use crate::codegen::pieces::Piece;
use crate::layout::{
    Encoding, Layout, LeafKind, MASK_ORDER, MAX_SORTED_K, NodeId, PathId, SORTED_K_BITS, bits_for, mask,
};
use crate::luau::builtins::{BAND, BOR, COUNTLZ, COUNTRZ, EXTRACT, FLOOR, LSHIFT, MAX, MIN, RSHIFT, TABLE_CREATE};
use crate::luau::{Ast, BinOp, Block, Declaration, ExprId, Name, Stmt, assign, increase, local, when, when_else};

/// A distinct list goes as a bitmask when its last item less its first is below this many bits
/// for each item after the first, as gaps then take at least about as many.
///
/// Measured on random sets of 2 to 600 items in ranges of 16 to 65,536 values: sending the
/// smaller of the two each time, this rule sends 0.03% more bits than that on uniform sets and
/// 0.6% more on clustered ones; gaps alone send 5% more. A bitmask of a 0..255 set half full
/// writes in 3.1 us interpreted against 16.5 for its gaps (1.1 against 3.2 natively).
const MASK_BITS_PER_ITEM: u32 = 3;

/// The bits of a bitmask written or read at once: `AppendBits` takes a value of up to 25 bits
/// and `Peek` holds 25 past the cursor.
const MASK_WORD: u32 = 24;

/// The range of a sorted list's items, from its element's only leaf, an int: `min` to
/// `min + span`. The first item is sent less `min`, in `bits`.
#[derive(Clone, Copy)]
struct ItemRange {
    min: i64,
    span: u64,
    bits: u32,
}

/// The shared locals and bounds of a sorted list being written or read.
#[derive(Clone, Copy)]
struct SortedList<'a> {
    list: Name<'a>,
    previous: Name<'a>,
    total: ExprId,
    distinct: bool,
    range: ItemRange,
}

impl ItemRange {
    fn of(layout: &Layout, element: NodeId) -> ItemRange {
        let [leaf] = layout.leaves(element) else { panic!("a sorted list's element is one int") };
        let LeafKind::Value(Encoding::Int { min, span, .. }) = leaf.kind else { panic!("a sorted list holds ints") };
        ItemRange { min, span, bits: bits_for(span) }
    }
}

/// The item of `list` at `at`, less `min`, floored to a whole number.
fn item_at<'a>(ast: &Ast<'a>, list: Name<'a>, at: ExprId, min: i64) -> ExprId {
    ast.invoke(FLOOR, [ast.minus(ast.index(ast.name(list), at), min as f64)])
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
        vec![append(ast.invoke(BAND, [first, ast.hex(0xffff)]), 16), append(joined, bits - 16 + SORTED_K_BITS)]
    }

    /// Writes a sorted list of `total` items, raising an error on an item out of order or out
    /// of range: as gaps, or for a distinct list that is dense enough, as a bitmask.
    pub(super) fn write_sorted(
        &self,
        path: PathId,
        element: NodeId,
        distinct: bool,
        total: ExprId,
        context: Context,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let range = ItemRange::of(emitter.layout, element);
        let ItemRange { min, span, bits } = range;
        let list = emitter.temp('L');
        let (previous, last, spread, order) =
            (emitter.temp('P'), emitter.temp('N'), emitter.temp('D'), emitter.temp('K'));
        let sorted = SortedList { list, previous, total, distinct, range };
        let item = |at: ExprId| item_at(ast, list, at, min);
        let between = if distinct { "above" } else { "at least" };
        let message = format!(
            "Courier: {} must be sorted, each item {between} the one before, within {min}..{}",
            self.place(context, path),
            min + span as i64
        );
        let fail = || vec![self.fail(message.clone())];
        let first_within = ast.binary(
            BinOp::And,
            ast.le(ast.number(0), ast.name(previous)),
            ast.le(ast.name(previous), ast.number(span as f64)),
        );

        // The mean gap, from the first and last items, sets the order: its log, but at least 1,
        // because `ReadCoded` takes the low bits with `bit32.extract`, which refuses a width of 0.
        let mean = ast.floor_div(ast.name(spread), ast.invoke(MAX, [ast.number(1), ast.sub(total, ast.number(1))]));
        let mean = if distinct { ast.sub(mean, ast.number(1)) } else { mean };
        let log = ast.sub(ast.number(31), ast.invoke(COUNTLZ, [ast.invoke(MAX, [ast.number(0), mean])]));
        let gap_order = ast.invoke(MAX, [ast.number(1), log]);
        let order_value = if distinct {
            let mask_bits = ast.mul(ast.number(MASK_BITS_PER_ITEM), ast.sub(total, ast.number(1)));
            ast.if_else(ast.lt(ast.name(spread), mask_bits), ast.number(MASK_ORDER), gap_order)
        } else {
            gap_order
        };

        let mut body = vec![
            local(list, emitter.read(path)),
            local(previous, item(ast.number(1))),
            when(ast.not(first_within), fail()),
            local(last, ast.invoke(MIN, [ast.number(span as f64), ast.invoke(MAX, [ast.number(0), item(total)])])),
            local(spread, ast.sub(ast.name(last), ast.name(previous))),
            local(order, order_value),
            self.check_room(ast.number(bits + SORTED_K_BITS)),
        ];
        body.extend(self.append_head(ast.name(previous), ast.name(order), bits));
        let gaps = self.write_gaps(sorted, order, fail());
        if distinct {
            let bitmask = self.write_mask(sorted, last, spread, fail());
            body.push(when_else(ast.eq(ast.name(order), ast.number(MASK_ORDER)), bitmask, gaps));
        } else {
            body.extend(gaps);
        }
        vec![when(ast.lt(ast.number(0), total), body)]
    }

    /// The loop that writes each item after the first as its gap from the one before, an
    /// Exp-Golomb code of order `order`, running `fail` on an item out of order or out of range.
    /// Hoists `2^order` out of the loop and inlines the fast <= `WINDOW_BITS` code path so
    /// `shifted` and `top` are computed once per item rather than twice.
    fn write_gaps(&self, sorted: SortedList<'a>, order: Name<'a>, fail: Block<'a>) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let SortedList { list, previous, total, distinct, range: ItemRange { min, span, .. } } = sorted;
        let (order_pow, position, value, gap, shifted, top) = (
            emitter.temp('Q'),
            emitter.temp('I'),
            emitter.temp('V'),
            emitter.temp('G'),
            emitter.temp('H'),
            emitter.temp('N'),
        );
        let (zeros, length, low) = (emitter.temp('Z'), emitter.temp('B'), emitter.temp('L'));
        let within = ast.binary(
            BinOp::And,
            ast.le(ast.number(0), ast.name(gap)),
            ast.le(ast.name(value), ast.number(span as f64)),
        );
        let gap_value = ast.sub(ast.name(value), ast.name(previous));
        let gap_value = if distinct { ast.sub(gap_value, ast.number(1)) } else { gap_value };
        let code = ast.invoke(
            BOR,
            [
                ast.invoke(LSHIFT, [ast.number(1), ast.name(zeros)]),
                ast.invoke(LSHIFT, [ast.name(low), ast.add(ast.name(zeros), ast.number(1))]),
            ],
        );
        let fast = assign(
            self.cursor(),
            emitter.call(Piece::AppendBits, [self.stream(), self.cursor(), code, ast.name(length)]),
        );
        let slow = assign(
            self.cursor(),
            emitter.call(
                Piece::WriteCodedSlow,
                [self.stream(), self.cursor(), ast.name(low), ast.name(zeros), ast.name(top)],
            ),
        );
        let each = vec![
            local(value, item_at(ast, list, ast.name(position), min)),
            local(gap, gap_value),
            when(ast.not(within), fail),
            local(shifted, ast.add(ast.name(gap), ast.name(order_pow))),
            local(top, ast.sub(ast.number(31), ast.invoke(COUNTLZ, [ast.name(shifted)]))),
            local(zeros, ast.sub(ast.name(top), ast.name(order))),
            local(length, ast.add(ast.add(ast.name(zeros), ast.number(1)), ast.name(top))),
            self.check_room(ast.name(length)),
            local(low, ast.sub(ast.name(shifted), ast.invoke(LSHIFT, [ast.number(1), ast.name(top)]))),
            when_else(ast.le(ast.name(length), emitter.piece(Piece::WindowBits)), vec![fast], vec![slow]),
            assign(ast.name(previous), ast.name(value)),
        ];
        vec![
            local(order_pow, ast.invoke(LSHIFT, [ast.number(1), ast.name(order)])),
            Stmt::For { variable: position, from: ast.number(2), to: total, body: each },
        ]
    }

    /// Writes the items after the first as a bitmask of the `spread` values after `previous`, the
    /// first item, up to `last`, running `fail` on an item that is not above the one before or
    /// is past the last. Room for every bit is checked once: an item that passes is at most
    /// `last`, so no bit past it is written.
    fn write_mask(&self, sorted: SortedList<'a>, last: Name<'a>, spread: Name<'a>, fail: Block<'a>) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let SortedList { list, previous, total, range: ItemRange { min, .. }, .. } = sorted;
        let (bits, base, position, value) =
            (emitter.temp('T'), emitter.temp('B'), emitter.temp('I'), emitter.temp('V'));
        let append = |value: ExprId, width: ExprId| {
            assign(self.cursor(), self.emitter.call(Piece::AppendBits, [self.stream(), self.cursor(), value, width]))
        };
        let above_previous = ast.lt(ast.name(previous), ast.name(value));
        let within = ast.binary(BinOp::And, above_previous, ast.le(ast.name(value), ast.name(last)));
        let offset = ast.sub(ast.name(value), ast.name(base));
        let next_word = vec![
            append(ast.name(bits), ast.number(MASK_WORD)),
            assign(ast.name(bits), ast.number(0)),
            increase(ast.name(base), ast.number(MASK_WORD)),
        ];
        let each = vec![
            local(value, item_at(ast, list, ast.name(position), min)),
            when(ast.not(within), fail),
            Stmt::While { condition: ast.le(ast.number(MASK_WORD), offset), body: next_word },
            assign(ast.name(bits), ast.invoke(BOR, [ast.name(bits), ast.invoke(LSHIFT, [ast.number(1), offset])])),
            assign(ast.name(previous), ast.name(value)),
        ];
        let rest = ast.add(ast.sub(ast.name(previous), ast.name(base)), ast.number(1));
        vec![
            self.check_room(ast.name(spread)),
            local(bits, ast.number(0)),
            local(base, ast.add(ast.name(previous), ast.number(1))),
            Stmt::For { variable: position, from: ast.number(2), to: total, body: each },
            append(ast.name(bits), rest),
        ]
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
        let range = ItemRange::of(emitter.layout, element);
        let ItemRange { min, span, bits } = range;
        let (previous, order) = (emitter.temp('P'), emitter.temp('K'));
        let sorted = SortedList { list, previous, total, distinct, range };
        let peek = |at: ExprId| self.emitter.call(Piece::Peek, [self.source(), at]);
        // A bit at least for each item after the first, as a gap or a bit of a bitmask.
        let least = ast.add(total, ast.number(f64::from(bits + SORTED_K_BITS - 1)));
        // A distinct list's order may also be `MASK_ORDER`, which the order's bits hold.
        let order_bad = if distinct {
            ast.lt(ast.name(order), ast.number(1))
        } else {
            ast.binary(
                BinOp::Or,
                ast.lt(ast.name(order), ast.number(1)),
                ast.gt(ast.name(order), ast.number(MAX_SORTED_K)),
            )
        };
        let head_bad = ast.binary(BinOp::Or, ast.gt(ast.name(previous), ast.number(span as f64)), order_bad);
        // Checked before the table is made, so a short frame cannot make the server allocate.
        let too_many = ast.binary(BinOp::And, ast.lt(ast.number(0), total), ast.gt(least, self.bits_left()));
        out.push(when(too_many, vec![self.refuse()]));
        let mut body = if bits + SORTED_K_BITS <= BITS_PAST_CURSOR {
            let head = emitter.temp('H');
            vec![
                local(head, peek(self.cursor())),
                local(previous, ast.invoke(BAND, [ast.name(head), ast.hex(mask(bits))])),
                local(order, ast.invoke(EXTRACT, [ast.name(head), ast.number(bits), ast.number(SORTED_K_BITS)])),
                increase(self.cursor(), ast.number(bits + SORTED_K_BITS)),
            ]
        } else {
            let first = if bits <= BITS_PAST_CURSOR {
                ast.invoke(BAND, [peek(self.cursor()), ast.hex(mask(bits))])
            } else {
                let high = ast.invoke(BAND, [peek(ast.add(self.cursor(), ast.number(16))), ast.hex(mask(bits - 16))]);
                ast.add(
                    ast.invoke(BAND, [peek(self.cursor()), ast.hex(0xffff)]),
                    ast.invoke(LSHIFT, [high, ast.number(16)]),
                )
            };
            vec![
                local(previous, first),
                increase(self.cursor(), ast.number(bits)),
                local(order, ast.invoke(BAND, [peek(self.cursor()), ast.number(mask(SORTED_K_BITS) as f64)])),
                increase(self.cursor(), ast.number(SORTED_K_BITS)),
            ]
        };
        if self.checks_values() {
            body.push(when(head_bad, vec![self.refuse()]));
        }
        body.push(assign(ast.index(ast.name(list), ast.number(1)), ast.plus(ast.name(previous), min as f64)));
        let gaps = self.read_gaps(sorted, order);
        if distinct {
            let bitmask = self.read_mask(sorted);
            body.push(when_else(ast.eq(ast.name(order), ast.number(MASK_ORDER)), bitmask, gaps));
        } else {
            body.extend(gaps);
        }
        if !self.checks_values() {
            body.push(when(ast.gt(self.cursor(), self.bit_limit()), vec![self.refuse()]));
        }
        out.push(local(list, ast.cast(ast.invoke(TABLE_CREATE, [total]), "any")));
        out.push(when(ast.lt(ast.number(0), total), body));
    }

    /// The loop that reads each item after the first from its gap, an Exp-Golomb code of order
    /// `order`, into `list`, after `previous`, the first item less `min`. Hoists `2^order` out
    /// of the loop and inlines the fast <= `WINDOW_BITS` path, calling `ReadCodedSlow` only on
    /// long codes.
    fn read_gaps(&self, sorted: SortedList<'a>, order: Name<'a>) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let SortedList { list, previous, total, distinct, range: ItemRange { min, span, .. } } = sorted;
        let (order_pow, position, window, zeros, payload, length, gap) = (
            emitter.temp('Q'),
            emitter.temp('I'),
            emitter.temp('U'),
            emitter.temp('Z'),
            emitter.temp('B'),
            emitter.temp('N'),
            emitter.temp('G'),
        );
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
        let fast_value = ast.sub(
            ast.add(
                ast.invoke(EXTRACT, [ast.name(window), ast.add(ast.name(zeros), ast.number(1)), ast.name(payload)]),
                ast.invoke(LSHIFT, [ast.number(1), ast.name(payload)]),
            ),
            ast.name(order_pow),
        );
        let fast = vec![assign(ast.name(gap), fast_value), increase(self.cursor(), ast.name(length))];
        let slow = vec![Stmt::Assign(
            vec![ast.name(gap), self.cursor()],
            vec![emitter.call(Piece::ReadCodedSlow, [self.source(), self.cursor(), ast.name(order)])],
        )];
        let mut each = vec![
            local(window, emitter.call(Piece::Peek, [self.source(), self.cursor()])),
            local(zeros, ast.invoke(COUNTRZ, [ast.name(window)])),
            local(payload, ast.add(ast.name(zeros), ast.name(order))),
            local(length, ast.add(ast.add(ast.name(zeros), ast.number(1)), ast.name(payload))),
            Stmt::Declare(vec![Declaration::untyped(gap)]),
            when_else(ast.le(ast.name(length), emitter.piece(Piece::WindowBits)), fast, slow),
            assign(ast.name(previous), ast.add(ast.name(previous), next)),
        ];
        if self.checks_values() {
            each.push(when(bad, vec![self.refuse()]));
        }
        each.push(assign(ast.index(ast.name(list), ast.name(position)), ast.plus(ast.name(previous), min as f64)));
        vec![
            local(order_pow, ast.invoke(LSHIFT, [ast.number(1), ast.name(order)])),
            Stmt::For { variable: position, from: ast.number(2), to: total, body: each },
        ]
    }

    /// Reads the items after the first from a bitmask of the values after `previous`, the first
    /// item less `min`: a word of `MASK_WORD` bits at a time, taking its set bits until the list
    /// has `total` items, then moving the cursor to just past the last one. Every reader refuses
    /// a bitmask that runs past the frame's bits, so a run of zeros cannot read on forever.
    fn read_mask(&self, sorted: SortedList<'a>) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let SortedList { list, previous, total, range: ItemRange { min, span, .. }, .. } = sorted;
        let (base, found, word, skip, bit) =
            (emitter.temp('B'), emitter.temp('F'), emitter.temp('U'), emitter.temp('S'), emitter.temp('X'));
        let past_bits = || when(ast.gt(self.cursor(), self.bit_limit()), vec![self.refuse()]);
        let peek = self.emitter.call(Piece::Peek, [self.source(), self.cursor()]);
        let mut each_bit = vec![
            local(bit, ast.invoke(COUNTRZ, [ast.name(word)])),
            assign(ast.name(word), ast.invoke(BAND, [ast.name(word), ast.sub(ast.name(word), ast.number(1))])),
            increase(ast.name(found), ast.number(1)),
            assign(ast.name(previous), ast.add(ast.name(base), ast.name(bit))),
        ];
        if self.checks_values() {
            each_bit.push(when(ast.gt(ast.name(previous), ast.number(span as f64)), vec![self.refuse()]));
        }
        each_bit.push(assign(ast.index(ast.name(list), ast.name(found)), ast.plus(ast.name(previous), min as f64)));
        each_bit.push(when(
            ast.eq(ast.name(found), total),
            vec![assign(ast.name(skip), ast.add(ast.name(bit), ast.number(1))), Stmt::Break],
        ));
        let each_word = vec![
            past_bits(),
            local(word, ast.invoke(BAND, [peek, ast.hex(mask(MASK_WORD))])),
            local(skip, ast.number(MASK_WORD)),
            Stmt::While { condition: ast.ne(ast.name(word), ast.number(0)), body: each_bit },
            increase(self.cursor(), ast.name(skip)),
            increase(ast.name(base), ast.number(MASK_WORD)),
        ];
        let mut out = vec![
            local(base, ast.add(ast.name(previous), ast.number(1))),
            local(found, ast.number(1)),
            Stmt::While { condition: ast.lt(ast.name(found), total), body: each_word },
        ];
        if self.checks_values() {
            out.push(past_bits());
        }
        out
    }
}
