//! Writing and reading messages: the generated Luau that packs each event into a stream and
//! the generated Luau that unpacks it again.
//!
//! A stream is a buffer with a 24-byte header (see `write.rs`). Bits fill from the front:
//! each message is its event id, then its head (every leaf at a fixed bit position, written as
//! 32-bit words), then its tails in order. The bytes of
//! strings and buffers fill from the back, so the two meet in the middle.
//!
//! A reader refuses a frame whose counts, tags or enum indexes do not fit the schema or the
//! bytes it holds, and a refused frame stops the read before anything reaches a handler. Where
//! the reader trusts its frames (`Reader::checks_values`), it skips the checks against the
//! schema, and still checks that each frame ends where its bytes do. Any float is read as it
//! was sent, NaN and infinity included. An event reader refuses by returning a cursor of -1.
//!
//! `write.rs` and `read.rs` hold the function of each event and the walk over a node's tails,
//! and `frame.rs` the loop that reads a whole frame. `head.rs` writes and reads a node's head,
//! and `segments.rs` splits a large one; `delta.rs` holds the `@delta` attribute, and
//! `accumulator.rs` the word that packed lists fill a few bits at a time. Most of the rest hold
//! one kind of value or list, with its write beside its read.

mod accumulator;
mod aligned;
mod arrays;
mod bools;
mod bytes;
mod chunks;
mod columns;
mod counts;
mod delta;
mod distinct;
mod field_checks;
mod frame;
mod groups;
mod head;
mod instances;
mod maps;
mod packed;
mod read;
mod segments;
mod sorted;
mod unions;
mod values;
mod view;
mod whole;
mod write;

pub(crate) use chunks::chunk_tables;
pub(crate) use frame::{ChannelNames, deliver_function};
pub(crate) use read::Reader;
pub(crate) use write::{batch_parameters, batch_writer, batch_writer_name, writer, writer_name};

/// One past the largest 32-bit word: a word's place in a 64-bit number.
const WORD: f64 = 4_294_967_296.0;

/// Multiplying by this moves a number down 32 bits: the part above a written word.
const CARRY: f64 = 1.0 / WORD;

/// A 32-bit read or write at the cursor's byte reaches at least this many bits past the
/// cursor, which is at most 7 bits into its byte.
const BITS_PAST_CURSOR: u32 = 32 - 7;

/// Whether a node's code still checks that its head fits in the stream or frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeadCheck {
    Needed,
    /// A caller checked already, as a list does once for all its items.
    Done,
}
