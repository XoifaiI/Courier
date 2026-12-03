//! Whole values in a padded list: an item whose leaves sit on byte boundaries is written and
//! read leaf by leaf with buffer calls (`writeu16`, `writef32`, `writevector`), not
//! assembled into words.

use super::HeadCheck;
use super::arrays::Items;
use super::head::at_byte;
use super::read::{ReadContext, Reader, Start};
use super::values::Stores;
use super::write::{Context, WriteLocals, Writer};
use crate::codegen::emitter::Base;
use crate::layout::{Codec, Leaf, LeafKind, LeafSlot, NodeId, PathId, mask};
use crate::luau::builtins::{
    MAX, READF32, READU8, READU16, READU32, READVEC, VECTOR3_ZERO, WRITEF32, WRITEU8, WRITEU16, WRITEU32, WRITEVEC,
};
use crate::luau::{Block, ExprId, Name, Stmt, assign, increase, local, when};

/// A leaf written and read with one buffer call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Direct {
    U8,
    U16,
    U32,
    F32,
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
            (LeafKind::Value(Codec::F64 { .. }), _) => None,
            (_, 8) => Some(Direct::U8),
            (_, 16) => Some(Direct::U16),
            (_, 32) => Some(Direct::U32),
            _ => None,
        }
    }

    pub(super) fn write(self) -> &'static str {
        match self {
            Direct::U8 => WRITEU8,
            Direct::U16 => WRITEU16,
            Direct::U32 => WRITEU32,
            Direct::F32 => WRITEF32,
        }
    }

    pub(super) fn read(self) -> &'static str {
        match self {
            Direct::U8 => READU8,
            Direct::U16 => READU16,
            Direct::U32 => READU32,
            Direct::F32 => READF32,
        }
    }
}

/// Whether a leaf is an int that wraps over all of its 8, 16 or 32 bits, so its stored number
/// is its value less its minimum, with no masking.
pub(super) fn is_raw_int(leaf: &Leaf) -> bool {
    matches!(leaf.kind, LeafKind::Value(Codec::Int { wraps: true, span, .. }) if span == mask(leaf.bits))
        && matches!(leaf.bits, 8 | 16 | 32)
}

impl<'a> Writer<'_, '_, 'a> {
    /// How each leaf of a list item is written directly, if the item is written that way.
    /// It pays when the item is one leaf, holds a float (which then skips `F32Bits`), or is
    /// all raw ints and floats.
    pub(super) fn whole_writes(&self, element: NodeId, context: Context) -> Option<Vec<Direct>> {
        let layout = self.emitter.layout;
        if !context.aligned || !layout.tails(element).is_empty() || !layout.groups(element).is_empty() {
            return None;
        }
        let leaves = layout.leaves(element);
        let writes = leaves.iter().map(Direct::of).collect::<Option<Vec<_>>>()?;
        let floats = leaves.iter().any(|leaf| matches!(leaf.kind, LeafKind::Value(Codec::F32)));
        let raw = leaves.iter().all(|leaf| is_raw_int(leaf) || matches!(leaf.kind, LeafKind::Value(Codec::F32)));
        (leaves.len() == 1 || floats || raw).then_some(writes)
    }

