//! The layout's data: each message as nodes of leaves and tails, flattened into shared lists.
//!
//! A node is one message, list item, map key or value, optional value or union variant. Its
//! leaves are numbers at fixed bit positions in its head; its tails are values whose size is
//! known only once sent, and follow the head in order. A shape says how a node's leaves and
//! tails make up the Luau value, and a path names where each one is found in it.

use std::ops::Range;

use super::id_codes::{IdCode, IdCodes};
use super::numbers::mask;
use super::packing::{Chunk, group_bits};
use crate::ids::id;
use crate::schema::{EnumId, Event, ListForm, Role, Side, UnionId};

/// The version of the frame format (see the `layout` module's doc). Raise it with every change
/// to what a frame holds or where; the schema hash covers it, so a server and a client built
/// with two formats refuse each other when the schema binds.
pub const WIRE_FORMAT: u32 = 8;

id! {
    /// A node in `Layout::nodes`.
    NodeId,
    /// A path in `Layout::paths`.
    PathId,
    /// A shape in `Layout::shapes`.
    ShapeId,
    /// A group in `Layout::groups`.
    GroupId,
    /// A leaf's index within its node.
    LeafSlot,
    /// A tail's index within its node.
    TailSlot,
}

/// The bits in a head word: heads are written and read as words of this many bits.
pub const WORD_BITS: u32 = 32;

/// The most bits a leaf takes: one head word.
pub const MAX_LEAF_BITS: u32 = WORD_BITS;

/// The head word that holds a bit position.
pub fn word_of(position: u32) -> u32 {
    position / WORD_BITS
}

/// How far into its head word a bit position is.
pub fn offset_in_word(position: u32) -> u32 {
    position % WORD_BITS
}

/// How a value becomes the whole number a leaf stores.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Encoding {
    Bool,
    /// Stored as `value - min`, at most `span`. A sized int such as `u8` wraps when out of
    /// range; a ranged one is clamped.
    Int {
        min: i64,
        span: u64,
        wraps: bool,
    },
    /// Stored as the number of `step`s above `min`, at most `steps`. A value out of range is
    /// clamped.
    Float {
        min: f64,
        step: f64,
        steps: u64,
    },
    F32,
    /// One of a double's two words: the low word, or the high one.
    F64 {
        high: bool,
    },
    /// Stored as the value's index; an optional enum keeps 0 for nil.
    Enum {
        id: EnumId,
        optional: bool,
    },
}

/// What a leaf stores.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LeafKind {
    Value(Encoding),
    /// Whether an optional value is there.
    Presence,
    /// Whether a delta event's field changed since its last message on the stream, and so is
    /// sent.
    Changed,
    /// Whether a delta event's list, of the count it last had, sends only its changed items,
    /// each after a flag, rather than every item.
    ByItem,
    /// A list's count, less `min`.
    Count {
        min: u32,
    },
    /// Which variant a union value is; an optional union keeps 0 for nil.
    Tag {
        union: UnionId,
        optional: bool,
    },
    /// Part 0 is which quaternion component is left out; parts 1 to 3 are the other three,
    /// each in `0..=steps`.
    Rotation {
        part: u8,
        steps: u32,
    },
    /// A unit vector's octahedral coordinates: part 0 is the first and part 1 the second, each
    /// in `0..=steps`.
    Unit {
        part: u8,
        steps: u32,
    },
    /// A group's low word (part 0) or the bits above it (part 1).
    Group {
        group: GroupId,
        part: u8,
    },
}

/// Where a packed leaf sits in its group's number: its value times `place`, below `base`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Digit {
    pub group: GroupId,
    pub place: u64,
    pub base: u64,
}

/// Leaves whose ranges waste bits, packed as the digits of one number (see `packing`).
#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    /// The product of the members' bases: the number is below it.
    pub product: u64,
    /// The leaf holding the number's low 32 bits.
    pub low: LeafSlot,
    /// The leaf holding the bits above them, if there are any.
    pub high: Option<LeafSlot>,
    /// The leaves packed into the number, the first as its lowest digit.
    pub members: Vec<LeafSlot>,
}

