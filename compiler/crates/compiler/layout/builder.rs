//! Works out where every value of every message goes, bit by bit.
//!
//! Each event becomes a node: its fixed-size values are leaves at bit positions in the head,
//! and its lists, maps, strings, optionals, unions and instances are tails that follow. Small
//! leaves are then packed into groups (see `packing`).

use super::numbers::{IdCodes, bits_for, float_steps, mask, rotation_steps};
use super::packing::{Chunk, group_bits, groups};
use super::types::{
    BytesKind, Channel, Codec, Count, Digit, EventLayout, Group, GroupId, InstanceKind, Layout, Leaf, LeafKind,
    LeafSlot, Node, NodeId, Path, PathId, Remote, Shape, ShapeField, ShapeId, Tail, TailSlot,
};
use crate::error::{Error, LayoutError};
use crate::schema::{Bounds, Event, Field, Schema, Side, Type, TypeId, UnionId};

/// The Exp-Golomb order of a coded count: strings and buffers tend to be longer than lists.
const BYTES_K: u32 = 3;
const ARRAY_K: u32 = 2;

/// An event that holds a list or map that may be longer than this is aligned: its head starts
/// on a byte, so its lists of whole-byte items can be padded and copied byte by byte.
const MAX_UNALIGNED_ITEMS: u32 = 64;

/// The layout of every event of the schema.
pub fn layout<'a>(schema: &'a Schema) -> Result<Layout<'a>, Error> {
    let mut builder = Builder::new(schema);
    for from in Side::BOTH {
        for remote in Remote::BOTH {
            let channel = builder.channel(from, remote)?;
            builder.layout.channels.push(channel);
        }
    }
    Ok(builder.layout)
}

/// Whether a value of this type may hold a list or map longer than `MAX_UNALIGNED_ITEMS`.
fn holds_long_list(schema: &Schema, ty: TypeId) -> bool {
    let any = |fields: &[Field]| fields.iter().any(|field| holds_long_list(schema, field.ty));
    match schema.ty(ty) {
        Type::Array { bounds, .. } | Type::Map { bounds, .. }
            if bounds.max.is_none_or(|max| max > MAX_UNALIGNED_ITEMS) =>
        {
            true
        }
        Type::Array { element: inner, .. } | Type::Optional(inner) => holds_long_list(schema, *inner),
        Type::Map { key, value, .. } => holds_long_list(schema, *key) || holds_long_list(schema, *value),
        Type::Struct(id) => any(&schema.structure(*id).fields),
        Type::Union(id) => schema.union(*id).variants.iter().any(|variant| any(&variant.fields)),
        Type::Bool
        | Type::Int { .. }
        | Type::Float { .. }
        | Type::Vector { .. }
        | Type::Real { .. }
        | Type::RealVector
        | Type::Rotation { .. }
        | Type::CFrame { .. }
        | Type::Enum(_)
        | Type::Text(_)
        | Type::Buffer(_)
        | Type::Instance { .. }
        | Type::Handle => false,
    }
}

/// The size of one value of a type, for the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Measure {
    /// Bits in the head.
    pub bits: u32,
    /// The fewest bits in all, tails included.
    pub min_bits: u32,
    /// Whether the size depends on the value.
    pub variable: bool,
    /// For a list or map, the fewest bits of each item or entry.
    pub per_item: Option<u32>,
    /// For a list or map, whether its items' size depends on their values.
    pub item_varies: bool,
}

