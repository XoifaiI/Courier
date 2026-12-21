//! The most a message can take on the wire, for the editor to show and to warn of an unreliable
//! event that can outgrow its stream. Read from a finished layout; the codegen never uses it.

use super::types::{BytesKind, Count, Layout, LeafKind, MAX_PADDING_BITS, NodeId, Tail, ascii_bytes};
use crate::schema::ListForm;

/// `MAX_PADDING_BITS`, as the bits it adds to a most.
const MAX_PADDING: u64 = MAX_PADDING_BITS as u64;

/// The most a node can take: bits in the bit section, bytes in the byte section.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Most {
    bits: u64,
    bytes: u64,
}

impl Most {
    /// Both together, or None when that is too large to count.
    fn add(self, other: Most) -> Option<Most> {
        Some(Most { bits: self.bits.checked_add(other.bits)?, bytes: self.bytes.checked_add(other.bytes)? })
    }

    /// `count` of these, or None when that is too large to count.
    fn times(self, count: u32) -> Option<Most> {
        let count = u64::from(count);
        Some(Most { bits: self.bits.checked_mul(count)?, bytes: self.bytes.checked_mul(count)? })
    }

    /// At least as much as either, in bits and in bytes.
    fn either(self, other: Most) -> Most {
        Most { bits: self.bits.max(other.bits), bytes: self.bytes.max(other.bytes) }
    }

    /// The bytes of a frame holding only this, or None when that is too large to count.
    fn frame_bytes(self) -> Option<u64> {
        self.bits.div_ceil(8).checked_add(self.bytes)
    }
}

/// What can be said of the most a message takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaxSize {
    /// A frame holding only the message takes at most this many bytes.
    Bytes(u64),
    /// A list, map, string, ascii or buffer has no bound, so neither has the message.
    Unbounded,
    /// Bounded, but sent in a way whose most is not worked out here: a sorted list's gaps, a
    /// list of columns, or a delta list sent item by item; or too large to count.
    Unknown,
}