/// Where a leaf is stored: in bits of its own in the head, or as a digit of a group's number.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Placement {
    Placed {
        /// The bits it takes in the head.
        bits: u32,
        /// The bit it starts at, from the start of the node's head.
        position: u32,
        /// The largest value a writer stores, when `bits` could hold more: a reader refuses more.
        check_max: Option<u64>,
    },
    /// Packed into a group, so it has no bits of its own.
    Packed(Digit),
    /// Always 0, so it takes no bits and nothing is read from the frame: the only value of an
    /// enum or union.
    Constant,
}

impl Group {
    /// The bits of the number: those of a value below `product`.
    pub fn bits(&self) -> u32 {
        group_bits(self.product)
    }
}

/// A whole number stored in its node's head.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Leaf {
    pub kind: LeafKind,
    /// Where the value this leaf belongs to is found.
    pub path: PathId,
    pub(super) placement: Placement,
}

impl Leaf {
    /// A leaf of `bits` bits at bit `position` of its head.
    pub(super) fn placed(kind: LeafKind, path: PathId, bits: u32, position: u32, check_max: Option<u64>) -> Leaf {
        Leaf { kind, path, placement: Placement::Placed { bits, position, check_max } }
    }

    /// Whether the leaf is a single bit that is true or false.
    pub fn is_flag(&self) -> bool {
        matches!(self.kind, LeafKind::Presence | LeafKind::Changed | LeafKind::ByItem | LeafKind::Value(Encoding::Bool))
    }

    /// A leaf that is always 0, with no bits.
    pub(super) fn constant(kind: LeafKind, path: PathId) -> Leaf {
        Leaf { kind, path, placement: Placement::Constant }
    }

    /// Whether the leaf is always 0, takes no bits and is not read from the frame.
    pub fn is_constant(&self) -> bool {
        matches!(self.placement, Placement::Constant)
    }

    /// The enum whose only value the leaf is, when it is a constant enum.
    pub fn constant_enum(&self) -> Option<EnumId> {
        match self.kind {
            LeafKind::Value(Encoding::Enum { id, .. }) if self.is_constant() => Some(id),
            _ => None,
        }
    }

    /// Whether the leaf is the constant tag of a union of one variant, which is always that one.
    pub fn is_constant_tag(&self) -> bool {
        self.is_constant() && matches!(self.kind, LeafKind::Tag { .. })
    }

    /// Whether the leaf has bits of its own, rather than being a digit of a group.
    pub fn is_placed(&self) -> bool {
        matches!(self.placement, Placement::Placed { .. })
    }

    /// The bits it takes in the head: 0 when it is packed into a group.
    pub fn bits(&self) -> u32 {
        match self.placement {
            Placement::Placed { bits, .. } => bits,
            Placement::Packed(_) | Placement::Constant => 0,
        }
    }

    /// The bit it starts at, from the start of the node's head: 0 when it is packed into a group.
    pub fn position(&self) -> u32 {
        match self.placement {
            Placement::Placed { position, .. } => position,
            Placement::Packed(_) | Placement::Constant => 0,
        }
    }

    /// The largest value a writer stores, when the leaf's bits could hold more: a reader
    /// refuses more.
    pub fn check_max(&self) -> Option<u64> {
        match self.placement {
            Placement::Placed { check_max, .. } => check_max,
            Placement::Packed(_) | Placement::Constant => None,
        }
    }

    /// Where the leaf sits in its group's number, if it is packed into one.
    pub fn digit(&self) -> Option<Digit> {
        match self.placement {
            Placement::Placed { .. } | Placement::Constant => None,
            Placement::Packed(digit) => Some(digit),
        }
    }

    /// The largest value the leaf holds.
    pub fn max_value(&self) -> u64 {
        match self.placement {
            Placement::Placed { bits, check_max, .. } => check_max.unwrap_or_else(|| mask(bits)),
            Placement::Packed(digit) => digit.base - 1,
            Placement::Constant => 0,
        }
    }

    /// The head word the leaf starts in.
    pub fn word(&self) -> u32 {
        word_of(self.position())
    }

    /// How far into that word the leaf starts.
    pub fn offset_in_word(&self) -> u32 {
        offset_in_word(self.position())
    }

