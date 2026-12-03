//! Hover: what a name's event, function, type or field costs to send.

use courier_compiler::Span;
use courier_compiler::layout::{self, Layout};
use courier_compiler::schema::{DeclarationKind, Schema, Token, parse_unit, tokenize};
use lsp_types::{Hover, HoverContents, MarkupContent, MarkupKind, Position};

use crate::declarations::{NameUse, enclosing_field, field_type, name_use};
use crate::sizes::{declaration_text, message_layouts, message_text, type_text};
use crate::source::{lsp_range, span_at, token_at, token_width};

/// Hover text for the field named at `index`: how its type is sent.
fn field_text(schema: &Schema, tokens: &[(Token, Span)], index: usize) -> Option<String> {
    let name = tokens[index].0.word()?;
    Some(format!("`{name}`: {}", type_text(schema, field_type(schema, tokens, index)?)))
}

/// Hover for a lone file.
pub fn hover(text: &str, position: Position) -> Option<Hover> {
    hover_unit(&[("", text)], 0, position)
}

/// Hover for the name at `position`: the size of an event's or function's messages, a declared
/// type's size and contents, or a field's size. A built-in type shows its field. Nothing when the
/// unit does not lay out.
pub fn hover_unit(files: &[(&str, &str)], current: usize, position: Position) -> Option<Hover> {
    let text = files.get(current)?.1;
    let tokens = tokenize(text).ok()?;
    let index = token_at(&tokens, span_at(text, position))?;
    let schema = parse_unit(files).ok()?;
    let layout = layout::layout(&schema).ok()?;
    let markdown = hover_markdown(&schema, &layout, &tokens, index)?;
    let (token, start) = tokens[index];
    Some(Hover {
        contents: HoverContents::Markup(MarkupContent { kind: MarkupKind::Markdown, value: markdown }),
        range: Some(lsp_range(text, start, token_width(&token))),
    })
}

fn hover_markdown(schema: &Schema, layout: &Layout, tokens: &[(Token, Span)], index: usize) -> Option<String> {
    match name_use(tokens, index)? {
        NameUse::Declaration { kind: DeclarationKind::Event | DeclarationKind::Function, name } => {
            let sizes: Vec<String> = message_layouts(schema, layout, name)
                .iter()
                .map(|message| message_text(schema, layout, message))
                .collect();
            Some(sizes.join("\n\n"))
        }
        NameUse::Declaration {
            kind: DeclarationKind::Enum | DeclarationKind::Struct | DeclarationKind::Union,
            name,
        } => declaration_text(schema, name),
        NameUse::Type(name) => match declaration_text(schema, name) {
            Some(text) => Some(text),
            None => field_text(schema, tokens, enclosing_field(tokens, index)?),
        },
        NameUse::Field { .. } => field_text(schema, tokens, index),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_built_in_type_hovers_as_its_field() {
        let hovered = hover_unit(&[("A.courier", "event Hit from Server { Damage: u8 }")], 0, Position::new(0, 33));
        let Some(Hover { contents: HoverContents::Markup(shown), .. }) = hovered else { panic!("a hover") };
        assert_eq!(shown.value, "`Damage`: 8 bits");
    }
}