impl Layout<'_> {
    /// The most a frame holding only one message of `node` takes, padding included. A union
    /// counts its largest variant's bits and its largest variant's bytes, which may be two.
    pub fn max_size(&self, node: NodeId) -> MaxSize {
        let unbounded = |tail: &Tail| match tail {
            Tail::Array { count, .. } | Tail::Map { count, .. } | Tail::Bytes { count, .. } => {
                matches!(count, Count::Coded { .. })
            }
            Tail::Optional { .. } | Tail::Instance { .. } | Tail::Aligned { .. } | Tail::Union { .. } => false,
        };
        if self.any_tail(node, &unbounded) {
            return MaxSize::Unbounded;
        }
        self.most(node).and_then(Most::frame_bytes).map_or(MaxSize::Unknown, MaxSize::Bytes)
    }

    fn most(&self, node: NodeId) -> Option<Most> {
        let by_item = self.leaves(node).iter().any(|leaf| leaf.kind == LeafKind::ByItem);
        let mut most = Most { bits: u64::from(self.node(node).bits), bytes: 0 };
        let mut aligned = false;
        for tail in self.tails(node) {
            let tail_most = match *tail {
                Tail::Optional { node, .. } => self.most(node)?,
                Tail::Array { count, element, chunk, padded, form, .. } => {
                    let max = count.max()?;
                    if by_item || matches!(form, ListForm::Sorted { .. } | ListForm::Columns { .. }) {
                        return None;
                    }
                    match chunk {
                        Some(chunk) => Most { bits: chunk.bits_for_count(u64::from(max)), bytes: 0 },
                        None => {
                            let padding = Most { bits: if padded { MAX_PADDING } else { 0 }, bytes: 0 };
                            self.most(element)?.times(max)?.add(padding)?
                        }
                    }
                }
                Tail::Map { count, key, value, .. } => self.most(key)?.add(self.most(value)?)?.times(count.max()?)?,
                Tail::Bytes { count, kind, .. } => {
                    let max = count.max()?;
                    let bytes = match kind {
                        BytesKind::String | BytesKind::Buffer => max,
                        BytesKind::Ascii => ascii_bytes(max),
                    };
                    Most { bits: 0, bytes: u64::from(bytes) }
                }
                Tail::Instance { .. } => Most::default(),
                // Consecutive aligned values (or tails that write no bit-section bits) stay on a
                // byte boundary, so only the first pads. Any tail that writes bits resets it.
                Tail::Aligned { node, .. } => {
                    let padding = if aligned { 0 } else { MAX_PADDING };
                    aligned = true;
                    self.most(node)?.add(Most { bits: padding, bytes: 0 })?
                }
                Tail::Union { ref variants, .. } => {
                    let mut largest = Most::default();
                    for &variant in self.variant_nodes(variants) {
                        largest = largest.either(self.most(variant)?);
                    }
                    largest
                }
            };
            if !matches!(*tail, Tail::Aligned { .. } | Tail::Instance { .. } | Tail::Bytes { .. }) {
                aligned = false;
            }
            most = most.add(tail_most)?;
        }
        Some(most)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::layout;
    use crate::schema::parse;

    /// The most of the one event of `source`, and that event's head bits.
    fn max_of(source: &str) -> (MaxSize, u64) {
        let schema = parse(source).expect("valid");
        let layout = layout(&schema).expect("lays out");
        let node = layout.channels[0].events[0].node;
        (layout.max_size(node), u64::from(layout.node(node).bits))
    }

    #[test]
    fn a_head_rounds_up_to_whole_bytes() {
        let (most, head) = max_of("event A from Server { X: u18, F: bool, Y: u14 }");
        assert_eq!(head, 33);
        assert_eq!(most, MaxSize::Bytes(5));
    }

    #[test]
    fn text_and_buffers_take_their_longest_in_bytes() {
        let (most, head) = max_of("event A from Server { S: string(..10), T: ascii(..8), B: buffer(3) }");
        assert_eq!(most, MaxSize::Bytes(head.div_ceil(8) + 10 + 7 + 3));
    }

    #[test]
    fn a_union_takes_its_largest_variants_bits_and_bytes() {
        let source = "union U { A { X: u32 }, B { S: string(..4) } } event E from Server { V: U, W: u8 }";
        let (most, head) = max_of(source);
        assert_eq!(most, MaxSize::Bytes((head + 32).div_ceil(8) + 4));
    }

    #[test]
    fn a_list_takes_its_most_items_and_any_padding() {
        let (most, head) = max_of("event A from Server { V: f32[..3], P: u16[..2] }");
        assert_eq!(most, MaxSize::Bytes((head + 7 + 3 * 32 + 2 * 16).div_ceil(8)));
        let (most, head) = max_of("struct S { X: u8, T: string(..2) } event A from Server { V: S[2] }");
        assert_eq!(most, MaxSize::Bytes((head + 2 * (8 + 2)).div_ceil(8) + 2 * 2));
    }

    #[test]
    fn only_the_first_aligned_float_pads() {
        let source = "event A from Server { X: f32, Y: f32, Z: f64 }";
        let schema = parse(source).expect("valid");
        let layout = layout(&schema).expect("lays out");
        let node = layout.channels[0].events[0].node;
        assert!(matches!(layout.tails(node), [Tail::Aligned { .. }, Tail::Aligned { .. }, Tail::Aligned { .. }]));
        let head = u64::from(layout.node(node).bits);
        assert_eq!(layout.max_size(node), MaxSize::Bytes((head + 7 + 32 + 32 + 64).div_ceil(8)));
    }

    #[test]
    fn aligned_floats_separated_by_a_bit_tail_each_pad() {
        let source = "event A from Server { X: f32, Flags: bool[2..5], Y: f64 }";
        let schema = parse(source).expect("valid");
        let layout = layout(&schema).expect("lays out");
        let node = layout.channels[0].events[0].node;
        let head = u64::from(layout.node(node).bits);
        assert_eq!(layout.max_size(node), MaxSize::Bytes((head + 7 + 32 + 5 + 7 + 64).div_ceil(8)));
    }

    #[test]
    fn a_map_takes_its_most_entries() {
        let (most, head) = max_of("enum K { A, B, C } event E from Server { M: map(K, u8, ..3) }");
        assert_eq!(most, MaxSize::Bytes((head + 3 * (2 + 8)).div_ceil(8)));
    }

    #[test]
    fn a_chunked_list_takes_its_chunks_bits() {
        let schema = parse("event A from Server { V: int(0..2)[5] }").expect("valid");
        let layout = layout(&schema).expect("lays out");
        let node = layout.channels[0].events[0].node;
        let [Tail::Array { chunk: Some(chunk), .. }] = layout.tails(node) else { panic!("a chunked list") };
        assert!(chunk.bits_for_count(5) < 10, "chunks take fewer bits than the items alone");
        let bits = u64::from(layout.node(node).bits) + chunk.bits_for_count(5);
        assert_eq!(layout.max_size(node), MaxSize::Bytes(bits.div_ceil(8)));
    }

    #[test]
    fn an_unbounded_or_unworked_part_says_so() {
        for field in ["u8[]", "string", "map(u8, u8)", "S[2]", "S?"] {
            let source = format!("struct S {{ X: string }} event A from Server {{ V: {field} }}");
            assert_eq!(max_of(&source).0, MaxSize::Unbounded, "{field}");
        }
        assert_eq!(max_of("event A from Server { V: u16[..4] @sorted }").0, MaxSize::Unknown);
        assert_eq!(max_of("struct P { X: u8 } event A from Server { V: P[..4] @soa }").0, MaxSize::Unknown);
        assert_eq!(max_of("event A from Server @delta { V: u16[..4] }").0, MaxSize::Unknown);
    }

    #[test]
    fn a_most_too_large_to_count_is_unknown() {
        let source = "struct In { X: f64[..16777215] } struct Mid { I: In[..16777215] }
event A from Server { V: Mid[..16777215] }";
        assert_eq!(max_of(source).0, MaxSize::Unknown);
    }
}