    /// The leaf as it would be `bits` further along the head.
    pub fn moved_up(&self, bits: u32) -> Leaf {
        let mut moved = *self;
        moved.place_at(self.position() + bits);
        moved
    }

    /// Places the leaf at bit `position` of its head.
    pub(super) fn place_at(&mut self, position: u32) {
        let Placement::Placed { position: at, .. } = &mut self.placement else {
            panic!("only a leaf with bits of its own is placed");
        };
        *at = position;
    }

    /// Packs the leaf into a group as `digit`, giving up its own bits.
    pub(super) fn pack_into(&mut self, digit: Digit) {
        self.placement = Placement::Packed(digit);
    }
}

/// How many items an array, map, string, ascii or buffer holds, and where that number is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Count {
    /// Always this many; nothing is sent.
    Fixed(u32),
    /// Kept in the head as `leaf`, offset by `min`.
    Head { leaf: LeafSlot, min: u32, max: u32 },
    /// Any count from 0, written before the items as an Exp-Golomb code of order `k`: short
    /// for small counts. `k` is at least 1, so every code has low bits: a reader takes them
    /// with `bit32.extract`, which refuses a width of 0.
    Coded { k: u32 },
}

impl Count {
    /// The largest count, or None when it is coded.
    pub fn max(self) -> Option<u32> {
        match self {
            Count::Fixed(fixed) => Some(fixed),
            Count::Head { max, .. } => Some(max),
            Count::Coded { .. } => None,
        }
    }
}

/// The bits of a sorted list's Exp-Golomb order, sent after its first item. The order is at
/// least 1, as `ReadCoded` refuses a code with no low bits, and at most `MAX_SORTED_K`, which
/// these bits hold; a distinct list may send `MASK_ORDER` instead.
pub const SORTED_K_BITS: u32 = 5;

/// The largest order a sorted list is sent with: a gap is below 2^31 (`MAX_SORTED_SPAN`), so
/// the log of the mean gap is at most 30.
pub const MAX_SORTED_K: u32 = 30;

/// The order a sorted distinct list sends when it is sent as a bitmask rather than as gaps: one
/// bit for each value above its first item up to its last, set where the list holds that value.
/// The reader knows the count, so the bits end at the last item. No gap order is this large.
pub const MASK_ORDER: u32 = 31;

/// The bools in a byte. A list of bools is packed a byte at a time unless its fixed count is
/// below this.
pub const BOOLS_PER_BYTE: u32 = 8;

/// What a `Tail::Bytes` holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BytesKind {
    String,
    /// ASCII text, 7 bits a character: its count is of characters, and it takes `ascii_bytes`
    /// of them in bytes.
    Ascii,
    Buffer,
}

/// The bits an ASCII character takes in the byte section.
pub const ASCII_CHARACTER_BITS: u32 = 7;

/// The most bits of padding before a value that starts on a byte: a padded list or an aligned
/// float.
pub const MAX_PADDING_BITS: u32 = 7;

/// The bytes `characters` of ASCII take, at `ASCII_CHARACTER_BITS` each.
pub fn ascii_bytes(characters: u32) -> u32 {
    (ASCII_CHARACTER_BITS * characters).div_ceil(8)
}

/// What a `Tail::Instance` holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstanceKind<'a> {
    /// An Instance, of `class` when the schema names one.
    Instance { class: Option<&'a str> },
    /// An `InstanceHandle`.
    Handle,
}

