//! What the editor shows for a .courier file. Errors, warnings and sizes come from the compiler's
//! own parse and layout, so they match what courier builds; names and everything read from them
//! come from the tokens alone, so they work while the schema does not parse.
//!
//! A file is read with the other schemas of its folder, in file name order, as courier compiles
//! them; those files together are a unit. A function whose name ends in `_unit` takes the unit as
//! `SourceFile`s in that order, and, unless it answers for every file, the index of the file the
//! editor is in. The others read the one text they are given, or, as `workspace_symbols` does,
//! every schema the editor knows of. Positions are LSP positions (see `source`).

mod code_actions;
mod completion;
mod declarations;
mod diagnostics;
mod docs;
mod folding;
#[cfg(test)]
mod grammar;
mod hover;
mod inlay_hints;
mod outline;
mod recovery;
mod references;
mod semantic;
mod signature;
mod sizes;
mod source;
mod warnings;

pub use code_actions::code_actions_unit;
pub use completion::{TRIGGER_CHARACTERS, completions_unit};
pub use diagnostics::diagnose_unit;
pub use folding::folding_ranges;
pub use hover::hover_unit;
pub use inlay_hints::inlay_hints_unit;
pub use outline::{symbols, workspace_symbols};
pub use references::{definition_unit, highlights_unit, prepare_rename_unit, references_unit, rename_unit};
pub use semantic::{semantic_legend, semantic_tokens_unit};
pub use signature::{SIGNATURE_TRIGGER_CHARACTERS, signature_help};
