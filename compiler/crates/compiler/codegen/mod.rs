//! Turns a laid out schema into Luau.

mod api;
mod declarations;
mod emitter;
mod luau_types;
mod message;
mod module;
mod options;
mod pieces;

pub use module::{File, generate};
pub use options::{Mode, Options, Runtime};