/// Lays out one value of `ty` on its own.
pub fn measure(schema: &Schema, ty: TypeId) -> Result<Measure, Error> {
    let mut builder = Builder::new(schema);
    let base = builder.path(None, None);
    let node = builder.node(0, base, |builder, base| builder.add(ty, base))?;
    let laid = builder.layout.node(node);
    let laid_out = &builder.layout;
    let (per_item, item_varies) = match laid_out.tails(node).first() {
        Some(Tail::Array { element, chunk: None, .. }) => {
            (Some(laid_out.node(*element).min_bits), varies(laid_out, *element))
        }
        Some(Tail::Map { key, value, .. }) => (
            Some(laid_out.node(*key).min_bits + laid_out.node(*value).min_bits),
            varies(laid_out, *key) || varies(laid_out, *value),
        ),
        Some(Tail::Array { chunk: Some(_), .. })
        | Some(Tail::Optional { .. } | Tail::Bytes { .. } | Tail::Instance { .. } | Tail::Union { .. })
        | None => (None, false),
    };
    Ok(Measure {
        bits: laid.bits,
        min_bits: laid.min_bits,
        variable: varies(&builder.layout, node),
        per_item,
        item_varies,
    })
}

/// Whether a node's size in bits depends on its values. An instance takes no bits, and a
/// fixed list varies only if its items do.
pub fn varies(layout: &Layout, node: NodeId) -> bool {
    layout.tails(node).iter().any(|tail| match tail {
        Tail::Instance { .. } => false,
        Tail::Array { count: Count::Fixed(_), element, padded: false, .. } => varies(layout, *element),
        Tail::Array { .. } | Tail::Optional { .. } | Tail::Map { .. } | Tail::Bytes { .. } | Tail::Union { .. } => true,
    })
}

/// A node being laid out.
#[derive(Default)]
struct Open<'a> {
    leaves: Vec<Leaf>,
    tails: Vec<Tail<'a>>,
    bits: u32,
    min_bits: u32,
}

struct Builder<'a> {
    schema: &'a Schema<'a>,
    layout: Layout<'a>,
    /// The nodes being laid out, innermost last.
    open: Vec<Open<'a>>,
    /// Finished nodes' buffers, to reuse.
    spare: Vec<Open<'a>>,
    /// The names down to the current field, for error messages.
    trail: Vec<&'a str>,
    /// The current event is aligned, so its lists may be padded.
    aligned: bool,
}

