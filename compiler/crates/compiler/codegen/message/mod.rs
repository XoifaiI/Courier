//! Writing and reading messages: the generated Luau that packs each event into a stream and
//! the generated Luau that unpacks it again.
//!
//! A stream is a buffer with a 24-byte header (see `write.rs`). Bits fill from the front:
//! each message is its event id, then its head (every leaf at a fixed bit position, written as
//! 32-bit words), then its tails in order (lists, maps, optionals, unions). The bytes of
//! strings and buffers fill from the back, so the two meet in the middle.
//!
//! A reader never trusts a frame: every count, tag, enum index and float is checked, and a
//! bad frame stops the read before anything reaches a handler. An event reader refuses by
//! returning a cursor of -1.
//!
//! `write.rs` and `read.rs` hold the function of each event and the walk over a node's tails,
//! and `frame.rs` the loop that reads a whole frame; every other module holds one kind of
//! value, with its write beside its read.

mod accumulator;
mod arrays;
mod bools;
mod bytes;
mod chunks;
mod columns;
mod counts;
mod delta;
mod frame;
mod groups;
mod head;
mod instances;
mod maps;
mod packed;
mod pieces;
mod read;
mod sorted;
mod unions;
mod values;
mod view;
mod whole;
mod write;

pub use chunks::chunk_tables;
pub use frame::{ChannelNames, handlers_table};
pub use read::Reader;
pub use values::is_matched_in_turn;
pub use write::{writer, writer_name};

/// Multiplying by this moves a number down 32 bits: the part above a written word.
const CARRY: f64 = 1.0 / 4_294_967_296.0;

/// One past the largest 32-bit word: a word's place in a 64-bit number.
const WORD: f64 = 4_294_967_296.0;

/// Whether a node's code still checks that its head fits in the stream or frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeadCheck {
    Needed,
    /// A caller checked already, as a list does once for all its items.
    Done,
}

/// A 32-bit read or write at the cursor's byte reaches at least this many bits past the
/// cursor, which is at most 7 bits into its byte.
const BITS_PAST_CURSOR: u32 = 25;
