//! Courier's schema compiler: schema text in, Luau out.

pub mod codegen;
mod compile;
mod error;
mod ids;
pub mod layout;
mod luau;
pub mod schema;

pub use compile::{compile, compile_schema};
pub use error::Error;
pub use layout::LayoutError;
pub use schema::{SchemaError, Span};
