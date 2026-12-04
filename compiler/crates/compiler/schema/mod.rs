//! The schema language: its keywords, attributes, built-in types and tokens, the parser and its checks, the
//! names a schema may not use, the parsed `Schema`, and printing a `Schema` back as text.

mod attribute;
mod built_in_type;
mod checks;
mod keyword;
mod lexer;
mod names;
mod parser;
mod print;
mod types;

pub use attribute::{AttributeName, AttributePlace};
pub use built_in_type::{BuiltInType, SizedInt};
pub use keyword::{DeclarationKind, Keyword};
pub use lexer::{SpannedToken, Token, tokenize, tokenize_file};
pub use names::{RESERVED_TYPES, is_luau_keyword, is_reserved_declaration};
pub use parser::{SourceFile, parse, parse_unit};
pub use types::*;
