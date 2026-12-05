//! Splitting a large head into segments.
//!
//! Each word and leaf of a head takes a Luau local, and a Luau function may have only
//! `MAX_LOCALS` alive at once. A head that would need more than `MAX_HEAD_LOCALS` is written
//! and read a segment at a time, each segment in its own `do` block so its locals end with it.
//!
//! Leaves that one call stores form an atom (see `atoms`), and a writer's segment never ends
//! inside one.

use std::ops::Range;

use super::values::{CFrameAxis, cframe_axes, is_stored_early};
use super::write::{Writer, local_number};
use crate::layout::{Encoding, Layout, LeafKind, NodeId, SEGMENT_WORDS, word_of};
use crate::luau::limits::MAX_LOCALS;
use crate::luau::{Block, ExprId, Name, Stmt, assign};

/// The most locals a head may need before it is split: three fifths of `MAX_LOCALS`, which leaves
/// the rest for the function around the head.
const MAX_HEAD_LOCALS: usize = MAX_LOCALS as usize * 3 / 5;

/// Whether a head is read in one segment, or a segment at a time to keep its locals few.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HeadSize {
    Whole,
    Segments,
}

/// How a writer splits a head into segments.
pub(super) struct Segments {
    /// The words each segment writes.
    pub(super) words: Vec<Range<u32>>,
    /// The segment that stores each leaf's value.
    pub(super) owners: Vec<usize>,
    /// The leaves stored in one segment and used by another, so declared before every segment.
    pub(super) predeclared: Vec<bool>,
}

/// A local that one call's result is stored in: a leaf's own, when `slot` names the leaf, or
/// one of the call's other results.
#[derive(Debug, Clone, Copy)]
pub(super) struct Target<'a> {
    pub(super) name: Name<'a>,
    pub(super) slot: Option<usize>,
}

