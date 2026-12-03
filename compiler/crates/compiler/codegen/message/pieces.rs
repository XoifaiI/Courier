//! Splitting a large head into pieces.
//!
//! Each word and leaf of a head takes a Luau local, and a Luau function may have only
//! `MAX_LOCALS` alive at once. A head that would need more than `MAX_HEAD_LOCALS` is written
//! and read a piece at a time, each piece in its own `do` block so its locals end with it.

use std::ops::Range;

use super::values::{cframe_axes, is_chained};
use super::write::Writer;
use crate::layout::{Codec, Layout, LeafKind, NodeId};
use crate::luau::limits::MAX_LOCALS;
use crate::luau::{Block, ExprId, Name, Stmt, assign};

/// The most locals a head may need before it is split: three fifths of what Luau allows, as
/// the rest of the function needs some.
const MAX_HEAD_LOCALS: usize = MAX_LOCALS as usize * 3 / 5;

/// Whether a head is read in one piece, or a piece at a time to keep its locals few.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HeadSize {
    Whole,
    Pieces,
}

/// How many words each piece covers, at least.
const PIECE_WORDS: u32 = 16;

/// Whether a node's head needs too many locals to be written or read in one piece: two per
/// word while it is assembled, one per leaf, and one per group and each of its members.
pub(super) fn is_wide(layout: &Layout, node: NodeId) -> bool {
    let groups: usize = layout.groups(node).iter().map(|group| group.members.len() + 1).sum();
    2 * layout.node(node).words() as usize + layout.leaves(node).len() + groups > MAX_HEAD_LOCALS
}

/// The words of each piece a reader reads.
pub(super) fn read_pieces(layout: &Layout, node: NodeId) -> Vec<Range<u32>> {
    let words = layout.node(node).words();
    if !is_wide(layout, node) {
        return std::iter::once(0..words).collect();
    }
    (0..words).step_by(PIECE_WORDS as usize).map(|start| start..(start + PIECE_WORDS).min(words)).collect()
}

/// The words a reader's piece must load: one more when a leaf starting in it runs past it.
pub(super) fn reach(layout: &Layout, node: NodeId, piece: &Range<u32>) -> Range<u32> {
    let words = layout.node(node).words();
    let crosses = layout.leaves(node).iter().any(|leaf| {
        leaf.is_placed() && piece.contains(&(leaf.position / 32)) && last_word(leaf.position, leaf.bits) >= piece.end
    });
    if crosses && piece.end < words { piece.start..piece.end + 1 } else { piece.clone() }
}

fn last_word(position: u32, bits: u32) -> u32 {
    (position + bits.max(1) - 1) / 32
}

/// How a writer splits a head into pieces.
pub(super) struct Pieces {
    /// The words each piece writes.
    pub(super) words: Vec<Range<u32>>,
    /// The piece that stores each leaf's value.
    pub(super) owner: Vec<usize>,
    /// The leaves stored in one piece and used by another, so declared before every piece.
    pub(super) predeclared: Vec<bool>,
}

/// The piece holding the word a bit position falls in.
fn piece_of(pieces: &[Range<u32>], position: u32) -> usize {
    pieces.iter().position(|piece| piece.contains(&(position / 32))).unwrap_or(0)
}

