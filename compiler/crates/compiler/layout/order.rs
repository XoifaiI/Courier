//! The order of a node's leaves on the wire. A leaf that crosses from one 32-bit head word to
//! the next is joined from both words by its reader and split across both by its writer, so the
//! leaves are ordered to cross as few word boundaries as they can, in the same bits.
//!
//! The order works on atoms: runs of leaves that stay together, such as a double's two words
//! or a vector's three axes, given by their widths.

use super::types::{WORD_BITS, offset_in_word};

/// How many words each segment of a large head covers, at least (`codegen::message::segments`).
pub const SEGMENT_WORDS: u32 = 16;

/// The widest head whose leaves are ordered: one segment. A wider one keeps its fields' order,
/// since ordering would move values computed together, such as a CFrame's position and
/// rotation, into different segments, keeping more of them in locals at once than
/// `luau::limits::MAX_LOCALS` allows.
pub const MAX_ARRANGED_BITS: u32 = SEGMENT_WORDS * WORD_BITS;

/// The order to place atoms of these widths in, from bit `offset`, as indices. Each word is
/// filled in turn. An atom of a word or more starts a word when one starts. Otherwise the
/// atoms that fill the room left in the word exactly go there, the narrowest first so that
/// each ends on the word's end and a whole byte lands on a byte; with none, the word is
/// filled as far as it can be, and the narrowest atom left crosses into the next.
pub fn arrange(widths: &[u32], offset: u32) -> Vec<usize> {
    let mut left: Vec<usize> = (0..widths.len()).collect();
    let mut order = Vec::with_capacity(widths.len());
    let mut position = offset;
    while !left.is_empty() {
        let room = WORD_BITS - offset_in_word(position);
        let total: u32 = left.iter().map(|&atom| widths[atom]).sum();
        if total <= room {
            // The rest fits in this word: widest first from a word's start, else narrowest
            // first, so they end on its end.
            let narrowest_first = room < WORD_BITS;
            left.sort_by_key(|&atom| if narrowest_first { widths[atom] } else { u32::MAX - widths[atom] });
            order.extend(left);
            break;
        }
        if room == WORD_BITS
            && let Some(at) = left.iter().position(|&atom| widths[atom] >= WORD_BITS)
        {
            let atom = left.remove(at);
            position += widths[atom];
            order.push(atom);
            continue;
        }
        let mut fill = fullest_fill(widths, &left, room);
        let filled: u32 = fill.iter().map(|&atom| widths[atom]).sum();
        fill.sort_by_key(|&atom| widths[atom]);
        left.retain(|atom| !fill.contains(atom));
        position += filled;
        order.extend(fill);
        if filled < room {
            let at = (0..left.len())
                .min_by_key(|&at| widths[left[at]])
                .expect("the atoms left take more than the room, so the fill left one over");
            let atom = left.remove(at);
            position += widths[atom];
            order.push(atom);
        }
    }
    order
}

/// The atoms of `left` that fill as much of `room` bits as they can, preferring wider atoms,
/// then earlier ones: a subset sum over the widths up to `room`.
fn fullest_fill(widths: &[u32], left: &[usize], room: u32) -> Vec<usize> {
    let mut candidates: Vec<usize> = left.iter().copied().filter(|&atom| widths[atom] <= room).collect();
    candidates.sort_by_key(|&atom| u32::MAX - widths[atom]);
    // `from[sum]`: the atom that first reached `sum`, and the sum it was added to.
    let mut from: Vec<Option<(usize, u32)>> = vec![None; room as usize + 1];
    let mut reached = vec![false; room as usize + 1];
    reached[0] = true;
    for &atom in &candidates {
        let width = widths[atom];
        for sum in (width..=room).rev() {
            if reached[(sum - width) as usize] && !reached[sum as usize] {
                reached[sum as usize] = true;
                from[sum as usize] = Some((atom, sum - width));
            }
        }
    }
    let mut sum = (0..=room).rev().find(|&sum| reached[sum as usize]).expect("an empty fill is reached");
    let mut fill = Vec::new();
    while let Some((atom, before)) = from[sum as usize] {
        fill.push(atom);
        sum = before;
    }
    fill
}

#[cfg(test)]
mod tests {
    use super::super::types::word_of;
    use super::*;

    /// How many word boundaries the atoms cross, placed in `order` from `offset`, counting an
    /// atom wider than a word by the words it starts past its first.
    fn crossings(widths: &[u32], order: &[usize], offset: u32) -> u32 {
        let mut position = offset;
        let mut crossed = 0;
        for &atom in order {
            let width = widths[atom];
            let end = position + width - 1;
            let whole = if width >= WORD_BITS && position.is_multiple_of(WORD_BITS) {
                width.div_ceil(WORD_BITS) - 1
            } else {
                0
            };
            crossed += word_of(end) - word_of(position) - whole;
            position += width;
        }
        crossed
    }

    fn is_permutation(order: &[usize], count: usize) -> bool {
        let mut sorted = order.to_vec();
        sorted.sort_unstable();
        sorted == (0..count).collect::<Vec<_>>()
    }

    #[test]
    fn fills_the_id_slack_and_keeps_words_whole() {
        // After a 3-bit id: a u8, a u32, a u16, a flag, a u32, four flags, a u32 and a u16. In
        // order the first two u32s cross; ordered, nothing does.
        let widths = [8, 32, 16, 1, 32, 1, 1, 1, 1, 32, 16];
        let in_order: Vec<usize> = (0..widths.len()).collect();
        assert_eq!(crossings(&widths, &in_order, 3), 2);
        let order = arrange(&widths, 3);
        assert!(is_permutation(&order, widths.len()));
        assert_eq!(crossings(&widths, &order, 3), 0, "{order:?}");
    }

    #[test]
    fn puts_bytes_on_bytes() {
        // From bit 3, 5 bits then a byte then 16 bits fill the first word with each on its own
        // boundary.
        let widths = [16, 8, 5];
        let order = arrange(&widths, 3);
        assert_eq!(order, [2, 1, 0]);
    }

    #[test]
    fn starts_doubles_and_vectors_on_words() {
        for widths in [&[7, 64, 25, 96][..], &[20, 64]] {
            let order = arrange(widths, 0);
            assert_eq!(crossings(widths, &order, 0), 0, "{widths:?} {order:?}");
        }
    }

    #[test]
    fn never_crosses_more_than_in_order() {
        let cases: [(&[u32], u32); 6] = [
            (&[3, 7, 20, 13, 1, 1, 9, 32], 2),
            (&[10, 10, 10, 10, 10, 10], 0),
            (&[17, 17, 17, 17, 17], 5),
            (&[32, 32, 5, 64, 3, 1, 1], 4),
            (&[12, 20, 12, 20, 6, 26], 1),
            (&[1; 40], 3),
        ];
        for (widths, offset) in cases {
            let order = arrange(widths, offset);
            assert!(is_permutation(&order, widths.len()), "{widths:?}");
            let in_order: Vec<usize> = (0..widths.len()).collect();
            assert!(crossings(widths, &order, offset) <= crossings(widths, &in_order, offset), "{widths:?} {order:?}");
        }
    }
}
