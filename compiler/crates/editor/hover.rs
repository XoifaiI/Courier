//! Hover: how many bits the event, function, type or field under the cursor takes to send.

use courier_compiler::layout::{self, Layout};
use courier_compiler::schema::{DeclarationKind, Schema, SourceFile, SpannedToken, parse_unit, tokenize};
use lsp_types::{Hover, HoverContents, MarkupContent, MarkupKind, Position};

use crate::declarations::{NameUse, enclosing_field, field_type, name_use};
use crate::sizes::{declaration_text, field_text, intern_declared_types, message_layouts, message_text};
use crate::source::{lsp_range, span_at, token_at, token_width};

/// Hover text for the field named at `index`: how it is sent in its message.
fn field_hover(schema: &Schema, layout: &Layout, tokens: &[SpannedToken], index: usize) -> Option<String> {
    let Some(NameUse::Field { owner, name }) = name_use(tokens, index) else { return None };
    let ty = field_type(schema, tokens, index)?;
    Some(format!("`{name}`: {}", field_text(schema, layout, owner, name, ty)))
}

/// The hover text for the name at `index`.
fn hover_markdown(schema: &Schema, layout: &Layout, tokens: &[SpannedToken], index: usize) -> Option<String> {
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
            None => field_hover(schema, layout, tokens, enclosing_field(tokens, index)?),
        },
        NameUse::Field { .. } => field_hover(schema, layout, tokens, index),
    }
}

/// Hover for the name at `position`: the size of an event's or function's messages, a declared
/// type's size and contents, or a field's size. A built-in type shows its field. Nothing when the
/// unit does not lay out.
pub fn hover_unit(files: &[SourceFile], current: usize, position: Position) -> Option<Hover> {
    let text = files.get(current)?.text;
    let tokens = tokenize(text).ok()?;
    let index = token_at(&tokens, span_at(text, position))?;
    let mut schema = parse_unit(files).ok()?;
    intern_declared_types(&mut schema);
    let layout = layout::layout(&schema).ok()?;
    let markdown = hover_markdown(&schema, &layout, &tokens, index)?;
    let spanned = &tokens[index];
    Some(Hover {
        contents: HoverContents::Markup(MarkupContent { kind: MarkupKind::Markdown, value: markdown }),
        range: Some(lsp_range(text, spanned.span, token_width(spanned))),
    })
}

#[cfg(test)]
mod tests {
    use courier_compiler::layout::{Count, EventLayout, Tail};
    use courier_compiler::schema::parse;

    use super::*;

    /// The hover over the field `Value` of `source`, without the field's name.
    fn value_hover(source: &str) -> String {
        let column = source.find("Value").expect("the schema has a field `Value`") as u32;
        let hovered = hover_unit(&[SourceFile::new("A.courier", source)], 0, Position::new(0, column));
        let Some(Hover { contents: HoverContents::Markup(shown), .. }) = hovered else { panic!("a hover") };
        shown.value.strip_prefix("`Value`: ").expect("a field's hover starts with its name").to_string()
    }

