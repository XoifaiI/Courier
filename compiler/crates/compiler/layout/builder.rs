//! Works out where every value of every message goes, bit by bit.
//!
//! Each event becomes a node: its fixed-size values are leaves at bit positions in the head,
//! and its lists, maps, strings, optionals, unions and instances are tails that follow. Small
//! leaves are then packed into groups (see `packing`).

use std::collections::HashMap;
use std::mem;
use std::ops::Range;

use super::error::{LayoutError, LayoutFailure, PathStep};
use super::id_codes::{IdCodes, MIN_BITS_WITHOUT_ID};
use super::numbers::{bits_for, float_steps, mask, rotation_steps, unit_steps};
use super::order::{MAX_ARRANGED_BITS, arrange};
use super::packing::{Chunk, group_bits, groups};
use super::types::{
    BatchLayout, BytesKind, Channel, Count, Digit, Encoding, EventLayout, Group, GroupId, InstanceKind, Layout, Leaf,
    LeafKind, LeafSlot, MAX_LEAF_BITS, Node, NodeId, Path, PathId, Remote, SORTED_K_BITS, Shape, ShapeField, ShapeId,
    Tail, TailSlot,
};
use crate::schema::{Bounds, DEFAULT_WEIGHT, Event, Field, ListForm, Schema, Side, Type, TypeId, UnionId};

/// The Exp-Golomb order of a coded length of a string, ascii or buffer: these tend to be longer
/// than lists.
const BYTES_K: u32 = 3;

/// The Exp-Golomb order of a coded count of a list or map.
const COUNT_K: u32 = 2;

/// A list of whole-byte items that can hold this many bits is padded: it starts on a byte, so
/// each item is written and read with buffer calls rather than shifted into words. A shorter
/// list is packed, which spends none of the up to 7 bits of padding, unless its items hold
/// floats, which a buffer call reads without converting their bits.
///
/// Measured: Arrays' Doubles, with lists of two f64s, wrote 12% slower packed, and its
/// SmallArrays wrote in 331 ns padded against 1043 packed, in the same bytes. Bench's State, 64
/// units with a vector each, writes 42% faster padded.
const MIN_PADDED_BITS: u64 = 512;

/// An event whose floats, doubles and full-precision vectors take at least this many bits
/// sends them after its head, on bytes, each written and read with one buffer call per axis.
/// One float stays in the head, where the padding would cost more than shifting it saves.
///
/// Measured: Bench's Input, a vector and two floats, wrote 36% faster interpreted and 12%
/// native, and read 49% and 9% faster, for up to 7 bits of padding a message.
const MIN_ALIGNED_BITS: u32 = 64;

/// The most bits a node's fewest bits may reach, 2^30 or 128 MiB. It is far past what a remote
/// carries, and low enough that adding two nodes' sizes stays inside a `u32`.
pub const MAX_MIN_BITS: u32 = 1 << 30;

/// The layout of every event of the schema.
pub fn layout<'a>(schema: &'a Schema) -> Result<Layout<'a>, LayoutFailure> {
    let mut builder = Builder::new(schema);
    for from in Side::BOTH {
        for remote in Remote::BOTH {
            let channel = builder.channel(from, remote)?;
            builder.layout.channels.push(channel);
        }
    }
    Ok(builder.layout)
}

/// How large one value of a type is when sent alone: what the editor shows beside a field.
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
    /// For a list, whether it starts on a byte, after up to 7 bits of padding.
    pub padded: bool,
}

/// Lays out one value of `ty` on its own.
pub fn measure(schema: &Schema, ty: TypeId) -> Result<Measure, LayoutFailure> {
    let mut builder = Builder::new(schema);
    let base = builder.path(None, None);
    let node = builder.node(0, base, |builder, base| builder.add(ty, base))?;
    let layout = &builder.layout;
    let measured = layout.node(node);
    let (per_item, item_varies) = match layout.tails(node).first() {
        Some(Tail::Array { element, chunk: None, form, .. }) if !form.is_sorted() => {
            (Some(layout.node(*element).min_bits), varies(layout, *element))
        }
        Some(Tail::Map { key, value, .. }) => (
            Some(layout.node(*key).min_bits + layout.node(*value).min_bits),
            varies(layout, *key) || varies(layout, *value),
        ),
        Some(Tail::Array { .. })
        | Some(
            Tail::Optional { .. }
            | Tail::Bytes { .. }
            | Tail::Instance { .. }
            | Tail::Aligned { .. }
            | Tail::Union { .. },
        )
        | None => (None, false),
    };
    Ok(Measure {
        bits: measured.bits,
        min_bits: measured.min_bits,
        variable: varies(layout, node),
        per_item,
        item_varies,
        padded: matches!(layout.tails(node).first(), Some(Tail::Array { padded: true, .. })),
    })
}

/// The fewest bits a message of `event` takes with no id, or None if it does not lay out,
/// which the channel's own layout then reports.
fn fewest_bits(schema: &Schema, event: &Event) -> Option<u32> {
    let mut builder = Builder::new(schema);
    let base = builder.path(None, None);
    let node = builder.node(0, base, |builder, base| builder.event_fields(event, base)).ok()?;
    Some(builder.layout.node(node).min_bits)
}

/// Whether a node's size in bits depends on its values. An instance takes no bits, a fixed
/// list that is neither padded nor sorted varies only if its items do, and an aligned value
/// varies with the padding before it.
pub fn varies(layout: &Layout, node: NodeId) -> bool {
    layout.tails(node).iter().any(|tail| match tail {
        Tail::Instance { .. } => false,
        Tail::Array { count: Count::Fixed(_), element, padded: false, form, .. } if !form.is_sorted() => {
            varies(layout, *element)
        }
        Tail::Array { .. }
        | Tail::Optional { .. }
        | Tail::Map { .. }
        | Tail::Bytes { .. }
        | Tail::Aligned { .. }
        | Tail::Union { .. } => true,
    })
}

/// A node being laid out.
#[derive(Default)]
struct OpenNode<'a> {
    leaves: Vec<Leaf>,
    tails: Vec<Tail<'a>>,
    /// The slots in `leaves` of each vector's three axes, which stay together on the wire.
    vectors: Vec<Range<usize>>,
    /// The head's bits so far, counting the event id that precedes the first leaf.
    bits: u32,
    /// The fewest bits the node takes outside its head, tails included.
    min_bits: u32,
}

