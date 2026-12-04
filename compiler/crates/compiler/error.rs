//! Everything the compiler can refuse, worded the way the CLI prints it.

use std::fmt;

use crate::luau::limits::{MAX_LOCALS, MAX_REGISTERS};
use crate::schema::{AttributeName, AttributePlace, CALL_ID, MAX_SIZE, MAX_WEIGHT, UNION_TAG};

/// A place in a schema. `file` is the file's index among those compiled together; the
/// message names it only when it differs from the file being reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub file: u32,
    pub line: u32,
    pub column: u32,
}

impl fmt::Display for Span {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        write!(formatter, "{}:{}", self.line, self.column)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The schema text is wrong at `Span`.
    #[error("{0}: {1}")]
    Schema(Span, SchemaError),
    /// The schema is valid but a value cannot be sent; `path` names it, as `Event.Field`.
    #[error("{path}: {problem}")]
    Layout { path: String, problem: LayoutError },
    #[error(
        "the module needs {needed} top level locals, over Luau's limit of {MAX_LOCALS}, one for each enum, union and function; merge some"
    )]
    TooManyLocals { needed: usize },
    /// A generated function is over Luau's limits (see `luau::limits`), so it would not load.
    #[error(
        "the generated function {function} needs {locals} locals alive at once and {registers} registers, over Luau's limits of {MAX_LOCALS} and {MAX_REGISTERS}; send fewer fields in one event"
    )]
    FunctionTooLarge { function: String, locals: u32, registers: u32 },
}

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
    #[error("an error in degrees must be 0.001 to 45, got {0}")]
    Degrees(f64),
    #[error("a size needs whole numbers from 0 to {MAX_SIZE} with min at most max, got {min}..{max}")]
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
    #[error("an enum needs at least two values")]
    TooFewValues,
    #[error("a struct needs at least one field")]
    EmptyStruct,
    #[error("a union needs at least two variants")]
    TooFewVariants,
    #[error("unreliable event \"{0}\" cannot carry Instances")]
    UnreliableInstances(String),
    #[error("\"@{name}\" is not an attribute of {}; it may take {}", place.text(), AttributeName::allowed_at(*place))]
    UnknownAttribute { name: String, place: AttributePlace },
    #[error("\"@{name}\" takes {expected} numbers in brackets")]
    AttributeArguments { name: &'static str, expected: usize },
    #[error("\"@{0}\" needs a list")]
    ListAttribute(&'static str),
    #[error("\"@{sorted}\" needs a list of ints whose range spans less than 2^31", sorted = AttributeName::Sorted)]
    SortedElements,
    #[error("\"@{distinct}\" needs a list of bools, numbers, enums, strings or ascii", distinct = AttributeName::Distinct)]
    DistinctElements,
    #[error("\"@{soa}\" needs a list of structs with no field optional or an Instance", soa = AttributeName::Soa)]
    ColumnElements,
    #[error("\"@{view}\" may only be written on an event's own fields", view = AttributeName::View)]
    ViewPlace,
    #[error(
        "\"@{view}\" cannot be written with \"@{sorted}\", \"@{distinct}\" or \"@{soa}\"",
        view = AttributeName::View,
        sorted = AttributeName::Sorted,
        distinct = AttributeName::Distinct,
        soa = AttributeName::Soa
    )]
    ViewWith,
    #[error(
        "\"@{delta}\" needs a reliable event: a lost message would leave its receiver with the wrong values",
        delta = AttributeName::Delta
    )]
    DeltaUnreliable,
    #[error("\"@{delta}\" may only be written on an event, not a function", delta = AttributeName::Delta)]
    DeltaFunction,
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

#[derive(Debug, thiserror::Error)]
pub enum LayoutError {
    #[error("needs {0} bits; a field may use at most 32, so narrow its range or coarsen its step")]
    LeafTooWide(u32),
    #[error("an array element must carry at least one bit or an Instance")]
    EmptyElement,
    #[error("a view's items must have a fixed size: no strings, buffers, lists, maps, optionals, unions or Instances")]
    ViewElement,
    #[error("takes more than 128 MiB at least: shorten its fixed lists")]
    TooLarge,
}
