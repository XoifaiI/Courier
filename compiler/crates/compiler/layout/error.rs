//! The ways a schema's values cannot be laid out.

use super::{MAX_LEAF_BITS, MAX_MIN_BITS};

#[derive(Debug, thiserror::Error)]
pub enum LayoutError {
    #[error("needs {0} bits; a field may use at most {MAX_LEAF_BITS}, so narrow its range or coarsen its step")]
    LeafTooWide(u32),
    #[error("an array element must carry at least one bit or an Instance")]
    EmptyElement,
    #[error(
        "a view's items must have a fixed size: no strings, ascii, buffers, lists, maps, optionals, unions or Instances"
    )]
    ViewElement,
    #[error("takes more than {} MiB at the least: shorten its fixed lists", MAX_MIN_BITS / (8 << 20))]
    TooLarge,
}
