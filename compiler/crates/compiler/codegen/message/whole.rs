//! Whole values in a padded list: an item whose leaves sit on byte boundaries is written and
//! read leaf by leaf with buffer calls (`writeu16`, `writef32`, and `writevector` where
//! `BUFFER_VECTORS` allows), not added to a word bit by bit. A list of one-leaf items of one or
//! two bytes is moved by word instead: four bytes of items joined into one `writeu32`, and
//! split from one `readu32`.

use super::arrays::Items;
use super::head::at_byte;
use super::read::{ReadContext, Reader};
use super::values::Stores;
use super::write::{Context, WriteLocals, Writer};
use crate::codegen::emitter::Binding;
use crate::layout::{Codec, Layout, Leaf, LeafKind, LeafSlot, NodeId, PathId, mask};
use crate::luau::builtins::{
    BAND, BOR, EXTRACT, LSHIFT, MAX, READF32, READF64, READU8, READU16, READU32, READVEC, RSHIFT, VECTOR3_ZERO,
    WRITEF32, WRITEF64, WRITEU8, WRITEU16, WRITEU32, WRITEVEC,
};
use crate::luau::{Block, ExprId, Name, Stmt, assign, increase, local, when};

/// A leaf written and read with one buffer call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Direct {
    U8,
    U16,
    U32,
    F32,
    /// A double's low word, read and written with its high word as one f64. Arrays' Doubles,
    /// 320 doubles in three lists, wrote in 2606 ns against 3514 as two words, and read in
    /// 4733 against 6496.
    F64,
    /// A double's high word, which its low word's call covers.
    F64High,
}

impl Direct {
    /// How a leaf is written directly, if it can be: a whole float, or an int of a whole
    /// number of bytes, starting on a byte.
    pub(super) fn of(leaf: &Leaf) -> Option<Direct> {
        if !leaf.is_placed() || leaf.is_flag() || !leaf.position.is_multiple_of(8) {
            return None;
        }
        match (leaf.kind, leaf.bits) {
            (LeafKind::Value(Codec::F32), _) => Some(Direct::F32),
            (LeafKind::Value(Codec::F64 { high: false }), _) => Some(Direct::F64),
            (LeafKind::Value(Codec::F64 { high: true }), _) => Some(Direct::F64High),
            (_, 8) => Some(Direct::U8),
            (_, 16) => Some(Direct::U16),
            (_, 32) => Some(Direct::U32),
            _ => None,
        }
    }

    /// The buffer function that writes it.
    pub(super) fn write(self) -> &'static str {
        match self {
            Direct::U8 => WRITEU8,
            Direct::U16 => WRITEU16,
            Direct::U32 => WRITEU32,
            Direct::F32 => WRITEF32,
            Direct::F64 => WRITEF64,
            Direct::F64High => panic!("a double's high word is written with its low word"),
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
            Direct::F64High => panic!("a double's high word is read with its low word"),
        }
    }
}

/// Whether vectors in padded lists are read and written whole, with `READVEC` and `WRITEVEC`.
/// Roblox has them behind fast flags not yet on everywhere; until they are, each axis is read
/// and written as its own f32. Turn the flags on in Studio to run this with it set.
const BUFFER_VECTORS: bool = false;

/// The vectors of a padded item written and read whole, if `BUFFER_VECTORS` allows: those of
/// three f32s in a row.
fn whole_vectors(layout: &Layout, node: NodeId) -> Vec<[LeafSlot; 3]> {
    if BUFFER_VECTORS { layout.byte_vectors(node) } else { Vec::new() }
}

/// A vector of a padded list's items, and the local that sums it over the list to check it
/// once: `vector * 0` for one written whole, which stays zero while every component is
/// finite; its axes' sum for one written axis by axis, which stays finite while they are, as
/// f32s cannot add up past an f64's range.
#[derive(Debug, Clone, Copy)]
struct WholeVector<'a> {
    axes: [LeafSlot; 3],
    sum: Name<'a>,
}

/// The loop that reads a list four bytes at a time, and how many items it reads.
pub(super) struct WordLoop<'a> {
    pub(super) body: Stmt<'a>,
    pub(super) done: ExprId,
}

