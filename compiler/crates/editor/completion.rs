//! Completion: what fits where the cursor is. That is a declaration keyword at the top level,
//! `from`, a side or `unreliable` in an event's head, a type after a field's `:` or inside
//! `map(`, and an attribute after `@`.

use std::fmt;

use courier_compiler::Span;
use courier_compiler::schema::{
    AttributeName, AttributePlace, BuiltInType, DeclarationKind, Keyword, Schema, Side, SizedInt, Token, parse_unit,
    tokenize,
};
use lsp_types::{CompletionItem, CompletionItemKind, InsertTextFormat, Position};

use crate::declarations::{Declaration, declarations};
use crate::sizes::declaration_text;
use crate::source::{span_at, token_width, tokenize_unit};

/// The declaration keywords, in the order completion offers them.
const OFFERED_DECLARATIONS: [DeclarationKind; 5] = [
    DeclarationKind::Event,
    DeclarationKind::Function,
    DeclarationKind::Enum,
    DeclarationKind::Struct,
    DeclarationKind::Union,
];

/// What can be typed at the cursor, for completion.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Expected {
    /// A keyword that starts a declaration.
    Declaration,
    /// `from`, after an event's or function's name.
    From,
    /// `Client` or `Server`, after `from`.
    Side,
    /// `unreliable`, after an event's side.
    Unreliable,
    /// A type, after a field's `:` or inside `map(`.
    Type,
    /// An attribute's name, after `@`: a field's inside braces, else an event's.
    Attribute(AttributePlace),
    Nothing,
}

/// The snippet completion inserts to start a declaration of `kind`.
fn declaration_snippet(kind: DeclarationKind) -> String {
    let keyword = kind.keyword();
    let from = Keyword::From;
    // A choice between the two sides, client first.
    let sides = format!("${{2|{},{}|}}", Keyword::Side(Side::Client), Keyword::Side(Side::Server));
    match kind {
        DeclarationKind::Event => format!("{keyword} ${{1:Name}} {from} {sides} {{\n\t$0\n}}"),
        DeclarationKind::Function => format!("{keyword} ${{1:Name}} {from} {sides} {{ $3 }} -> {{ $0 }}"),
        DeclarationKind::Enum => format!("{keyword} ${{1:Name}} {{ $0 }}"),
        DeclarationKind::Struct | DeclarationKind::Union => format!("{keyword} ${{1:Name}} {{\n\t$0\n}}"),
    }
}

/// What completion says a declaration of `kind` is.
fn declaration_summary(kind: DeclarationKind) -> &'static str {
    match kind {
        DeclarationKind::Event => "a message one side sends",
        DeclarationKind::Function => "a call that waits for results",
        DeclarationKind::Enum => "one of a set of names",
        DeclarationKind::Struct => "named fields",
        DeclarationKind::Union => "one of several variants",
    }
}

/// The tokens that end at or before the cursor, leaving out a name that ends at the cursor, which
/// is the word being completed.
fn tokens_before<'s>(tokens: &[(Token<'s>, Span)], cursor: Span) -> Vec<(Token<'s>, Span)> {
    let end = |(token, span): &(Token, Span)| (span.line, span.column + token_width(token));
    let cursor_end = (cursor.line, cursor.column);
    let mut before: Vec<(Token, Span)> =
        tokens.iter().filter(|entry| entry.0 != Token::End && end(entry) <= cursor_end).copied().collect();
    if before.last().is_some_and(|last| last.0.word().is_some() && end(last) == cursor_end) {
        before.pop();
    }
    before
}

/// How many braces are open after `tokens`.
fn brace_depth(tokens: &[(Token, Span)]) -> i32 {
    let mut depth = 0;
    for (token, _) in tokens {
        if *token == Token::Symbol("{") {
            depth += 1;
        } else if *token == Token::Symbol("}") {
            depth -= 1;
        }
    }
    depth
}

/// Whether the last `(` in `tokens` is still open and follows `map`.
fn is_inside_map(tokens: &[(Token, Span)]) -> bool {
    let Some(open) = tokens.iter().rposition(|(token, _)| *token == Token::Symbol("(")) else { return false };
    let close = tokens.iter().rposition(|(token, _)| *token == Token::Symbol(")"));
    close.is_none_or(|close| close < open) && open > 0 && tokens[open - 1].0 == Token::Name(BuiltInType::Map.text())
}

