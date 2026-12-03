//! The outline of a file: each declaration, by name.

use courier_compiler::schema::{DeclarationKind, tokenize};
use lsp_types::{DocumentSymbol, SymbolKind};

use crate::declarations::declarations;
use crate::source::lsp_range;

/// The outline of a lone file: each declaration, by name.
// `DocumentSymbol::deprecated` is itself deprecated, and the struct has no `Default` to leave it out.
#[allow(deprecated)]
pub fn symbols(text: &str) -> Vec<DocumentSymbol> {
    let Ok(tokens) = tokenize(text) else { return Vec::new() };
    declarations(&tokens)
        .into_iter()
        .map(|declaration| {
            let kind = match declaration.kind {
                DeclarationKind::Enum | DeclarationKind::Union => SymbolKind::ENUM,
                DeclarationKind::Struct => SymbolKind::STRUCT,
                DeclarationKind::Event => SymbolKind::EVENT,
                DeclarationKind::Function => SymbolKind::FUNCTION,
            };
            let range = lsp_range(text, declaration.span, declaration.name.len() as u32);
            DocumentSymbol {
                name: declaration.name.to_string(),
                detail: Some(declaration.kind.keyword().text().to_string()),
                kind,
                tags: None,
                deprecated: None,
                range,
                selection_range: range,
                children: None,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_declaration_is_an_entry_of_its_kind_even_when_the_schema_does_not_parse() {
        let text = "enum Weapon { Sword }\nstruct Point { X: Missing }\nunion Shape { Dot }\nevent Hit from Server { At: Point }\nfunction Ask from Client { Q: u8 } -> { A: u8 }";
        let found: Vec<(String, SymbolKind, Option<String>)> =
            symbols(text).into_iter().map(|symbol| (symbol.name, symbol.kind, symbol.detail)).collect();
        let expected = [
            ("Weapon", SymbolKind::ENUM, "enum"),
            ("Point", SymbolKind::STRUCT, "struct"),
            ("Shape", SymbolKind::ENUM, "union"),
            ("Hit", SymbolKind::EVENT, "event"),
            ("Ask", SymbolKind::FUNCTION, "function"),
        ]
        .map(|(name, kind, detail)| (name.to_string(), kind, Some(detail.to_string())));
        assert_eq!(found, expected);
    }

    #[test]
    fn an_entry_covers_its_name() {
        let point = &symbols("enum A { B }\nstruct Point { X: u8 }")[1];
        let name = lsp_types::Range::new(lsp_types::Position::new(1, 7), lsp_types::Position::new(1, 12));
        assert_eq!((point.range, point.selection_range), (name, name));
    }

    #[test]
    fn a_file_that_does_not_tokenize_has_no_outline() {
        assert!(symbols("event A from Server { X: \"unclosed }").is_empty());
    }
}
