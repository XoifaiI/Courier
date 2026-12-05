//! Layout: where every value goes in bits, decided before any Luau is generated.
//!
//! # Frames
//!
//! A frame is what one remote carries in one send: a buffer, and beside it a list of the
//! Instances its messages hold, or nil when they hold none. It has no header. Each side sends
//! over two remotes, the reliable one and the unreliable one, and each pair of a side and a
//! remote is a `Channel` that numbers its own events, so a frame read from one remote holds
//! none of the other's events. The schema hash, which covers `WIRE_FORMAT`, is checked at bind,
//! not in any frame; see `codegen::module`. A change to anything below raises `WIRE_FORMAT`.
//!
//! The buffer is a bit section and then a byte section:
//!
//! - The bit section is read from bit 0 of byte 0, the low bit of each byte first. It holds the
//!   messages one after another, each:
//!   1. the event's id, a prefix code (see `IdCodes`) among its channel's events, shorter for
//!      heavier events, or nothing in a channel of one event that takes `MIN_BITS_WITHOUT_ID` or
//!      more;
//!   2. the head: the event's fixed-size values at the bit positions of its leaves;
//!   3. its tails (`Tail`) in order, the values whose size is known only once sent: a list's or
//!      map's count and items, a string's, ascii's or buffer's length, an optional's or union variant's
//!      node, each item and node with a head and tails of its own. A padded list's items
//!      start after zero bits up to the next byte. So do the floats, doubles and full-precision
//!      vectors of an event whose own such values take at least `MIN_ALIGNED_BITS` (`Tail::Aligned`):
//!      each run of them in a row starts on a byte and takes whole bytes, 4 for a float or an
//!      axis.
//!
//!   Unused bits of the section's last byte are zero. With ids, a reader stops at id 0, which
//!   those zero bits read as, or when fewer bits are left in the section than the shortest id
//!   takes. With no ids, it stops when fewer bits are left than one message takes, so a message
//!   must take more than the at most 7 zero bits that can trail (`MIN_BITS_WITHOUT_ID`).
//! - The byte section holds the bytes of strings, ascii and buffers, written from the end of the
//!   frame backwards: the first one written is last. A reader keeps a cursor at the frame's end
//!   and moves it down by each value's length, so by the end of the last message it is where
//!   the bit section ends.
//!
//! An Instance takes no bits: it is the next entry of the Instances list.

mod builder;
mod error;
mod id_codes;
mod maximum;
mod numbers;
mod order;
mod packing;
mod types;

pub use builder::{MAX_MIN_BITS, Measure, layout, measure, varies};
pub use error::{LayoutError, LayoutFailure, PathStep};
pub use id_codes::{IdCode, IdCodes};
pub use maximum::MaxSize;
pub use numbers::{bits_for, float_steps, mask, rotation_steps, unit_steps};
pub use order::SEGMENT_WORDS;
pub use packing::{Chunk, MAX_ADDED_BITS, MAX_PRODUCT, group_bits};
pub use types::*;
