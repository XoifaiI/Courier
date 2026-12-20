//! The parsed schema: its declared types, events and functions, and the arena of every type a
//! field uses.
//!
//! Everything refers to everything else by id: a `TypeId` is an index into `Schema::types`, an
//! `EnumId` into `Schema::enums`, and so on. After `Schema::desugar` each function is also two
//! events and a union (see `Role`), and later stages work from those events.

use std::borrow::Cow;

use crate::ids::id;

/// A name from the schema. Borrowed from the source text, or owned when the compiler made it,
/// as `Schema::desugar` does for `BuyReply`.
pub type Name<'s> = Cow<'s, str>;

id! {
    /// A type in `Schema::types`. Equal types share one id (`Schema::intern`), so two ids are
    /// equal exactly when their types are.
    TypeId,
    /// An enum in `Schema::enums`.
    EnumId,
    /// A struct in `Schema::structs`.
    StructId,
    /// A union in `Schema::unions`, declared or made by `Schema::desugar`.
    UnionId,
    /// A function in `Schema::functions`.
    FunctionId,
}

/// The limits on a count: an array's length, a map's entries, or a string's or buffer's bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bounds {
    /// Any count from 0 up.
    Unbounded,
    /// From `min` to `max` items, both included, with `min` at most `max`.
    Within { min: u32, max: u32 },
}

impl Bounds {
    /// The fewest items: 0 when unbounded.
    pub fn min(self) -> u32 {
        match self {
            Bounds::Unbounded => 0,
            Bounds::Within { min, .. } => min,
        }
    }

    /// The most items, or `None` when unbounded.
    pub fn max(self) -> Option<u32> {
        match self {
            Bounds::Unbounded => None,
            Bounds::Within { max, .. } => Some(max),
        }
    }

    pub fn is_bounded(self) -> bool {
        self != Bounds::Unbounded
    }

    /// The count, when `min` and `max` are the same so every value has exactly that many.
    pub fn fixed(self) -> Option<u32> {
        match self {
            Bounds::Within { min, max } if min == max => Some(max),
            Bounds::Within { .. } | Bounds::Unbounded => None,
        }
    }
}

/// How a list is laid out on the wire and represented in Luau. Invalid attribute combinations
/// (`@view` with anything else, `@deep` without `@soa`, `@aligned` with `@sorted`, etc.) are
/// unrepresentable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListForm {
    /// A regular list of items, optionally `@distinct` and/or `@aligned`.
    Plain { distinct: bool, aligned: bool },
    /// `@sorted` integers sent as Exp-Golomb gaps (or a bitmask when `distinct`).
    Sorted { distinct: bool },
    /// `@soa` struct-of-lists (`deep` also splits nested structs into columns), optionally `@aligned`.
    Columns { deep: bool, aligned: bool },
    /// `@view`: lazy zero-allocation reader `{ Count, Read(Index) }`.
    View,
}

impl Default for ListForm {
    fn default() -> ListForm {
        ListForm::Plain { distinct: false, aligned: false }
    }
}

impl ListForm {
    /// Whether the list carries none of the attributes.
    pub fn is_plain(self) -> bool {
        self == ListForm::default()
    }

    /// Whether the list carries `@sorted`.
    pub fn is_sorted(self) -> bool {
        matches!(self, ListForm::Sorted { .. })
    }

    /// Whether the list carries `@aligned`.
    pub fn is_aligned(self) -> bool {
        matches!(self, ListForm::Plain { aligned: true, .. } | ListForm::Columns { aligned: true, .. })
    }
}

/// How often an event with no weight is sent, against which `@weight` is measured.
pub const DEFAULT_WEIGHT: f64 = 1.0;
/// The weight `@hot` gives.
pub const HOT_WEIGHT: f64 = 32.0;
/// The weight `@cold` gives.
pub const COLD_WEIGHT: f64 = 1.0 / 32.0;
/// The largest weight `@weight(N)` may give.
pub const MAX_WEIGHT: f64 = 1_000_000.0;

