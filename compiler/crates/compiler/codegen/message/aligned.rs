//! Aligned floats: the floats, doubles and full-precision vectors of an event that holds
//! enough of them, sent after its head on bytes (`Tail::Aligned`). A run of them in a row
//! takes one padding, one room check and one finite check, and each axis one buffer call.
//!
//! The cursor is moved past the head and padded in one step: the head's bits are passed in as
//! `behind`, as the bits the cursor has not yet moved past.

use super::read::Reader;
use super::values::F32_LIMIT;
use super::write::{Context, Writer, number};
use crate::layout::{Codec, Layout, LeafKind, NodeId, PathId, Shape, Tail};
use crate::luau::builtins::{ABS, BAND, READF32, READF64, RSHIFT, WRITEF32, WRITEF64};
use crate::luau::{Ast, BinOp, Block, ExprId, Name, Stmt, assign, increase, local, when};

/// The cursor `behind` bits on, padded up to the next byte.
pub(super) fn aligned_cursor(ast: &Ast<'_>, behind: u32) -> ExprId {
    let past = ast.add(ast.fixed("Cursor"), ast.number(behind + 7));
    ast.invoke(BAND, [past, ast.hex(0xFFFF_FFF8)])
}

/// The nodes of the run of aligned floats that starts at tail `index` of `node`.
pub(super) fn aligned_run(layout: &Layout, node: NodeId, index: usize) -> Vec<NodeId> {
    let run = layout.tails(node)[index..].iter().map_while(|tail| match *tail {
        Tail::Aligned { node, .. } => Some(node),
        _ => None,
    });
    run.collect()
}

/// Whether tail `index` of `node` is aligned and not the first of its run.
pub(super) fn continues_run(layout: &Layout, node: NodeId, index: usize) -> bool {
    let tails = layout.tails(node);
    index > 0 && matches!(tails[index], Tail::Aligned { .. }) && matches!(tails[index - 1], Tail::Aligned { .. })
}

/// Whether a node's tails are all aligned floats, of which it has some: its size is known.
pub(super) fn is_sized(layout: &Layout, node: NodeId) -> bool {
    let tails = layout.tails(node);
    !tails.is_empty() && tails.iter().all(|tail| matches!(tail, Tail::Aligned { .. }))
}

/// Moves the cursor past a run of aligned floats of `bits` that starts at bit `start`.
pub(super) fn past_aligned<'a>(ast: &Ast<'a>, start: Name<'a>, bits: u32) -> Stmt<'a> {
    assign(ast.fixed("Cursor"), ast.add(ast.name(start), ast.number(bits)))
}

/// The bits a run of aligned floats takes.
pub(super) fn run_bits(layout: &Layout, nodes: &[NodeId]) -> u32 {
    nodes.iter().map(|node| layout.node(*node).bits).sum()
}

/// How an aligned float's leaf is written and read: an f32 or an f64.
#[derive(Clone, Copy)]
enum Float {
    Single,
    Double,
}

/// The float of a leaf, none for a double's high word, which its low word's call covers.
fn float_of(kind: LeafKind) -> Option<Float> {
    match kind {
        LeafKind::Value(Codec::F32) => Some(Float::Single),
        LeafKind::Value(Codec::F64 { high: false }) => Some(Float::Double),
        LeafKind::Value(Codec::F64 { high: true }) => None,
        _ => panic!("an aligned float's leaves are floats"),
    }
}

/// `byte + offset`.
fn at<'a>(ast: &Ast<'a>, byte: Name<'a>, offset: u32) -> ExprId {
    if offset == 0 { ast.name(byte) } else { ast.add(ast.name(byte), ast.number(offset)) }
}

/// Whether `value`, written as `float`, is finite: an f32 also below the f32 limit, past
/// which it would be written as infinity.
fn is_finite<'a>(ast: &Ast<'a>, value: Name<'a>, float: Float) -> ExprId {
    let value = ast.name(value);
    match float {
        Float::Single => ast.lt(ast.invoke(ABS, [value]), ast.number(F32_LIMIT)),
        Float::Double => ast.eq(ast.sub(value, value), ast.number(0)),
    }
}

