//! Turns a laid out schema into Luau.
#![warn(unreachable_pub)]

mod api;
mod declarations;
mod emitter;
mod luau_types;
mod message;
mod module;
mod options;
mod pieces;

pub use module::{File, Generated, MADE_BY, generate};
pub use options::{Mode, Options, Runtime};
pub use pieces::HEADER_WORDS;