/// Lays out a schema into a `Layout`, one node at a time.
struct Builder<'a> {
    schema: &'a Schema<'a>,
    layout: Layout<'a>,
    /// The nodes being event_layouts out, innermost last.
    open: Vec<OpenNode<'a>>,
    /// Finished nodes' buffers, to reuse.
    spare: Vec<OpenNode<'a>>,
    /// The names down to the current field, for error messages; `None` for a list's items.
    trail: Vec<Option<&'a str>>,
    /// Lists may be padded here: not inside a map.
    may_pad: bool,
    /// The open node's floats go on bytes after its head: it is an event's, and they take at
    /// least `MIN_ALIGNED_BITS`. `event_fields` sets it inside the event's `node` call, and a
    /// node opened inside that one starts with it false.
    align_floats: bool,
    /// The groups `packing::groups` found for the maximums of a node's leaves. Finding them tries
    /// every split of up to `MAX_EXACT` leaves, and a struct sent in many events has the same
    /// leaves. Measured: finding them takes about 3 ms.
    groups_by_maxes: HashMap<Vec<u64>, Vec<Vec<usize>>>,
}

/// The axis labels of a 3D (`vector`) and 2D (`vec2`) vector.
const AXES_3: [&str; 3] = ["X", "Y", "Z"];
const AXES_2: [&str; 2] = ["X", "Y"];