/// The largest span of a sorted list's items, `max - min`: below 2^31, so a gap and the
/// Exp-Golomb code's offset fit one 32-bit word.
pub const MAX_SORTED_SPAN: i64 = (1 << 31) - 1;
/// The smallest error, in degrees, a `rotation` or `unit` may be sent with.
pub const MIN_DEGREES: f64 = 0.001;
/// The largest error, in degrees, a `rotation` or `unit` may be sent with.
pub const MAX_DEGREES: f64 = 45.0;
/// The largest count a bound on an array's length, a map's entries or a string's or buffer's bytes
/// may name.
pub const MAX_BOUND: u32 = 16_777_215;

/// The field of a union value, in Luau, that holds the name of its variant.
pub const UNION_TAG: &str = "Kind";
/// The first field of a function's request and reply events, which pairs a reply with its call.
pub const CALL_ID: &str = "CallId";
/// The field of a function's reply event that holds its `{name}Result` union.
pub const CALL_RESULT: &str = "Result";
/// The variant of a function's result union for a call that succeeded; its fields are the
/// function's results.
pub const RESULT_OK: &str = "Ok";
/// The variant of a function's result union for a call that failed.
pub const RESULT_ERROR: &str = "Error";
/// The one field of `RESULT_ERROR`: why the call failed.
pub const ERROR_REASON: &str = "Reason";
/// The most bytes an `ERROR_REASON` may hold.
pub const MAX_REASON_BYTES: u32 = 200;

/// A type a field can have. Types that hold other types refer to them by `TypeId`.
#[derive(Debug, Clone, PartialEq)]
pub enum Type<'s> {
    Bool,
    /// A whole number from `min` to `max`, both included. `wraps` is true for the sized types
    /// (`u8`, `i32`), whose values are written masked to their width; it is false for
    /// `int(min..max)`, whose values are clamped to the range.
    Int {
        min: i64,
        max: i64,
        wraps: bool,
    },
    /// `float(min..max, step)`: a number from `min` to `max`, sent as the nearest value of
    /// the form `min + k * step`.
    Float {
        min: f64,
        max: f64,
        step: f64,
    },
    /// `vector(min..max, step)`: a `Vector3` whose axes are each sent like a `Float`.
    Vector {
        min: f64,
        max: f64,
        step: f64,
    },
    /// `vec2(min..max, step)`: a 2D vector (`Vector3` with `Z = 0`) whose `X` and `Y` axes are
    /// each sent like a `Float`.
    Vec2 {
        min: f64,
        max: f64,
        step: f64,
    },
    /// `f32`, or `f64` when `wide`, sent at full precision.
    Real {
        wide: bool,
    },
    /// `vector` with no range: a `Vector3` whose axes are each an `f32`.
    RealVector,
    /// `vec2` with no range: a 2D vector (`Vector3` with `Z = 0`) whose `X` and `Y` axes are each
    /// an `f32`, using `buffer.readvectorf32x2` / `buffer.writevectorf32x2`.
    RealVec2,
    /// `rotation(degrees)`: the rotation of a `CFrame`, sent to within `degrees`, from
    /// `MIN_DEGREES` to `MAX_DEGREES`.
    Rotation {
        degrees: f64,
    },
    /// `unit(degrees)`: a direction, a `Vector3` of length 1, sent to within `degrees`, from
    /// `MIN_DEGREES` to `MAX_DEGREES`.
    Unit {
        degrees: f64,
    },
    /// `cframe(min..max, step, degrees)`: a position sent like a `Vector` and a rotation sent
    /// like a `Rotation`.
    CFrame {
        min: f64,
        max: f64,
        step: f64,
        degrees: f64,
    },
    Enum(EnumId),
    Struct(StructId),
    Union(UnionId),
    /// `T?`: a value or nil. The inner type is never itself `Optional`.
    Optional(TypeId),
    /// `T[bounds]`. The element is never `Optional`, since a Luau array cannot hold nil.
    Array {
        element: TypeId,
        bounds: Bounds,
        form: ListForm,
    },
    /// `map(key, value, bounds)`, with `bounds` on the number of entries. The key is a bool, a
    /// number, an enum, a string or ascii, and the value is never `Optional`.
    Map {
        key: TypeId,
        value: TypeId,
        bounds: Bounds,
    },
    /// `string(bounds)`, with `bounds` on its length in bytes.
    String(Bounds),
    /// `ascii(bounds)`: a string of ASCII, `bounds` on its length, sent as 7 bits a character.
    Ascii(Bounds),
    /// `buffer(bounds)`, with `bounds` on its length in bytes.
    Buffer(Bounds),
    /// `Instance` or `Instance(class)`. Sent beside the buffer, not in it; when it comes from a
    /// client, the reader checks that it is a `class`.
    Instance {
        class: Option<Name<'s>>,
    },
    /// An `InstanceHandle`, passed through as it is rather than resolved to its Instance.
    Handle,
}