/// Whether every one of `values` is finite.
fn all_finite<'a>(ast: &Ast<'a>, values: &[(Name<'a>, Float)]) -> ExprId {
    let tests = values.iter().map(|(value, float)| is_finite(ast, *value, *float));
    tests.reduce(|all, test| ast.binary(BinOp::And, all, test)).expect("an aligned float has a value")
}

impl<'a> Writer<'_, '_, 'a> {
    /// The error for an aligned float that is not finite, as a vector's or a number's.
    fn non_finite_message(&self, context: Context, node: NodeId) -> String {
        let layout = self.emitter.layout;
        let place = self.place(context, layout.node(node).base);
        match layout.shape(layout.node(node).shape) {
            Shape::Vector(_) => format!("Courier: {place} must have finite components, not NaN or infinity"),
            _ => format!("Courier: {place} must be a finite number, not NaN or infinity"),
        }
    }

    /// Writes the run of aligned floats `nodes`, the first at `path`, `behind` bits past the
    /// cursor: pads to a byte, reads every value, checks they are all finite at once, then
    /// writes each axis with a buffer call.
    pub(super) fn write_aligned(&self, path: PathId, nodes: &[NodeId], context: Context, behind: u32) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let layout = emitter.layout;
        let bits = run_bits(layout, nodes);
        let mut out: Block<'a> = self.mark(path, behind).into_iter().collect();
        out.push(assign(self.cursor(), aligned_cursor(ast, behind)));
        if !self.sized {
            out.push(self.room(Some(ast.number(bits))));
        }
        let byte = emitter.temp('B');
        let mut block = vec![local(byte, ast.floor_div(self.cursor(), ast.number(8)))];
        let mut each = Vec::new();
        let mut writes = Vec::new();
        let mut offset = 0;
        for &node in nodes {
            let mut values = Vec::new();
            block.extend(emitter.scope(layout.node(node).base, || {
                let mut loads = Vec::new();
                for leaf in layout.leaves(node) {
                    let Some(float) = float_of(leaf.kind) else { continue };
                    let value = emitter.temp('X');
                    loads.push(number(value, emitter.read(leaf.path)));
                    let write = match float {
                        Float::Single => WRITEF32,
                        Float::Double => WRITEF64,
                    };
                    let at = at(ast, byte, offset + leaf.position / 8);
                    writes.push(Stmt::Call(ast.invoke(write, [self.stream(), at, ast.name(value)])));
                    values.push((value, float));
                }
                loads
            }));
            each.push((node, values));
            offset += layout.node(node).bits / 8;
        }
        // One test for the whole run, then one per value to name the one that is not finite.
        let every: Vec<(Name<'a>, Float)> = each.iter().flat_map(|(_, values)| values.iter().copied()).collect();
        let mut blame = Vec::new();
        for (position, (node, values)) in each.iter().enumerate() {
            let fail = self.fail(self.non_finite_message(context, *node));
            if position + 1 == each.len() {
                blame.push(fail);
            } else {
                blame.push(when(ast.not(all_finite(ast, values)), vec![fail]));
            }
        }
        block.push(when(ast.not(all_finite(ast, &every)), blame));
        block.extend(writes);
        out.push(Stmt::Do(block));
        out.push(increase(self.cursor(), ast.number(bits)));
        out
    }
}

/// A run of aligned floats read: the statements that read and check them, and each one's
/// value, a vector made from its axes' locals only where it is used: made into a local before
/// a handler's table, Bench's Input read 10% slower natively.
pub(super) struct AlignedReads<'a> {
    pub(super) statements: Block<'a>,
    pub(super) values: Vec<ExprId>,
}

impl<'a> Reader<'_, '_, 'a> {
    /// Reads the run of aligned floats `nodes` from bit `start`, on a byte and checked to fit,
    /// refusing NaN or infinity with `refuse` where the reader checks values. The caller moves
    /// the cursor past them with `past_aligned`.
    pub(super) fn read_aligned(
        &self,
        nodes: &[NodeId],
        start: Name<'a>,
        refuse: &dyn Fn() -> Block<'a>,
    ) -> AlignedReads<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let layout = emitter.layout;
        let byte = emitter.temp('B');
        let mut out = vec![local(byte, ast.invoke(RSHIFT, [ast.name(start), ast.number(3)]))];
        // An f32 is at most about 3.4e38, so f32s cannot add up past an f64's range; a double
        // is added as `x * 0`, which is 0 while it is finite.
        let mut terms = Vec::new();
        let mut values = Vec::new();
        let mut offset = 0;
        for &node in nodes {
            let leaves = layout.leaves(node);
            let mut read = vec![ast.nil(); leaves.len()];
            for (slot, leaf) in leaves.iter().enumerate() {
                let Some(float) = float_of(leaf.kind) else { continue };
                let name = emitter.temp('V');
                let (call, term) = match float {
                    Float::Single => (READF32, ast.name(name)),
                    Float::Double => (READF64, ast.mul(ast.name(name), ast.number(0))),
                };
                let at = at(ast, byte, offset + leaf.position / 8);
                out.push(number(name, ast.invoke(call, [self.source(), at])));
                terms.push(term);
                // A double's value stands at its high word, which follows its low word.
                let slot = if matches!(float, Float::Double) { slot + 1 } else { slot };
                read[slot] = ast.name(name);
            }
            let shape = layout.node(node).shape;
            values.push(self.shape_value(shape, &read, &[], &[], None));
            offset += layout.node(node).bits / 8;
        }
        if self.checks_values() {
            let non_finite = ast.ne(ast.mul(ast.sum(terms), ast.number(0)), ast.number(0));
            out.push(when(non_finite, refuse()));
        }
        AlignedReads { statements: out, values }
    }

    /// Reads a run of aligned floats as `read_aligned` does, into the locals `names`.
    pub(super) fn read_aligned_into(&self, nodes: &[NodeId], start: Name<'a>, names: &[Name<'a>], out: &mut Block<'a>) {
        let AlignedReads { statements, values } = self.read_aligned(nodes, start, &|| vec![self.refuse()]);
        out.extend(statements);
        out.extend(names.iter().zip(values).map(|(name, value)| local(*name, value)));
        out.push(past_aligned(self.emitter.ast, start, run_bits(self.emitter.layout, nodes)));
    }
}
