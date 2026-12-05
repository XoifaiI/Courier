//! Inlay hints: the bits each field and each message takes, shown after it.

use courier_compiler::Span;
use courier_compiler::layout::{self, EventLayout, Layout, MaxSize};
use courier_compiler::schema::{DeclarationKind, Schema, SourceFile, SpannedToken, Type, TypeId, parse_unit, tokenize};
use lsp_types::{InlayHint, InlayHintLabel};

use crate::declarations::{FieldOwner, NameUse, field_type, name_uses, type_end};
use crate::recovery::recover;
use crate::sizes::{DOES_NOT_LAY_OUT, Size, field_changed_flag_bits, message_layouts, message_min_bits};
use crate::source::{lsp_position, token_width};

/// The inlay hint after the type of the field `field` of `owner`: its bits in its message.
fn field_hint(schema: &Schema, layout: &Layout, owner: FieldOwner, field: &str, ty: TypeId) -> String {
    if matches!(schema.ty(ty), Type::Instance { .. } | Type::Handle) {
        return "an Instance beside the frame".to_string();
    }
    if let Some(flag_bits) = field_changed_flag_bits(schema, layout, owner, field) {
        // Unchanged, the field is its flag alone.
        return Size::AtLeast(flag_bits).short_text();
    }
    match layout::measure(schema, ty) {
        Ok(measured) => Size::new(measured.min_bits, measured.variable).short_text(),
        Err(_) => DOES_NOT_LAY_OUT.to_string(),
    }
}

/// The inlay hint after an event or function name: each message's bits, and the most bytes one
/// whose size varies can take when that has a bound.
fn message_hint(layout: &Layout, message: &EventLayout) -> String {
    let size = Size::new(message_min_bits(layout, message), layout::varies(layout, message.node));
    match (size, layout.max_size(message.node)) {
        (Size::AtLeast(_), MaxSize::Bytes(bytes)) => format!("{}, \u{2264} {bytes} bytes", size.short_text()),
        (Size::AtLeast(_) | Size::Exactly(_), _) => size.short_text(),
    }
}

/// A hint placed just after `after`.
fn hint_after(text: &str, after: SpannedToken, label: String) -> InlayHint {
    let span = after.span;
    InlayHint {
        position: lsp_position(text, Span { column: span.column + token_width(&after), ..span }),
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
/// messages' bits (`, reply ` between a function's request and reply), for each declaration that
/// lays out.
pub fn inlay_hints_unit(files: &[SourceFile], current: usize) -> Vec<InlayHint> {
    let Some(text) = files.get(current).map(|file| file.text) else { return Vec::new() };
    let recovered = recover(files);
    let (Ok(tokens), Ok(schema)) = (tokenize(text), parse_unit(&recovered.files(files))) else { return Vec::new() };
    let Ok(layout) = layout::layout(&schema) else { return Vec::new() };
    let mut hints = Vec::new();
    for (index, used) in name_uses(&tokens).into_iter().enumerate() {
        let (label, end) = match used {
            Some(NameUse::Field { owner, name }) => {
                let Some(ty) = field_type(&schema, owner, name) else { continue };
                // The type starts after the field's name and its `:`.
                (field_hint(&schema, &layout, owner, name, ty), type_end(&tokens, index + 2))
            }
            Some(NameUse::Declaration { kind: DeclarationKind::Event | DeclarationKind::Function, name }) => {
                let sizes: Vec<String> = message_layouts(&schema, &layout, name)
                    .iter()
                    .map(|message| message_hint(&layout, message))
                    .collect();
                // A declaration recovery blanked out has no messages.
                if sizes.is_empty() {
                    continue;
                }
                (sizes.join(", reply "), index)
            }
            Some(
                NameUse::Declaration {
                    kind: DeclarationKind::Enum | DeclarationKind::Struct | DeclarationKind::Union,
                    ..
                }
                | NameUse::Member { .. }
                | NameUse::InstanceClass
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
    use courier_compiler::schema::parse;
    use lsp_types::Position;

    use super::*;

    /// The hints of a schema of one file, as their positions and labels.
    fn hints(source: &str) -> Vec<(Position, String)> {
        let files = [SourceFile { name: "A.courier", text: source }];
        let hints = inlay_hints_unit(&files, 0).into_iter();
        hints
            .map(|hint| match hint.label {
                InlayHintLabel::String(label) => (hint.position, label),
                InlayHintLabel::LabelParts(_) => panic!("a plain label"),
            })
            .collect()
    }

    #[test]
    fn hints_give_each_field_and_message_its_bits() {
        let hints = hints("event Hit from Server { Damage: int(0..100), Tags: u8[..4] }");
        assert_eq!(hints[0].1, "9+ bits, \u{2264} 6 bytes", "7 + 3 + 4 * 8 bits");
        assert_eq!(hints[1], (Position::new(0, 43), "7 bits".to_string()));
        assert_eq!(hints[2], (Position::new(0, 58), "3+ bits".to_string()));
    }

    #[test]
    fn a_fields_hint_sits_after_its_type_not_its_attributes() {
        let files = [SourceFile { name: "A.courier", text: "event Hit from Server { Tags: u8[..4] @sorted }" }];
        let positions: Vec<Position> = inlay_hints_unit(&files, 0).into_iter().map(|hint| hint.position).collect();
        assert_eq!(positions[1], Position::new(0, 37), "just after the `]`");
    }

    #[test]
    fn a_fields_hint_sits_after_a_type_with_commas_in_its_brackets() {
        let source = "event Hit from Server { Ratio: float(0..1, 0.5), Names: map(string(..20), u8, ..4), Flag: bool }";
        let files = [SourceFile { name: "A.courier", text: source }];
        let positions: Vec<Position> = inlay_hints_unit(&files, 0).into_iter().map(|hint| hint.position).collect();
        let after =
            |text: &str| Position::new(0, (source.find(text).expect("the text is in the schema") + text.len()) as u32);
        assert_eq!(positions[1], after("float(0..1, 0.5)"), "just after the float's `)`");
        assert_eq!(positions[2], after("map(string(..20), u8, ..4)"), "just after the map's `)`");
        assert_eq!(positions[3], after("Flag: bool"), "the next field's hint is its own");
    }

    #[test]
    fn a_fields_hint_is_what_the_layout_gives_it_in_its_event() {
        let sources = [
            "enum E { A, B, C, D } event Only from Server { Value: E? }",
            "event Only from Server { Value: u8[2..9] }",
            "event Only from Server @delta { Value: u8 }",
            "event Only from Server { Value: u8[4] }",
            "event Only from Server { Value: u8[64] }",
            "event Only from Server { Value: f32[2] }",
            "event Only from Server { Value: u8[4] @sorted }",
        ];
        for source in sources {
            let schema = parse(source).expect("the schema parses");
            let layout = layout::layout(&schema).expect("the schema lays out");
            let (_, message) = layout.events().next().expect("the schema declares one event");
            // The event holds its id and the one field: what it takes past its id is the field's.
            let field_bits = layout.node(message.node).min_bits - layout.event_code(message).width;
            let laid_out = Size::new(field_bits, layout::varies(&layout, message.node)).short_text();
            let [_, (_, field_hint)] = &hints(source)[..] else { panic!("a hint for the event and its field") };
            assert_eq!(*field_hint, laid_out, "{source}");
        }
    }
}
