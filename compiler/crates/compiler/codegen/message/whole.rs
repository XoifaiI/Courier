//! Whole values in a padded list: an item whose leaves sit on byte boundaries is written and
//! read leaf by leaf with buffer calls (`writeu16`, `writef32`, and `writevectorf32x2`/`x3`), not
//! added to a word bit by bit. A list of one-leaf items of one or two bytes is moved by word
//! instead: four bytes of items combined into one `writeu32`, and split from one `readu32`.

use super::arrays::Items;
use super::head::at_byte;
use super::read::{ReadContext, Reader};
use super::values::Stores;
use super::write::{Context, WriteLocals, Writer, local_number};
use crate::codegen::emitter::Binding;
use crate::layout::{ByteVector, Encoding, Leaf, LeafKind, NodeId, PathId, WORD_BITS, mask};
use crate::luau::builtins::{
    BAND, BOR, EXTRACT, LSHIFT, MAX, READF32, READF64, READU8, READU16, READU32, READVEC, READVEC2, RSHIFT, WRITEF32,
    WRITEF64, WRITEU8, WRITEU16, WRITEU32, WRITEVEC, WRITEVEC2,
};
use crate::luau::{Block, ExprId, Name, Stmt, assign, increase, local, typed_local, when};

/// A buffer call that writes and reads a whole leaf.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Direct {
    U8,
    U16,
    U32,
    F32,
    /// A double's two words, written and read as one f64 from its low word's place.
    ///
    /// Measured: Bench's Arrays/Doubles case, 320 doubles in three lists, wrote in 2606 ns
    /// against 3514 as two words, and read in 4733 against 6496.
    F64,
}

impl Direct {
    /// The buffer function that writes it.
    pub(super) fn write(self) -> &'static str {
        match self {
            Direct::U8 => WRITEU8,
            Direct::U16 => WRITEU16,
            Direct::U32 => WRITEU32,
            Direct::F32 => WRITEF32,
            Direct::F64 => WRITEF64,
        }
    }

    /// The buffer function that reads it.
    pub(super) fn read(self) -> &'static str {
        match self {
            Direct::U8 => READU8,
            Direct::U16 => READU16,
            Direct::U32 => READU32,
            Direct::F32 => READF32,
            Direct::F64 => READF64,
        }
    }
}

/// How a leaf of a padded item is stored directly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DirectLeaf {
    /// With a buffer call of its own.
    Call(Direct),
    /// A double's high word, which its low word's `Direct::F64` covers.
    HighWord,
}

impl DirectLeaf {
    /// How a leaf is stored directly, if it can be: a whole float, or an int of a whole number
    /// of bytes, starting on a byte.
    pub(super) fn of(leaf: &Leaf) -> Option<DirectLeaf> {
        if !leaf.is_placed() || leaf.is_flag() || !leaf.position().is_multiple_of(8) {
            return None;
        }
        let call = match (leaf.kind, leaf.bits()) {
            (LeafKind::Value(Encoding::F32), _) => Direct::F32,
            (LeafKind::Value(Encoding::F64 { high: false }), _) => Direct::F64,
            (LeafKind::Value(Encoding::F64 { high: true }), _) => return Some(DirectLeaf::HighWord),
            (_, 8) => Direct::U8,
            (_, 16) => Direct::U16,
            (_, WORD_BITS) => Direct::U32,
            _ => return None,
        };
        Some(DirectLeaf::Call(call))
    }

    /// The leaf's own buffer call, if it has one.
    pub(super) fn call(self) -> Option<Direct> {
        match self {
            DirectLeaf::Call(call) => Some(call),
            DirectLeaf::HighWord => None,
        }
    }
}

/// The Luau `buffer.writevectorf32x*` builtin for `vec`.
pub(super) fn vector_write(vec: ByteVector) -> &'static str {
    match vec {
        ByteVector::Vec2(_) => WRITEVEC2,
        ByteVector::Vec3(_) => WRITEVEC,
    }
}

/// The Luau `buffer.readvectorf32x*` builtin for `vec`.
pub(super) fn vector_read(vec: ByteVector) -> &'static str {
    match vec {
        ByteVector::Vec2(_) => READVEC2,
        ByteVector::Vec3(_) => READVEC,
    }
}

/// Which axis a leaf is of a vector in `vectors`, read or written whole, if it is one: 0 for the
/// axis that holds the vector, and 1 or 2 for the others.
pub(super) fn axis_of(vectors: &[ByteVector], slot: usize) -> Option<usize> {
    vectors.iter().find_map(|vec| vec.axes().iter().position(|axis| axis.index() == slot))
}