impl<'a> Target<'a> {
    /// The local of the leaf at `slot`.
    pub(super) fn leaf(locals: &[Name<'a>], slot: usize) -> Target<'a> {
        Target { name: locals[slot], slot: Some(slot) }
    }
}

/// Whether leaf `slot` is declared before the segments. A short slice means none is.
fn is_predeclared(predeclared: &[bool], slot: usize) -> bool {
    predeclared.get(slot).copied().unwrap_or(false)
}

/// The word holding the last bit of a leaf of `bits` bits at `position`.
fn last_word(position: u32, bits: u32) -> u32 {
    word_of(position + bits.max(1) - 1)
}

/// The segment holding the word a bit position falls in.
fn segment_of(segments: &[Range<u32>], position: u32) -> usize {
    segment_of_word(segments, word_of(position))
}

/// The segment holding `word`.
fn segment_of_word(segments: &[Range<u32>], word: u32) -> usize {
    segments.iter().position(|segment| segment.contains(&word)).expect("a leaf's word is in a segment")
}

/// Whether a node's head needs too many locals to be written or read in one segment: two per
/// word while it is assembled, one per leaf, and one per group and each of its members.
pub(super) fn is_wide(layout: &Layout, node: NodeId) -> bool {
    let groups: usize = layout.groups(node).iter().map(|group| group.members.len() + 1).sum();
    2 * layout.node(node).words() as usize + layout.leaves(node).len() + groups > MAX_HEAD_LOCALS
}

/// The one segment of a head that is not split: all its words.
fn one_segment(layout: &Layout, node: NodeId) -> Vec<Range<u32>> {
    std::iter::once(0..layout.node(node).words()).collect()
}

/// The words of each segment a reader reads.
pub(super) fn read_segments(layout: &Layout, node: NodeId) -> Vec<Range<u32>> {
    let words = layout.node(node).words();
    if !is_wide(layout, node) {
        return one_segment(layout, node);
    }
    (0..words).step_by(SEGMENT_WORDS as usize).map(|start| start..(start + SEGMENT_WORDS).min(words)).collect()
}

/// The words a reader's segment must load: one more when a leaf starting in it runs past it.
pub(super) fn reach(layout: &Layout, node: NodeId, segment: &Range<u32>) -> Range<u32> {
    let words = layout.node(node).words();
    let crosses = layout.leaves(node).iter().any(|leaf| {
        leaf.is_placed() && segment.contains(&leaf.word()) && last_word(leaf.position(), leaf.bits()) >= segment.end
    });
    if crosses && segment.end < words { segment.start..segment.end + 1 } else { segment.clone() }
}

/// The words of each segment a writer writes. A segment cannot end inside an atom of several
/// leaves, since one statement stores them.
fn split_words(layout: &Layout, node: NodeId, atoms: &[usize]) -> Vec<Range<u32>> {
    let leaves = layout.leaves(node);
    let words = layout.node(node).words();
    let mut span: Vec<Option<(u32, u32)>> = vec![None; leaves.len()];
    for (slot, leaf) in leaves.iter().enumerate().filter(|(_, leaf)| leaf.is_placed()) {
        let (first, last) = (leaf.word(), last_word(leaf.position(), leaf.bits()));
        let known = span[atoms[slot]].get_or_insert((first, last));
        *known = (known.0.min(first), known.1.max(last));
    }
    let mut size = vec![0; leaves.len()];
    for &atom in atoms {
        size[atom] += 1;
    }
    let splits_atom = |at: u32| {
        span.iter()
            .enumerate()
            .any(|(atom, known)| size[atom] > 1 && known.is_some_and(|(first, last)| first < at && last >= at))
    };
    let mut segments = Vec::new();
    let mut start = 0;
    while start < words {
        let mut end = (start + SEGMENT_WORDS).min(words);
        while end < words && splits_atom(end) {
            end += 1;
        }
        segments.push(start..end);
        start = end;
    }
    segments
}

/// The segment that first needs each leaf: where it is placed, or where its group's number is assembled.
fn first_uses(layout: &Layout, node: NodeId, segments: &[Range<u32>]) -> Vec<usize> {
    let leaves = layout.leaves(node);
    let mut used = vec![0; leaves.len()];
    for (slot, leaf) in leaves.iter().enumerate().filter(|(_, leaf)| leaf.is_placed()) {
        used[slot] = segment_of(segments, leaf.position());
    }
    for group in layout.groups(node) {
        let summed = segment_of(segments, leaves[group.low.index()].position());
        for member in &group.members {
            used[member.index()] = summed;
        }
        for part in std::iter::once(group.low).chain(group.high) {
            used[part.index()] = summed.min(used[part.index()]);
        }
    }
    used
}

/// The segment that stores each leaf: the first segment any leaf of its atom is needed in.
fn first_owner_segments(atoms: &[usize], used: &[usize]) -> Vec<usize> {
    let mut first = vec![usize::MAX; atoms.len()];
    for (slot, &atom) in atoms.iter().enumerate() {
        first[atom] = first[atom].min(used[slot]);
    }
    atoms.iter().map(|&atom| first[atom]).collect()
}

impl<'a> Writer<'_, '_, 'a> {
    /// For each leaf, the first leaf of the atom it is stored with: a cframe's position and
    /// rotation, a unit vector's two parts, or a double's two words, come from one call.
    fn atoms(&self, node: NodeId) -> Vec<usize> {
        let layout = self.emitter.layout;
        let leaves = layout.leaves(node);
        let mut atoms: Vec<usize> = (0..leaves.len()).collect();
        for (slot, axis) in cframe_axes(layout, node).into_iter().enumerate() {
            if let Some(CFrameAxis { rotation, .. }) = axis {
                atoms[slot] = rotation;
            }
        }
        for (slot, leaf) in leaves.iter().enumerate() {
            match leaf.kind {
                LeafKind::Rotation { part, .. } if part > 0 => atoms[slot] = slot - part as usize,
                LeafKind::Value(Encoding::F64 { high: true }) | LeafKind::Unit { part: 1, .. } => {
                    atoms[slot] = slot - 1
                }
                LeafKind::Rotation { .. }
                | LeafKind::Unit { .. }
                | LeafKind::Value(_)
                | LeafKind::Presence
                | LeafKind::Changed
                | LeafKind::ByItem
                | LeafKind::Count { .. }
                | LeafKind::Tag { .. }
                | LeafKind::Group { .. } => {}
            }
        }
        atoms
    }

    /// The leaves stored in one segment and used in another, which must be declared before
    /// every segment.
    fn predeclared(&self, node: NodeId, segments: &[Range<u32>], owners: &[usize], used: &[usize]) -> Vec<bool> {
        let layout = self.emitter.layout;
        let leaves = layout.leaves(node);
        let last_segment =
            |slot: usize| segment_of_word(segments, last_word(leaves[slot].position(), leaves[slot].bits()));
        let mut predeclared: Vec<bool> = (0..leaves.len())
            .map(|slot| {
                if leaves[slot].is_placed() {
                    owners[slot] != segment_of(segments, leaves[slot].position()) || owners[slot] != last_segment(slot)
                } else {
                    owners[slot] != used[slot]
                }
            })
            .collect();
        for group in layout.groups(node) {
            let summed = segment_of(segments, leaves[group.low.index()].position());
            for part in std::iter::once(group.low).chain(group.high) {
                let slot = part.index();
                predeclared[slot] =
                    segment_of(segments, leaves[slot].position()) != summed || last_segment(slot) != summed;
            }
        }
        // Flags and early values are declared before the head anyway.
        for (slot, leaf) in leaves.iter().enumerate() {
            predeclared[slot] &= !is_stored_early(self.emitter.schema, leaf.kind);
        }
        predeclared
    }

    /// How the head of `node` is split into segments: one segment unless it is wide.
    pub(super) fn segments(&self, node: NodeId) -> Segments {
        let layout = self.emitter.layout;
        let leaves = layout.leaves(node);
        if !is_wide(layout, node) {
            return Segments {
                words: one_segment(layout, node),
                owners: vec![0; leaves.len()],
                predeclared: vec![false; leaves.len()],
            };
        }
        let atoms = self.atoms(node);
        let words = split_words(layout, node, &atoms);
        let used = first_uses(layout, node, &words);
        let owners = first_owner_segments(&atoms, &used);
        let predeclared = self.predeclared(node, &words, &owners, &used);
        Segments { words, owners, predeclared }
    }

    /// Stores `value` in leaf `slot`'s local: declares it, or assigns it if it was predeclared.
    pub(super) fn bind(&self, slot: usize, locals: &[Name<'a>], value: ExprId, predeclared: &[bool]) -> Stmt<'a> {
        if is_predeclared(predeclared, slot) {
            return assign(self.emitter.ast.name(locals[slot]), value);
        }
        local_number(locals[slot], value)
    }

    /// Stores the results of one call in several locals. A target with a slot is that leaf's
    /// local; a predeclared one gets a temporary that is then assigned to it.
    pub(super) fn unpack(
        &self,
        targets: &[Target<'a>],
        value: ExprId,
        locals: &[Name<'a>],
        predeclared: &[bool],
    ) -> Block<'a> {
        let ast = self.emitter.ast;
        let mut names = Vec::with_capacity(targets.len());
        let mut stores = Vec::new();
        for &Target { name, slot } in targets {
            match slot {
                Some(slot) if is_predeclared(predeclared, slot) => {
                    let temporary = self.emitter.temp('T');
                    names.push(temporary);
                    stores.push(self.bind(slot, locals, ast.name(temporary), predeclared));
                }
                Some(_) | None => names.push(name),
            }
        }
        let mut out = vec![Stmt::Locals { names, ty: Some("number".into()), value }];
        out.extend(stores);
        out
    }
}
