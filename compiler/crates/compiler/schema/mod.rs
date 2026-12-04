//! The schema language: lexing, parsing and checking schema text into a `Schema`, and printing one
//! back as text.

mod attribute;
mod built_in_type;
mod checks;
mod error;
mod keyword;
mod lexer;
mod names;
mod parser;
mod print;
mod types;

pub use attribute::{AttributeName, AttributePlace};
pub use built_in_type::{BuiltInType, SizedInt};
pub use error::{SchemaError, SchemaFailure, Span};
pub use keyword::{DeclarationKind, Keyword};
pub use lexer::{SpannedToken, Token, is_word, tokenize, tokenize_file};
pub use names::{RESERVED_TYPES, is_luau_keyword, is_reserved_declaration};
pub use parser::{SourceFile, parse, parse_unit};
pub use types::*;
