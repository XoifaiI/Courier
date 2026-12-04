//! Inlay hints: the bits each field and each message takes, shown after it.

use courier_compiler::Span;
use courier_compiler::layout::{self, EventLayout, Layout};
use courier_compiler::schema::{
    DeclarationKind, Schema, SourceFile, SpannedToken, Token, Type, TypeId, parse_unit, tokenize,
};
use lsp_types::{InlayHint, InlayHintLabel};

use crate::declarations::{NameUse, field_type, name_use};
use crate::sizes::{DOES_NOT_LAY_OUT, Size, bits_text, message_layouts, message_min_bits};
use crate::source::{lsp_position, token_width};

/// The index of the last token of the field type that starts at `start`. The type ends before the
/// next `,`, `}`, `@` (its attributes) or end of file, or before a `)` that does not close a
/// bracket of its own.
fn type_end(tokens: &[SpannedToken], start: usize) -> usize {
    let mut depth = 0;
    let mut last = start;
    for (index, SpannedToken { token, .. }) in tokens.iter().enumerate().skip(start) {
        match token {
            Token::Symbol("(" | "[") => depth += 1,
            Token::Symbol(")" | "]") if depth > 0 => depth -= 1,
            Token::Symbol("," | "}" | ")" | "@") | Token::End => break,
            Token::Name(_) | Token::Keyword(_) | Token::Number(_) | Token::Symbol(_) => {}
        }
        last = index;
    }
    last
}

/// `N bits`, or `N+ bits` when the size varies: the short form inlay hints use.
fn short_size_text(size: Size) -> String {
    match size {
        Size::Exactly(bits) => bits_text(bits),
        Size::AtLeast(bits) => format!("{bits}+ bits"),
    }
}

/// The inlay hint after a field's type: its bits.
fn field_hint(schema: &Schema, ty: TypeId) -> String {
    if matches!(schema.ty(ty), Type::Instance { .. } | Type::Handle) {
        return "an Instance beside the frame".to_string();
    }
    match layout::measure(schema, ty) {
        Ok(measured) => short_size_text(Size::new(measured.min_bits, measured.variable)),
        Err(_) => DOES_NOT_LAY_OUT.to_string(),
    }
}

/// The inlay hint after an event or function name: each message's bits.
fn message_hint(layout: &Layout, message: &EventLayout) -> String {
    short_size_text(Size::new(message_min_bits(layout, message), layout::varies(layout, message.node)))
}

/// A hint placed just after `token`.
fn hint_after(text: &str, after: SpannedToken, label: String) -> InlayHint {
    let span = after.span;
    InlayHint {
        position: lsp_position(text, Span { column: span.column + token_width(&after.token), ..span }),
        label: InlayHintLabel::String(label),
        kind: None,
        text_edits: None,
        tooltip: None,
        padding_left: Some(true),
        padding_right: Some(true),
        data: None,
    }
}

/// A hint after each field's type with its bits, and after each event or function name with its
/// messages' bits (`, reply ` between a function's request and reply). None when the unit does not
/// lay out.
pub fn inlay_hints_unit(files: &[SourceFile], current: usize) -> Vec<InlayHint> {
    let Some(text) = files.get(current).map(|file| file.text) else { return Vec::new() };
    let (Ok(tokens), Ok(schema)) = (tokenize(text), parse_unit(files)) else { return Vec::new() };
    let Ok(layout) = layout::layout(&schema) else { return Vec::new() };
    let mut hints = Vec::new();
    for index in 0..tokens.len() {
        let (label, end) = match name_use(&tokens, index) {
            Some(NameUse::Field { .. }) => {
                let Some(ty) = field_type(&schema, &tokens, index) else { continue };
                // The type starts after the field's name and its `:`.
                (field_hint(&schema, ty), type_end(&tokens, index + 2))
            }
            Some(NameUse::Declaration { kind: DeclarationKind::Event | DeclarationKind::Function, name }) => {
                let sizes: Vec<String> = message_layouts(&schema, &layout, name)
                    .iter()
                    .map(|message| message_hint(&layout, message))
                    .collect();
                (sizes.join(", reply "), index)
            }
            Some(
                NameUse::Declaration {
                    kind: DeclarationKind::Enum | DeclarationKind::Struct | DeclarationKind::Union,
                    ..
                }
                | NameUse::Type(_),
            )
            | None => continue,
        };
        hints.push(hint_after(text, tokens[end], label));
    }
    hints
}

#[cfg(test)]
mod tests {
    use lsp_types::Position;

    use super::*;

    #[test]
    fn hints_give_each_field_and_message_its_bits() {
        let files = [SourceFile::new("A.courier", "event Hit from Server { Damage: int(0..100), Tags: u8[..4] }")];
        let hints: Vec<(Position, String)> = inlay_hints_unit(&files, 0)
            .into_iter()
            .map(|hint| match hint.label {
                InlayHintLabel::String(label) => (hint.position, label),
                InlayHintLabel::LabelParts(_) => panic!("a plain label"),
            })
            .collect();
        assert_eq!(hints[0].1, "10+ bits");
        assert_eq!(hints[1], (Position::new(0, 43), "7 bits".to_string()));
        assert_eq!(hints[2], (Position::new(0, 58), "3+ bits".to_string()));
    }

    #[test]
    fn a_fields_hint_sits_after_its_type_not_its_attributes() {
        let files = [SourceFile::new("A.courier", "event Hit from Server { Tags: u8[..4] @sorted }")];
        let positions: Vec<Position> = inlay_hints_unit(&files, 0).into_iter().map(|hint| hint.position).collect();
        assert_eq!(positions[1], Position::new(0, 37), "just after the `]`");
    }
}