    pub(super) fn write_whole(
        &self,
        element: NodeId,
        writes: &[Direct],
        items: &Items<'a>,
        context: Context,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let byte = emitter.temp('B');
        let vectors: Vec<([LeafSlot; 3], Name<'a>)> =
            emitter.layout.byte_vectors(element).into_iter().map(|axes| (axes, emitter.temp('A'))).collect();
        let mut body = vec![items.fetch(self)];
        body.extend(self.write_whole_item(element, writes, byte, &vectors, context));
        let mut block = vec![local(byte, ast.floor_div(self.cursor(), ast.number(8)))];
        for (_, sum) in &vectors {
            block.push(Stmt::Local(*sum, Some("Vector3".into()), Some(ast.fixed(VECTOR3_ZERO))));
        }
        block.push(Stmt::For(items.position, ast.number(1), items.total, body));
        for (axes, sum) in &vectors {
            let place = self.place(context, self.vector_path(element, axes));
            let message = format!("Courier: {place} must have finite components, not NaN or infinity");
            block.push(when(ast.ne(ast.name(*sum), ast.fixed(VECTOR3_ZERO)), vec![self.fail(message)]));
        }
        let bits = emitter.layout.node(element).bits;
        vec![Stmt::Do(block), increase(self.cursor(), ast.mul(items.total, ast.number(bits)))]
    }

    fn vector_path(&self, element: NodeId, axes: &[LeafSlot; 3]) -> PathId {
        let axis = self.emitter.layout.leaf(element, axes[0]).path;
        self.emitter.layout.path(axis).parent.expect("an axis is a field of its vector")
    }

    /// Writes one item at `byte` and moves `byte` past it. Each vector in `vectors` is
    /// written whole and adds `vector * 0` to its sum, which stays zero only while every
    /// component is finite.
    fn write_whole_item(
        &self,
        element: NodeId,
        writes: &[Direct],
        byte: Name<'a>,
        vectors: &[([LeafSlot; 3], Name<'a>)],
        context: Context,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let bytes = emitter.layout.node(element).bits / 8;
        emitter.scope(emitter.layout.node(element).base, || {
            let locals = WriteLocals::new(emitter, element);
            let first_axis = |slot: usize| vectors.iter().any(|(axes, _)| axes[0].0 as usize == slot);
            let other_axis =
                |slot: usize| vectors.iter().any(|(axes, _)| axes[1..].iter().any(|axis| axis.0 as usize == slot));
            let mut out = self.early_values(element, &locals, context);
            let scalar = |slot: usize| !first_axis(slot) && !other_axis(slot);
            out.extend(self.store_leaves(
                element,
                &locals,
                context,
                Stores { include: &scalar, predeclared: &[], raw: true },
            ));
            for (axes, sum) in vectors {
                let vector = locals.leaves[axes[0].0 as usize];
                out.push(Stmt::Local(
                    vector,
                    Some("Vector3".into()),
                    Some(emitter.read(self.vector_path(element, axes))),
                ));
                out.push(increase(ast.name(*sum), ast.mul(ast.name(vector), ast.number(0))));
            }
            let leaves = emitter.layout.leaves(element);
            let mut order: Vec<usize> = (0..leaves.len()).filter(|slot| !other_axis(*slot)).collect();
            order.sort_by_key(|slot| std::cmp::Reverse(leaves[*slot].position));
            for slot in order {
                let offset = leaves[slot].position / 8;
                let at = if offset == 0 { ast.name(byte) } else { ast.add(ast.name(byte), ast.number(offset)) };
                let write = if first_axis(slot) { WRITEVEC } else { writes[slot].write() };
                out.push(Stmt::Call(ast.invoke(write, [self.stream(), at, ast.name(locals.leaves[slot])])));
            }
            out.push(increase(ast.name(byte), ast.number(bytes)));
            out
        })
    }

    /// A list of one-leaf items of one or two bytes: four bytes' worth of items are summed
    /// into one `writeu32`, and the items left over are written one at a time.
    pub(super) fn write_grouped(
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
        let mut group = vec![local(end, ast.mul(ast.name(step), ast.number(factor)))];
        let mut terms = Vec::new();
        for at in 0..factor {
            let item = emitter.temp('X');
            emitter.bind(base, Base::Local(item));
            let back = f64::from(factor - 1 - at);
            let index = if back == 0.0 { ast.name(end) } else { ast.minus(ast.name(end), back) };
            group.push(local(item, ast.index(list, index)));
            let mut stored = None;
            group.extend(emitter.scope(base, || {
                let locals = WriteLocals::new(emitter, element);
                let mut out = self.early_values(element, &locals, context);
                out.extend(self.store_leaves(element, &locals, context, Stores::ALL));
                stored = Some(locals.leaves[0]);
                out
            }));
            let value = ast.name(stored.expect("an item of one leaf"));
            let weight = 1u64 << (at * bits);
            terms.push(if weight == 1 { value } else { ast.mul(value, ast.hex(weight)) });
        }
        group.push(Stmt::Call(ast.invoke(WRITEU32, [self.stream(), ast.name(byte), ast.sum(terms)])));
        group.push(increase(ast.name(byte), ast.number(4)));
        emitter.bind(base, Base::Local(items.item));
        let mut single = vec![items.fetch(self)];
        single.extend(self.write_whole_item(element, &[write], byte, &[], context));
        let groups = ast.floor_div(items.total, ast.number(factor));
        let done = ast.mul(groups, ast.number(factor));
        vec![
            Stmt::Do(vec![
                local(byte, ast.floor_div(self.cursor(), ast.number(8))),
                Stmt::For(step, ast.number(1), groups, group),
                Stmt::For(items.position, ast.add(done, ast.number(1)), items.total, single),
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
        self.emitter.layout.byte_vectors(node)
    }

    /// Reads a whole vector into `name`, refusing NaN or infinity in any component.
    pub(super) fn vector_assign(&self, context: ReadContext<'a>, leaf: &Leaf, name: Name<'a>) -> Block<'a> {
        let ast = self.emitter.ast;
        let offset = at_byte(ast, leaf.position / 8);
        let nonfinite = ast.mul(ast.name(name), ast.number(0));
        let check = match context.sums.vectors {
            Some(sum) => increase(ast.name(sum), nonfinite),
            None => when(ast.ne(nonfinite, ast.fixed(VECTOR3_ZERO)), vec![self.refuse()]),
        };
        vec![assign(ast.name(name), ast.invoke(READVEC, [self.source(), offset])), check]
    }

    /// Reads a padded list of one-leaf items of one or two bytes four bytes at a time, checking
    /// the largest of each four once. Returns the loop and how many items it reads; the
    /// caller reads the rest one at a time.
    pub(super) fn read_grouped(
        &self,
        context: ReadContext<'a>,
        element: NodeId,
        total: ExprId,
        base: Name<'a>,
        list: Name<'a>,
    ) -> (Stmt<'a>, ExprId) {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let bytes = emitter.layout.node(element).bits / 8;
        let factor = 4 / bytes;
        let (step, end, first) = (emitter.temp('P'), emitter.temp('E'), emitter.temp('F'));
        let start = ast.minus(ast.name(end), f64::from(factor - 1));
        let offset = if bytes == 1 { start } else { ast.mul(start, ast.number(bytes)) };
        let mut group = vec![
            local(end, ast.mul(ast.name(step), ast.number(factor))),
            local(first, ast.add(ast.name(base), offset)),
        ];
        let check_max = emitter.layout.leaves(element)[0].check_max;
        let mut raws = Vec::new();
        for at in 0..factor {
            let byte = if at == 0 { ast.name(first) } else { ast.add(ast.name(first), ast.number(at * bytes)) };
            let mut item = ReadContext { start: Start::ItemByte(byte), ..context };
            if check_max.is_some() {
                let raw = emitter.temp('R');
                group.push(Stmt::Local(raw, Some("number".into()), None));
                item.raw = Some(raw);
                raws.push(ast.name(raw));
            }
            let value = self.node_read(item, element, HeadCheck::Done, None, &mut group);
            let ahead = f64::from(factor - 1 - at);
            let index = if ahead == 0.0 { ast.name(end) } else { ast.minus(ast.name(end), ahead) };
            group.push(assign(ast.index(ast.name(list), index), value));
        }
        if let Some(max) = check_max {
            let pairs: Vec<ExprId> = raws.chunks(2).map(|pair| ast.invoke(MAX, [pair[0], pair[1]])).collect();
            let highest = if let [one, two] = pairs[..] { ast.invoke(MAX, [one, two]) } else { pairs[0] };
            group.push(when(ast.gt(highest, ast.number(max as f64)), vec![self.refuse()]));
        }
        let groups = ast.floor_div(total, ast.number(factor));
        let done = ast.mul(groups, ast.number(factor));
        (Stmt::For(step, ast.number(1), groups, group), done)
    }
}
