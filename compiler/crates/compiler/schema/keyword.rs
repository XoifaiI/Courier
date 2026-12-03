//! The words the schema language gives a meaning of its own: those that open a declaration, the
//! `from` and side of an event or function, and `unreliable`. `Keyword::text` is the one place
//! each is spelled.
//!
//! A keyword is not reserved. Where the grammar expects a name, the parser reads a keyword as one
//! (`Token::word`), so `event union from Server {}` declares an event named `union`. The names a
//! schema may not use are in `names`.
//!
//! The built-in types (`u8`, `float`, `map` and the rest) are names, not keywords; see
//! `built_in_type`.

use std::fmt;

use super::types::Side;

/// A word of the schema language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keyword {
    /// Opens a declaration of this kind.
    Declaration(DeclarationKind),
    /// Comes before the side that sends an event or calls a function.
    From,
    /// Marks an event that may be lost or arrive out of order.
    Unreliable,
    /// The side that sends an event or calls a function.
    Side(Side),
}

/// What a top level declaration declares, named by the keyword that opens it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeclarationKind {
    Enum,
    Struct,
    Union,
    Event,
    Function,
}

impl Keyword {
    pub const ALL: [Keyword; 9] = [
        Keyword::Declaration(DeclarationKind::Enum),
        Keyword::Declaration(DeclarationKind::Struct),
        Keyword::Declaration(DeclarationKind::Union),
        Keyword::Declaration(DeclarationKind::Event),
        Keyword::Declaration(DeclarationKind::Function),
        Keyword::From,
        Keyword::Unreliable,
        Keyword::Side(Side::Server),
        Keyword::Side(Side::Client),
    ];

    /// The keyword as it is written in a schema.
    pub fn text(self) -> &'static str {
        match self {
            Keyword::Declaration(DeclarationKind::Enum) => "enum",
            Keyword::Declaration(DeclarationKind::Struct) => "struct",
            Keyword::Declaration(DeclarationKind::Union) => "union",
            Keyword::Declaration(DeclarationKind::Event) => "event",
            Keyword::Declaration(DeclarationKind::Function) => "function",
            Keyword::From => "from",
            Keyword::Unreliable => "unreliable",
            Keyword::Side(Side::Server) => "Server",
            Keyword::Side(Side::Client) => "Client",
        }
    }

    /// The keyword written as `word`, or `None` when `word` is not one.
    pub fn from_text(word: &str) -> Option<Keyword> {
        Keyword::ALL.into_iter().find(|keyword| keyword.text() == word)
    }
}

impl fmt::Display for Keyword {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str(self.text())
    }
}

impl DeclarationKind {
    /// Every kind, in the order the grammar lists them.
    pub const ALL: [DeclarationKind; 5] = [
        DeclarationKind::Enum,
        DeclarationKind::Struct,
        DeclarationKind::Union,
        DeclarationKind::Event,
        DeclarationKind::Function,
    ];

    /// The keyword that opens a declaration of this kind.
    pub fn keyword(self) -> Keyword {
        Keyword::Declaration(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_keyword_reads_back_from_its_text() {
        for keyword in Keyword::ALL {
            assert_eq!(Keyword::from_text(keyword.text()), Some(keyword));
        }
        assert_eq!(Keyword::from_text("map"), None);
    }
}
