//! Where a schema is wrong, and how.

use std::fmt;

use super::{AttributeName, AttributePlace, CALL_ID, MAX_BOUND, MAX_DEGREES, MAX_WEIGHT, MIN_DEGREES, UNION_TAG};

/// A place in a schema. `file` is the file's index among those compiled together. A span
/// prints as `line:column`; whoever reports it names the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub file: u32,
    pub line: u32,
    pub column: u32,
}

impl fmt::Display for Span {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}:{}", self.line, self.column)
    }
}

/// A mistake in schema text and where it was found.
#[derive(Debug, thiserror::Error)]
#[error("{span}: {error}")]
pub struct SchemaFailure {
    pub span: Span,
    pub error: SchemaError,
}

/// What is wrong with a schema's text.
#[derive(Debug, thiserror::Error)]
pub enum SchemaError {
    #[error("unexpected character '{0}'")]
    UnexpectedCharacter(char),
    #[error("\"{0}\" is not a number")]
    NotANumber(String),
    #[error("expected {expected}, got {found}")]
    Expected { expected: String, found: String },
    #[error("\"{0}\" is reserved by Luau or the generated code")]
    ReservedName(String),
    #[error("\"{name}\" is already declared at {at}")]
    AlreadyDeclared { name: String, at: String },
    #[error("{kind} \"{name}\" is repeated")]
    Repeated { kind: &'static str, name: String },
    #[error("field name \"{0}\" is a Luau keyword")]
    KeywordField(String),
    #[error("variant field \"{UNION_TAG}\" is reserved for the variant's name")]
    VariantTag,
    #[error("a function's argument or result named \"{CALL_ID}\" would clash with its call id")]
    CallIdField,
    #[error("a function's result named \"{UNION_TAG}\" would clash with the name of the result's variant")]
    ResultTag,
    #[error("unknown type \"{0}\"; declare it as an enum, struct or union in any schema of this folder")]
    UnknownType(String),
    #[error("\"{0}\" cannot hold itself")]
    HoldsItself(String),
    #[error("integer width must be 1 to 32, got {0}")]
    IntWidth(u64),
    #[error("int needs whole numbers from -2^53 to 2^53 with min below max, got {min}..{max}")]
    IntRange { min: f64, max: f64 },
    #[error("{kind} needs finite min below max and a step from above 0 to max - min, got {min}..{max}, {step}")]
    QuantizedRange { kind: &'static str, min: f64, max: f64, step: f64 },
    #[error("an error in degrees must be {MIN_DEGREES} to {MAX_DEGREES}, got {0}")]
    Degrees(f64),
    #[error("a size needs whole numbers from 0 to {MAX_BOUND} with min at most max, got {min}..{max}")]
    Size { min: f64, max: f64 },
    #[error("a type is optional once")]
    OptionalTwice,
    #[error(
        "an array cannot hold optional values, since a Luau array cannot hold nil; use an array of structs with an optional field"
    )]
    OptionalElements,
    #[error("a map key must be a bool, a number, an enum, a string or ascii")]
    MapKey,
    #[error("a map cannot hold optional values, since a Luau table cannot hold nil")]
    OptionalMapValues,
    #[error("an enum needs at least one value")]
    EmptyEnum,
    #[error("a struct needs at least one field")]
    EmptyStruct,
    #[error("a union needs at least one variant")]
    EmptyUnion,
    #[error("unreliable event \"{0}\" cannot carry Instances")]
    UnreliableInstances(String),
    #[error("\"@{name}\" is not an attribute of {}; it may take {}", place.text(), AttributeName::allowed_at(*place))]
    UnknownAttribute { name: String, place: AttributePlace },
    #[error("\"@{name}\" takes {expected} numbers in parentheses")]
    AttributeArguments { name: &'static str, expected: usize },
    #[error("\"@{0}\" needs a list")]
    ListAttribute(&'static str),
    #[error("\"@{sorted}\" needs a list of ints whose range spans less than 2^31", sorted = AttributeName::Sorted)]
    SortedElements,
    #[error("\"@{distinct}\" needs a list of bools, numbers, enums, strings or ascii", distinct = AttributeName::Distinct)]
    DistinctElements,
    #[error("\"@{soa}\" needs a list of structs with no field optional or an Instance", soa = AttributeName::Soa)]
    ColumnElements,
    #[error("\"@{deep}\" can only be written with \"@{soa}\"", deep = AttributeName::Deep, soa = AttributeName::Soa)]
    DeepWithoutSoa,
    #[error("\"@{view}\" may only be written on an event's own fields", view = AttributeName::View)]
    ViewPlace,
    #[error("\"@{utf8}\" needs a string, or a list or optional of strings", utf8 = AttributeName::Utf8)]
    Utf8Values,
    #[error(
        "\"@{finite}\" needs an f32, f64, vector or vec2 with no range, or a list or optional of them; a number with a range is always finite",
        finite = AttributeName::Finite
    )]
    FiniteValues,
    #[error(
        "a \"@{view}\" list's items cannot hold \"@{finite}\" or \"@{utf8}\": they are read only when asked for, after the message was accepted",
        view = AttributeName::View,
        finite = AttributeName::Finite,
        utf8 = AttributeName::Utf8
    )]
    CheckedView,
    #[error(
        "\"@{view}\" cannot be written with \"@{sorted}\", \"@{distinct}\", \"@{soa}\" or \"@{aligned}\"",
        view = AttributeName::View,
        sorted = AttributeName::Sorted,
        distinct = AttributeName::Distinct,
        soa = AttributeName::Soa,
        aligned = AttributeName::Aligned
    )]
    ViewWith,
    #[error(
        "\"@{aligned}\" cannot be written with \"@{sorted}\" or \"@{view}\"",
        aligned = AttributeName::Aligned,
        sorted = AttributeName::Sorted,
        view = AttributeName::View
    )]
    AlignedWith,
    #[error(
        "\"@{delta}\" needs a reliable event: a lost message would leave its receiver with the wrong values",
        delta = AttributeName::Delta
    )]
    DeltaUnreliable,
    #[error("\"@{delta}\" may only be written on an event, not a function", delta = AttributeName::Delta)]
    DeltaFunction,
    #[error("\"@{sync}\" may only be written on an event, not a function", sync = AttributeName::Sync)]
    SyncFunction,
    #[error("\"@{batch}\" may only be written on an event, not a function", batch = AttributeName::Batch)]
    BatchFunction,
    #[error(
        "\"@{batch}\" cannot be written with \"@{delta}\"",
        batch = AttributeName::Batch,
        delta = AttributeName::Delta
    )]
    BatchDelta,
    #[error(
        "\"@{delta}\" needs a field it can leave out when unchanged: a number, enum, vector, rotation, unit, CFrame, string or ascii, an optional of one or of a bool, or a plain list of one or of bools",
        delta = AttributeName::Delta
    )]
    DeltaFields,
    #[error(
        "an event or function takes one of \"@{hot}\", \"@{cold}\" and \"@{weight}\"",
        hot = AttributeName::Hot,
        cold = AttributeName::Cold,
        weight = AttributeName::Weight
    )]
    WeightTwice,
    #[error("a weight must be a positive number up to {MAX_WEIGHT}, got {0}")]
    Weight(f64),
}

impl SchemaError {
    /// This mistake, found at `span`.
    pub fn at(self, span: Span) -> SchemaFailure {
        SchemaFailure { span, error: self }
    }
}
