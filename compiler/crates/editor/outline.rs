//! The outline of a file: each declaration, from its keyword to the token before the next one, so
//! breadcrumbs and sticky scroll follow the cursor through its body. Inside each are its parts:
//! an enum's values, a union's variants with their fields, and the fields of a struct, an event
//! or a function, a function's marked as arguments or results. Read from the tokens alone, so the
//! outline is there while the schema does not parse. `workspace_symbols` searches the declarations
//! of many files.

use courier_compiler::Span;
use courier_compiler::schema::{DeclarationKind, SpannedToken, Token, tokenize};
use lsp_types::{DocumentSymbol, Location, OneOf, Range, SymbolKind, Uri, WorkspaceSymbol};

use crate::declarations::{attributes_end, declarations, declared_kind, is_field_name, type_end};
use crate::source::{lsp_position, lsp_range, token_width};

/// A symbol with no deprecation, which `DocumentSymbol` has no `Default` to leave out.
// `DocumentSymbol::deprecated` is itself deprecated.
#[allow(deprecated)]
fn symbol(name: &str, detail: Option<String>, kind: SymbolKind, range: Range, selection: Range) -> DocumentSymbol {
    DocumentSymbol {
        name: name.to_string(),
        detail,
        kind,
        tags: None,
        deprecated: None,
        range,
        selection_range: selection,
        children: None,
    }
}

/// From the start of the token at `first` to the end of the token at `last`.
fn tokens_range(text: &str, tokens: &[SpannedToken], first: usize, last: usize) -> Range {
    let end = Span { column: tokens[last].span.column + token_width(&tokens[last]), ..tokens[last].span };
    Range { start: lsp_position(text, tokens[first].span), end: lsp_position(text, end) }
}

/// The text of the tokens from `first` to `last`, when they are on one line.
fn source_text<'t>(text: &'t str, tokens: &[SpannedToken], first: usize, last: usize) -> Option<&'t str> {
    let (start, end) = (tokens[first].span, tokens[last].span);
    if start.line != end.line {
        return None;
    }
    let line = text.lines().nth(start.line as usize - 1)?;
    line.get(start.column as usize - 1..(end.column + token_width(&tokens[last])) as usize - 1)
}

/// The field named at `index`: from its name to the end of its type and attributes, which are its
/// detail.
fn field_symbol(text: &str, tokens: &[SpannedToken], index: usize, role: Option<&str>) -> DocumentSymbol {
    let name = tokens[index].token.word().unwrap_or_default();
    let last = attributes_end(tokens, type_end(tokens, index + 2));
    let ty = source_text(text, tokens, index + 2, last).unwrap_or_default();
    let detail = match role {
        Some(role) => format!("{role}: {ty}"),
        None => ty.to_string(),
    };
    let selection = tokens_range(text, tokens, index, index);
    symbol(name, Some(detail), SymbolKind::FIELD, tokens_range(text, tokens, index, last), selection)
}

/// The parts of the declaration of `kind` whose tokens after its name are `body`, a range of
/// indexes into `tokens`.
fn parts(
    text: &str,
    tokens: &[SpannedToken],
    kind: DeclarationKind,
    body: std::ops::Range<usize>,
) -> Vec<DocumentSymbol> {
    let mut found: Vec<DocumentSymbol> = Vec::new();
    let mut depth = 0usize;
    let mut results = false;
    for index in body {
        match tokens[index].token {
            Token::Symbol("{") => depth += 1,
            Token::Symbol("}") => depth = depth.saturating_sub(1),
            Token::Symbol("->") if depth == 0 => results = true,
            _ => {}
        }
        let Some(name) = tokens[index].token.word() else { continue };
        let here = tokens_range(text, tokens, index, index);
        match (kind, depth) {
            (DeclarationKind::Enum, 1) => found.push(symbol(name, None, SymbolKind::ENUM_MEMBER, here, here)),
            (DeclarationKind::Union, 1) if !is_field_name(tokens, index) => {
                found.push(symbol(name, None, SymbolKind::ENUM_MEMBER, here, here));
            }
            (DeclarationKind::Union, 2) if is_field_name(tokens, index) => {
                if let Some(variant) = found.last_mut() {
                    let field = field_symbol(text, tokens, index, None);
                    variant.range.end = field.range.end;
                    variant.children.get_or_insert_with(Vec::new).push(field);
                }
            }
            (DeclarationKind::Struct | DeclarationKind::Event, 1) if is_field_name(tokens, index) => {
                found.push(field_symbol(text, tokens, index, None));
            }
            (DeclarationKind::Function, 1) if is_field_name(tokens, index) => {
                let role = if results { "result" } else { "argument" };
                found.push(field_symbol(text, tokens, index, Some(role)));
            }
            _ => {}
        }
    }
    found
}

/// The kind of symbol a declaration of `kind` is.
fn symbol_kind(kind: DeclarationKind) -> SymbolKind {
    match kind {
        DeclarationKind::Enum | DeclarationKind::Union => SymbolKind::ENUM,
        DeclarationKind::Struct => SymbolKind::STRUCT,
        DeclarationKind::Event => SymbolKind::EVENT,
        DeclarationKind::Function => SymbolKind::FUNCTION,
    }
}