fn expected_at(tokens: &[(Token, Span)], cursor: Span) -> Expected {
    let before = tokens_before(tokens, cursor);
    let depth = brace_depth(&before);
    let from_end = |steps: usize| before.len().checked_sub(steps).map(|index| before[index].0);
    let event = Token::Keyword(DeclarationKind::Event.keyword());
    match (from_end(2), from_end(1)) {
        (_, None) => Expected::Declaration,
        (_, Some(Token::Symbol("}"))) if depth <= 0 => Expected::Declaration,
        (
            Some(Token::Keyword(Keyword::Declaration(DeclarationKind::Event | DeclarationKind::Function))),
            Some(name),
        ) if name.word().is_some() => Expected::From,
        (_, Some(Token::Keyword(Keyword::From))) => Expected::Side,
        (Some(Token::Keyword(Keyword::From)), Some(Token::Keyword(Keyword::Side(_)))) if from_end(4) == Some(event) => {
            Expected::Unreliable
        }
        (_, Some(Token::Symbol(":"))) if depth > 0 => Expected::Type,
        (_, Some(Token::Symbol("@"))) if depth > 0 => Expected::Attribute(AttributePlace::Field),
        (_, Some(Token::Symbol("@"))) => Expected::Attribute(AttributePlace::Event),
        (_, Some(Token::Symbol("(" | ","))) if is_inside_map(&before) => Expected::Type,
        _ => Expected::Nothing,
    }
}

fn snippet(label: &str, kind: CompletionItemKind, text: &str, detail: Option<String>) -> CompletionItem {
    CompletionItem {
        label: label.to_string(),
        kind: Some(kind),
        detail,
        insert_text: Some(text.to_string()),
        insert_text_format: Some(InsertTextFormat::SNIPPET),
        ..CompletionItem::default()
    }
}

fn declaration_items() -> Vec<CompletionItem> {
    OFFERED_DECLARATIONS
        .iter()
        .map(|kind| {
            let summary = declaration_summary(*kind).to_string();
            snippet(kind.keyword().text(), CompletionItemKind::KEYWORD, &declaration_snippet(*kind), Some(summary))
        })
        .collect()
}

/// A built-in type for completion: labelled with its name and `label_tail`, inserting its name and
/// `arguments`.
fn built_in_type_item(name: impl fmt::Display, label_tail: &str, arguments: &str) -> CompletionItem {
    snippet(&format!("{name}{label_tail}"), CompletionItemKind::KEYWORD, &format!("{name}{arguments}"), None)
}

/// The built-in types, in the order completion offers them.
fn built_in_type_items() -> Vec<CompletionItem> {
    let unsigned = |width| SizedInt { is_signed: false, width };
    let signed = |width| SizedInt { is_signed: true, width };
    let map_arguments = format!("(${{1:{}}}, ${{2:{}}}, ..${{3:100}})", BuiltInType::String, unsigned(8));
    vec![
        built_in_type_item(BuiltInType::Bool, "", ""),
        built_in_type_item(unsigned(8), "", ""),
        built_in_type_item(unsigned(16), "", ""),
        built_in_type_item(unsigned(32), "", ""),
        built_in_type_item(signed(8), "", ""),
        built_in_type_item(signed(16), "", ""),
        built_in_type_item(signed(32), "", ""),
        built_in_type_item(BuiltInType::Int, "", "(${1:0}..${2:100})"),
        built_in_type_item(BuiltInType::Float, "", "(${1:0}..${2:100}, ${3:0.01})"),
        built_in_type_item(BuiltInType::F32, "", ""),
        built_in_type_item(BuiltInType::F64, "", ""),
        built_in_type_item(BuiltInType::Vector, "", ""),
        built_in_type_item(BuiltInType::Vector, "(min..max, step)", "(${1:-1024}..${2:1024}, ${3:0.01})"),
        built_in_type_item(BuiltInType::Rotation, "", "(${1:0.5})"),
        built_in_type_item(BuiltInType::Unit, "", "(${1:0.25})"),
        built_in_type_item(BuiltInType::CFrame, "", "(${1:-1024}..${2:1024}, ${3:0.01}, ${4:0.5})"),
        built_in_type_item(BuiltInType::String, "", "(..${1:100})"),
        built_in_type_item(BuiltInType::Ascii, "", "(..${1:100})"),
        built_in_type_item(BuiltInType::Buffer, "", "(..${1:100})"),
        built_in_type_item(BuiltInType::Instance, "", ""),
        built_in_type_item(BuiltInType::Handle, "", ""),
        built_in_type_item(BuiltInType::Map, "", &map_arguments),
    ]
}

/// The detail completion shows for a declared type, such as `struct: 24 bits`: its keyword, and
/// the size its hover text starts with.
fn declaration_detail(schema: &Schema, declaration: Declaration) -> Option<String> {
    let text = declaration_text(schema, declaration.name)?;
    let first_line = text.lines().next()?;
    let size = first_line.split_once(": ").map_or(first_line, |(_, size)| size);
    Some(format!("{}: {size}", declaration.kind.keyword()))
}

