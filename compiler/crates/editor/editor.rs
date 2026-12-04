//! What the editor shows for a .courier file: errors, sizes on hover and as inlay hints,
//! definitions, references, renames, completion and the outline. It all comes from the compiler, so
//! it always matches what courier builds.
//!
//! A file is read with the other schemas of its folder, in file name order, as courier compiles
//! them; those files together are a unit. Functions ending in `_unit` take the unit as
//! `(file name, text)` pairs in that order and, all but `diagnose_unit`, which answers for every
//! file, the index of the file the editor is in. `symbols` reads one file alone. Positions are LSP
//! positions (see `source`).

mod completion;
mod declarations;
mod diagnostics;
mod hover;
mod inlay_hints;
mod outline;
mod references;
mod sizes;
mod source;

pub use completion::{TRIGGER_CHARACTERS, completions_unit};
pub use diagnostics::diagnose_unit;
pub use hover::hover_unit;
pub use inlay_hints::inlay_hints_unit;
pub use outline::symbols;
pub use references::{definition_unit, references_unit, rename_unit};
