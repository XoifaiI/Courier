//! Completion: what fits where the cursor is, worked out from the tokens before it (`Expected`).

use std::fmt;

use courier_compiler::Span;
use courier_compiler::schema::{
    AttributeName, AttributePlace, BuiltInType, DeclarationKind, Keyword, Schema, Side, SizedInt, SourceFile,
    SpannedToken, Token, parse_unit, tokenize,
};
use lsp_types::{CompletionItem, CompletionItemKind, InsertTextFormat, Position};

use crate::declarations::{Declaration, declarations};
use crate::sizes::{declaration_size, intern_declared_types};
use crate::source::{span_at, token_width, tokenize_unit};

/// The characters that make the editor ask for completion unprompted.
pub const TRIGGER_CHARACTERS: [&str; 4] = [":", "(", ",", "@"];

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
    /// `->`, after a function's arguments.
    Results,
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
        DeclarationKind::Struct => "a group of named fields",
        DeclarationKind::Union => "one of several variants",
    }
}

/// The tokens that end at or before the cursor, leaving out a name that ends at the cursor, which
/// is the word being completed.
fn tokens_before<'s>(tokens: &[SpannedToken<'s>], cursor: Span) -> Vec<SpannedToken<'s>> {
    let end = |spanned: &SpannedToken| (spanned.span.line, spanned.span.column + token_width(spanned));
    let cursor_end = (cursor.line, cursor.column);
    let mut before: Vec<SpannedToken> =
        tokens.iter().filter(|spanned| spanned.token != Token::End && end(spanned) <= cursor_end).copied().collect();
    if before.last().is_some_and(|last| last.token.word().is_some() && end(last) == cursor_end) {
        before.pop();
    }
    before
}

/// How many braces are open after `tokens`.
fn brace_depth(tokens: &[SpannedToken]) -> i32 {
    let mut depth = 0;
    for SpannedToken { token, .. } in tokens {
        if *token == Token::Symbol("{") {
            depth += 1;
        } else if *token == Token::Symbol("}") {
            depth -= 1;
        }
    }
    depth
}

/// Whether `tokens` end in a function's head with no `->` yet: the last declaration keyword at the
/// top level is `function`, and no `->` has come at the top level since.
fn is_awaiting_results(tokens: &[SpannedToken]) -> bool {
    let mut depth = 0;
    let mut is_awaiting = false;
    for SpannedToken { token, .. } in tokens {
        match token {
            Token::Keyword(Keyword::Declaration(kind)) if depth == 0 => {
                is_awaiting = *kind == DeclarationKind::Function;
            }
            Token::Symbol("{") => depth += 1,
            Token::Symbol("}") => depth -= 1,
            Token::Symbol("->") if depth == 0 => is_awaiting = false,
            Token::Name(_) | Token::Keyword(_) | Token::Number(_) | Token::Symbol(_) | Token::End => {}
        }
    }
    is_awaiting
}

/// Whether the innermost `(` still open in `tokens` follows `map`.
fn is_inside_map(tokens: &[SpannedToken]) -> bool {
    let mut closed = 0;
    for (index, spanned) in tokens.iter().enumerate().rev() {
        match spanned.token {
            Token::Symbol(")") => closed += 1,
            Token::Symbol("(") if closed > 0 => closed -= 1,
            Token::Symbol("(") => {
                return index > 0 && tokens[index - 1].token == Token::Name(BuiltInType::Map.text());
            }
            _ => {}
        }
    }
    false
}

