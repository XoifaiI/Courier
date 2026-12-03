//! The schema language: its keywords, built-in types and tokens, the parser and its checks, the
//! names a schema may not use, the parsed `Schema`, and printing a `Schema` back as text.

mod built_in_type;
mod keyword;
mod lexer;
mod names;
mod parser;
mod print;
mod types;

pub use built_in_type::{BuiltInType, SizedInt};
pub use keyword::{DeclarationKind, Keyword};
pub use lexer::{Token, tokenize, tokenize_file};
pub use names::{LUAU_KEYWORDS, RESERVED_TYPES, is_luau_keyword, is_reserved_declaration, is_reserved_field};
pub use parser::{parse, parse_unit};
pub use types::*;