/// Whether a leaf is an int that wraps over all of its 8, 16 or 32 bits, so its stored number
/// is its value less its minimum, with no masking.
pub(super) fn is_raw_int(leaf: &Leaf) -> bool {
    matches!(leaf.kind, LeafKind::Value(Codec::Int { wraps: true, span, .. }) if span == mask(leaf.bits))
        && matches!(leaf.bits, 8 | 16 | 32)
}

impl<'a> Writer<'_, '_, 'a> {
    /// How each leaf of a list item is written directly, if the item is written that way.
    /// It pays when the item is one leaf, holds a float (which then skips `F32Bits` or `F64Bits`), or is
    /// all raw ints and floats.
    pub(super) fn whole_writes(&self, element: NodeId, context: Context) -> Option<Vec<Direct>> {
        let layout = self.emitter.layout;
        if !context.aligned || !layout.tails(element).is_empty() || !layout.groups(element).is_empty() {
            return None;
        }
        let leaves = layout.leaves(element);
        let writes = leaves.iter().map(Direct::of).collect::<Option<Vec<_>>>()?;
        let is_float = |leaf: &Leaf| matches!(leaf.kind, LeafKind::Value(Codec::F32 | Codec::F64 { .. }));
        let floats = leaves.iter().any(is_float);
        let raw = leaves.iter().all(|leaf| is_raw_int(leaf) || is_float(leaf));
        (leaves.len() == 1 || floats || raw).then_some(writes)
    }

    /// The path of the vector whose axes are `axes`.
    fn vector_path(&self, element: NodeId, axes: &[LeafSlot; 3]) -> PathId {
        let axis = self.emitter.layout.leaf(element, axes[0]).path;
        self.emitter.layout.path(axis).parent.expect("an axis is a field of its vector")
    }

