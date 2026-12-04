//! What the editor shows for a .courier file: errors, sizes on hover and as inlay hints,
//! definitions, references, renames, completion and the outline. Errors and sizes come from the
//! compiler's own parse and layout, so they match what courier builds; names, definitions,
//! references and the outline are read from the tokens alone, so they work while the schema does
//! not parse.
//!
//! A file is read with the other schemas of its folder, in file name order, as courier compiles
//! them; those files together are a unit. Functions ending in `_unit` take the unit as
//! `SourceFile`s in that order. All but `diagnose_unit`, which answers for every file, also take the
//! index of the file the editor is in. `symbols` reads one file alone. Positions are LSP positions
//! (see `source`).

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
