//! Packs fields that waste bits into one number, so they share the waste.
//!
//! A leaf for `0..=4` takes 3 bits, but only 5 of their 8 values are used. Two such leaves
//! as the digits of one number in base 5 take 5 bits, not 6. Grouping works on a node's
//! leaves; chunking works on the items of a list of one small leaf.

use std::mem;

use super::numbers::bits_for;

/// A group's product is at most this, so its number, which is below the product, is exact in a
/// double.
pub const MAX_PRODUCT: u64 = 1 << 52;

/// The widest value added to a word accumulator at once, such as a chunk or a packed item. The
/// accumulator holds up to 31 bits before a value is added, and 31 + 21 bits stay exact in a
/// double.
pub const MAX_ADDED_BITS: u32 = 21;

/// Whether a leaf for `0..=max` wastes at least a 64th of its bits' values.
fn wastes_values(max: u64) -> bool {
    let capacity = 1u64 << bits_for(max);
    max > 0 && (capacity - (max + 1)) * 64 >= capacity
}

/// `size` items of a list, sent as the digits of one number in `base`, in `bits` bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chunk {
    pub size: u32,
    pub base: u64,
    pub bits: u32,
}

impl Chunk {
    /// The largest chunk of items in `0..=max`, if chunks save bits.
    pub fn new(max: u64) -> Option<Chunk> {
        if !wastes_values(max) {
            return None;
        }
        let base = max + 1;
        let (mut size, mut product) = (0u32, 1u64);
        while product * base <= 1 << MAX_ADDED_BITS {
            product *= base;
            size += 1;
        }
        let bits = group_bits(product);
        (size >= 2 && bits < size * bits_for(max)).then_some(Chunk { size, base, bits })
    }

    /// The bits of a last chunk of `count` items.
    pub fn partial_bits(self, count: u32) -> u32 {
        if count == 0 { 0 } else { group_bits(self.base.pow(count)) }
    }

    /// The bits of a list of `count` items.
    pub fn bits_for_count(self, count: u64) -> u64 {
        let size = u64::from(self.size);
        count / size * u64::from(self.bits) + u64::from(self.partial_bits((count % size) as u32))
    }
}

/// The bits of a number below `product`.
pub fn group_bits(product: u64) -> u32 {
    bits_for(product - 1)
}

/// Up to this many leaves that waste bits are grouped exactly; past it, greedily.
const MAX_EXACT: usize = 14;

/// Groups of the leaves with these maximums, as indices in order. Of every way to split the
/// leaves that waste bits into groups of product at most `MAX_PRODUCT`, it picks the fewest bits, then the
/// fewest leaves grouped, since each is a division to read. Past `MAX_EXACT` such leaves, a
/// group takes them in order until the next would pass `MAX_PRODUCT`.
pub fn groups(maxes: &[u64]) -> Vec<Vec<usize>> {
    let candidates: Vec<usize> = (0..maxes.len()).filter(|&index| wastes_values(maxes[index])).collect();
    let mut grouped = if candidates.len() <= MAX_EXACT {
        exact_groups(maxes, &candidates)
    } else {
        greedy_groups(maxes, &candidates)
    };
    grouped.retain(|members| saves_bits(maxes, members));
    grouped.sort();
    grouped
}

/// Whether the members take fewer bits as one group than apart.
fn saves_bits(maxes: &[u64], members: &[usize]) -> bool {
    let apart: u32 = members.iter().map(|&index| bits_for(maxes[index])).sum();
    let product = members.iter().try_fold(1u64, |product, &index| product.checked_mul(maxes[index] + 1));
    members.len() >= 2 && product.is_some_and(|product| product <= MAX_PRODUCT && group_bits(product) < apart)
}

/// What a split of leaves costs: its bits first, then how many leaves it groups, since each
/// grouped leaf costs its reader and writer a division or a multiplication.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Cost {
    bits: u32,
    grouped: u32,
}

/// The cheapest split of a set of leaves: what it costs, and the group holding the set's
/// lowest member, the rest being split as `best` says for them.
#[derive(Debug, Clone, Copy)]
struct Split {
    cost: Cost,
    /// The members of the group, as a bit mask over `candidates`.
    group: usize,
}