    /// Writes one item at `byte` and moves `byte` past it. Each vector in `vectors` is
    /// written whole and each in `summed` axis by axis, both adding to their sums.
    fn write_whole_item(
        &self,
        element: NodeId,
        writes: &[Direct],
        byte: Name<'a>,
        vectors: &[WholeVector<'a>],
        summed: &[WholeVector<'a>],
        context: Context,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let bytes = emitter.layout.node(element).bits / 8;
        emitter.scope(emitter.layout.node(element).base, || {
            let locals = WriteLocals::new(emitter, element);
            let first_axis = |slot: usize| vectors.iter().any(|vector| vector.axes[0].0 as usize == slot);
            let other_axis =
                |slot: usize| vectors.iter().any(|vector| vector.axes[1..].iter().any(|axis| axis.0 as usize == slot));
            let mut out = self.early_values(element, &locals, context);
            let leaves = emitter.layout.leaves(element);
            let summed_axis =
                |slot: usize| summed.iter().any(|vector| vector.axes.iter().any(|axis| axis.0 as usize == slot));
            let read_in_write =
                |slot: usize| is_raw_int(&leaves[slot]) && !first_axis(slot) && !other_axis(slot) && !summed_axis(slot);
            let stored = |slot: usize| !first_axis(slot) && !other_axis(slot) && !read_in_write(slot);
            out.extend(self.store_leaves(
                element,
                &locals,
                context,
                Stores { include: &stored, predeclared: &[], raw: true, summed: &summed_axis },
            ));
            for vector in summed {
                let [x, y, z] = vector.axes.map(|axis| ast.name(locals.leaves[axis.0 as usize]));
                out.push(increase(ast.name(vector.sum), ast.add(ast.add(x, y), z)));
            }
            for whole in vectors {
                let vector = locals.leaves[whole.axes[0].0 as usize];
                out.push(Stmt::Local {
                    name: vector,
                    ty: Some("Vector3".into()),
                    value: Some(emitter.read(self.vector_path(element, &whole.axes))),
                });
                out.push(increase(ast.name(whole.sum), ast.mul(ast.name(vector), ast.number(0))));
            }
            let mut order: Vec<usize> =
                (0..leaves.len()).filter(|slot| !other_axis(*slot) && writes[*slot] != Direct::F64High).collect();
            // Highest first: an item written from its first byte up had 64 bytes less native
            // code, but Bench's Entities wrote about 1% slower.
            order.sort_by_key(|slot| std::cmp::Reverse(leaves[*slot].position));
            for slot in order {
                let offset = leaves[slot].position / 8;
                let at = if offset == 0 { ast.name(byte) } else { ast.add(ast.name(byte), ast.number(offset)) };
                let write = if first_axis(slot) { WRITEVEC } else { writes[slot].write() };
                let value = match leaves[slot].kind {
                    LeafKind::Value(Codec::Int { min, .. }) if read_in_write(slot) => {
                        ast.minus(emitter.read(leaves[slot].path), min as f64)
                    }
                    _ => ast.name(locals.leaves[slot]),
                };
                out.push(Stmt::Call(ast.invoke(write, [self.stream(), at, value])));
            }
            out.push(increase(ast.name(byte), ast.number(bytes)));
            out
        })
    }

    /// A padded list of items written with buffer calls, leaf by leaf.
    pub(super) fn write_whole(
        &self,
        element: NodeId,
        writes: &[Direct],
        items: &Items<'a>,
        context: Context,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let byte = emitter.temp('B');
        let with_sums = |axes| WholeVector { axes, sum: emitter.temp('A') };
        let vectors: Vec<WholeVector<'a>> = whole_vectors(emitter.layout, element).into_iter().map(with_sums).collect();
        // Three branches an item for each vector written axis by axis took WriteVectors' 500
        // vectors 30.2 µs interpreted and 4.6 natively; see `write_whole`'s measurement.
        let summed: Vec<WholeVector<'a>> = if BUFFER_VECTORS {
            Vec::new()
        } else {
            emitter.layout.byte_vectors(element).into_iter().map(with_sums).collect()
        };
        let mut body = vec![items.fetch(self)];
        body.extend(self.write_whole_item(element, writes, byte, &vectors, &summed, context));
        let mut block = vec![local(byte, ast.floor_div(self.cursor(), ast.number(8)))];
        for vector in &vectors {
            block.push(Stmt::Local {
                name: vector.sum,
                ty: Some("Vector3".into()),
                value: Some(ast.fixed(VECTOR3_ZERO)),
            });
        }
        for vector in &summed {
            block.push(local(vector.sum, ast.number(0)));
        }
        block.push(Stmt::For { variable: items.position, from: ast.number(1), to: items.total, body });
        let message = |vector: &WholeVector<'a>| {
            let place = self.place(context, self.vector_path(element, &vector.axes));
            format!("Courier: {place} must have finite components, not NaN or infinity")
        };
        for vector in &vectors {
            let nonfinite = ast.ne(ast.name(vector.sum), ast.fixed(VECTOR3_ZERO));
            block.push(when(nonfinite, vec![self.fail(message(vector))]));
        }
        for vector in &summed {
            let nonfinite = ast.ne(ast.sub(ast.name(vector.sum), ast.name(vector.sum)), ast.number(0));
            block.push(when(nonfinite, vec![self.fail(message(vector))]));
        }
        let bits = emitter.layout.node(element).bits;
        vec![Stmt::Do(block), increase(self.cursor(), ast.mul(items.total, ast.number(bits)))]
    }