    /// The one event a test schema declares, as the compiler lays it out.
    fn only_message<'l>(layout: &'l Layout) -> &'l EventLayout {
        let mut messages = layout.events().map(|(_, message)| message);
        messages.next().expect("the schema declares one event")
    }

    /// The tail of the one field of the one event of `layout`.
    fn only_tail<'l, 'a>(layout: &'l Layout<'a>) -> &'l Tail<'a> {
        let [tail] = layout.tails(only_message(layout).node) else { panic!("the field is a tail") };
        tail
    }

    #[test]
    fn a_built_in_type_hovers_as_its_field() {
        let hovered = hover_unit(
            &[SourceFile::new("A.courier", "event Hit from Server { Damage: u8 }")],
            0,
            Position::new(0, 33),
        );
        let Some(Hover { contents: HoverContents::Markup(shown), .. }) = hovered else { panic!("a hover") };
        assert_eq!(shown.value, "`Damage`: 8 bits");
    }

    #[test]
    fn an_optional_enum_keeps_nil_in_its_tag_as_the_layout_does() {
        let source = "enum E { A, B, C, D } event Only from Server { Value: E? }";
        let schema = parse(source).expect("the schema parses");
        let layout = layout::layout(&schema).expect("the schema lays out");
        let [tag] = layout.leaves(only_message(&layout).node) else {
            panic!("one leaf: the tag, with no presence bit")
        };
        assert_eq!(value_hover(source), format!("{} bits, nil or one of 4 names", tag.bits()));
    }

    #[test]
    fn a_list_with_a_minimum_counts_up_from_it_as_the_layout_does() {
        let source = "event Only from Server { Value: u8[2..9] }";
        let schema = parse(source).expect("the schema parses");
        let layout = layout::layout(&schema).expect("the schema lays out");
        let Tail::Array { count: Count::Head { leaf, min, max }, .. } = *only_tail(&layout) else {
            panic!("a list whose count is in the head")
        };
        let count_bits = layout.leaf(only_message(&layout).node, leaf).bits();
        let expected = format!("a list of {min} to {max}: a {count_bits} bit count, then 8 bits per item");
        assert_eq!(value_hover(source), expected);
    }

    #[test]
    fn a_coded_count_takes_at_least_what_the_layout_gives_it() {
        for (field, expected) in [
            ("u8[]", "a list with no bound: a count of at least {} bits, then 8 bits per item"),
            ("string", "a length of at least {} bits, then its bytes in the byte section"),
        ] {
            let source = format!("event Only from Server {{ Value: {field} }}");
            let schema = parse(&source).expect("the schema parses");
            let layout = layout::layout(&schema).expect("the schema lays out");
            let message = only_message(&layout);
            let count_bits = layout.node(message.node).min_bits - message.code_bits;
            let padded = matches!(only_tail(&layout), Tail::Array { padded: true, .. });
            let padding = if padded { ", starting on a byte" } else { "" };
            let expected = expected.replace("{}", &count_bits.to_string()) + padding;
            assert_eq!(value_hover(&source), expected, "{field}");
        }
    }

    #[test]
    fn a_delta_events_field_is_sent_behind_the_layouts_changed_flag() {
        let source = "event Only from Server @delta { Value: u8 }";
        let schema = parse(source).expect("the schema parses");
        let layout = layout::layout(&schema).expect("the schema lays out");
        let Tail::Optional { present, delta: true, .. } = *only_tail(&layout) else { panic!("a delta field") };
        let flag_bits = layout.leaf(only_message(&layout).node, present).bits();
        let sent = format!("a {flag_bits} bit changed flag; when changed, 8 bits");
        assert_eq!(value_hover(source), sent);
        let hovered = hover_unit(&[SourceFile::new("A.courier", source)], 0, Position::new(0, 6));
        let Some(Hover { contents: HoverContents::Markup(shown), .. }) = hovered else { panic!("a hover") };
        assert!(
            shown.value.ends_with(&format!(
                "; more with `Value`
- `Value`: {sent}"
            )),
            "{}",
            shown.value
        );
    }

    #[test]
    fn a_list_says_it_is_padded_when_the_layout_pads_it() {
        for (field, items) in [("u8[4]", "4: 8 bits"), ("u8[64]", "64: 8 bits"), ("f32[2]", "2: 32 bits")] {
            let source = format!("event Only from Server {{ Value: {field} }}");
            let schema = parse(&source).expect("the schema parses");
            let layout = layout::layout(&schema).expect("the schema lays out");
            let Tail::Array { padded, .. } = *only_tail(&layout) else { panic!("a list") };
            let padding = if padded { ", starting on a byte" } else { "" };
            assert_eq!(value_hover(&source), format!("a list of exactly {items} per item{padding}"), "{field}");
        }
    }
}