/// What can be typed at `cursor`, from the tokens before it.
fn expected_at(tokens: &[SpannedToken], cursor: Span) -> Expected {
    let before = tokens_before(tokens, cursor);
    let depth = brace_depth(&before);
    let from_end = |steps: usize| before.len().checked_sub(steps).map(|index| before[index].token);
    let event = Token::Keyword(DeclarationKind::Event.keyword());
    match (from_end(2), from_end(1)) {
        (_, None) => Expected::Declaration,
        (_, Some(Token::Symbol("}"))) if depth <= 0 && is_awaiting_results(&before) => Expected::Results,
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
    let mut items = Vec::new();
    for kind in OFFERED_DECLARATIONS {
        let summary = declaration_summary(kind).to_string();
        items.push(snippet(
            kind.keyword().text(),
            CompletionItemKind::KEYWORD,
            &declaration_snippet(kind),
            Some(summary),
        ));
    }
    items
}

/// A built-in type for completion: labelled with its name and `label_tail`, inserting its name and
/// `arguments`.
fn built_in_type_item(name: impl fmt::Display, label_tail: &str, arguments: &str) -> CompletionItem {
    snippet(&format!("{name}{label_tail}"), CompletionItemKind::KEYWORD, &format!("{name}{arguments}"), None)
}

/// The snippet completion inserts after a built-in type's name: its arguments, if it takes any.
fn built_in_type_arguments(built_in: BuiltInType) -> String {
    match built_in {
        BuiltInType::Bool
        | BuiltInType::F32
        | BuiltInType::F64
        | BuiltInType::Vector
        | BuiltInType::Instance
        | BuiltInType::Handle => String::new(),
        BuiltInType::Int => "(${1:0}..${2:100})".to_string(),
        BuiltInType::Float => "(${1:0}..${2:100}, ${3:0.01})".to_string(),
        BuiltInType::Rotation => "(${1:0.5})".to_string(),
        BuiltInType::Unit => "(${1:0.25})".to_string(),
        BuiltInType::CFrame => "(${1:-1024}..${2:1024}, ${3:0.01}, ${4:0.5})".to_string(),
        BuiltInType::String | BuiltInType::Ascii | BuiltInType::Buffer => "(..${1:100})".to_string(),
        BuiltInType::Map => {
            let byte = SizedInt { is_signed: false, width: 8 };
            format!("(${{1:{}}}, ${{2:{byte}}}, ..${{3:100}})", BuiltInType::String)
        }
    }
}

/// The built-in types: the sized integers, each of `BuiltInType::ALL`, and the second way to
/// write a vector.
fn built_in_type_items() -> Vec<CompletionItem> {
    let mut items = Vec::new();
    // The sized integers are a family of names, so `ALL` does not list them.
    for is_signed in [false, true] {
        for width in [8, 16, 32] {
            items.push(built_in_type_item(SizedInt { is_signed, width }, "", ""));
        }
    }
    for built_in in BuiltInType::ALL {
        items.push(built_in_type_item(built_in, "", &built_in_type_arguments(built_in)));
    }
    let ranged_vector = "(${1:-1024}..${2:1024}, ${3:0.01})";
    items.push(built_in_type_item(BuiltInType::Vector, "(min..max, step)", ranged_vector));
    items
}

/// The detail completion shows for a declared type, such as `struct: 24 bits`: its keyword, and
/// its size.
fn declaration_detail(schema: &Schema, declaration: Declaration) -> Option<String> {
    let size = declaration_size(schema, declaration.name)?;
    Some(format!("{}: {size}", declaration.kind.keyword()))
}

/// The built-in types, then the enums, structs and unions the unit declares, each with its size
/// when the unit parses.
fn type_items(files: &[SourceFile]) -> Vec<CompletionItem> {
    let mut items = built_in_type_items();
    let mut schema = parse_unit(files).ok();
    if let Some(schema) = &mut schema {
        intern_declared_types(schema);
    }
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

/// What completion says an attribute does.
fn attribute_detail(attribute: AttributeName) -> &'static str {
    match attribute {
        AttributeName::Sorted => "items go up; sent as the gaps between them",
        AttributeName::Distinct => "no two items are equal",
        AttributeName::Soa => "held as a list per field, read with no table per item",
        AttributeName::View => "read an item at a time with Read(Index)",
        AttributeName::Delta => "sends only the fields that changed, and of a list only its changed items",
        AttributeName::Hot => "sent often: a short id",
        AttributeName::Cold => "sent rarely: a long id",
        AttributeName::Weight => "how often it is sent, compared with an event that has no weight",
    }
}

/// The snippet completion inserts for an attribute: its name, then a placeholder for each number
/// it takes, in parentheses.
fn attribute_snippet(attribute: AttributeName) -> String {
    if attribute.arguments() == 0 {
        return attribute.text().to_string();
    }
    let placeholders: Vec<String> = (1..=attribute.arguments()).map(|number| format!("${number}")).collect();
    format!("{}({})", attribute.text(), placeholders.join(", "))
}

/// The attributes that may be written at `place`, each with what it says.
fn attribute_items(place: AttributePlace) -> Vec<CompletionItem> {
    let mut items = Vec::new();
    for attribute in AttributeName::ALL {
        if attribute.place() != place {
            continue;
        }
        let detail = attribute_detail(attribute).to_string();
        items.push(snippet(attribute.text(), CompletionItemKind::KEYWORD, &attribute_snippet(attribute), Some(detail)));
    }
    items
}

/// Completion for what can be typed at `position`.
pub fn completions_unit(files: &[SourceFile], current: usize, position: Position) -> Vec<CompletionItem> {
    let Some(text) = files.get(current).map(|file| file.text) else { return Vec::new() };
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
        Expected::Results => {
            let detail = Some("the results the call waits for".to_string());
            vec![snippet("->", CompletionItemKind::OPERATOR, "-> { $0 }", detail)]
        }
        Expected::Type => type_items(files),
        Expected::Attribute(place) => attribute_items(place),
        Expected::Nothing => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(items: &[CompletionItem]) -> Vec<&str> {
        items.iter().map(|item| item.label.as_str()).collect()
    }

    #[test]
    fn completion_offers_what_fits_where_the_cursor_is() {
        let complete = |text: &str, character: u32| {
            completions_unit(&[SourceFile::new("A.courier", text)], 0, Position::new(0, character))
        };
        assert!(labels(&complete("", 0)).contains(&"event"));
        assert!(labels(&complete("event Hit ", 10)).contains(&"from"));
        assert_eq!(labels(&complete("event Hit from ", 15)), ["Client", "Server"]);
        assert_eq!(labels(&complete("event Hit from Se", 17)), ["Client", "Server"]);
        assert_eq!(labels(&complete("event Hit from Server ", 22)), ["unreliable"]);
        assert!(labels(&complete("event Hit from Server { A: ", 27)).contains(&"bool"));
        assert!(labels(&complete("event Hit from Server { A: map(", 31)).contains(&"string"));
        assert!(labels(&complete("event Hit from Server { A: map(string(..20), ", 45)).contains(&"u8"));
        assert!(complete("event Hit from Server { A: map(u8, u8), ", 40).is_empty());
        assert!(complete("event Hit from Server { ", 24).is_empty());
        assert!(labels(&complete("enum E { A, B } ", 16)).contains(&"struct"));
        assert_eq!(labels(&complete("event Hit from Server @", 23)), ["delta", "hot", "cold", "weight"]);
        assert_eq!(labels(&complete("event Hit from Server { A: u8[] @", 33)), ["sorted", "distinct", "soa", "view"]);
    }

    #[test]
    fn a_declared_type_shows_its_size_and_an_attribute_inserts_its_arguments() {
        let files = [SourceFile::new("A.courier", "struct Point { X: u8, Y: u8 }\nevent Hit from Server { A: u8 }")];
        let types = completions_unit(&files, 0, Position::new(1, 27));
        let point = types.iter().find(|item| item.label == "Point").expect("the struct is offered");
        assert_eq!(point.detail.as_deref(), Some("struct: 16 bits"));
        let attributes =
            completions_unit(&[SourceFile::new("A.courier", "event Hit from Server @")], 0, Position::new(0, 23));
        let inserts: Vec<Option<&str>> = attributes.iter().map(|item| item.insert_text.as_deref()).collect();
        assert_eq!(inserts, [Some("delta"), Some("hot"), Some("cold"), Some("weight($1)")]);
    }

    #[test]
    fn after_a_functions_arguments_only_the_arrow_fits() {
        let complete = |text: &str, character: u32| {
            completions_unit(&[SourceFile::new("A.courier", text)], 0, Position::new(0, character))
        };
        assert_eq!(labels(&complete("function Ask from Client { Q: u8 } ", 35)), ["->"]);
        assert_eq!(labels(&complete("function Ask from Client @hot { Q: u8 } ", 40)), ["->"]);
        let after_results = complete("function Ask from Client { Q: u8 } -> { A: u8 } ", 48);
        assert!(labels(&after_results).contains(&"event"), "a whole function is followed by a declaration");
    }
}