/// A named, typed value of an event, function, struct or variant.
#[derive(Debug, Clone, PartialEq)]
pub struct Field<'s> {
    pub name: Name<'s>,
    pub ty: TypeId,
    pub checks: FieldChecks,
}

/// What a field's values must be, from `@utf8` and `@finite`, beyond what its type sends: each
/// is about the field's value, or the values inside its optional and lists. The bytes sent are
/// the same either way. A writer raises an error on a value that fails a check, and a reader
/// that checks values refuses the frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FieldChecks {
    /// Each string is UTF-8.
    pub utf8: bool,
    /// Each `f32`, `f64` and axis of a full-precision vector is neither NaN nor infinite.
    pub finite: bool,
}

impl FieldChecks {
    /// Whether the field has no check.
    pub fn is_none(self) -> bool {
        self == FieldChecks::default()
    }
}

/// One end of the connection: the side that sends an event or calls a function.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Side {
    Server,
    Client,
}

impl Side {
    pub const BOTH: [Side; 2] = [Side::Server, Side::Client];

    pub fn other(self) -> Side {
        match self {
            Side::Server => Side::Client,
            Side::Client => Side::Server,
        }
    }
}

/// What an event is for. `Schema::desugar` turns each function into a `Request` event, sent from
/// the calling side with `CALL_ID` before the arguments, and a `Reply` event, sent back from the
/// other side with `CALL_ID` and the call's result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// An event the schema declared as an event.
    Message,
    Request(FunctionId),
    Reply(FunctionId),
}

/// How an event is delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Every message arrives, in order. With `delta` (`@delta`), each field
    /// `Schema::delta_can_skip` is sent only when it changed since the event's last message on the
    /// same stream, which a lost message would leave the receiver wrong about.
    Reliable { delta: bool },
    /// An event declared `unreliable`, which carries no Instances.
    Unreliable,
}

/// An event, declared or made from a function by `Schema::desugar`.
#[derive(Debug, Clone, PartialEq)]
pub struct Event<'s> {
    pub name: Name<'s>,
    /// The side that sends it.
    pub from: Side,
    pub delivery: Delivery,
    pub role: Role,
    pub fields: Vec<Field<'s>>,
    /// How often it is sent against an event with no weight (`DEFAULT_WEIGHT`), which sets
    /// how short its id is.
    pub weight: f64,
    /// Runs the handler directly on the reader thread instead of spawning a coroutine (`@sync`).
    pub sync: bool,
    /// Generates `FireBatch` / `WriteBatch` for amortized bulk sending (`@batch`).
    pub batch: bool,
}

impl Event<'_> {
    pub fn is_reliable(&self) -> bool {
        self.delivery != Delivery::Unreliable
    }

    /// Whether the event is `@delta`.
    pub fn is_delta(&self) -> bool {
        self.delivery == (Delivery::Reliable { delta: true })
    }
}

/// A function as declared: a call from `from` with `arguments`, answered with `results`.
#[derive(Debug, Clone, PartialEq)]
pub struct Function<'s> {
    pub name: Name<'s>,
    /// The side that calls it.
    pub from: Side,
    /// The weight of its request and reply events.
    pub weight: f64,
    pub arguments: Vec<Field<'s>>,
    pub results: Vec<Field<'s>>,
}

