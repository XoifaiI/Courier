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
/// `max` is `None` when there is no upper limit, and then `min` is 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bounds {
    pub min: u32,
    pub max: Option<u32>,
}

impl Bounds {
    pub const UNBOUNDED: Bounds = Bounds { min: 0, max: None };

    /// The count, when `min` and `max` are the same so every value has exactly that many.
    pub fn fixed(self) -> Option<u32> {
        self.max.filter(|max| *max == self.min)
    }
}

/// Which attributes a list carries: `@sorted`, `@distinct`, `@soa` (`columns`) and `@view`.
/// What each means is in `AttributeName`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ListForm {
    pub sorted: bool,
    pub distinct: bool,
    pub columns: bool,
    pub view: bool,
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
    /// `f32`, or `f64` when `wide`, sent at full precision.
    Real {
        wide: bool,
    },
    /// `vector` with no range: a `Vector3` whose axes are each an `f32`.
    RealVector,
    /// `rotation(degrees)`: the rotation of a `CFrame`, sent to within `degrees`.
    Rotation {
        degrees: f64,
    },
    /// `unit(degrees)`: a direction, a `Vector3` of length 1, sent to within `degrees`.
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

#[derive(Debug, Clone, PartialEq)]
pub struct Field<'s> {
    pub name: Name<'s>,
    pub ty: TypeId,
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

/// An event, declared or made from a function by `Schema::desugar`.
#[derive(Debug, Clone, PartialEq)]
pub struct Event<'s> {
    pub name: Name<'s>,
    /// The side that sends it.
    pub from: Side,
    /// False for an event declared `unreliable`, which then carries no Instances.
    pub reliable: bool,
    pub role: Role,
    pub fields: Vec<Field<'s>>,
    /// How often it is sent against an event with no weight (`DEFAULT_WEIGHT`), which sets
    /// how short its id is.
    pub weight: f64,
    /// `@delta`: each field `Schema::delta_keeps` is sent only when it changed since the
    /// event's last message on the same stream.
    pub delta: bool,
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
pub const REASON_LENGTH: u32 = 200;
/// The largest count a bound on an array's length, a map's entries or a string's or buffer's bytes
/// may name.
pub const MAX_SIZE: u32 = 16_777_215;

/// The name of the event that carries a function's reply.
pub(super) fn reply_event_name(function: &str) -> String {
    format!("{function}Reply")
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

    /// The id of `ty` in `types`, adding it if no equal type is there yet.
    pub fn intern(&mut self, ty: Type<'s>) -> TypeId {
        if let Some(found) = self.types.iter().position(|existing| *existing == ty) {
            return TypeId(found as u32);
        }
        self.types.push(ty);
        TypeId(self.types.len() as u32 - 1)
    }

    /// Whether a delta event may leave out a field of this type while it is unchanged, its
    /// receiver keeping the last value. True for a type Luau's `==` compares by value (not a
    /// table, buffer or Instance) that takes more than the one bit its flag costs. A bare bool is
    /// always sent. A list qualifies only as `delta_lists` says: its items are then compared one
    /// by one, and a list of the same count may send only those that changed.
    pub fn delta_keeps(&self, ty: TypeId) -> bool {
        match self.ty(ty) {
            Type::Optional(inner) => matches!(self.ty(*inner), Type::Bool) || self.delta_keeps(*inner),
            Type::Array { .. } => self.delta_lists(ty),
            Type::Int { .. }
            | Type::Float { .. }
            | Type::Vector { .. }
            | Type::Real { .. }
            | Type::RealVector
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

    /// Whether a delta event compares a list of this type item by item: a list that is not
    /// sorted, distinct, of columns or a view, whose items `==` compares for what they hold.
    pub fn delta_lists(&self, ty: TypeId) -> bool {
        let &Type::Array { element, form, .. } = self.ty(ty) else { return false };
        let plain = !(form.sorted || form.distinct || form.columns || form.view);
        let by_value = match self.ty(element) {
            Type::Bool => true,
            Type::Optional(_) | Type::Array { .. } => false,
            _ => self.delta_keeps(element),
        };
        plain && by_value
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
            | Type::Real { .. }
            | Type::RealVector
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
    ///   holding a `Reason` string of at most `REASON_LENGTH` bytes;
    /// - a `{name}Reply` event, sent from the other side, whose fields are `CALL_ID` and
    ///   `CALL_RESULT`, the result union.
    ///
    /// The functions stay in `functions`. Run it once; `parse_unit` does.
    pub fn desugar(&mut self) {
        let call_id = self.intern(Type::Int { min: 0, max: i64::from(u16::MAX), wraps: true });
        let reason = self.intern(Type::String(Bounds { min: 0, max: Some(REASON_LENGTH) }));
        for index in 0..self.functions.len() {
            self.desugar_function(FunctionId(index as u32), call_id, reason);
        }
    }

    fn desugar_function(&mut self, id: FunctionId, call_id: TypeId, reason: TypeId) {
        let function = self.function(id).clone();

        let mut request = vec![Field { name: Cow::Borrowed(CALL_ID), ty: call_id }];
        request.extend(function.arguments);
        self.events.push(Event {
            name: function.name.clone(),
            from: function.from,
            reliable: true,
            role: Role::Request(id),
            fields: request,
            weight: function.weight,
            delta: false,
        });

        self.unions.push(Union {
            name: Cow::Owned(result_union_name(&function.name)),
            variants: vec![
                Variant { name: Cow::Borrowed(RESULT_OK), fields: function.results },
                Variant {
                    name: Cow::Borrowed(RESULT_ERROR),
                    fields: vec![Field { name: Cow::Borrowed(ERROR_REASON), ty: reason }],
                },
            ],
        });
        let result = self.intern(Type::Union(UnionId(self.unions.len() as u32 - 1)));

        self.events.push(Event {
            name: Cow::Owned(reply_event_name(&function.name)),
            from: function.from.other(),
            reliable: true,
            role: Role::Reply(id),
            fields: vec![
                Field { name: Cow::Borrowed(CALL_ID), ty: call_id },
                Field { name: Cow::Borrowed(CALL_RESULT), ty: result },
            ],
            weight: function.weight,
            delta: false,
        });
    }
}