/// The best split of `candidates`, found over every subset: `best[set]` is the cheapest split
/// of the candidates in `set`, built from the group holding its lowest member and the best
/// split of the rest.
fn exact_groups(maxes: &[u64], candidates: &[usize]) -> Vec<Vec<usize>> {
    let count = candidates.len();
    let full = (1usize << count) - 1;
    let members =
        |set: usize| -> Vec<usize> { (0..count).filter(|at| set >> at & 1 == 1).map(|at| candidates[at]).collect() };
    // What each subset costs as one group, or alone if it is one leaf; None if it may not be one.
    let group_cost: Vec<Option<Cost>> = (0..=full)
        .map(|set: usize| match set.count_ones() {
            0 => Some(Cost { bits: 0, grouped: 0 }),
            1 => Some(Cost { bits: bits_for(maxes[candidates[set.trailing_zeros() as usize]]), grouped: 0 }),
            grouped => {
                let members = members(set);
                saves_bits(maxes, &members).then(|| {
                    let product = members.iter().map(|&index| maxes[index] + 1).product::<u64>();
                    Cost { bits: group_bits(product), grouped }
                })
            }
        })
        .collect();
    let mut best: Vec<Split> = vec![Split { cost: Cost { bits: 0, grouped: 0 }, group: 0 }; full + 1];
    for set in 1..=full {
        let lowest = set.isolate_lowest_one();
        let rest = set ^ lowest;
        let mut choice: Option<Split> = None;
        // Every subset of `set` that holds its lowest member, as `lowest | part`.
        let mut part = rest;
        loop {
            let group = lowest | part;
            if let Some(cost) = group_cost[group] {
                let others = best[set ^ group].cost;
                let cost = Cost { bits: cost.bits + others.bits, grouped: cost.grouped + others.grouped };
                if choice.is_none_or(|chosen| cost < chosen.cost) {
                    choice = Some(Split { cost, group });
                }
            }
            if part == 0 {
                break;
            }
            part = (part - 1) & rest;
        }
        best[set] = choice.expect("a lone leaf is always a choice");
    }
    let mut out = Vec::new();
    let mut set = full;
    while set != 0 {
        let group = best[set].group;
        if group.count_ones() >= 2 {
            out.push(members(group));
        }
        set ^= group;
    }
    out
}