impl<'a> Builder<'a> {
    fn new(schema: &'a Schema<'a>) -> Builder<'a> {
        Builder {
            schema,
            layout: Layout::default(),
            open: Vec::new(),
            spare: Vec::new(),
            trail: Vec::new(),
            may_pad: true,
            align_floats: false,
            groups_by_maxes: HashMap::new(),
        }
    }

    /// Lays out the events `from` sends over `remote`, numbered among themselves: the
    /// heaviest first, so a reader tests them first, then in the order declared. A lone event
    /// of at least `MIN_BITS_WITHOUT_ID` is sent with no id.
    fn channel(&mut self, from: Side, remote: Remote) -> Result<Channel, LayoutFailure> {
        let schema = self.schema;
        let is_sent = |event: &Event| event.from == from && Remote::of(event) == remote;
        let mut event_indices: Vec<usize> =
            (0..schema.events.len()).filter(|index| is_sent(&schema.events[*index])).collect();
        event_indices.sort_by(|a, b| schema.events[*b].weight.total_cmp(&schema.events[*a].weight));
        let mut batch_nodes: Vec<Option<NodeId>> = Vec::with_capacity(event_indices.len());
        let mut batch_count: u32 = 0;
        for &index in &event_indices {
            let event = &schema.events[index];
            let candidate = if event.batch && !event.is_delta() {
                self.trail.push(Some(&event.name));
                let base = self.path(None, None);
                let node =
                    self.node(0, base, |builder, base| builder.fields_with_delta(&event.fields, base, |_| false))?;
                self.trail.pop();
                let meta = self.layout.node(node);
                let eligible = self.layout.tails(node).is_empty()
                    && self.layout.groups(node).is_empty()
                    && meta.bits > 0
                    && meta.bits.is_multiple_of(8)
                    && self.layout.leaves(node).iter().all(Leaf::is_whole_byte);
                eligible.then_some(node)
            } else {
                None
            };
            if candidate.is_some() {
                batch_count += 1;
            }
            batch_nodes.push(candidate);
        }
        let mut weights: Vec<f64> = event_indices.iter().map(|index| schema.events[*index].weight).collect();
        weights.extend(std::iter::repeat_n(DEFAULT_WEIGHT, batch_count as usize));
        let ids = match event_indices[..] {
            [lone]
                if batch_count == 0
                    && fewest_bits(schema, &schema.events[lone]).is_some_and(|bits| bits >= MIN_BITS_WITHOUT_ID) =>
            {
                IdCodes::without_ids()
            }
            _ => IdCodes::new(&weights),
        };
        let channel = self.layout.channels.len();
        let mut event_layouts = Vec::with_capacity(event_indices.len());
        let mut next_batch_id = event_indices.len() as u32 + 1;
        for (position, (&index, batch_node)) in event_indices.iter().zip(batch_nodes).enumerate() {
            let event = &schema.events[index];
            let id = position as u32 + 1;
            let code_bits = ids.code(id).width;
            self.trail.push(Some(&event.name));
            let base = self.path(None, None);
            let node = self.node(code_bits, base, |builder, base| builder.event_fields(event, base))?;
            self.trail.pop();
            let batch = batch_node.map(|batch_node| {
                let batch_id = next_batch_id;
                next_batch_id += 1;
                BatchLayout { id: batch_id, node: batch_node }
            });
            event_layouts.push(EventLayout { event: index, id, channel, role: event.role, node, batch });
        }
        Ok(Channel { from, remote, ids, events: event_layouts })
    }

    fn path(&mut self, parent: Option<PathId>, field: Option<&'a str>) -> PathId {
        PathId::push(&mut self.layout.paths, Path { parent, field })
    }

    fn shape(&mut self, shape: Shape) -> ShapeId {
        ShapeId::push(&mut self.layout.shapes, shape)
    }

    fn fail(&self, problem: LayoutError) -> LayoutFailure {
        let path = self.trail.iter().map(|step| step.map_or(PathStep::Item, |name| PathStep::Name(name.to_string())));
        LayoutFailure { path: path.collect(), problem }
    }

    /// Adds `bits` to the fewest bits the open node takes, refusing a node past `MAX_MIN_BITS`.
    fn add_min_bits(&mut self, bits: u64) -> Result<(), LayoutFailure> {
        let total = u64::from(self.current().min_bits) + bits;
        if total > u64::from(MAX_MIN_BITS) {
            return Err(self.fail(LayoutError::TooLarge));
        }
        self.current().min_bits = total as u32;
        Ok(())
    }

    fn current(&mut self) -> &mut OpenNode<'a> {
        self.open.last_mut().expect("a node is open while its fields are event_layouts out")
    }

    /// Lays out a node whose head starts at bit `offset`: `fill` adds its values.
    fn node(
        &mut self,
        offset: u32,
        base: PathId,
        fill: impl FnOnce(&mut Self, PathId) -> Result<ShapeId, LayoutFailure>,
    ) -> Result<NodeId, LayoutFailure> {
        let mut open = self.spare.pop().unwrap_or_default();
        open.bits = offset;
        open.min_bits = 0;
        open.vectors.clear();
        self.open.push(open);
        // The flag applies to the node that sets it: a node opened inside takes it as false, and
        // it is put back after.
        let align_floats = mem::replace(&mut self.align_floats, false);
        let shape = fill(self, base);
        self.align_floats = align_floats;
        let shape = shape?;
        let mut open = self.open.pop().expect("the node opened above");
        let groups = self.pack(&mut open, offset);
        let leaves = self.layout.leaves.len() as u32..(self.layout.leaves.len() + open.leaves.len()) as u32;
        let tails = self.layout.tails.len() as u32..(self.layout.tails.len() + open.tails.len()) as u32;
        self.layout.leaves.append(&mut open.leaves);
        self.layout.tails.append(&mut open.tails);
        let bits = open.bits;
        let min_bits = open.min_bits.checked_add(bits).filter(|&total| total <= MAX_MIN_BITS);
        self.spare.push(open);
        let Some(min_bits) = min_bits else { return Err(self.fail(LayoutError::TooLarge)) };
        Ok(NodeId::push(&mut self.layout.nodes, Node { leaves, tails, groups, bits, min_bits, shape, base }))
    }

    /// Adds a leaf wide enough for `0..=max`. A reader refuses a value above `max` when the
    /// leaf's bits could hold more (`Leaf::check_max`). An enum or union that is not optional and
    /// has one name gets a constant leaf of no bits: there is nothing to send.
    fn leaf(&mut self, kind: LeafKind, max: u64, path: PathId) -> Result<LeafSlot, LayoutFailure> {
        let never_nil_name = matches!(
            kind,
            LeafKind::Tag { optional: false, .. } | LeafKind::Value(Encoding::Enum { optional: false, .. })
        );
        if max == 0 && never_nil_name {
            return Ok(LeafSlot::push(&mut self.current().leaves, Leaf::constant(kind, path)));
        }
        let bits = bits_for(max);
        if bits > MAX_LEAF_BITS {
            return Err(self.fail(LayoutError::LeafTooWide(bits)));
        }
        let open = self.current();
        let check_max = (mask(bits) > max).then_some(max);
        let slot = LeafSlot::push(&mut open.leaves, Leaf::placed(kind, path, bits, open.bits, check_max));
        open.bits += bits;
        Ok(slot)
    }

    /// Packs a finished node's small leaves into groups, then places its other leaves and
    /// its groups' words from bit `offset`, in the order `order::arrange` gives if the head is
    /// at most `MAX_ARRANGED_BITS`. Returns the node's groups.
    fn pack(&mut self, open: &mut OpenNode<'a>, offset: u32) -> Range<u32> {
        let start = self.layout.groups.len() as u32;
        let maxes: Vec<u64> = open.leaves.iter().map(Leaf::max_value).collect();
        let grouped = self.groups_by_maxes.entry(maxes.clone()).or_insert_with_key(|maxes| groups(maxes)).clone();
        let path = open.leaves.first().map(|leaf| leaf.path);
        for (group_index, members) in grouped.iter().enumerate() {
            let group = GroupId(start + group_index as u32);
            let mut place = 1u64;
            for &member in members {
                let base = maxes[member] + 1;
                let leaf = &mut open.leaves[member];
                leaf.pack_into(Digit { group, place, base });
                place *= base;
            }
            let path = path.expect("a group has members");
            let bits = group_bits(place);
            let mut part = |part: u8, width: u32| {
                let kind = LeafKind::Group { group, part };
                LeafSlot::push(&mut open.leaves, Leaf::placed(kind, path, width, 0, None))
            };
            let low = part(0, bits.min(32));
            let high = (bits > 32).then(|| part(1, bits - 32));
            let members = members.iter().map(|&index| LeafSlot(index as u32)).collect();
            self.layout.groups.push(Group { product: place, low, high, members });
        }
        let atoms = atoms(&open.leaves, &open.vectors);
        let widths: Vec<u32> =
            atoms.iter().map(|atom| atom.clone().map(|slot| open.leaves[slot].bits()).sum()).collect();
        let total = offset + widths.iter().sum::<u32>();
        let order: Vec<usize> =
            if total <= MAX_ARRANGED_BITS { arrange(&widths, offset) } else { (0..atoms.len()).collect() };
        let mut position = offset;
        for atom in order {
            for slot in atoms[atom].clone() {
                open.leaves[slot].place_at(position);
                position += open.leaves[slot].bits();
            }
        }
        open.bits = position;
        start..self.layout.groups.len() as u32
    }

    fn tail(&mut self, tail: Tail<'a>) -> ShapeId {
        let open = self.current();
        let slot = TailSlot::push(&mut open.tails, tail);
        self.shape(Shape::Tail(slot))
    }

    /// Where a list's count goes: nowhere if fixed, a head leaf if bounded, else coded.
    fn count(&mut self, bounds: Bounds, k: u32, path: PathId) -> Result<Count, LayoutFailure> {
        match bounds {
            Bounds::Within { min, max } if min == max => Ok(Count::Fixed(max)),
            Bounds::Within { min, max } => {
                let leaf = self.leaf(LeafKind::Count { min }, u64::from(max - min), path)?;
                Ok(Count::Head { leaf, min, max })
            }
            Bounds::Unbounded => {
                // The shortest code, for a count of 0.
                self.add_min_bits(u64::from(k + 1))?;
                Ok(Count::Coded { k })
            }
        }
    }

    fn fields(&mut self, fields: &'a [Field], base: PathId) -> Result<ShapeId, LayoutFailure> {
        self.fields_with_delta(fields, base, |_| false)
    }

    /// An event's fields. In a delta event, each field `Schema::delta_can_skip` accepts is sent as a
    /// tail when its `Changed` flag is set, as an optional's value is when present. The floats of
    /// the other fields go on bytes after the head if they take at least `MIN_ALIGNED_BITS`.
    fn event_fields(&mut self, event: &'a Event, base: PathId) -> Result<ShapeId, LayoutFailure> {
        let schema = self.schema;
        let is_delta_field = |field: &Field| event.is_delta() && schema.delta_can_skip(field.ty);
        let floats: u32 =
            event.fields.iter().filter(|field| !is_delta_field(field)).map(|field| self.float_bits(field.ty)).sum();
        self.align_floats = floats >= MIN_ALIGNED_BITS;
        self.fields_with_delta(&event.fields, base, is_delta_field)
    }

    /// The bits of the floats, doubles and full-precision vectors a value of `ty` holds in
    /// its own node.
    fn float_bits(&self, ty: TypeId) -> u32 {
        let schema = self.schema;
        match *schema.ty(ty) {
            Type::Real { wide: false } => 32,
            Type::Real { wide: true } | Type::RealVec2 => 64,
            Type::RealVector => 96,
            Type::Struct(id) => schema.structure(id).fields.iter().map(|field| self.float_bits(field.ty)).sum(),
            Type::Bool
            | Type::Int { .. }
            | Type::Float { .. }
            | Type::Vector { .. }
            | Type::Vec2 { .. }
            | Type::Rotation { .. }
            | Type::Unit { .. }
            | Type::CFrame { .. }
            | Type::Enum(_)
            | Type::Union(_)
            | Type::Optional(_)
            | Type::Array { .. }
            | Type::Map { .. }
            | Type::String(_)
            | Type::Ascii(_)
            | Type::Buffer(_)
            | Type::Instance { .. }
            | Type::Handle => 0,
        }
    }

    /// A float, double or full-precision vector in a node of its own, sent on bytes after
    /// the head.
    fn aligned(&mut self, ty: TypeId, path: PathId) -> Result<ShapeId, LayoutFailure> {
        let node = self.node(0, path, |builder, base| builder.add(ty, base))?;
        self.add_min_bits(u64::from(self.layout.node(node).bits))?;
        Ok(self.tail(Tail::Aligned { path, node }))
    }

    /// Fields as a struct. Each field `is_delta_field` accepts is sent as a tail behind a `Changed` flag,
    /// rather than in place.
    fn fields_with_delta(
        &mut self,
        fields: &'a [Field],
        base: PathId,
        is_delta_field: impl Fn(&Field) -> bool,
    ) -> Result<ShapeId, LayoutFailure> {
        let mut shapes = Vec::with_capacity(fields.len());
        for field in fields {
            self.trail.push(Some(&field.name));
            let path = self.path(Some(base), Some(&field.name));
            let shape = if is_delta_field(field) {
                let present = self.leaf(LeafKind::Changed, 1, path)?;
                let schema = self.schema;
                let node = self.node(0, path, |builder, base| {
                    let shape = builder.add(field.ty, base)?;
                    // A flag per item takes as many bits as items of one bit, so those are never
                    // sent by item.
                    if schema.delta_lists(field.ty)
                        && let Some(&Tail::Array { element, .. }) = builder.current().tails.last()
                        && builder.layout.node(element).min_bits > 1
                    {
                        builder.leaf(LeafKind::ByItem, 1, base)?;
                    }
                    Ok(shape)
                })?;
                self.tail(Tail::Optional { path, present, node, delta: true })
            } else {
                self.add(field.ty, path)?
            };
            self.trail.pop();
            shapes.push(ShapeField { name: &field.name, shape });
        }
        let start = self.layout.shape_fields.len() as u32;
        self.layout.shape_fields.extend(shapes);
        Ok(self.shape(Shape::Struct(start..self.layout.shape_fields.len() as u32)))
    }

    /// A vector's axes, each a leaf of `encoding` up to `max`, kept together on the wire.
    fn axes<const N: usize>(
        &mut self,
        encoding: Encoding,
        max: u64,
        labels: [&'a str; N],
        path: PathId,
    ) -> Result<[LeafSlot; N], LayoutFailure> {
        let first = self.current().leaves.len();
        let mut axes = [LeafSlot(0); N];
        for (slot, axis) in axes.iter_mut().zip(labels) {
            let axis_path = self.path(Some(path), Some(axis));
            *slot = self.leaf(LeafKind::Value(encoding), max, axis_path)?;
        }
        self.current().vectors.push(first..first + N);
        Ok(axes)
    }

    /// The axes of a quantized vector (`vector`, `vec2`, or a CFrame's position).
    fn quantized_axes<const N: usize>(
        &mut self,
        min: f64,
        max: f64,
        step: f64,
        labels: [&'a str; N],
        path: PathId,
    ) -> Result<[LeafSlot; N], LayoutFailure> {
        let steps = float_steps(min, max, step);
        self.axes(Encoding::Float { min, step, steps }, steps, labels, path)
    }

    /// A map's key or value, as a node of its own.
    fn entry(&mut self, ty: TypeId, label: &'a str) -> Result<NodeId, LayoutFailure> {
        self.trail.push(Some(label));
        let base = self.path(None, None);
        let node = self.node(0, base, |builder, base| builder.add(ty, base));
        self.trail.pop();
        node
    }

    fn rotation(
        &mut self,
        degrees: f64,
        position: Option<[LeafSlot; 3]>,
        path: PathId,
    ) -> Result<ShapeId, LayoutFailure> {
        let steps = rotation_steps(degrees);
        let mut parts = [LeafSlot(0); 4];
        for (part, slot) in (0u8..).zip(parts.iter_mut()) {
            // Part 0 says which of the four quaternion components is left out.
            let largest = if part == 0 { 3 } else { u64::from(steps) };
            *slot = self.leaf(LeafKind::Rotation { part, steps }, largest, path)?;
        }
        Ok(self.shape(Shape::Rotation { parts, position, steps }))
    }

    fn unit(&mut self, degrees: f64, path: PathId) -> Result<ShapeId, LayoutFailure> {
        let steps = unit_steps(degrees);
        let mut parts = [LeafSlot(0); 2];
        for (part, slot) in (0u8..).zip(parts.iter_mut()) {
            *slot = self.leaf(LeafKind::Unit { part, steps }, u64::from(steps), path)?;
        }
        Ok(self.shape(Shape::Unit { parts, steps }))
    }

    fn union(&mut self, union: UnionId, optional: bool, path: PathId) -> Result<ShapeId, LayoutFailure> {
        let variants = &self.schema.union(union).variants;
        let tag = self.leaf(LeafKind::Tag { union, optional }, largest_tag(variants.len(), optional), path)?;
        let mut nodes = Vec::with_capacity(variants.len());
        for variant in variants {
            self.trail.push(Some(&variant.name));
            let base = self.path(None, None);
            nodes.push(self.node(0, base, |builder, base| builder.fields(&variant.fields, base))?);
            self.trail.pop();
        }
        let start = self.layout.variants.len() as u32;
        self.layout.variants.extend(nodes);
        let range = start..self.layout.variants.len() as u32;
        Ok(self.tail(Tail::Union { path, union, tag, variants: range, optional }))
    }

    /// A string, ascii or buffer.
    fn bytes(&mut self, bounds: Bounds, kind: BytesKind, path: PathId) -> Result<ShapeId, LayoutFailure> {
        let count = self.count(bounds, BYTES_K, path)?;
        Ok(self.tail(Tail::Bytes { path, count, kind }))
    }

    /// Lays out a value of `ty` in the open node and returns its shape.
    fn add(&mut self, ty: TypeId, path: PathId) -> Result<ShapeId, LayoutFailure> {
        let schema = self.schema;
        let value_leaf = |builder: &mut Self, encoding: Encoding, max: u64| -> Result<ShapeId, LayoutFailure> {
            let slot = builder.leaf(LeafKind::Value(encoding), max, path)?;
            Ok(builder.shape(Shape::Leaf(slot)))
        };
        match schema.ty(ty) {
            Type::Bool => value_leaf(self, Encoding::Bool, 1),
            &Type::Int { min, max, wraps } => {
                let span = (max - min) as u64;
                value_leaf(self, Encoding::Int { min, span, wraps }, span)
            }
            &Type::Float { min, max, step } => {
                let steps = float_steps(min, max, step);
                value_leaf(self, Encoding::Float { min, step, steps }, steps)
            }
            &Type::Vector { min, max, step } => {
                let axes = self.quantized_axes(min, max, step, AXES_3, path)?;
                Ok(self.shape(Shape::Vector(axes)))
            }
            &Type::Vec2 { min, max, step } => {
                let axes = self.quantized_axes(min, max, step, AXES_2, path)?;
                Ok(self.shape(Shape::Vec2(axes)))
            }
            Type::Real { .. } | Type::RealVector | Type::RealVec2 if self.align_floats => self.aligned(ty, path),
            Type::Real { wide: false } => value_leaf(self, Encoding::F32, u64::from(u32::MAX)),
            // The low word, then the high word, whose leaf stands for the whole value.
            Type::Real { wide: true } => {
                self.leaf(LeafKind::Value(Encoding::F64 { high: false }), u64::from(u32::MAX), path)?;
                let high = self.leaf(LeafKind::Value(Encoding::F64 { high: true }), u64::from(u32::MAX), path)?;
                Ok(self.shape(Shape::Leaf(high)))
            }
            Type::RealVector => {
                let axes = self.axes(Encoding::F32, u64::from(u32::MAX), AXES_3, path)?;
                Ok(self.shape(Shape::Vector(axes)))
            }
            Type::RealVec2 => {
                let axes = self.axes(Encoding::F32, u64::from(u32::MAX), AXES_2, path)?;
                Ok(self.shape(Shape::Vec2(axes)))
            }
            &Type::Map { key, value, bounds } => self.map(key, value, bounds, path),
            &Type::Rotation { degrees } => self.rotation(degrees, None, path),
            &Type::Unit { degrees } => self.unit(degrees, path),
            &Type::CFrame { min, max, step, degrees } => {
                let position = self.quantized_axes(min, max, step, AXES_3, path)?;
                self.rotation(degrees, Some(position), path)
            }
            &Type::Enum(id) => {
                let largest = largest_tag(schema.enumeration(id).values.len(), false);
                value_leaf(self, Encoding::Enum { id, optional: false }, largest)
            }
            &Type::Union(id) => self.union(id, false, path),
            &Type::Struct(id) => self.fields(&schema.structure(id).fields, path),
            &Type::Optional(inner) => self.optional(inner, path),
            &Type::Array { element, bounds, form } => self.list(element, bounds, form, path),
            Type::Instance { class } => {
                Ok(self.tail(Tail::Instance { path, kind: InstanceKind::Instance { class: class.as_deref() } }))
            }
            Type::Handle => Ok(self.tail(Tail::Instance { path, kind: InstanceKind::Handle })),
            &Type::String(bounds) => self.bytes(bounds, BytesKind::String, path),
            &Type::Ascii(bounds) => self.bytes(bounds, BytesKind::Ascii, path),
            &Type::Buffer(bounds) => self.bytes(bounds, BytesKind::Buffer, path),
        }
    }

    /// An optional value. An optional enum or union keeps nil as tag 0; anything else takes a
    /// presence bit, and its value is a node of its own sent when the bit is set.
    fn optional(&mut self, inner: TypeId, path: PathId) -> Result<ShapeId, LayoutFailure> {
        match *self.schema.ty(inner) {
            Type::Enum(id) => {
                let largest = largest_tag(self.schema.enumeration(id).values.len(), true);
                let slot = self.leaf(LeafKind::Value(Encoding::Enum { id, optional: true }), largest, path)?;
                Ok(self.shape(Shape::Leaf(slot)))
            }
            Type::Union(id) => self.union(id, true, path),
            Type::Bool
            | Type::Int { .. }
            | Type::Float { .. }
            | Type::Vector { .. }
            | Type::Vec2 { .. }
            | Type::Real { .. }
            | Type::RealVector
            | Type::RealVec2
            | Type::Rotation { .. }
            | Type::Unit { .. }
            | Type::CFrame { .. }
            | Type::Struct(_)
            | Type::Optional(_)
            | Type::Array { .. }
            | Type::Map { .. }
            | Type::String(_)
            | Type::Ascii(_)
            | Type::Buffer(_)
            | Type::Instance { .. }
            | Type::Handle => {
                let present = self.leaf(LeafKind::Presence, 1, path)?;
                let node = self.node(0, path, |builder, base| builder.add(inner, base))?;
                Ok(self.tail(Tail::Optional { path, present, node, delta: false }))
            }
        }
    }

    /// A list of `element`s: its count, then a node per item. Decides whether its items are
    /// chunked or padded.
    fn list(
        &mut self,
        element: TypeId,
        bounds: Bounds,
        form: ListForm,
        path: PathId,
    ) -> Result<ShapeId, LayoutFailure> {
        let count = self.count(bounds, COUNT_K, path)?;
        self.trail.push(None);
        let base = self.path(None, None);
        let node = self.node(0, base, |builder, base| builder.add(element, base))?;
        let element_node = self.layout.node(node);
        let element_bits = u64::from(element_node.min_bits);
        // A plain unaligned list of one small leaf may be chunked.
        let may_chunk = matches!(form, ListForm::Plain { aligned: false, .. }) && self.layout.tails(node).is_empty();
        let chunk = match self.layout.leaves(node) {
            [leaf] if may_chunk && leaf.is_placed() => Chunk::new(leaf.max_value()),
            _ => None,
        };
        self.trail.pop();
        // A view finds an item by its position alone: each takes the same bits.
        if form == ListForm::View && !self.layout.tails(node).is_empty() {
            return Err(self.fail(LayoutError::ViewElement));
        }
        if let Count::Fixed(fixed) = count {
            let fixed = u64::from(fixed);
            let bits = if form.is_sorted() {
                // The first item whole, the gaps' order, then a bit at least per gap.
                match fixed {
                    0 => 0,
                    _ => element_bits + u64::from(SORTED_K_BITS) + (fixed - 1),
                }
            } else {
                match chunk {
                    Some(chunk) => chunk.bits_for_count(fixed),
                    None => fixed * element_bits,
                }
            };
            self.add_min_bits(bits)?;
        }
        if form.is_aligned() && !self.can_pad(count, node) {
            return Err(self.fail(LayoutError::AlignedElement));
        }
        let padded = match form {
            ListForm::Sorted { .. } | ListForm::View => false,
            ListForm::Plain { aligned, .. } | ListForm::Columns { aligned, .. } => {
                chunk.is_none() && (aligned || self.is_padded(count, node))
            }
        };
        Ok(self.tail(Tail::Array { path, count, element: node, chunk, padded, form }))
    }

    /// Whether a list of `element`s satisfies the structural requirements for padding: outside a
    /// map, holding fixed-size tail-free items of whole bytes (or bools packed 8 to a byte).
    fn can_pad(&self, count: Count, element: NodeId) -> bool {
        let layout = &self.layout;
        let element_bits = u64::from(layout.node(element).min_bits);
        let whole_bytes = element_bits > 0
            && layout.tails(element).is_empty()
            && (element_bits.is_multiple_of(8) || layout.packs_bools(count, element));
        self.may_pad && whole_bytes
    }

    /// Whether a list of `element`s is auto-padded. The caller has ruled out a chunked, sorted or
    /// view list. It must satisfy `can_pad` and either reach `MIN_PADDED_BITS` or hold floats.
    fn is_padded(&self, count: Count, element: NodeId) -> bool {
        if !self.can_pad(count, element) {
            return false;
        }
        let layout = &self.layout;
        let element_bits = u64::from(layout.node(element).min_bits);
        let floats = layout
            .leaves(element)
            .iter()
            .any(|leaf| matches!(leaf.kind, LeafKind::Value(Encoding::F32 | Encoding::F64 { .. })));
        let long = count.max().is_none_or(|max| u64::from(max) * element_bits >= MIN_PADDED_BITS);
        long || floats
    }

    /// A map: its count, then a node per key and per value. Nothing inside a map is padded.
    fn map(&mut self, key: TypeId, value: TypeId, bounds: Bounds, path: PathId) -> Result<ShapeId, LayoutFailure> {
        let count = self.count(bounds, COUNT_K, path)?;
        let may_pad = mem::replace(&mut self.may_pad, false);
        let key = self.entry(key, "[key]");
        let value = self.entry(value, "[value]");
        self.may_pad = may_pad;
        let (key, value) = (key?, value?);
        let entry_bits = self.layout.node(key).min_bits + self.layout.node(value).min_bits;
        if entry_bits == 0 {
            return Err(self.fail(LayoutError::EmptyElement));
        }
        if let Count::Fixed(fixed) = count {
            self.add_min_bits(u64::from(fixed) * u64::from(entry_bits))?;
        }
        Ok(self.tail(Tail::Map { path, count, key, value }))
    }
}

/// The largest tag of an enum or union of `count` values or variants: they are numbered from 0,
/// or from 1 when `optional`, which keeps tag 0 for nil.
fn largest_tag(count: usize, optional: bool) -> u64 {
    if optional { count as u64 } else { count as u64 - 1 }
}

/// The runs of placed leaves that stay together on the wire, as slots: a double's two words, a
/// vector's three axes, a rotation's or unit vector's parts and a group's words. Each other
/// placed leaf is a run of its own.
fn atoms(leaves: &[Leaf], vectors: &[Range<usize>]) -> Vec<Range<usize>> {
    // Whether the leaf at `slot` stays with the one before it.
    let joined = |slot: usize| match (leaves[slot - 1].kind, leaves[slot].kind) {
        (LeafKind::Value(Encoding::F64 { high: false }), LeafKind::Value(Encoding::F64 { high: true })) => true,
        (LeafKind::Rotation { part: before, .. }, LeafKind::Rotation { part, .. }) => part == before + 1,
        (LeafKind::Unit { part: 0, .. }, LeafKind::Unit { part: 1, .. }) => true,
        (LeafKind::Group { group: before, .. }, LeafKind::Group { group, part: 1 }) => group == before,
        _ => vectors.iter().any(|axes| axes.contains(&(slot - 1)) && axes.contains(&slot)),
    };
    let mut out: Vec<Range<usize>> = Vec::new();
    for (slot, leaf) in leaves.iter().enumerate() {
        if !leaf.is_placed() {
            continue;
        }
        match out.last_mut() {
            Some(run) if run.end == slot && joined(slot) => run.end += 1,
            _ => out.push(slot..slot + 1),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::parse;

    #[test]
    fn heads_pack_after_the_event_id() {
        let schema = parse("event A from Server { X: u18, F: bool, Y: u14 } event B from Server {}").expect("valid");
        let layout = layout(&schema).expect("lays out");
        assert_eq!([0, 1, 2].map(|symbol| layout.channels[0].ids.code(symbol).width), [1, 2, 2]);
        let node = layout.channels[0].events[0].node;
        let positions: Vec<(u32, u32)> =
            layout.leaves(node).iter().map(|leaf| (leaf.position(), leaf.bits())).collect();
        // The flag and X fill as much of the first word as fits, the flag first; Y crosses.
        assert_eq!(positions, [(3, 18), (2, 1), (21, 14)]);
        assert_eq!(layout.node(node).bits, 35);
    }

    #[test]
    fn a_delta_events_list_of_values_is_kept_and_may_send_only_its_changed_items() {
        let source = "struct P { X: u8 } event A from Server @delta { Hp: u16[..8], Names: string[], Parts: P[], Seen: u8[] @sorted, Flags: bool[..8] }";
        let schema = parse(source).expect("valid");
        let layout = layout(&schema).expect("lays out");
        let node = layout.channels[0].events[0].node;
        let tails = layout.tails(node);
        // A list of values is a delta field; a list of structs or a sorted list is sent whole.
        let kept: Vec<bool> = tails.iter().map(|tail| matches!(tail, Tail::Optional { delta: true, .. })).collect();
        assert_eq!(kept, [true, true, false, false, true]);
        let kinds = |tail: usize| {
            let Tail::Optional { node: inner, .. } = tails[tail] else { panic!("a delta field") };
            assert!(matches!(layout.tails(inner), [Tail::Array { .. }]));
            layout.leaves(inner).iter().map(|leaf| leaf.kind).collect::<Vec<LeafKind>>()
        };
        assert_eq!(kinds(0), [LeafKind::Count { min: 0 }, LeafKind::ByItem]);
        // A flag per bool takes as many bits as the bools, so a list of them is sent whole.
        assert_eq!(kinds(4), [LeafKind::Count { min: 0 }]);
    }

    #[test]
    fn a_lone_event_of_a_byte_or_more_sends_no_id() {
        let schema = parse("event A from Server { X: u8 } event B from Client { F: bool }").expect("valid");
        let layout = layout(&schema).expect("lays out");
        let lone = |from: Side| {
            let channel =
                layout.channels.iter().find(|channel| channel.from == from && channel.remote == Remote::Reliable);
            channel.expect("each side has both channels")
        };
        let (byte, bit) = (lone(Side::Server), lone(Side::Client));
        assert_eq!((layout.event_code(&byte.events[0]).width, byte.ids.bits()), (0, 0));
        assert_eq!(layout.leaves(byte.events[0].node)[0].position(), 0);
        assert_eq!(layout.node(byte.events[0].node).min_bits, 8);
        // One bit of message would let a frame's zero padding read as a message.
        assert_eq!((layout.event_code(&bit.events[0]).width, bit.ids.bits()), (1, 1));
    }

    #[test]
    fn an_events_floats_go_on_bytes_after_its_head() {
        let source = "struct Pose { At: vector, Speed: f64 } \
                      event A from Client { Fire: bool, P: Pose, Other: f32 } event B from Client { One: f32 }";
        let schema = parse(source).expect("valid");
        let layout = layout(&schema).expect("lays out");
        let channel = &layout.channels[2];
        let laid = |name: &str| {
            let found = channel.events.iter().find(|event| schema.events[event.event].name.as_ref() == name);
            found.expect("the event is on the client's reliable channel")
        };
        let event = |name: &str| laid(name).node;
        let id_bits = layout.event_code(laid("A")).width;
        let aligned: Vec<u32> = layout
            .tails(event("A"))
            .iter()
            .map(|tail| match tail {
                Tail::Aligned { node, .. } => layout.node(*node).bits,
                other => panic!("expected the floats' own nodes, got {other:?}"),
            })
            .collect();
        assert_eq!(aligned, [96, 64, 32]);
        assert_eq!(layout.node(event("A")).bits, id_bits + 1, "the id and the bool");
        assert_eq!(layout.node(event("A")).min_bits, id_bits + 1 + 192);
        // One f32 is fewer than `MIN_ALIGNED_BITS`, so it stays in the head.
        assert!(layout.tails(event("B")).is_empty());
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
        let bits: Vec<u32> = layout.leaves(node).iter().map(|leaf| leaf.bits()).collect();
        assert_eq!(bits, [2, 2]);
        assert!(matches!(layout.leaves(node)[0].kind, LeafKind::Value(Encoding::Enum { optional: true, .. })));
    }

    #[test]
    fn the_only_value_of_an_enum_or_union_takes_no_bits() {
        let source = "enum Lone { Solo } union Bare { Alone } union Only { Single { Value: u8 } } enum Two { A, B } \
                      event A from Server { L: Lone, B: Bare, O: Only, T: Two, M: Lone?, N: Bare? }";
        let schema = parse(source).expect("valid");
        let layout = layout(&schema).expect("lays out");
        let node = layout.channels[0].events[0].node;
        let bits: Vec<u32> = layout.leaves(node).iter().map(|leaf| leaf.bits()).collect();
        // Lone, Bare and Only send nothing; Two takes a bit; the optional ones keep 0 for nil.
        assert_eq!(bits, [0, 0, 0, 1, 1, 1]);
        // Those three bits and the one bit of the event's id: a message of one bit would read as padding.
        assert_eq!(layout.node(node).bits, 4);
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
            [Count::Fixed(3), Count::Head { leaf: LeafSlot(0), min: 2, max: 9 }, Count::Coded { k: COUNT_K }]
        );
        let padded: Vec<bool> =
            layout.tails(node).iter().map(|tail| matches!(tail, Tail::Array { padded: true, .. })).collect();
        assert_eq!(padded, [false, false, true]);
        assert_eq!(layout.node(node).min_bits, 3 + 24 + 3);
    }

    /// The node of the first event's first field, an optional: floats there stay in the head.
    fn optional_node(layout: &Layout) -> NodeId {
        let Tail::Optional { node, .. } = layout.tails(layout.channels[0].events[0].node)[0] else {
            panic!("the event's first tail is an optional")
        };
        node
    }

    #[test]
    fn doubles_vectors_rotations_and_group_words_are_atoms() {
        let text = "struct S { F: bool, D: f64, V: vector, R: rotation(1), G: int(0..99999), H: int(0..99999), I: int(0..99999), Q: vector(0..255, 1) } event A from Server { S: S? }";
        let schema = parse(text).expect("valid");
        let layout = layout(&schema).expect("lays out");
        let leaves = layout.leaves(optional_node(&layout));
        let first = |encoding: fn(&Encoding) -> bool| {
            let slot = leaves.iter().position(|leaf| matches!(&leaf.kind, LeafKind::Value(value) if encoding(value)));
            let slot = slot.expect("the vector is laid out");
            slot..slot + 3
        };
        let vectors = [
            first(|encoding| *encoding == Encoding::F32),
            first(|encoding| matches!(encoding, Encoding::Float { .. })),
        ];
        let runs: Vec<usize> = atoms(leaves, &vectors).iter().map(|run| run.len()).collect();
        // The flag; the double; the vector; the rotation; the quantized vector; the group's words.
        assert_eq!(runs, [1, 2, 3, 4, 3, 2], "{leaves:?}");
    }

    #[test]
    fn ordering_keeps_doubles_vectors_rotations_and_groups_together() {
        let text = "struct S { F: bool, D: f64, T: u3, V: vector, R: rotation(1), G: int(0..99999), H: int(0..99999), I: int(0..99999), K: u5 } event A from Server { S: S? }";
        let schema = parse(text).expect("valid");
        let layout = layout(&schema).expect("lays out");
        let leaves = layout.leaves(optional_node(&layout));
        let follows = |kind: fn(&LeafKind) -> bool, count: usize| {
            let start = leaves.iter().position(|leaf| kind(&leaf.kind)).expect("the leaf is laid out");
            for slot in start + 1..start + count {
                assert_eq!(
                    leaves[slot].position(),
                    leaves[slot - 1].position() + leaves[slot - 1].bits(),
                    "{leaves:?}"
                );
            }
        };
        follows(|kind| matches!(kind, LeafKind::Value(Encoding::F64 { high: false })), 2);
        follows(|kind| matches!(kind, LeafKind::Value(Encoding::F32)), 3);
        follows(|kind| matches!(kind, LeafKind::Rotation { part: 0, .. }), 4);
        follows(|kind| matches!(kind, LeafKind::Group { part: 0, .. }), 2);
        assert!(leaves.iter().any(|leaf| matches!(leaf.kind, LeafKind::Group { part: 1, .. })));
        // Ordering moves leaves: the double does not sit right after the flag.
        let double = leaves.iter().find(|leaf| matches!(leaf.kind, LeafKind::Value(Encoding::F64 { high: false })));
        assert_ne!(double.map(|leaf| leaf.position()), Some(leaves[0].position() + 1));
    }

    #[test]
    fn lists_are_padded_from_512_bits() {
        let text = "event A from Server { A: u8[..63], B: u8[..64], C: bool[..511], D: bool[512], E: u8[100][..2] }
            event B from Server { M: map(u8, u8[], ..4), F: f32[..2], G: f64[1] }";
        let schema = parse(text).expect("valid");
        let layout = layout(&schema).expect("lays out");
        let padded = |node: NodeId| -> Vec<bool> {
            let lists = layout.tails(node).iter().filter(|tail| matches!(tail, Tail::Array { .. }));
            lists
                .map(|tail| layout.tail_holds(tail, &|tail| matches!(tail, Tail::Array { padded: true, .. })))
                .collect()
        };
        let [first, second] = &layout.channels[0].events[..] else { panic!("two events") };
        // `E` is a short list of padded lists.
        assert_eq!(padded(first.node), [false, true, false, true, true]);
        let Tail::Array { padded: outer, .. } = layout.tails(first.node)[4] else { panic!("a list") };
        assert!(!outer);
        // Nothing inside a map is padded; short lists of floats are.
        let [map, floats @ ..] = layout.tails(second.node) else { panic!("a map and lists") };
        assert!(!layout.tail_holds(map, &|tail| matches!(tail, Tail::Array { padded: true, .. })));
        assert_eq!(floats.len(), 2);
        assert!(floats.iter().all(|tail| matches!(tail, Tail::Array { padded: true, .. })));
    }

    #[test]
    fn doubles_take_two_words_and_maps_a_tail() {
        let schema = parse("struct S { D: f64, M: map(u8, bool, ..4) } event A from Server { S: S? }").expect("valid");
        let layout = layout(&schema).expect("lays out");
        let node = optional_node(&layout);
        let bits: Vec<u32> = layout.leaves(node).iter().map(|leaf| leaf.bits()).collect();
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
            Err(failure @ LayoutFailure { problem: LayoutError::LeafTooWide(_), .. }) => {
                assert_eq!(failure.path_text(), "A.S")
            }
            other => panic!("expected a layout error, got {other:?}"),
        }
        let schema = parse("struct P { X: u8, N: string } event A from Server { V: P[] @view }").expect("valid");
        match layout(&schema) {
            Err(failure @ LayoutFailure { problem: LayoutError::ViewElement, .. }) => {
                assert_eq!(failure.path_text(), "A.V")
            }
            other => panic!("expected a view's items to need a fixed size, got {other:?}"),
        }
        let text = "struct S { A: f64, B: f64, C: f64, D: f64, E: f64 } event A from Server { X: S[16777215] }";
        let schema = parse(text).expect("valid");
        match layout(&schema) {
            Err(failure @ LayoutFailure { problem: LayoutError::TooLarge, .. }) => {
                assert_eq!(failure.path_text(), "A.X")
            }
            other => panic!("expected a list too large to lay out, got {other:?}"),
        }
    }

    #[test]
    fn aligned_disables_chunking_for_whole_byte_elements() {
        // `int(0..200)` takes 8 bits and is chunkable without `@aligned`, so `@aligned` must
        // suppress chunking rather than silently leaving `padded = false`.
        let schema = parse("event A from Server { X: int(0..200)[..16] @aligned }").expect("valid");
        let layout = layout(&schema).expect("lays out");
        let node = layout.channels[0].events[0].node;
        let Tail::Array { chunk, padded, .. } = layout.tails(node)[0] else { panic!("a list") };
        assert!(chunk.is_none(), "@aligned list must not be chunked");
        assert!(padded, "@aligned list must be padded");
    }
}