/// The built-in types, then the enums, structs and unions the unit declares, each with its size
/// when the unit parses.
fn type_items(files: &[(&str, &str)]) -> Vec<CompletionItem> {
    let mut items = built_in_type_items();
    let schema = parse_unit(files).ok();
    for tokens in tokenize_unit(files) {
        for declaration in declarations(&tokens) {
            let kind = match declaration.kind {
                DeclarationKind::Enum | DeclarationKind::Union => CompletionItemKind::ENUM,
                DeclarationKind::Struct => CompletionItemKind::STRUCT,
                DeclarationKind::Event | DeclarationKind::Function => continue,
            };
            let detail = schema.as_ref().and_then(|schema| declaration_detail(schema, declaration));
            items.push(CompletionItem {
                label: declaration.name.to_string(),
                kind: Some(kind),
                detail,
                ..CompletionItem::default()
            });
        }
    }
    items
}

/// Completion for a lone file, wherever the cursor is: every type, then the declaration keywords.
pub fn completions(text: &str) -> Vec<CompletionItem> {
    let mut items = type_items(&[("", text)]);
    items.extend(declaration_items());
    items
}

/// Completion for what can be typed at `position`.
pub fn completions_unit(files: &[(&str, &str)], current: usize, position: Position) -> Vec<CompletionItem> {
    let Some((_, text)) = files.get(current) else { return Vec::new() };
    let Ok(tokens) = tokenize(text) else { return Vec::new() };
    let keyword_item = |keyword: Keyword, detail: &str| {
        snippet(keyword.text(), CompletionItemKind::KEYWORD, keyword.text(), Some(detail.to_string()))
    };
    match expected_at(&tokens, span_at(text, position)) {
        Expected::Declaration => declaration_items(),
        Expected::From => vec![keyword_item(Keyword::From, "who sends it")],
        Expected::Side => vec![
            keyword_item(Keyword::Side(Side::Client), "a client sends it to the server"),
            keyword_item(Keyword::Side(Side::Server), "the server sends it"),
        ],
        Expected::Unreliable => {
            vec![keyword_item(Keyword::Unreliable, "may be lost or arrive out of order; cannot carry Instances")]
        }
        Expected::Type => type_items(files),
        Expected::Attribute(place) => attribute_items(place),
        Expected::Nothing => Vec::new(),
    }
}

/// The attributes that may be written at `place`, each with what it says.
fn attribute_items(place: AttributePlace) -> Vec<CompletionItem> {
    AttributeName::ALL
        .into_iter()
        .filter(|attribute| attribute.place() == place)
        .map(|attribute| {
            let (text, detail) = match attribute {
                AttributeName::Sorted => ("sorted", "items go up; sent as the gaps between them"),
                AttributeName::Distinct => ("distinct", "no two items are equal"),
                AttributeName::Soa => ("soa", "held as a list per field, read with no table per item"),
                AttributeName::View => ("view", "read an item at a time with Read(Index)"),
                AttributeName::Delta => ("delta", "sends only the fields that changed"),
                AttributeName::Hot => ("hot", "sent often: a short id"),
                AttributeName::Cold => ("cold", "sent rarely: a long id"),
                AttributeName::Weight => ("weight(${1:4})", "how often it is sent against an event with none"),
            };
            snippet(attribute.text(), CompletionItemKind::KEYWORD, text, Some(detail.to_string()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(items: &[CompletionItem]) -> Vec<&str> {
        items.iter().map(|item| item.label.as_str()).collect()
    }

    #[test]
    fn completion_offers_what_fits_where_the_cursor_is() {
        let complete =
            |text: &str, character: u32| completions_unit(&[("A.courier", text)], 0, Position::new(0, character));
        assert!(labels(&complete("", 0)).contains(&"event"));
        assert!(labels(&complete("event Hit ", 10)).contains(&"from"));
        assert_eq!(labels(&complete("event Hit from ", 15)), ["Client", "Server"]);
        assert_eq!(labels(&complete("event Hit from Se", 17)), ["Client", "Server"]);
        assert_eq!(labels(&complete("event Hit from Server ", 22)), ["unreliable"]);
        assert!(labels(&complete("event Hit from Server { A: ", 27)).contains(&"bool"));
        assert!(labels(&complete("event Hit from Server { A: map(", 31)).contains(&"string"));
        assert!(complete("event Hit from Server { ", 24).is_empty());
        assert!(labels(&complete("enum E { A, B } ", 16)).contains(&"struct"));
        assert_eq!(labels(&complete("event Hit from Server @", 23)), ["delta", "hot", "cold", "weight"]);
        assert_eq!(labels(&complete("event Hit from Server { A: u8[] @", 33)), ["sorted", "distinct", "soa", "view"]);
    }
}