/// A value whose size is known only once sent. A node's tails follow its head in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Tail<'a> {
    /// The value's node, sent when the `present` leaf is set. In a delta event (`delta`), the
    /// value of a field that is not sent is the one its last message held.
    Optional {
        path: PathId,
        present: LeafSlot,
        node: NodeId,
        delta: bool,
    },
    /// `count` items of `element`. A list of one small leaf may be sent in chunks; a padded
    /// list starts on a byte, so its items can be copied a byte at a time. A sorted list, of
    /// one int leaf, is its first item, then `SORTED_K_BITS` of an order `k`, then each gap
    /// to the next item as an Exp-Golomb code of order `k`, less 1 when it is also distinct. A
    /// distinct one may instead send `MASK_ORDER` and a bitmask of the values after its first item.
    Array {
        path: PathId,
        count: Count,
        element: NodeId,
        chunk: Option<Chunk>,
        padded: bool,
        form: ListForm,
    },
    Map {
        path: PathId,
        count: Count,
        key: NodeId,
        value: NodeId,
    },
    /// A string, ascii or a buffer; the bytes go at the back of the stream.
    Bytes {
        path: PathId,
        count: Count,
        kind: BytesKind,
    },
    /// An Instance or a handle to one; sent beside the buffer, taking no bits.
    Instance {
        path: PathId,
        kind: InstanceKind<'a>,
    },
    /// A float, double or full-precision vector of an event whose floats take at least 64 bits
    /// (`MIN_ALIGNED_BITS` in the builder), in a node of its own that starts on a byte: the writer pads the
    /// cursor with zero bits up to the next byte, and the value is written and read with one
    /// buffer call per axis rather than shifted into the head's words. Such fields follow one
    /// another, each a whole number of bytes, so only the first pads.
    Aligned {
        path: PathId,
        node: NodeId,
    },
    /// The variant's node, out of `variants`, that the `tag` leaf names.
    Union {
        path: PathId,
        union: UnionId,
        tag: LeafSlot,
        variants: Range<u32>,
        optional: bool,
    },
}

impl Tail<'_> {
    pub fn path(&self) -> PathId {
        match self {
            Tail::Optional { path, .. }
            | Tail::Array { path, .. }
            | Tail::Map { path, .. }
            | Tail::Bytes { path, .. }
            | Tail::Instance { path, .. }
            | Tail::Aligned { path, .. }
            | Tail::Union { path, .. } => *path,
        }
    }
}

/// How a node's leaves and tails make up its Luau value.
#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    Leaf(LeafSlot),
    Vector([LeafSlot; 3]),
    Vec2([LeafSlot; 2]),
    /// A rotation, or a CFrame when it has a position.
    Rotation {
        parts: [LeafSlot; 4],
        position: Option<[LeafSlot; 3]>,
        steps: u32,
    },
    /// A unit vector, from its two octahedral coordinates.
    Unit {
        parts: [LeafSlot; 2],
        steps: u32,
    },
    /// A table of the fields in this range of `Layout::shape_fields`.
    Struct(Range<u32>),
    Tail(TailSlot),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ShapeField<'a> {
    pub name: &'a str,
    pub shape: ShapeId,
}

/// Where a value is found: a field of its parent, or a node's own value when it has no field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Path<'a> {
    pub parent: Option<PathId>,
    pub field: Option<&'a str>,
}

/// One message, item, key, value, optional value or variant. Its `leaves`, `tails` and `groups`
/// are ranges into the lists of the same name in `Layout`.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub leaves: Range<u32>,
    pub tails: Range<u32>,
    pub groups: Range<u32>,
    /// The head's bits, counting the event id that precedes it.
    pub bits: u32,
    /// The fewest bits the node takes in all, tails included.
    pub min_bits: u32,
    pub shape: ShapeId,
    /// The path of the node's own value; its leaves' and tails' paths descend from it.
    pub base: PathId,
}

impl Node {
    /// The 32-bit words its head spans.
    pub fn words(&self) -> u32 {
        self.bits.div_ceil(WORD_BITS)
    }
}

/// One event of a channel.
#[derive(Debug, Clone, PartialEq)]
pub struct EventLayout {
    /// Its index in `Schema::events`.
    pub event: usize,
    /// Its number among its channel's events, from 1; 0 ends a frame.
    pub id: u32,
    /// Its channel's index in `Layout::channels`, whose `ids` hold the code it is sent as.
    pub channel: usize,
    pub role: Role,
    pub node: NodeId,
}

/// One of the two remotes each side sends over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Remote {
    Reliable,
    /// For events declared `unreliable`.
    Unreliable,
}

impl Remote {
    pub const BOTH: [Remote; 2] = [Remote::Reliable, Remote::Unreliable];

    /// The remote an event is sent over.
    pub fn of(event: &Event) -> Remote {
        if event.is_reliable() { Remote::Reliable } else { Remote::Unreliable }
    }
}

