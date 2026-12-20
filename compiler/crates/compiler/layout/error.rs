//! The ways a schema's values cannot be laid out.

use super::{MAX_LEAF_BITS, MAX_MIN_BITS};

/// One step of the way to a value: a declaration's, field's or variant's name, or a list's items.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathStep {
    Name(String),
    Item,
}

/// A value of the schema that cannot be sent: where it is, and why.
#[derive(Debug, thiserror::Error)]
#[error("{}: {problem}", self.path_text())]
pub struct LayoutFailure {
    /// The declaration the value is in, then the names down to it.
    pub path: Vec<PathStep>,
    pub problem: LayoutError,
}

impl LayoutFailure {
    /// The path as `Event.Field`, with `[]` for a list's items.
    pub fn path_text(&self) -> String {
        let steps: Vec<&str> = self
            .path
            .iter()
            .map(|step| match step {
                PathStep::Name(name) => name.as_str(),
                PathStep::Item => "[]",
            })
            .collect();
        steps.join(".")
    }
}

/// Why a value cannot be laid out.
#[derive(Debug, thiserror::Error)]
pub enum LayoutError {
    #[error("needs {0} bits; a field may use at most {MAX_LEAF_BITS}, so narrow its range or coarsen its step")]
    LeafTooWide(u32),
    #[error("a map entry must carry at least one bit or an Instance")]
    EmptyElement,
    #[error(
        "a view's items must have a fixed size: no strings, ascii, buffers, lists, maps, optionals, unions or Instances"
    )]
    ViewElement,
    #[error("an aligned list must sit outside a map and hold fixed-size items of whole bytes (or bools)")]
    AlignedElement,
    #[error("takes more than {} MiB at the least: shorten its fixed lists", MAX_MIN_BITS / (8 << 20))]
    TooLarge,
}
