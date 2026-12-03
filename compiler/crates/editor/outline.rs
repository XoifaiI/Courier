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