/// The events one side sends over one remote. Each channel numbers its own events, so a frame
/// read from one remote holds none of the other's.
#[derive(Debug, Clone, PartialEq)]
pub struct Channel {
    pub from: Side,
    pub remote: Remote,
    pub ids: IdCodes,
    pub events: Vec<EventLayout>,
}

/// A full-precision vector of 2 (`vec2`) or 3 (`vector`) f32 axes sitting side by side from a
/// byte, so it can be read or written with one `readvectorf32x2`/`f32x3` or `writevectorf32x2`/`f32x3`
/// buffer call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByteVector {
    Vec2([LeafSlot; 2]),
    Vec3([LeafSlot; 3]),
}

impl ByteVector {
    pub fn axes(&self) -> &[LeafSlot] {
        match self {
            ByteVector::Vec2(axes) => axes,
            ByteVector::Vec3(axes) => axes,
        }
    }

    pub fn first(&self) -> LeafSlot {
        self.axes()[0]
    }

    pub fn is_vec2(&self) -> bool {
        matches!(self, ByteVector::Vec2(_))
    }
}

/// Every node, leaf, tail, shape and path of a schema's events. Nodes hold ranges of the
/// shared lists.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Layout<'a> {
    pub nodes: Vec<Node>,
    pub leaves: Vec<Leaf>,
    pub tails: Vec<Tail<'a>>,
    pub shapes: Vec<Shape>,
    pub shape_fields: Vec<ShapeField<'a>>,
    pub groups: Vec<Group>,
    pub paths: Vec<Path<'a>>,
    pub variants: Vec<NodeId>,
    pub channels: Vec<Channel>,
}