/// An enum, with its values in the order declared. It has at least one.
#[derive(Debug, Clone, PartialEq)]
pub struct Enum<'s> {
    pub name: Name<'s>,
    pub values: Vec<Name<'s>>,
}

/// A struct. It has at least one field.
#[derive(Debug, Clone, PartialEq)]
pub struct Struct<'s> {
    pub name: Name<'s>,
    pub fields: Vec<Field<'s>>,
}

/// One of a union's variants. Its fields may be empty, and none is named `UNION_TAG`.
#[derive(Debug, Clone, PartialEq)]
pub struct Variant<'s> {
    pub name: Name<'s>,
    pub fields: Vec<Field<'s>>,
}

/// A union: a value is one of its variants. It has at least one.
#[derive(Debug, Clone, PartialEq)]
pub struct Union<'s> {
    pub name: Name<'s>,
    pub variants: Vec<Variant<'s>>,
}

/// A type the schema declared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Declaration {
    Enum(EnumId),
    Struct(StructId),
    Union(UnionId),
}

impl Declaration {
    /// The type a field of this declaration has.
    pub fn ty(self) -> Type<'static> {
        match self {
            Declaration::Enum(id) => Type::Enum(id),
            Declaration::Struct(id) => Type::Struct(id),
            Declaration::Union(id) => Type::Union(id),
        }
    }

    /// Its name in `schema`.
    pub fn name<'a>(self, schema: &'a Schema) -> &'a str {
        match self {
            Declaration::Enum(id) => &schema.enumeration(id).name,
            Declaration::Struct(id) => &schema.structure(id).name,
            Declaration::Union(id) => &schema.union(id).name,
        }
    }
}

/// What a function's name is followed by to name the event that carries its reply.
const REPLY_SUFFIX: &str = "Reply";

/// The name of the event that carries a function's reply.
pub(super) fn reply_event_name(function: &str) -> String {
    format!("{function}{REPLY_SUFFIX}")
}

/// The function whose reply `event` would carry, by its name alone.
pub fn replying_function(event: &str) -> Option<&str> {
    event.strip_suffix(REPLY_SUFFIX)
}

/// The name of the union a function's reply holds.
pub(super) fn result_union_name(function: &str) -> String {
    format!("{function}Result")
}

/// Everything a unit declares. Types, enums, structs, unions, events and functions refer to each
/// other by id into these lists.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Schema<'s> {
    /// Every type a field uses, each once.
    pub types: Vec<Type<'s>>,
    pub enums: Vec<Enum<'s>>,
    pub structs: Vec<Struct<'s>>,
    /// The declared unions, then one `{name}Result` union per function.
    pub unions: Vec<Union<'s>>,
    /// The declared events, then a request and a reply per function.
    pub events: Vec<Event<'s>>,
    pub functions: Vec<Function<'s>>,
    /// The declared enums, structs and unions in the order they were declared. The unions made
    /// by `desugar` are not listed.
    pub declarations: Vec<Declaration>,
}

impl Type<'_> {
    /// Whether values of this type can be told apart by `==` in Luau, as a map's keys and a
    /// `@distinct` list's items are: a bool, a number, an enum or a string. A float qualifies
    /// although NaN is not equal to itself: a reader refuses a NaN map key, which no table can
    /// hold (`message::maps`), and a distinct list's repeat check passes a NaN item over
    /// (`message::sorted`, `message::write`).
    pub fn is_key(&self) -> bool {
        match self {
            Type::Bool
            | Type::Int { .. }
            | Type::Float { .. }
            | Type::Real { .. }
            | Type::Enum(_)
            | Type::String(_)
            | Type::Ascii(_) => true,
            Type::Vector { .. }
            | Type::Vec2 { .. }
            | Type::RealVector
            | Type::RealVec2
            | Type::Rotation { .. }
            | Type::Unit { .. }
            | Type::CFrame { .. }
            | Type::Struct(_)
            | Type::Union(_)
            | Type::Optional(_)
            | Type::Array { .. }
            | Type::Map { .. }
            | Type::Buffer(_)
            | Type::Instance { .. }
            | Type::Handle => false,
        }
    }
}