/// The `ByteVector` whose first axis sits at `slot`, if any.
pub(super) fn vector_at(vectors: &[ByteVector], slot: usize) -> Option<ByteVector> {
    vectors.iter().copied().find(|vec| vec.first().index() == slot)
}

/// How many items of `bits` each, of one or two bytes, make one 32-bit word.
fn items_per_word(bits: u32) -> u32 {
    WORD_BITS / bits
}

/// The loop that reads a list four bytes at a time, and how many items it reads.
pub(super) struct WordLoop<'a> {
    pub(super) body: Stmt<'a>,
    pub(super) done: ExprId,
}

/// Whether a leaf is an int that wraps over all of its 8, 16 or 32 bits, so its stored number
/// is its value less its minimum, with no masking.
pub(super) fn is_raw_int(leaf: &Leaf) -> bool {
    matches!(leaf.kind, LeafKind::Value(Encoding::Int { wraps: true, span, .. }) if span == mask(leaf.bits()))
        && matches!(leaf.bits(), 8 | 16 | WORD_BITS)
}

impl<'a> Writer<'_, '_, 'a> {
    /// How each leaf of a list item is written directly, if the item is written that way. It
    /// pays when the item is one leaf, holds a float (which then skips `FloatToBits32` or `FloatToBits64`),
    /// or is all raw ints and floats.
    pub(super) fn whole_writes(&self, element: NodeId, context: Context) -> Option<Vec<DirectLeaf>> {
        let layout = self.emitter.layout;
        if !context.aligned || !layout.tails(element).is_empty() || !layout.groups(element).is_empty() {
            return None;
        }
        let leaves = layout.leaves(element);
        let writes = leaves.iter().map(DirectLeaf::of).collect::<Option<Vec<_>>>()?;
        let is_float = |leaf: &Leaf| matches!(leaf.kind, LeafKind::Value(Encoding::F32 | Encoding::F64 { .. }));
        let has_float = leaves.iter().any(is_float);
        let all_raw = leaves.iter().all(|leaf| is_raw_int(leaf) || is_float(leaf));
        (leaves.len() == 1 || has_float || all_raw).then_some(writes)
    }

    /// The path of the vector `vec`.
    fn vector_path(&self, element: NodeId, vec: ByteVector) -> PathId {
        let axis = self.emitter.layout.leaf(element, vec.first()).path;
        self.emitter.layout.path(axis).parent.expect("an axis is a field of its vector")
    }

    /// Writes one item at `byte` and moves `byte` past it, each vector in `vectors` whole. The
    /// leaves are written highest first.
    ///
    /// Measured: written from the item's first byte up, an item had 64 bytes less native code,
    /// but Bench's Entities wrote about 1% slower.
    fn write_whole_item(
        &self,
        element: NodeId,
        writes: &[DirectLeaf],
        byte: Name<'a>,
        vectors: &[ByteVector],
        context: Context,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let bytes = emitter.layout.node(element).bits / 8;
        emitter.scope(emitter.layout.node(element).base, || {
            let locals = WriteLocals::new(emitter, element);
            let is_first_axis = |slot: usize| axis_of(vectors, slot) == Some(0);
            let is_other_axis = |slot: usize| matches!(axis_of(vectors, slot), Some(1 | 2));
            let mut out = self.early_values(element, &locals, context);
            let leaves = emitter.layout.leaves(element);
            // A raw int is written from its field itself, less its minimum, with no local of its own.
            let is_read_in_write =
                |slot: usize| is_raw_int(&leaves[slot]) && !is_first_axis(slot) && !is_other_axis(slot);
            let is_stored = |slot: usize| !is_first_axis(slot) && !is_other_axis(slot) && !is_read_in_write(slot);
            out.extend(self.store_leaves(
                element,
                &locals,
                context,
                Stores { include: &is_stored, predeclared: &[], raw: true },
            ));
            for &vec in vectors {
                out.push(typed_local(
                    locals.leaves[vec.first().index()],
                    "Vector3",
                    emitter.read(self.vector_path(element, vec)),
                ));
            }
            let mut order: Vec<(usize, Direct)> = writes
                .iter()
                .enumerate()
                .filter_map(|(slot, leaf)| leaf.call().filter(|_| !is_other_axis(slot)).map(|call| (slot, call)))
                .collect();
            order.sort_by_key(|(slot, _)| std::cmp::Reverse(leaves[*slot].position()));
            let at_offset =
                |offset: u32| if offset == 0 { ast.name(byte) } else { ast.add(ast.name(byte), ast.number(offset)) };
            let value_of = |slot: usize| match leaves[slot].kind {
                LeafKind::Value(Encoding::Int { min, .. }) if is_read_in_write(slot) => {
                    ast.minus(emitter.read(leaves[slot].path), min as f64)
                }
                _ => ast.name(locals.leaves[slot]),
            };
            let mut rest = order.as_slice();
            while let Some(&(slot, call)) = rest.first() {
                let offset = leaves[slot].position() / 8;
                // Two bytes next to each other go in one `writeu16`, the low byte first and the
                // high byte times 256, with no `% 256`: a value outside its byte is the
                // developer's bug and spills into its neighbour.
                if let (Direct::U8, Some(&(low, Direct::U8))) = (call, rest.get(1))
                    && !is_first_axis(slot)
                    && leaves[low].position() / 8 + 1 == offset
                {
                    let packed = ast.add(value_of(low), ast.mul(value_of(slot), ast.number(256)));
                    out.push(ast.run(ast.invoke(WRITEU16, [self.stream(), at_offset(offset - 1), packed])));
                    rest = &rest[2..];
                    continue;
                }
                let write = vector_at(vectors, slot).map_or_else(|| call.write(), vector_write);
                out.push(ast.run(ast.invoke(write, [self.stream(), at_offset(offset), value_of(slot)])));
                rest = &rest[1..];
            }
            out.push(increase(ast.name(byte), ast.number(bytes)));
            out
        })
    }