/// Groups taken in order: a group closes when the next leaf would take its product past
/// `MAX_PRODUCT`.
fn greedy_groups(maxes: &[u64], candidates: &[usize]) -> Vec<Vec<usize>> {
    let mut grouped: Vec<Vec<usize>> = Vec::new();
    let mut members: Vec<usize> = Vec::new();
    let mut product = 1u64;
    for &index in candidates {
        let base = maxes[index] + 1;
        if u128::from(product) * u128::from(base) > u128::from(MAX_PRODUCT) {
            grouped.push(mem::take(&mut members));
            product = 1;
        }
        members.push(index);
        product *= base;
    }
    grouped.push(members);
    grouped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs_fractional_fields() {
        assert_eq!(groups(&[1050, 2]), [vec![0, 1]]);
        assert_eq!(group_bits(1051 * 3), 12);
    }

    #[test]
    fn leaves_powers_of_two_and_single_values_alone() {
        assert!(groups(&[255, 1, 0, 0, 65535]).is_empty());
    }

    #[test]
    fn leaves_nearly_full_ranges_alone() {
        assert!(groups(&[510, 510, 510, 62, 62]).is_empty());
        assert_eq!(groups(&[40, 40]), [vec![0, 1]]);
    }

    #[test]
    fn keeps_only_groups_that_save_bits() {
        assert_eq!(groups(&[2, 4]), [vec![0, 1]]);
        assert!(groups(&[2, 2]).is_empty());
    }

    #[test]
    fn chunks_pack_small_ranges() {
        assert_eq!(Chunk::new(2), Some(Chunk { size: 13, base: 3, bits: 21 }));
        assert_eq!(Chunk::new(2).map(|chunk| chunk.partial_bits(4)), Some(7));
        assert_eq!(Chunk::new(2).map(|chunk| chunk.bits_for_count(30)), Some(21 + 21 + 7));
        assert_eq!(Chunk::new(1050), Some(Chunk { size: 2, base: 1051, bits: 21 }));
        assert_eq!(Chunk::new(1800), None);
        assert_eq!(Chunk::new(255), None);
        assert_eq!(Chunk::new(510), None);
    }

    #[test]
    fn splits_at_the_product_limit() {
        assert_eq!(groups(&[102_400, 102_400, 102_400]), [vec![0, 1, 2]]);
        assert!(groups(&[409_600, 409_600, 409_600]).is_empty());
        assert_eq!(groups(&[409_600, 409_600, 2]), [vec![0, 1, 2]]);
    }

    /// The bits of the leaves, with `found` grouped.
    fn bits_of(maxes: &[u64], found: &[Vec<usize>]) -> u32 {
        let grouped: Vec<usize> = found.iter().flatten().copied().collect();
        let apart: u32 =
            (0..maxes.len()).filter(|index| !grouped.contains(index)).map(|index| bits_for(maxes[index])).sum();
        let together: u32 =
            found.iter().map(|members| group_bits(members.iter().map(|&index| maxes[index] + 1).product())).sum();
        apart + together
    }

    /// The groups taken in order, those that save bits.
    fn greedy_kept(maxes: &[u64]) -> Vec<Vec<usize>> {
        let candidates: Vec<usize> = (0..maxes.len()).filter(|&index| wastes_values(maxes[index])).collect();
        let mut found = greedy_groups(maxes, &candidates);
        found.retain(|members| saves_bits(maxes, members));
        found
    }

    #[test]
    fn finds_the_fewest_bits() {
        // Grouping in order takes a bit more than the fewest, which a separate brute force over
        // every split of the leaves found.
        let cases: [(&[u64], u32, u32); 7] = [
            (&[1_048_581, 99_999, 24, 6, 1_048_581, 2], 67, 66),
            (&[999, 999, 1_048_581, 33_554_439], 66, 65),
            (&[59, 33_554_439, 2, 99_999, 1050, 409_600], 79, 78),
            (&[99_999, 1050, 99_999, 5, 5, 1050], 60, 59),
            (&[1_048_581, 1_048_581, 9, 6, 33_554_439], 73, 72),
            (&[409_600, 99, 999_999, 999_999, 2, 99_999], 85, 84),
            (&[999, 99, 999_999, 11, 4999], 54, 53),
        ];
        for (maxes, in_order, fewest) in cases {
            assert_eq!(bits_of(maxes, &greedy_kept(maxes)), in_order, "{maxes:?} in order");
            assert_eq!(bits_of(maxes, &groups(maxes)), fewest, "{maxes:?}");
        }
    }

    #[test]
    fn prefers_fewer_leaves_grouped_at_the_same_bits() {
        // Three of 0..=4 take 7 bits grouped against 9 apart. With the 0..=2 leaf they take 9
        // bits, the same as beside it, and one more division to read.
        assert_eq!(groups(&[4, 4, 4, 2]), [vec![0, 1, 2]]);
        assert_eq!(bits_of(&[4, 4, 4, 2], &greedy_kept(&[4, 4, 4, 2])), 9);
    }

    #[test]
    fn never_takes_more_bits_than_in_order() {
        let cases: [&[u64]; 4] = [
            &[1050, 2, 409_600, 4, 4, 409_600, 2],
            &[2, 4, 2, 4, 2, 4, 2, 4, 2, 4],
            &[999, 999, 999, 999, 999, 5],
            &[262_142, 262_142, 262_142, 2, 2, 2],
        ];
        for maxes in cases {
            let found = groups(maxes);
            assert!(bits_of(maxes, &found) <= bits_of(maxes, &greedy_kept(maxes)), "{maxes:?}");
            for members in found {
                let product: u128 = members.iter().map(|&index| u128::from(maxes[index] + 1)).product();
                assert!(product <= u128::from(MAX_PRODUCT));
            }
        }
    }
}