/// The words of each piece a writer writes. A piece cannot end inside an atom of several
/// leaves, since they are stored by one statement.
fn split_words(layout: &Layout, node: NodeId, atoms: &[usize]) -> Vec<Range<u32>> {
    let leaves = layout.leaves(node);
    let words = layout.node(node).words();
    let mut span: Vec<Option<(u32, u32)>> = vec![None; leaves.len()];
    for (slot, leaf) in leaves.iter().enumerate().filter(|(_, leaf)| leaf.is_placed()) {
        let (first, last) = (leaf.position / 32, last_word(leaf.position, leaf.bits));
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
    let mut pieces = Vec::new();
    let mut start = 0;
    while start < words {
        let mut end = (start + PIECE_WORDS).min(words);
        while end < words && splits_atom(end) {
            end += 1;
        }
        pieces.push(start..end);
        start = end;
    }
    pieces
}

/// The piece that first needs each leaf: where it is placed, or where its group is summed.
fn first_uses(layout: &Layout, node: NodeId, pieces: &[Range<u32>]) -> Vec<usize> {
    let leaves = layout.leaves(node);
    let mut used = vec![0; leaves.len()];
    for (slot, leaf) in leaves.iter().enumerate().filter(|(_, leaf)| leaf.is_placed()) {
        used[slot] = piece_of(pieces, leaf.position);
    }
    for group in layout.groups(node) {
        let summed = piece_of(pieces, leaves[group.low.0 as usize].position);
        for member in &group.members {
            used[member.0 as usize] = summed;
        }
        for part in std::iter::once(group.low).chain(group.high) {
            used[part.0 as usize] = summed.min(used[part.0 as usize]);
        }
    }
    used
}

/// The piece that stores each leaf: the first piece any leaf of its atom is needed in.
fn owners(atoms: &[usize], used: &[usize]) -> Vec<usize> {
    let mut first = vec![usize::MAX; atoms.len()];
    for (slot, &atom) in atoms.iter().enumerate() {
        first[atom] = first[atom].min(used[slot]);
    }
    atoms.iter().map(|&atom| first[atom]).collect()
}

impl<'a> Writer<'_, '_, 'a> {
    pub(super) fn pieces(&self, node: NodeId) -> Pieces {
        let layout = self.emitter.layout;
        let leaves = layout.leaves(node);
        if !is_wide(layout, node) {
            return Pieces {
                words: std::iter::once(0..layout.node(node).words()).collect(),
                owner: vec![0; leaves.len()],
                predeclared: vec![false; leaves.len()],
            };
        }
        let atoms = self.atoms(node);
        let words = split_words(layout, node, &atoms);
        let used = first_uses(layout, node, &words);
        let owner = owners(&atoms, &used);
        let predeclared = self.predeclared(node, &words, &owner, &used);
        Pieces { words, owner, predeclared }
    }

    /// The leaves stored in one piece and used in another, which must be declared before
    /// every piece.
    fn predeclared(&self, node: NodeId, pieces: &[Range<u32>], owner: &[usize], used: &[usize]) -> Vec<bool> {
        let layout = self.emitter.layout;
        let leaves = layout.leaves(node);
        let last_piece = |slot: usize| piece_of(pieces, leaves[slot].position + leaves[slot].bits.max(1) - 1);
        let mut predeclared: Vec<bool> = (0..leaves.len())
            .map(|slot| {
                if leaves[slot].is_placed() {
                    owner[slot] != piece_of(pieces, leaves[slot].position) || owner[slot] != last_piece(slot)
                } else {
                    owner[slot] != used[slot]
                }
            })
            .collect();
        for group in layout.groups(node) {
            let summed = piece_of(pieces, leaves[group.low.0 as usize].position);
            for part in std::iter::once(group.low).chain(group.high) {
                let slot = part.0 as usize;
                predeclared[slot] = piece_of(pieces, leaves[slot].position) != summed || last_piece(slot) != summed;
            }
        }
        // Flags and early values are declared before the head anyway.
        for (slot, leaf) in leaves.iter().enumerate() {
            predeclared[slot] &= self.stored_in_head(leaf.kind);
        }
        predeclared
    }

    /// Whether a leaf's value is stored while its head is written, rather than before.
    fn stored_in_head(&self, kind: LeafKind) -> bool {
        match kind {
            LeafKind::Value(Codec::Bool | Codec::Enum { optional: true, .. }) => false,
            LeafKind::Value(Codec::Enum { id, .. }) => !is_chained(self.emitter.schema, id),
            LeafKind::Value(_)
            | LeafKind::Count { .. }
            | LeafKind::Group { .. }
            | LeafKind::Rotation { .. }
            | LeafKind::Unit { .. } => true,
            LeafKind::Presence | LeafKind::Changed | LeafKind::Tag { .. } => false,
        }
    }

    /// For each leaf, the first leaf of the atom it is stored with: a cframe's position and
    /// rotation, a unit vector's two parts, or a double's two words, come from one call.
    fn atoms(&self, node: NodeId) -> Vec<usize> {
        let layout = self.emitter.layout;
        let leaves = layout.leaves(node);
        let mut atoms: Vec<usize> = (0..leaves.len()).collect();
        for (slot, axis) in cframe_axes(layout, node).into_iter().enumerate() {
            if let Some((rotation, _)) = axis {
                atoms[slot] = rotation;
            }
        }
        for (slot, leaf) in leaves.iter().enumerate() {
            match leaf.kind {
                LeafKind::Rotation { part, .. } if part > 0 => atoms[slot] = slot - part as usize,
                LeafKind::Value(Codec::F64 { high: true }) | LeafKind::Unit { part: 1, .. } => atoms[slot] = slot - 1,
                LeafKind::Rotation { .. }
                | LeafKind::Unit { .. }
                | LeafKind::Value(_)
                | LeafKind::Presence
                | LeafKind::Changed
                | LeafKind::Count { .. }
                | LeafKind::Tag { .. }
                | LeafKind::Group { .. } => {}
            }
        }
        atoms
    }

    /// Stores `value` in leaf `slot`'s local: declares it, or assigns it if it was predeclared.
    pub(super) fn bind(&self, slot: usize, locals: &[Name<'a>], value: ExprId, predeclared: &[bool]) -> Stmt<'a> {
        if predeclared.get(slot).copied().unwrap_or(false) {
            return assign(self.emitter.ast.name(locals[slot]), value);
        }
        super::write::number(locals[slot], value)
    }

    /// Stores the results of one call in several locals. A target with a slot is that leaf's
    /// local; a predeclared one gets a temporary that is then assigned to it.
    pub(super) fn unpack(
        &self,
        targets: &[(Name<'a>, Option<usize>)],
        value: ExprId,
        locals: &[Name<'a>],
        predeclared: &[bool],
    ) -> Block<'a> {
        let is_predeclared =
            |slot: Option<usize>| slot.is_some_and(|slot| predeclared.get(slot).copied().unwrap_or(false));
        let names: Vec<Name<'a>> = targets
            .iter()
            .map(|(name, slot)| if is_predeclared(*slot) { self.emitter.temp('T') } else { *name })
            .collect();
        let mut out = vec![Stmt::Locals(names.clone(), Some("number".into()), value)];
        for ((_, slot), name) in targets.iter().zip(names) {
            if let Some(slot) = slot.filter(|slot| is_predeclared(Some(*slot))) {
                out.push(self.bind(slot, locals, self.emitter.ast.name(name), predeclared));
            }
        }
        out
    }
}