    /// A padded list of items written with buffer calls, leaf by leaf (and whole vectors via
    /// `WRITEVEC`). `fetch` binds the item local for row lists; column lists (`@soa`) read each
    /// field directly from its column binding and pass `None`.
    pub(super) fn write_whole(
        &self,
        element: NodeId,
        writes: &[DirectLeaf],
        position: Name<'a>,
        total: ExprId,
        fetch: Option<Stmt<'a>>,
        context: Context,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let byte = emitter.temp('B');
        let vectors = emitter.layout.byte_vectors(element);
        let mut body: Block<'a> = fetch.into_iter().collect();
        body.extend(self.write_whole_item(element, writes, byte, &vectors, context));
        let block = vec![
            local(byte, ast.floor_div(self.cursor(), ast.number(8))),
            Stmt::For { variable: position, from: ast.number(1), to: total, body },
        ];
        let bits = emitter.layout.node(element).bits;
        vec![Stmt::Do(block), increase(self.cursor(), ast.mul(total, ast.number(bits)))]
    }

    /// A list of one-leaf items of one or two bytes: four bytes' worth of items are combined
    /// into one `writeu32` with `bit32.bor` and shifts, and the items left over are written one
    /// at a time.
    ///
    /// Measured: against sums of products, 2000 bytes wrote in 3380 ns against 3460 natively,
    /// and in 19.2 µs against 21.9 interpreted.
    pub(super) fn write_by_word(
        &self,
        element: NodeId,
        write: Direct,
        items: &Items<'a>,
        context: Context,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let base = emitter.layout.node(element).base;
        let bits = emitter.layout.node(element).bits;
        let per_word = items_per_word(bits);
        let list = emitter.read(items.path);
        let leaf = emitter.layout.leaves(element)[0];
        let (byte, step, end) = (emitter.temp('B'), emitter.temp('P'), emitter.temp('E'));
        let mut each_word = vec![local(end, ast.mul(ast.name(step), ast.number(per_word)))];
        let mut terms = Vec::new();
        for at in 0..per_word {
            let item = emitter.temp('X');
            emitter.bind(base, Binding::Local(item));
            let back = f64::from(per_word - 1 - at);
            let index = ast.minus(ast.name(end), back);
            each_word.push(local(item, ast.index(list, index)));
            let value = match leaf.kind {
                // The top item's shift drops its high bits, so it needs no mask.
                LeafKind::Value(Encoding::Int { min, .. }) if at == per_word - 1 && is_raw_int(&leaf) => {
                    let mut read = None;
                    each_word.extend(emitter.scope(base, || {
                        read = Some(ast.minus(emitter.read(leaf.path), min as f64));
                        Vec::new()
                    }));
                    read.expect("the item's field is read in its scope")
                }
                _ => {
                    let mut stored = None;
                    each_word.extend(emitter.scope(base, || {
                        let locals = WriteLocals::new(emitter, element);
                        let mut out = self.early_values(element, &locals, context);
                        out.extend(self.store_leaves(element, &locals, context, Stores::ALL));
                        stored = Some(locals.leaves[0]);
                        out
                    }));
                    ast.name(stored.expect("an item of one leaf"))
                }
            };
            let shift = at * bits;
            terms.push(if shift == 0 { value } else { ast.invoke(LSHIFT, [value, ast.number(shift)]) });
        }
        each_word.push(ast.run(ast.invoke(WRITEU32, [self.stream(), ast.name(byte), ast.invoke(BOR, terms)])));
        each_word.push(increase(ast.name(byte), ast.number(4)));
        emitter.bind(base, Binding::Local(items.item));
        let mut single = vec![items.fetch(self)];
        single.extend(self.write_whole_item(element, &[DirectLeaf::Call(write)], byte, &[], context));
        let words = ast.floor_div(items.total, ast.number(per_word));
        let done = ast.mul(words, ast.number(per_word));
        vec![
            Stmt::Do(vec![
                local(byte, ast.floor_div(self.cursor(), ast.number(8))),
                Stmt::For { variable: step, from: ast.number(1), to: words, body: each_word },
                Stmt::For {
                    variable: items.position,
                    from: ast.add(done, ast.number(1)),
                    to: items.total,
                    body: single,
                },
            ]),
            increase(self.cursor(), ast.mul(items.total, ast.number(bits))),
        ]
    }
}