impl<'a> Builder<'a> {
    fn new(schema: &'a Schema<'a>) -> Builder<'a> {
        Builder {
            schema,
            layout: Layout::default(),
            open: Vec::new(),
            spare: Vec::new(),
            trail: Vec::new(),
            aligned: false,
        }
    }

    /// Lays out the events `from` sends over `remote`, numbered among themselves.
    fn channel(&mut self, from: Side, remote: Remote) -> Result<Channel, Error> {
        let schema = self.schema;
        let sent = |event: &Event| event.from == from && Remote::of(event) == remote;
        let events: Vec<usize> = (0..schema.events.len()).filter(|index| sent(&schema.events[*index])).collect();
        let ids = IdCodes::new(events.len() as u64);
        let mut laid = Vec::with_capacity(events.len());
        for (position, &index) in events.iter().enumerate() {
            let event = &schema.events[index];
            let (code, code_bits) = ids.code(position as u32 + 1);
            let aligned = event.fields.iter().any(|field| holds_long_list(schema, field.ty));
            self.trail.push(&event.name);
            self.aligned = aligned;
            let base = self.path(None, None);
            // An aligned event's id goes before the padding, not in its head.
            let offset = if aligned { 0 } else { code_bits };
            let node = self.node(offset, base, |builder, base| builder.fields(&event.fields, base))?;
            self.trail.pop();
            laid.push(EventLayout {
                event: index,
                id: position as u32 + 1,
                code,
                code_bits,
                aligned,
                role: event.role,
                node,
            });
        }
        Ok(Channel { from, remote, ids, events: laid })
    }

    fn path(&mut self, parent: Option<PathId>, field: Option<&'a str>) -> PathId {
        self.layout.paths.push(Path { parent, field });
        PathId(self.layout.paths.len() as u32 - 1)
    }

    fn shape(&mut self, shape: Shape) -> ShapeId {
        self.layout.shapes.push(shape);
        ShapeId(self.layout.shapes.len() as u32 - 1)
    }

    fn fail(&self, problem: LayoutError) -> Error {
        Error::Layout { path: self.trail.join("."), problem }
    }

    fn current(&mut self) -> &mut Open<'a> {
        self.open.last_mut().expect("a node is open while its fields are laid out")
    }

    /// Lays out a node whose head starts at bit `offset`: `fill` adds its values.
    fn node(
        &mut self,
        offset: u32,
        base: PathId,
        fill: impl FnOnce(&mut Self, PathId) -> Result<ShapeId, Error>,
    ) -> Result<NodeId, Error> {
        let mut open = self.spare.pop().unwrap_or_default();
        open.bits = offset;
        open.min_bits = 0;
        self.open.push(open);
        let shape = fill(self, base)?;
        let mut open = self.open.pop().expect("the node opened above");
        let groups = self.pack(&mut open, offset);
        let leaves = self.layout.leaves.len() as u32..(self.layout.leaves.len() + open.leaves.len()) as u32;
        let tails = self.layout.tails.len() as u32..(self.layout.tails.len() + open.tails.len()) as u32;
        self.layout.leaves.append(&mut open.leaves);
        self.layout.tails.append(&mut open.tails);
        let (bits, min_bits) = (open.bits, open.min_bits + open.bits);
        self.spare.push(open);
        self.layout.nodes.push(Node { leaves, tails, groups, bits, min_bits, shape, base });
        Ok(NodeId(self.layout.nodes.len() as u32 - 1))
    }

    /// Adds a leaf wide enough for `0..=max`. If `max` leaves some of its bits' values
    /// unused, a reader checks the value against it.
    fn leaf(&mut self, kind: LeafKind, max: u64, path: PathId) -> Result<LeafSlot, Error> {
        let bits = bits_for(max);
        if bits > 32 {
            return Err(self.fail(LayoutError::LeafTooWide(bits)));
        }
        let open = self.current();
        let check_max = (mask(bits) > max).then_some(max);
        open.leaves.push(Leaf { kind, bits, position: open.bits, check_max, path, digit: None });
        open.bits += bits;
        Ok(LeafSlot(open.leaves.len() as u32 - 1))
    }

    /// Packs a finished node's small leaves into groups, then places its other leaves and
    /// its groups' words from bit `offset`. Returns the node's groups.
    fn pack(&mut self, open: &mut Open<'a>, offset: u32) -> std::ops::Range<u32> {
        let start = self.layout.groups.len() as u32;
        let maxes: Vec<u64> =
            open.leaves.iter().map(|leaf| leaf.check_max.unwrap_or_else(|| mask(leaf.bits))).collect();
        let found = groups(&maxes);
        if found.is_empty() {
            return start..start;
        }
        let mut gathered = Vec::with_capacity(found.len());
        for (index, members) in found.iter().enumerate() {
            let group = GroupId(start + index as u32);
            let mut place = 1u64;
            for &index in members {
                let base = maxes[index] + 1;
                let leaf = &mut open.leaves[index];
                leaf.digit = Some(Digit { group, place, base });
                leaf.bits = 0;
                leaf.position = 0;
                leaf.check_max = None;
                place *= base;
            }
            gathered.push((place, members.iter().map(|&index| LeafSlot(index as u32)).collect::<Vec<_>>()));
        }
        let mut position = offset;
        for leaf in open.leaves.iter_mut().filter(|leaf| leaf.is_placed()) {
            leaf.position = position;
            position += leaf.bits;
        }
        let path = open.leaves[0].path;
        for (index, (product, members)) in gathered.into_iter().enumerate() {
            let group = GroupId(start + index as u32);
            let bits = group_bits(product);
            let mut part = |part: u8, width: u32| {
                let kind = LeafKind::Group { group, part };
                open.leaves.push(Leaf { kind, bits: width, position, check_max: None, path, digit: None });
                position += width;
                LeafSlot(open.leaves.len() as u32 - 1)
            };
            let low = part(0, bits.min(32));
            let high = (bits > 32).then(|| part(1, bits - 32));
            self.layout.groups.push(Group { product, bits, low, high, members });
        }
        open.bits = position;
        start..self.layout.groups.len() as u32
    }

    fn tail(&mut self, tail: Tail<'a>) -> ShapeId {
        let open = self.current();
        open.tails.push(tail);
        let slot = TailSlot(open.tails.len() as u32 - 1);
        self.shape(Shape::Tail(slot))
    }

    /// Where a list's count goes: nowhere if fixed, a head leaf if bounded, else coded.
    fn count(&mut self, bounds: Bounds, k: u32, path: PathId) -> Result<Count, Error> {
        match bounds.max {
            Some(max) if max == bounds.min => Ok(Count::Fixed(max)),
            Some(max) => {
                let kind = LeafKind::Count { min: bounds.min };
                let leaf = self.leaf(kind, u64::from(max - bounds.min), path)?;
                Ok(Count::Head { leaf, min: bounds.min, max })
            }
            None => {
                debug_assert_eq!(bounds.min, 0, "a count with no maximum has no minimum");
                // The shortest code, for a count of 0.
                self.current().min_bits += k + 1;
                Ok(Count::Coded { k })
            }
        }
    }

    fn fields(&mut self, fields: &'a [Field], base: PathId) -> Result<ShapeId, Error> {
        let mut shapes = Vec::with_capacity(fields.len());
        for field in fields {
            self.trail.push(&field.name);
            let path = self.path(Some(base), Some(&field.name));
            let shape = self.add(field.ty, path)?;
            self.trail.pop();
            shapes.push(ShapeField { name: &field.name, shape });
        }
        let start = self.layout.shape_fields.len() as u32;
        self.layout.shape_fields.extend(shapes);
        Ok(self.shape(Shape::Struct(start..self.layout.shape_fields.len() as u32)))
    }

    fn axes(&mut self, (min, max, step): (f64, f64, f64), path: PathId) -> Result<[LeafSlot; 3], Error> {
        let steps = float_steps(min, max, step);
        let mut axes = [LeafSlot(0); 3];
        for (slot, axis) in axes.iter_mut().zip(["X", "Y", "Z"]) {
            let axis_path = self.path(Some(path), Some(axis));
            *slot = self.leaf(LeafKind::Value(Codec::Float { min, step, steps }), steps, axis_path)?;
        }
        Ok(axes)
    }

    fn real_axes(&mut self, path: PathId) -> Result<[LeafSlot; 3], Error> {
        let mut axes = [LeafSlot(0); 3];
        for (slot, axis) in axes.iter_mut().zip(["X", "Y", "Z"]) {
            let axis_path = self.path(Some(path), Some(axis));
            *slot = self.leaf(LeafKind::Value(Codec::F32), u64::from(u32::MAX), axis_path)?;
        }
        Ok(axes)
    }

    /// A map's key or value, as a node of its own.
    fn entry(&mut self, ty: TypeId, step: &'a str) -> Result<NodeId, Error> {
        self.trail.push(step);
        let base = self.path(None, None);
        let node = self.node(0, base, |builder, base| builder.add(ty, base));
        self.trail.pop();
        node
    }

    fn rotation(&mut self, degrees: f64, position: Option<[LeafSlot; 3]>, path: PathId) -> Result<ShapeId, Error> {
        let steps = rotation_steps(degrees);
        let mut parts = [LeafSlot(0); 4];
        for (part, slot) in (0u8..).zip(parts.iter_mut()) {
            // Part 0 says which of the four quaternion components is left out.
            let largest = if part == 0 { 3 } else { u64::from(steps) };
            *slot = self.leaf(LeafKind::Rotation { part, steps }, largest, path)?;
        }
        Ok(self.shape(Shape::Rotation { parts, position, steps }))
    }

    fn union(&mut self, union: UnionId, optional: bool, path: PathId) -> Result<ShapeId, Error> {
        let variants = &self.schema.union(union).variants;
        let largest = variants.len() as u64 - u64::from(!optional);
        let tag = self.leaf(LeafKind::Tag { union, optional }, largest, path)?;
        let mut nodes = Vec::with_capacity(variants.len());
        for variant in variants {
            self.trail.push(&variant.name);
            let base = self.path(None, None);
            nodes.push(self.node(0, base, |builder, base| builder.fields(&variant.fields, base))?);
            self.trail.pop();
        }
        let start = self.layout.variants.len() as u32;
        self.layout.variants.extend(nodes);
        let range = start..self.layout.variants.len() as u32;
        Ok(self.tail(Tail::Union { path, union, tag, variants: range, optional }))
    }

    /// A string or buffer.
    fn bytes(&mut self, bounds: Bounds, kind: BytesKind, path: PathId) -> Result<ShapeId, Error> {
        let count = self.count(bounds, BYTES_K, path)?;
        Ok(self.tail(Tail::Bytes { path, count, kind }))
    }

    /// Lays out a value of `ty` in the open node and returns its shape.
    fn add(&mut self, ty: TypeId, path: PathId) -> Result<ShapeId, Error> {
        let schema = self.schema;
        let leaf = |builder: &mut Self, codec: Codec, max: u64| -> Result<ShapeId, Error> {
            let slot = builder.leaf(LeafKind::Value(codec), max, path)?;
            Ok(builder.shape(Shape::Leaf(slot)))
        };
        match schema.ty(ty) {
            Type::Bool => leaf(self, Codec::Bool, 1),
            &Type::Int { min, max, wraps } => {
                let span = (max - min) as u64;
                leaf(self, Codec::Int { min, span, wraps }, span)
            }
            &Type::Float { min, max, step } => {
                let steps = float_steps(min, max, step);
                leaf(self, Codec::Float { min, step, steps }, steps)
            }
            &Type::Vector { min, max, step } => {
                let axes = self.axes((min, max, step), path)?;
                Ok(self.shape(Shape::Vector(axes)))
            }
            Type::Real { wide: false } => leaf(self, Codec::F32, u64::from(u32::MAX)),
            // The low word, then the high word, whose leaf stands for the whole value.
            Type::Real { wide: true } => {
                self.leaf(LeafKind::Value(Codec::F64 { high: false }), u64::from(u32::MAX), path)?;
                let high = self.leaf(LeafKind::Value(Codec::F64 { high: true }), u64::from(u32::MAX), path)?;
                Ok(self.shape(Shape::Leaf(high)))
            }
            Type::RealVector => {
                let axes = self.real_axes(path)?;
                Ok(self.shape(Shape::Vector(axes)))
            }
            &Type::Map { key, value, bounds } => {
                let count = self.count(bounds, ARRAY_K, path)?;
                // Nothing inside a map is padded.
                let aligned = std::mem::replace(&mut self.aligned, false);
                let key = self.entry(key, "[key]");
                let value = self.entry(value, "[value]");
                self.aligned = aligned;
                let (key, value) = (key?, value?);
                let entry_bits = self.layout.node(key).min_bits + self.layout.node(value).min_bits;
                if entry_bits == 0 {
                    return Err(self.fail(LayoutError::EmptyElement));
                }
                if let Count::Fixed(fixed) = count {
                    self.current().min_bits += fixed * entry_bits;
                }
                Ok(self.tail(Tail::Map { path, count, key, value }))
            }
            &Type::Rotation { degrees } => self.rotation(degrees, None, path),
            &Type::CFrame { min, max, step, degrees } => {
                let position = self.axes((min, max, step), path)?;
                self.rotation(degrees, Some(position), path)
            }
            &Type::Enum(id) => {
                let count = schema.enumeration(id).values.len() as u64;
                leaf(self, Codec::Enum { id, optional: false }, count - 1)
            }
            &Type::Union(id) => self.union(id, false, path),
            &Type::Struct(id) => self.fields(&schema.structure(id).fields, path),
            // An optional enum or union keeps nil as tag 0; anything else takes a presence bit.
            &Type::Optional(inner) => match *schema.ty(inner) {
                Type::Enum(id) => {
                    let count = schema.enumeration(id).values.len() as u64;
                    leaf(self, Codec::Enum { id, optional: true }, count)
                }
                Type::Union(id) => self.union(id, true, path),
                Type::Bool
                | Type::Int { .. }
                | Type::Float { .. }
                | Type::Vector { .. }
                | Type::Real { .. }
                | Type::RealVector
                | Type::Rotation { .. }
                | Type::CFrame { .. }
                | Type::Struct(_)
                | Type::Optional(_)
                | Type::Array { .. }
                | Type::Map { .. }
                | Type::Text(_)
                | Type::Buffer(_)
                | Type::Instance { .. }
                | Type::Handle => {
                    let present = self.leaf(LeafKind::Presence, 1, path)?;
                    let node = self.node(0, path, |builder, base| builder.add(inner, base))?;
                    Ok(self.tail(Tail::Optional { path, present, node }))
                }
            },
            &Type::Array { element, bounds } => {
                let count = self.count(bounds, ARRAY_K, path)?;
                self.trail.push("[]");
                let base = self.path(None, None);
                let node = self.node(0, base, |builder, base| builder.add(element, base))?;
                let element_node = self.layout.node(node);
                let holds_instance = self.layout.tails(node).iter().any(|tail| matches!(tail, Tail::Instance { .. }));
                if element_node.min_bits == 0 && !holds_instance {
                    return Err(self.fail(LayoutError::EmptyElement));
                }
                let element_bits = element_node.min_bits;
                let chunk = match (self.layout.leaves(node), self.layout.tails(node).is_empty()) {
                    ([leaf], true) if leaf.is_placed() => Chunk::new(leaf.check_max.unwrap_or_else(|| mask(leaf.bits))),
                    _ => None,
                };
                self.trail.pop();
                if let Count::Fixed(fixed) = count {
                    let bits = match chunk {
                        Some(chunk) => chunk.bits_for_count(u64::from(fixed)) as u32,
                        None => fixed * element_bits,
                    };
                    self.current().min_bits += bits;
                }
                let padded = self.aligned
                    && chunk.is_none()
                    && self.layout.tails(node).is_empty()
                    && element_bits > 0
                    && (element_bits.is_multiple_of(8) || self.layout.packs_bools(count, node));
                Ok(self.tail(Tail::Array { path, count, element: node, chunk, padded }))
            }
            Type::Instance { class } => {
                Ok(self.tail(Tail::Instance { path, kind: InstanceKind::Instance { class: class.as_deref() } }))
            }
            Type::Handle => Ok(self.tail(Tail::Instance { path, kind: InstanceKind::Handle })),
            &Type::Text(bounds) => self.bytes(bounds, BytesKind::Text, path),
            &Type::Buffer(bounds) => self.bytes(bounds, BytesKind::Buffer, path),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::parse;

    #[test]
    fn heads_pack_after_the_event_id() {
        let schema = parse("event A from Server { X: u18, F: bool, Y: u14 } event B from Server {}").expect("valid");
        let layout = layout(&schema).expect("lays out");
        assert_eq!(layout.channels[0].ids, IdCodes { bits: 2, short: 1 });
        let node = layout.channels[0].events[0].node;
        let positions: Vec<(u32, u32)> = layout.leaves(node).iter().map(|leaf| (leaf.position, leaf.bits)).collect();
        assert_eq!(positions, [(2, 18), (20, 1), (21, 14)]);
        assert_eq!(layout.node(node).bits, 35);
    }

    #[test]
    fn each_remote_numbers_its_own_events() {
        let source = "event A from Client { } event B from Client unreliable { } event C from Client { }";
        let schema = parse(source).expect("valid");
        let layout = layout(&schema).expect("lays out");
        let numbered = |remote: Remote| {
            let channel =
                layout.channels.iter().find(|channel| channel.from == Side::Client && channel.remote == remote);
            let channel = channel.expect("each side has both channels");
            channel.events.iter().map(|event| (schema.events[event.event].name.as_ref(), event.id)).collect::<Vec<_>>()
        };
        assert_eq!(numbered(Remote::Reliable), [("A", 1), ("C", 2)]);
        assert_eq!(numbered(Remote::Unreliable), [("B", 1)]);
        assert_eq!(layout.channels.len(), 4, "both remotes of both sides, even with no events");
    }

    #[test]
    fn nil_folds_into_enum_and_union_tags() {
        let schema = parse("enum E { A, B, C } union U { P, Q } event A from Server { E: E?, U: U? }").expect("valid");
        let layout = layout(&schema).expect("lays out");
        let node = layout.channels[0].events[0].node;
        let bits: Vec<u32> = layout.leaves(node).iter().map(|leaf| leaf.bits).collect();
        assert_eq!(bits, [2, 2]);
        assert!(matches!(layout.leaves(node)[0].kind, LeafKind::Value(Codec::Enum { optional: true, .. })));
    }

    #[test]
    fn counts_are_fixed_in_the_head_or_coded() {
        let schema = parse("event A from Server { F: u8[3], H: u8[2..9], C: u8[] }").expect("valid");
        let layout = layout(&schema).expect("lays out");
        let node = layout.channels[0].events[0].node;
        let counts: Vec<Count> = layout
            .tails(node)
            .iter()
            .map(|tail| match tail {
                Tail::Array { count, .. } => *count,
                other => panic!("expected arrays, got {other:?}"),
            })
            .collect();
        assert_eq!(
            counts,
            [Count::Fixed(3), Count::Head { leaf: LeafSlot(0), min: 2, max: 9 }, Count::Coded { k: ARRAY_K }]
        );
        assert!(layout.channels[0].events[0].aligned);
        assert_eq!(layout.node(node).min_bits, 3 + 24 + 3);
    }

    #[test]
    fn doubles_take_two_words_and_maps_a_tail() {
        let schema = parse("event A from Server { D: f64, M: map(u8, bool, ..4) }").expect("valid");
        let layout = layout(&schema).expect("lays out");
        let node = layout.channels[0].events[0].node;
        let bits: Vec<u32> = layout.leaves(node).iter().map(|leaf| leaf.bits).collect();
        assert_eq!(bits, [32, 32, 3]);
        assert!(matches!(layout.tails(node)[0], Tail::Map { count: Count::Head { min: 0, max: 4, .. }, .. }));
    }

    #[test]
    fn optional_paths_share_the_inner_node_base() {
        let schema = parse("struct P { X: u8 } event A from Server { O: P? }").expect("valid");
        let layout = layout(&schema).expect("lays out");
        let node = layout.channels[0].events[0].node;
        let Tail::Optional { path, node: inner, .. } = layout.tails(node)[0] else { panic!("an optional") };
        assert_eq!(layout.node(inner).base, path);
        assert_eq!(layout.leaves(inner)[0].path, PathId(path.0 + 1));
    }

    #[test]
    fn errors_name_the_field() {
        let schema = parse("event A from Server { S: float(0..1000000, 0.0000001) }").expect("valid");
        match layout(&schema) {
            Err(Error::Layout { path, problem: LayoutError::LeafTooWide(_) }) => assert_eq!(path, "A.S"),
            other => panic!("expected a layout error, got {other:?}"),
        }
    }
}