    /// A list of one-leaf items of one or two bytes: four bytes' worth of items are joined
    /// into one `writeu32`, and the items left over are written one at a time. Joined with
    /// `bit32.bor` and shifts rather than sums of products: 2000 bytes wrote in 3380 ns
    /// against 3460 natively, and 19.2 µs against 21.9 interpreted.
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
        let factor = 32 / bits;
        let list = emitter.read(items.path);
        let (byte, step, end) = (emitter.temp('B'), emitter.temp('P'), emitter.temp('E'));
        let mut each_word = vec![local(end, ast.mul(ast.name(step), ast.number(factor)))];
        let mut terms = Vec::new();
        for at in 0..factor {
            let item = emitter.temp('X');
            emitter.bind(base, Binding::Local(item));
            let back = f64::from(factor - 1 - at);
            let index = if back == 0.0 { ast.name(end) } else { ast.minus(ast.name(end), back) };
            each_word.push(local(item, ast.index(list, index)));
            let leaf = emitter.layout.leaves(element)[0];
            let value = match leaf.kind {
                // The top item's shift drops its high bits, so it needs no mask.
                LeafKind::Value(Codec::Int { min, .. }) if at == factor - 1 && is_raw_int(&leaf) => {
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
        each_word.push(Stmt::Call(ast.invoke(WRITEU32, [self.stream(), ast.name(byte), ast.invoke(BOR, terms)])));
        each_word.push(increase(ast.name(byte), ast.number(4)));
        emitter.bind(base, Binding::Local(items.item));
        let mut single = vec![items.fetch(self)];
        single.extend(self.write_whole_item(element, &[write], byte, &[], &[], context));
        let words = ast.floor_div(items.total, ast.number(factor));
        let done = ast.mul(words, ast.number(factor));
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
    /// The vectors of a node read whole: in a padded list, those of three f32s in a row.
    pub(super) fn byte_vectors(&self, context: ReadContext<'a>, node: NodeId) -> Vec<[LeafSlot; 3]> {
        if !context.start.is_aligned() {
            return Vec::new();
        }
        whole_vectors(self.emitter.layout, node)
    }

    /// Reads a whole vector into `name`, refusing NaN or infinity in any component where the
    /// reader checks values.
    pub(super) fn vector_assign(&self, context: ReadContext<'a>, leaf: &Leaf, name: Name<'a>) -> Block<'a> {
        let ast = self.emitter.ast;
        let offset = at_byte(ast, leaf.position / 8);
        let read = assign(ast.name(name), ast.invoke(READVEC, [self.source(), offset]));
        let nonfinite = ast.mul(ast.name(name), ast.number(0));
        let check = match context.sums.vectors {
            Some(sum) => increase(ast.name(sum), nonfinite),
            None if self.checks_values() => when(ast.ne(nonfinite, ast.fixed(VECTOR3_ZERO)), vec![self.refuse()]),
            None => return vec![read],
        };
        vec![read, check]
    }

    /// Reads a padded list of one-leaf items of one or two bytes four bytes at a time: one
    /// `readu32`, split with shifts, checking the largest of each four once. The caller reads
    /// the items past the loop's one at a time. One read rather
    /// than one per item filled a list of 2000 bytes in 16.0 µs against 19.0 interpreted, and
    /// the same 2.8 µs natively.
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
        let bits = leaf.bits;
        let factor = 32 / bits;
        let (step, end, word) = (emitter.temp('P'), emitter.temp('E'), emitter.temp('W'));
        let start = ast.minus(ast.name(end), f64::from(factor - 1));
        let offset = if bits == 8 { start } else { ast.mul(start, ast.number(bits / 8)) };
        let mut each_word = vec![
            local(end, ast.mul(ast.name(step), ast.number(factor))),
            Stmt::Local {
                name: word,
                ty: Some("number".into()),
                value: Some(ast.invoke(READU32, [self.source(), ast.add(ast.name(base), offset)])),
            },
        ];
        let mut raws = Vec::new();
        for at in 0..factor {
            let shift = at * bits;
            let split = match shift {
                0 => ast.invoke(BAND, [ast.name(word), ast.hex(mask(bits))]),
                _ if shift + bits == 32 => ast.invoke(RSHIFT, [ast.name(word), ast.number(shift)]),
                _ => ast.invoke(EXTRACT, [ast.name(word), ast.number(shift), ast.number(bits)]),
            };
            let raw = emitter.temp('R');
            each_word.push(Stmt::Local { name: raw, ty: Some("number".into()), value: Some(split) });
            raws.push(ast.name(raw));
            let shape = emitter.layout.node(element).shape;
            let value = self.shape_value(shape, &[self.leaf_value(context, leaf, ast.name(raw))], &[], &[], None);
            let ahead = f64::from(factor - 1 - at);
            let index = if ahead == 0.0 { ast.name(end) } else { ast.minus(ast.name(end), ahead) };
            each_word.push(assign(ast.index(ast.name(list), index), value));
        }
        if let Some(max) = leaf.check_max.filter(|_| self.checks_values()) {
            let pairs: Vec<ExprId> = raws.chunks(2).map(|pair| ast.invoke(MAX, [pair[0], pair[1]])).collect();
            let highest = if let [one, two] = pairs[..] { ast.invoke(MAX, [one, two]) } else { pairs[0] };
            each_word.push(when(ast.gt(highest, ast.number(max as f64)), vec![self.refuse()]));
        }
        let words = ast.floor_div(total, ast.number(factor));
        let done = ast.mul(words, ast.number(factor));
        WordLoop { body: Stmt::For { variable: step, from: ast.number(1), to: words, body: each_word }, done }
    }
}