impl<'a> Reader<'_, '_, 'a> {
    /// The vectors of a node read whole: in a padded list, those of two or three f32s in a row.
    pub(super) fn byte_vectors(&self, context: ReadContext<'a>, node: NodeId) -> Vec<ByteVector> {
        if !context.start.is_aligned() {
            return Vec::new();
        }
        self.emitter.layout.byte_vectors(node)
    }

    /// Reads a whole vector (`vec2` or `vector`) into `name`.
    pub(super) fn vector_assign(&self, leaf: &Leaf, vec: ByteVector, name: Name<'a>) -> Stmt<'a> {
        let ast = self.emitter.ast;
        let offset = at_byte(ast, leaf.position() / 8);
        assign(ast.name(name), ast.invoke(vector_read(vec), [self.source(), offset]))
    }

    /// Reads a padded list of one-leaf items of one or two bytes four bytes at a time: one
    /// `readu32`, split with shifts, checking the largest of each four once. The caller reads
    /// the items past the loop's one at a time.
    ///
    /// Measured: one read rather than one per item filled a list of 2000 bytes in 16.0 µs
    /// against 19.0 interpreted, and in the same 2.8 µs natively.
    pub(super) fn read_by_word(
        &self,
        context: ReadContext<'a>,
        element: NodeId,
        total: ExprId,
        base: Name<'a>,
        list: Name<'a>,
    ) -> WordLoop<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let [leaf] = emitter.layout.leaves(element) else { panic!("an item read by word is one leaf") };
        let bits = leaf.bits();
        let per_word = items_per_word(bits);
        let (step, end, word) = (emitter.temp('P'), emitter.temp('E'), emitter.temp('R'));
        let start = ast.minus(ast.name(end), f64::from(per_word - 1));
        let offset = if bits == 8 { start } else { ast.mul(start, ast.number(bits / 8)) };
        let mut each_word = vec![
            local(end, ast.mul(ast.name(step), ast.number(per_word))),
            local_number(word, ast.invoke(READU32, [self.source(), ast.add(ast.name(base), offset)])),
        ];
        let mut raws = Vec::new();
        for at in 0..per_word {
            let shift = at * bits;
            let split = match shift {
                0 => ast.invoke(BAND, [ast.name(word), ast.hex(mask(bits))]),
                _ if shift + bits == WORD_BITS => ast.invoke(RSHIFT, [ast.name(word), ast.number(shift)]),
                _ => ast.invoke(EXTRACT, [ast.name(word), ast.number(shift), ast.number(bits)]),
            };
            let raw = emitter.temp('R');
            each_word.push(local_number(raw, split));
            raws.push(ast.name(raw));
            let shape = emitter.layout.node(element).shape;
            let value = self.shape_value(shape, &[self.leaf_value(context, leaf, ast.name(raw))], &[], &[], None);
            let ahead = f64::from(per_word - 1 - at);
            let index = ast.minus(ast.name(end), ahead);
            each_word.push(assign(ast.index(ast.name(list), index), value));
        }
        if let Some(max) = leaf.check_max().filter(|_| self.checks_values()) {
            let pairs: Vec<ExprId> = raws.chunks(2).map(|pair| ast.invoke(MAX, [pair[0], pair[1]])).collect();
            let highest = if let [one, two] = pairs[..] { ast.invoke(MAX, [one, two]) } else { pairs[0] };
            each_word.push(when(ast.gt(highest, ast.number(max as f64)), vec![self.refuse()]));
        }
        let words = ast.floor_div(total, ast.number(per_word));
        let done = ast.mul(words, ast.number(per_word));
        WordLoop { body: Stmt::For { variable: step, from: ast.number(1), to: words, body: each_word }, done }
    }
}