/// The last token of the declaration named at `names[position]`: the token before the next
/// declaration's keyword, or the file's last token before `Token::End`.
fn declaration_end(tokens: &[SpannedToken], names: &[(usize, DeclarationKind)], position: usize) -> usize {
    let (name, _) = names[position];
    let last_token = tokens.len().saturating_sub(2);
    names.get(position + 1).map_or(last_token, |&(next, _)| next - 2).max(name)
}

/// The outline of a lone file: each declaration and its parts.
pub fn symbols(text: &str) -> Vec<DocumentSymbol> {
    let Ok(tokens) = tokenize(text) else { return Vec::new() };
    let names: Vec<(usize, DeclarationKind)> =
        (1..tokens.len()).filter_map(|index| declared_kind(&tokens, index).map(|kind| (index, kind))).collect();
    names
        .iter()
        .enumerate()
        .map(|(position, &(name, kind))| {
            let last = declaration_end(&tokens, &names, position);
            let selection = tokens_range(text, &tokens, name, name);
            let mut declared = symbol(
                tokens[name].token.word().unwrap_or_default(),
                Some(kind.keyword().text().to_string()),
                symbol_kind(kind),
                tokens_range(text, &tokens, name - 1, last),
                selection,
            );
            let inside = parts(text, &tokens, kind, name + 1..last + 1);
            declared.children = (!inside.is_empty()).then_some(inside);
            declared
        })
        .collect()
}

/// Every declaration in `files`, each a URI and its text, whose name holds `query`, ignoring case,
/// for the editor's search across the workspace.
pub fn workspace_symbols(files: &[(Uri, String)], query: &str) -> Vec<WorkspaceSymbol> {
    let query = query.to_lowercase();
    let mut found = Vec::new();
    for (uri, text) in files {
        let Ok(tokens) = tokenize(text) else { continue };
        for declared in declarations(&tokens) {
            if !declared.name.to_lowercase().contains(&query) {
                continue;
            }
            let range = lsp_range(text, declared.span, declared.name.len() as u32);
            found.push(WorkspaceSymbol {
                name: declared.name.to_string(),
                kind: symbol_kind(declared.kind),
                tags: None,
                container_name: None,
                location: OneOf::Left(Location { uri: uri.clone(), range }),
                data: None,
            });
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp_types::Position;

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
    fn an_entry_covers_its_declaration_and_selects_its_name() {
        let found = symbols("enum A { B }\nstruct Point {\n\tX: u8,\n}\n\nevent E from Server {}");
        let point = &found[1];
        let name = Range::new(Position::new(1, 7), Position::new(1, 12));
        assert_eq!(point.selection_range, name);
        assert_eq!(point.range, Range::new(Position::new(1, 0), Position::new(3, 1)));
        assert_eq!(found[2].range.end, Position::new(5, 22), "the last declaration ends at the file's last token");
    }

    #[test]
    fn an_entry_holds_its_parts() {
        let text = "enum W { Sword, Bow }\nunion S { Dot, Circle { R: u8, C: u8[..2] } }\nfunction Ask from Client { Q: u8 } -> { A: string(..8) }";
        let found = symbols(text);
        let names = |symbol: &DocumentSymbol| -> Vec<(String, Option<String>)> {
            symbol.children.iter().flatten().map(|child| (child.name.clone(), child.detail.clone())).collect()
        };
        assert_eq!(names(&found[0]), [("Sword".into(), None), ("Bow".into(), None)]);
        assert_eq!(names(&found[1]), [("Dot".into(), None), ("Circle".into(), None)]);
        let circle = &found[1].children.as_ref().expect("variants")[1];
        assert_eq!(names(circle), [("R".into(), Some("u8".into())), ("C".into(), Some("u8[..2]".into()))]);
        assert_eq!(
            names(&found[2]),
            [("Q".into(), Some("argument: u8".into())), ("A".into(), Some("result: string(..8)".into()))]
        );
    }

    #[test]
    fn a_fields_detail_is_its_type_and_attributes() {
        let found = symbols("event E from Server { Ids: u16[..8] @sorted @distinct, Seen: u8[..4] @view, X: u8 }");
        let details: Vec<Option<String>> =
            found[0].children.iter().flatten().map(|child| child.detail.clone()).collect();
        assert_eq!(
            details,
            [Some("u16[..8] @sorted @distinct".into()), Some("u8[..4] @view".into()), Some("u8".into())]
        );
    }

    #[test]
    fn a_file_that_does_not_tokenize_has_no_outline() {
        assert!(symbols("event A from Server { X: $ }").is_empty());
    }

    #[test]
    fn a_workspace_search_finds_each_declaration_whose_name_holds_the_query() {
        let file = |name: &str, text: &str| (format!("file:///{name}").parse().expect("a uri"), text.to_string());
        let files = [
            file(
                "a.courier",
                "enum Weapon { Sword }
event Hit from Server {}",
            ),
            file("b.courier", "struct Hitbox { X: u8 }"),
        ];
        let found: Vec<(String, SymbolKind)> =
            workspace_symbols(&files, "hit").into_iter().map(|symbol| (symbol.name, symbol.kind)).collect();
        assert_eq!(found, [("Hit".to_string(), SymbolKind::EVENT), ("Hitbox".to_string(), SymbolKind::STRUCT)]);
        assert_eq!(workspace_symbols(&files, "").len(), 3);
    }
}
