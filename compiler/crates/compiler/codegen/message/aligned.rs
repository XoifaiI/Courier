//! Aligned floats: the floats, doubles and full-precision vectors of an event that holds
//! enough of them, sent after its head on bytes (`Tail::Aligned`). A run of them in a row
//! takes one padding and one room check, each float/double one buffer call and each vector one
//! `buffer.writevectorf32x2`/`x3` or `buffer.readvectorf32x2`/`x3` call.
//!
//! `behind` is the number of head bits the cursor has not yet moved past. Padding is computed
//! from there in one step.

use super::head::byte_plus;
use super::read::Reader;
use super::whole::{vector_read, vector_write};
use super::write::{Writer, local_number};
use crate::layout::{ByteVector, Encoding, Layout, LeafKind, NodeId, PathId, Tail};
use crate::luau::builtins::{BAND, READF32, READF64, RSHIFT, WRITEF32, WRITEF64};
use crate::luau::{Ast, Block, ExprId, Name, Stmt, assign, increase, local, typed_local};

/// The cursor `behind` bits on, padded up to the next byte.
pub(super) fn aligned_cursor(ast: &Ast<'_>, behind: u32) -> ExprId {
    let past = ast.add(ast.fixed("Cursor"), ast.number(behind + 7));
    ast.invoke(BAND, [past, ast.hex(0xffff_fff8)])
}

/// Moves `Cursor`, a writer's or a reader's, up to the next byte, where a padded list starts.
pub(super) fn align_cursor<'a>(ast: &Ast<'a>) -> Stmt<'a> {
    assign(ast.fixed("Cursor"), aligned_cursor(ast, 0))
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
        LeafKind::Value(Encoding::F32) => Some(Float::Single),
        LeafKind::Value(Encoding::F64 { high: false }) => Some(Float::Double),
        LeafKind::Value(Encoding::F64 { high: true }) => None,
        _ => panic!("an aligned float's leaves are floats"),
    }
}

/// If an aligned tail node is a full-precision 2D or 3D vector, returns its `ByteVector` kind.
fn aligned_vector(layout: &Layout, node: NodeId) -> Option<ByteVector> {
    layout.byte_vectors(node).into_iter().next()
}

impl<'a> Writer<'_, '_, 'a> {
    /// Writes the run of aligned floats `nodes`, the first at `path`, `behind` bits past the
    /// cursor: pads to a byte, then writes each vector with `WRITEVEC` and each scalar float with
    /// `WRITEF32`/`WRITEF64`.
    pub(super) fn write_aligned(&self, path: PathId, nodes: &[NodeId], behind: u32) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let layout = emitter.layout;
        let bits = run_bits(layout, nodes);
        let mut out: Block<'a> = self.mark(path, behind).into_iter().collect();
        out.push(assign(self.cursor(), aligned_cursor(ast, behind)));
        if !self.sized {
            out.push(self.check_room(ast.number(bits)));
        }
        let byte = emitter.temp('B');
        let mut block = vec![local(byte, ast.floor_div(self.cursor(), ast.number(8)))];
        let mut writes = Vec::new();
        let mut offset = 0;
        for &node in nodes {
            let base = layout.node(node).base;
            if let Some(vec) = aligned_vector(layout, node) {
                block.extend(emitter.scope(base, || {
                    let value = emitter.temp('X');
                    let at = byte_plus(ast, byte, offset);
                    writes.push(ast.run(ast.invoke(vector_write(vec), [self.stream(), at, ast.name(value)])));
                    vec![typed_local(value, "Vector3", emitter.read(base))]
                }));
            } else {
                block.extend(emitter.scope(base, || {
                    let mut loads = Vec::new();
                    for leaf in layout.leaves(node) {
                        let Some(float) = float_of(leaf.kind) else { continue };
                        let value = emitter.temp('X');
                        loads.push(local_number(value, emitter.read(leaf.path)));
                        let write = match float {
                            Float::Single => WRITEF32,
                            Float::Double => WRITEF64,
                        };
                        let at = byte_plus(ast, byte, offset + leaf.position() / 8);
                        writes.push(ast.run(ast.invoke(write, [self.stream(), at, ast.name(value)])));
                    }
                    loads
                }));
            }
            offset += layout.node(node).bits / 8;
        }
        block.extend(writes);
        out.push(Stmt::Do(block));
        out.push(increase(self.cursor(), ast.number(bits)));
        out
    }
}

/// The statements that read a run of aligned floats, and one value per node.
pub(super) struct AlignedReads<'a> {
    pub(super) statements: Block<'a>,
    pub(super) values: Vec<ExprId>,
}

impl<'a> Reader<'_, '_, 'a> {
    /// Reads the run of aligned floats `nodes` from bit `start`; the caller has
    /// padded to a byte and checked the room. The caller moves the cursor past them with `past_aligned`.
    pub(super) fn read_aligned(&self, nodes: &[NodeId], start: Name<'a>) -> AlignedReads<'a> {
        self.read_aligned_with(nodes, start, None)
    }

    fn read_aligned_with(&self, nodes: &[NodeId], start: Name<'a>, targets: Option<&[Name<'a>]>) -> AlignedReads<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let layout = emitter.layout;
        let byte = emitter.temp('B');
        let mut out = vec![local(byte, ast.invoke(RSHIFT, [ast.name(start), ast.number(3)]))];
        let mut values = Vec::new();
        let mut offset = 0;
        for (node_index, &node) in nodes.iter().enumerate() {
            if let Some(vec) = aligned_vector(layout, node) {
                let name = targets.map_or_else(|| emitter.temp('V'), |names| names[node_index]);
                let at = byte_plus(ast, byte, offset);
                out.push(typed_local(name, "Vector3", ast.invoke(vector_read(vec), [self.source(), at])));
                values.push(ast.name(name));
            } else {
                let leaves = layout.leaves(node);
                debug_assert_eq!(
                    leaves.iter().filter(|leaf| float_of(leaf.kind).is_some()).count(),
                    1,
                    "a non-vector aligned tail node holds one scalar float or double"
                );
                let mut read = vec![ast.nil(); leaves.len()];
                for (slot, leaf) in leaves.iter().enumerate() {
                    let Some(float) = float_of(leaf.kind) else { continue };
                    let name = targets.map_or_else(|| emitter.temp('V'), |names| names[node_index]);
                    let call = match float {
                        Float::Single => READF32,
                        Float::Double => READF64,
                    };
                    let at = byte_plus(ast, byte, offset + leaf.position() / 8);
                    out.push(local_number(name, ast.invoke(call, [self.source(), at])));
                    // A double's value stands at its high word, which follows its low word.
                    let slot = if matches!(float, Float::Double) { slot + 1 } else { slot };
                    read[slot] = ast.name(name);
                }
                let shape = layout.node(node).shape;
                values.push(self.shape_value(shape, &read, &[], &[], None));
            }
            offset += layout.node(node).bits / 8;
        }
        AlignedReads { statements: out, values }
    }

    /// Reads a run of aligned floats as `read_aligned` does, directly into the locals `names`.
    pub(super) fn read_aligned_into(&self, nodes: &[NodeId], start: Name<'a>, names: &[Name<'a>], out: &mut Block<'a>) {
        let AlignedReads { statements, .. } = self.read_aligned_with(nodes, start, Some(names));
        out.extend(statements);
        out.push(past_aligned(self.emitter.ast, start, run_bits(self.emitter.layout, nodes)));
    }
}
