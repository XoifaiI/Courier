//! The errors the compiler returns, worded the way the CLI prints them.

use crate::layout::LayoutFailure;
use crate::luau::limits::{MAX_LOCALS, MAX_REGISTERS};
use crate::schema::SchemaFailure;

/// What the compiler refuses. A schema and a layout each own their error, and the rest are
/// raised by code generation.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The schema text is wrong.
    #[error(transparent)]
    Schema(#[from] SchemaFailure),
    /// The schema is valid but a value cannot be sent.
    #[error(transparent)]
    Layout(#[from] LayoutFailure),
    /// The module declares more enums, unions and functions than Luau allows top level locals.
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