impl<'a> Layout<'a> {
    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id.index()]
    }

    /// Whether the node is a single bool and nothing else.
    pub fn is_bare_bool(&self, node: NodeId) -> bool {
        matches!(self.leaves(node), [leaf] if matches!(leaf.kind, LeafKind::Value(Encoding::Bool)) && leaf.is_placed())
            && matches!(self.shape(self.node(node).shape), Shape::Leaf(_))
            && self.tails(node).is_empty()
    }

    /// Whether a list of `element` with this count packs its bools a byte at a time.
    pub fn packs_bools(&self, count: Count, element: NodeId) -> bool {
        self.is_bare_bool(element) && !matches!(count, Count::Fixed(fixed) if fixed < BOOLS_PER_BYTE)
    }

    pub fn leaves(&self, node: NodeId) -> &[Leaf] {
        let range = &self.node(node).leaves;
        &self.leaves[range.start as usize..range.end as usize]
    }

    pub fn tails(&self, node: NodeId) -> &[Tail<'a>] {
        let range = &self.node(node).tails;
        &self.tails[range.start as usize..range.end as usize]
    }

    pub fn leaf(&self, node: NodeId, slot: LeafSlot) -> &Leaf {
        &self.leaves(node)[slot.index()]
    }

    pub fn groups(&self, node: NodeId) -> &[Group] {
        let range = &self.node(node).groups;
        &self.groups[range.start as usize..range.end as usize]
    }

    pub fn group(&self, id: GroupId) -> &Group {
        &self.groups[id.index()]
    }

    pub fn tail(&self, node: NodeId, slot: TailSlot) -> &Tail<'a> {
        &self.tails(node)[slot.index()]
    }

    pub fn shape(&self, id: ShapeId) -> &Shape {
        &self.shapes[id.index()]
    }

    pub fn fields(&self, range: &Range<u32>) -> &[ShapeField<'a>] {
        &self.shape_fields[range.start as usize..range.end as usize]
    }

    pub fn path(&self, id: PathId) -> &Path<'a> {
        &self.paths[id.index()]
    }

    /// The path of the field `name` of the value at `parent`. Every field of a struct has one.
    pub fn child(&self, parent: PathId, name: &str) -> PathId {
        let index = self
            .paths
            .iter()
            .position(|path| path.parent == Some(parent) && path.field == Some(name))
            .expect("every field of a struct has a path");
        PathId(index as u32)
    }

    pub fn variant_nodes(&self, range: &Range<u32>) -> &[NodeId] {
        &self.variants[range.start as usize..range.end as usize]
    }

    /// The code `event` is sent as, `width` bits wide: none in a channel that sends no ids.
    pub fn event_code(&self, event: &EventLayout) -> IdCode {
        self.channels[event.channel].ids.code(event.id)
    }

    /// The id `event` is sent as, or None in a channel that sends no ids.
    pub fn sent_id(&self, event: &EventLayout) -> Option<u32> {
        let IdCode { code, width } = self.event_code(event);
        (width > 0).then_some(code)
    }

    /// Every event, with its direction.
    pub fn events(&self) -> impl Iterator<Item = (&Channel, &EventLayout)> {
        self.channels.iter().flat_map(|channel| channel.events.iter().map(move |event| (channel, event)))
    }

    /// The node's vectors of two or three f32 axes that sit side by side from a byte, so each
    /// vector can be read or written with one buffer call.
    pub fn byte_vectors(&self, node: NodeId) -> Vec<ByteVector> {
        let mut out = Vec::new();
        self.collect_byte_vectors(node, self.node(node).shape, &mut out);
        out
    }

    /// Whether `axes` are placed f32 leaves sitting side by side starting on a byte boundary.
    fn is_byte_aligned_f32_axes(&self, node: NodeId, axes: &[LeafSlot]) -> bool {
        let Some((&first, rest)) = axes.split_first() else { return false };
        let origin = self.leaf(node, first);
        if !matches!(origin.kind, LeafKind::Value(Encoding::F32))
            || !origin.is_placed()
            || !origin.position().is_multiple_of(8)
        {
            return false;
        }
        rest.iter().enumerate().all(|(index, &slot)| {
            let leaf = self.leaf(node, slot);
            matches!(leaf.kind, LeafKind::Value(Encoding::F32))
                && leaf.is_placed()
                && leaf.position() == origin.position() + (index as u32 + 1) * 32
        })
    }

    fn collect_byte_vectors(&self, node: NodeId, shape: ShapeId, out: &mut Vec<ByteVector>) {
        match self.shape(shape) {
            Shape::Vector(axes) if self.is_byte_aligned_f32_axes(node, axes) => {
                out.push(ByteVector::Vec3(*axes));
            }
            Shape::Vec2(axes) if self.is_byte_aligned_f32_axes(node, axes) => {
                out.push(ByteVector::Vec2(*axes));
            }
            Shape::Struct(fields) => {
                for field in self.fields(fields) {
                    self.collect_byte_vectors(node, field.shape, out);
                }
            }
            Shape::Leaf(_)
            | Shape::Vector(_)
            | Shape::Vec2(_)
            | Shape::Rotation { .. }
            | Shape::Unit { .. }
            | Shape::Tail(_) => {}
        }
    }

    /// The nodes directly inside a tail: an optional's, a list's item, a map's key and value, a
    /// union's variants, or an aligned value's.
    fn tail_nodes(&self, tail: &Tail) -> Vec<NodeId> {
        match tail {
            Tail::Optional { node, .. } | Tail::Array { element: node, .. } | Tail::Aligned { node, .. } => vec![*node],
            Tail::Map { key, value, .. } => vec![*key, *value],
            Tail::Union { variants, .. } => self.variant_nodes(variants).to_vec(),
            Tail::Bytes { .. } | Tail::Instance { .. } => Vec::new(),
        }
    }

    /// Whether any tail of the node, or of a node inside it, satisfies `matches`.
    pub fn any_tail(&self, node: NodeId, matches: &impl Fn(&Tail) -> bool) -> bool {
        self.tails(node).iter().any(|tail| self.tail_holds(tail, matches))
    }

    /// Whether the tail, or a tail inside it, satisfies `matches`.
    pub fn tail_holds(&self, tail: &Tail, matches: &impl Fn(&Tail) -> bool) -> bool {
        matches(tail) || self.tail_nodes(tail).into_iter().any(|inner| self.any_tail(inner, matches))
    }

    /// Whether any leaf of the node, or of a node inside it, satisfies `matches`.
    pub fn any_leaf(&self, node: NodeId, matches: &impl Fn(&Leaf) -> bool) -> bool {
        self.leaves(node).iter().any(matches)
            || self.tails(node).iter().flat_map(|tail| self.tail_nodes(tail)).any(|inner| self.any_leaf(inner, matches))
    }
}