impl<'s> Schema<'s> {
    pub fn ty(&self, id: TypeId) -> &Type<'s> {
        &self.types[id.index()]
    }

    pub fn enumeration(&self, id: EnumId) -> &Enum<'s> {
        &self.enums[id.index()]
    }

    pub fn structure(&self, id: StructId) -> &Struct<'s> {
        &self.structs[id.index()]
    }

    pub fn union(&self, id: UnionId) -> &Union<'s> {
        &self.unions[id.index()]
    }

    pub fn function(&self, id: FunctionId) -> &Function<'s> {
        &self.functions[id.index()]
    }

    /// Whether a value of the field is checked: the field has a check of its own, or holds a
    /// struct, union or map whose fields do.
    pub fn is_checked(&self, field: &Field) -> bool {
        !field.checks.is_none() || self.holds_checks(field.ty)
    }

    /// Whether a value of `ty` holds a field with a check: a field of a struct or a union's
    /// variant, found through optionals, lists and map values. A map's key has no field.
    pub fn holds_checks(&self, ty: TypeId) -> bool {
        match self.ty(ty) {
            Type::Optional(inner) => self.holds_checks(*inner),
            Type::Array { element, .. } => self.holds_checks(*element),
            Type::Map { value, .. } => self.holds_checks(*value),
            Type::Struct(id) => self.structure(*id).fields.iter().any(|field| self.is_checked(field)),
            Type::Union(id) => {
                let variants = &self.union(*id).variants;
                variants.iter().any(|variant| variant.fields.iter().any(|field| self.is_checked(field)))
            }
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
            | Type::Enum(_)
            | Type::String(_)
            | Type::Ascii(_)
            | Type::Buffer(_)
            | Type::Instance { .. }
            | Type::Handle => false,
        }
    }

    /// The id of `ty` in `types`, adding it if no equal type is there yet.
    pub fn intern(&mut self, ty: Type<'s>) -> TypeId {
        match self.types.iter().position(|existing| *existing == ty) {
            Some(found) => TypeId(found as u32),
            None => TypeId::push(&mut self.types, ty),
        }
    }

    /// Whether a delta event may leave out a field of this type while it is unchanged. True for a
    /// type Luau's `==` compares by value (not a table, buffer or Instance) that takes more than
    /// the one bit its flag costs. A bare bool is always sent. A list qualifies only as
    /// `delta_lists` says.
    pub fn delta_can_skip(&self, ty: TypeId) -> bool {
        match self.ty(ty) {
            Type::Optional(inner) => matches!(self.ty(*inner), Type::Bool) || self.delta_can_skip(*inner),
            Type::Array { .. } => self.delta_lists(ty),
            Type::Int { .. }
            | Type::Float { .. }
            | Type::Vector { .. }
            | Type::Vec2 { .. }
            | Type::Real { .. }
            | Type::RealVector
            | Type::RealVec2
            | Type::Rotation { .. }
            | Type::Unit { .. }
            | Type::CFrame { .. }
            | Type::Enum(_)
            | Type::String(_)
            | Type::Ascii(_) => true,
            Type::Bool
            | Type::Struct(_)
            | Type::Union(_)
            | Type::Map { .. }
            | Type::Buffer(_)
            | Type::Instance { .. }
            | Type::Handle => false,
        }
    }

    /// Whether a delta event compares a list of this type item by item, and may send only the
    /// items that changed: a list with no attribute whose items `==` compares for what they hold.
    pub fn delta_lists(&self, ty: TypeId) -> bool {
        let &Type::Array { element, form, .. } = self.ty(ty) else { return false };
        let items_compare_by_value = match self.ty(element) {
            Type::Bool => true,
            // A list of lists or optionals is sent whole.
            Type::Optional(_) | Type::Array { .. } => false,
            // Every other element is as a field is: by value or not at all.
            Type::Int { .. }
            | Type::Float { .. }
            | Type::Vector { .. }
            | Type::Vec2 { .. }
            | Type::Real { .. }
            | Type::RealVector
            | Type::RealVec2
            | Type::Rotation { .. }
            | Type::Unit { .. }
            | Type::CFrame { .. }
            | Type::Enum(_)
            | Type::Struct(_)
            | Type::Union(_)
            | Type::Map { .. }
            | Type::String(_)
            | Type::Ascii(_)
            | Type::Buffer(_)
            | Type::Instance { .. }
            | Type::Handle => self.delta_can_skip(element),
        };
        form.is_plain() && items_compare_by_value
    }

    /// Whether a value of this type carries an `Instance` or a `Handle` anywhere inside it.
    /// Never finishes on a type that holds itself, which the parser refuses.
    pub fn holds_instance(&self, ty: TypeId) -> bool {
        let any_field_holds = |fields: &[Field]| fields.iter().any(|field| self.holds_instance(field.ty));
        match self.ty(ty) {
            Type::Instance { .. } | Type::Handle => true,
            Type::Optional(inner) | Type::Array { element: inner, .. } => self.holds_instance(*inner),
            Type::Map { key, value, .. } => self.holds_instance(*key) || self.holds_instance(*value),
            Type::Struct(id) => any_field_holds(&self.structure(*id).fields),
            Type::Union(id) => self.union(*id).variants.iter().any(|variant| any_field_holds(&variant.fields)),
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
            | Type::Enum(_)
            | Type::String(_)
            | Type::Ascii(_)
            | Type::Buffer(_) => false,
        }
    }

    pub fn events_from(&self, side: Side) -> impl Iterator<Item = &Event<'s>> {
        self.events.iter().filter(move |event| event.from == side)
    }

    /// Turns each function into two reliable events and a union, added after the declared
    /// events and unions in the order of the functions:
    ///
    /// - a request named as the function, sent from its side, whose fields are `CALL_ID` (a
    ///   `u16`) and then the arguments;
    /// - a `{name}Result` union with an `Ok` variant holding the results and an `Error` variant
    ///   holding a `Reason` string of at most `MAX_REASON_BYTES` bytes;
    /// - a `{name}Reply` event, sent from the other side, whose fields are `CALL_ID` and
    ///   `CALL_RESULT`, the result union.
    ///
    /// The functions stay in `functions`.
    pub(super) fn desugar(&mut self) {
        let call_id = self.intern(Type::Int { min: 0, max: i64::from(u16::MAX), wraps: true });
        let reason = self.intern(Type::String(Bounds::Within { min: 0, max: MAX_REASON_BYTES }));
        for index in 0..self.functions.len() {
            self.desugar_function(FunctionId(index as u32), call_id, reason);
        }
    }

    fn desugar_function(&mut self, id: FunctionId, call_id: TypeId, reason: TypeId) {
        let function = self.function(id).clone();

        let mut request = vec![Field { name: Cow::Borrowed(CALL_ID), ty: call_id, checks: FieldChecks::default() }];
        request.extend(function.arguments);
        self.events.push(Event {
            name: function.name.clone(),
            from: function.from,
            delivery: Delivery::Reliable { delta: false },
            role: Role::Request(id),
            fields: request,
            weight: function.weight,
            sync: false,
            batch: false,
        });

        let result_union = UnionId::push(
            &mut self.unions,
            Union {
                name: Cow::Owned(result_union_name(&function.name)),
                variants: vec![
                    Variant { name: Cow::Borrowed(RESULT_OK), fields: function.results },
                    Variant {
                        name: Cow::Borrowed(RESULT_ERROR),
                        fields: vec![Field {
                            name: Cow::Borrowed(ERROR_REASON),
                            ty: reason,
                            checks: FieldChecks::default(),
                        }],
                    },
                ],
            },
        );
        let result = self.intern(Type::Union(result_union));

        self.events.push(Event {
            name: Cow::Owned(reply_event_name(&function.name)),
            from: function.from.other(),
            delivery: Delivery::Reliable { delta: false },
            role: Role::Reply(id),
            fields: vec![
                Field { name: Cow::Borrowed(CALL_ID), ty: call_id, checks: FieldChecks::default() },
                Field { name: Cow::Borrowed(CALL_RESULT), ty: result, checks: FieldChecks::default() },
            ],
            weight: function.weight,
            sync: false,
            batch: false,
        });
    }
}
