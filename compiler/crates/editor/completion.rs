//! Completion: what fits where the cursor is, worked out from the tokens before it (`Expected`).

use std::fmt;

use courier_compiler::Span;
use courier_compiler::schema::{
    AttributeName, AttributePlace, BuiltInType, DeclarationKind, Keyword, Side, SizedInt, SourceFile, SpannedToken,
    Token, parse_unit, tokenize,
};
use lsp_types::{
    CompletionItem, CompletionItemKind, Documentation, InsertTextFormat, MarkupContent, MarkupKind, Position,
};

use crate::declarations::{DeclaredName, declarations};
use crate::docs::{built_in_doc, sized_int_doc};
use crate::recovery::recover;
use crate::sizes::{SizedSchema, declaration_size};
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

/// Roblox classes an `Instance(Class)` commonly names, offered inside `Instance(`. Any class
/// may be written; these are the ones a game sends most.
const INSTANCE_CLASSES: [&str; 48] = [
    "Accessory",
    "Animation",
    "Attachment",
    "BasePart",
    "Beam",
    "BillboardGui",
    "BindableEvent",
    "Bone",
    "Camera",
    "CharacterMesh",
    "Clothing",
    "Configuration",
    "Constraint",
    "Decal",
    "Explosion",
    "Folder",
    "Frame",
    "GuiObject",
    "Humanoid",
    "ImageButton",
    "ImageLabel",
    "Light",
    "LocalScript",
    "MeshPart",
    "Model",
    "ModuleScript",
    "Motor6D",
    "Part",
    "ParticleEmitter",
    "Player",
    "ProximityPrompt",
    "RemoteEvent",
    "ScreenGui",
    "Script",
    "Seat",
    "Shirt",
    "Sound",
    "SpawnLocation",
    "SurfaceGui",
    "TextButton",
    "TextLabel",
    "Texture",
    "Tool",
    "Trail",
    "UnionOperation",
    "VehicleSeat",
    "Weld",
    "WeldConstraint",
];

/// What is already written in the current event or function header, for filtering `@` attributes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HeaderContext {
    is_function: bool,
    unreliable: bool,
    existing: Vec<AttributeName>,
}

/// What is already written on the current field, for filtering suffixes and `@` attributes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FieldContext {
    is_list: bool,
    is_optional: bool,
    in_event: bool,
    check: Option<AttributeName>,
    existing: Vec<AttributeName>,
}

/// What can be typed at the cursor, for completion.
#[derive(Debug, Clone, PartialEq)]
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
    /// A built-in type's arguments, after its `(`.
    Arguments(BuiltInType),
    /// What may follow a field's type: `?`, list brackets (when not already optional), and valid
    /// attributes.
    AfterType(FieldContext),
    /// An attribute's name, after `@`.
    EventAttribute(HeaderContext),
    FieldAttribute(FieldContext),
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

/// Whether `tokens` end with a field's whole type: the last token ends a type, and going back
/// outside any brackets, a `:` comes before a `,` or `{`.
fn ends_a_field_type(tokens: &[SpannedToken]) -> bool {
    let ends_type = |token: Token| token.word().is_some() || matches!(token, Token::Symbol(")" | "]" | "?"));
    if !tokens.last().is_some_and(|last| ends_type(last.token)) {
        return false;
    }
    let mut closed = 0usize;
    for spanned in tokens.iter().rev() {
        match spanned.token {
            Token::Symbol(")" | "]") => closed += 1,
            Token::Symbol("(" | "[") if closed > 0 => closed -= 1,
            Token::Symbol(":") if closed == 0 => return true,
            Token::Symbol("," | "{" | "}" | "(" | "[" | "@") if closed == 0 => return false,
            _ => {}
        }
    }
    false
}

/// Collects valid attribute names written in `slice` (`@name ...`).
fn written_attributes(slice: &[SpannedToken]) -> Vec<AttributeName> {
    let mut found = Vec::new();
    for index in 0..slice.len() {
        if slice[index].token == Token::Symbol("@")
            && let Some(attr) =
                slice.get(index + 1).and_then(|next| next.token.word()).and_then(AttributeName::from_text)
        {
            found.push(attr);
        }
    }
    found
}

/// The top-level declaration kind currently open at the end of `tokens`.
fn enclosing_declaration(tokens: &[SpannedToken]) -> Option<DeclarationKind> {
    let mut depth = 0i32;
    let mut current = None;
    for (index, spanned) in tokens.iter().enumerate() {
        match spanned.token {
            Token::Symbol("{") => depth += 1,
            Token::Symbol("}") => depth -= 1,
            Token::Keyword(Keyword::Declaration(kind))
                if depth == 0
                    && !index
                        .checked_sub(1)
                        .is_some_and(|prev| matches!(tokens[prev].token, Token::Keyword(Keyword::Declaration(_)))) =>
            {
                current = Some(kind);
            }
            _ => {}
        }
    }
    current
}

/// Header context for a top-level `@` in `tokens` (stopping before the trailing `@`).
fn header_context(tokens: &[SpannedToken]) -> HeaderContext {
    let mut start = 0;
    let mut depth = 0i32;
    let mut is_function = false;
    for (index, spanned) in tokens.iter().enumerate() {
        match spanned.token {
            Token::Symbol("{") => depth += 1,
            Token::Symbol("}") => depth -= 1,
            Token::Keyword(Keyword::Declaration(kind))
                if depth == 0
                    && !index
                        .checked_sub(1)
                        .is_some_and(|prev| matches!(tokens[prev].token, Token::Keyword(Keyword::Declaration(_)))) =>
            {
                start = index;
                is_function = kind == DeclarationKind::Function;
            }
            _ => {}
        }
    }
    let header = &tokens[start..];
    let unreliable = header.iter().any(|spanned| spanned.token == Token::Keyword(Keyword::Unreliable));
    HeaderContext { is_function, unreliable, existing: written_attributes(header) }
}

/// The check that fits the values of a field whose type tokens are `ty_tokens`.
fn fitting_check(ty_tokens: &[SpannedToken]) -> Option<AttributeName> {
    let base = BuiltInType::from_text(ty_tokens.first()?.token.word()?)?;
    let has_range = ty_tokens.get(1).is_some_and(|next| next.token == Token::Symbol("("));
    match base {
        BuiltInType::String => Some(AttributeName::Utf8),
        BuiltInType::F32 | BuiltInType::F64 => Some(AttributeName::Finite),
        BuiltInType::Vector | BuiltInType::Vec2 if !has_range => Some(AttributeName::Finite),
        _ => None,
    }
}

/// Field context from the current field's `:` up to the end of `tokens`.
fn field_context(tokens: &[SpannedToken], depth: i32) -> Option<FieldContext> {
    let mut closed = 0usize;
    let mut colon = None;
    for (index, spanned) in tokens.iter().enumerate().rev() {
        match spanned.token {
            Token::Symbol(")" | "]") => closed += 1,
            Token::Symbol("(" | "[") if closed > 0 => closed -= 1,
            Token::Symbol(":") if closed == 0 => {
                colon = Some(index);
                break;
            }
            Token::Symbol("," | "{" | "}") if closed == 0 => return None,
            _ => {}
        }
    }
    let after_colon = &tokens[colon? + 1..];
    let first_at =
        after_colon.iter().position(|spanned| spanned.token == Token::Symbol("@")).unwrap_or(after_colon.len());
    let ty_tokens = &after_colon[..first_at];
    let last = ty_tokens.last()?.token;
    let is_optional = last == Token::Symbol("?");
    let is_list = last == Token::Symbol("]")
        || (is_optional && ty_tokens.len() >= 2 && ty_tokens[ty_tokens.len() - 2].token == Token::Symbol("]"));
    let in_event = depth == 1 && enclosing_declaration(tokens) == Some(DeclarationKind::Event);
    Some(FieldContext {
        is_list,
        is_optional,
        in_event,
        check: fitting_check(ty_tokens),
        existing: written_attributes(&after_colon[first_at..]),
    })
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
        (_, Some(Token::Symbol("@"))) if depth > 0 => {
            field_context(&before[..before.len() - 1], depth).map_or(Expected::Nothing, Expected::FieldAttribute)
        }
        (_, Some(Token::Symbol("@"))) => Expected::EventAttribute(header_context(&before[..before.len() - 1])),
        (_, Some(Token::Symbol("(" | ","))) if is_inside_map(&before) => Expected::Type,
        (Some(name), Some(Token::Symbol("("))) if depth > 0 => {
            name.word().and_then(BuiltInType::from_text).map_or(Expected::Nothing, Expected::Arguments)
        }
        (_, Some(_)) if depth > 0 && ends_a_field_type(&before) => {
            field_context(&before, depth).map_or(Expected::Nothing, Expected::AfterType)
        }
        _ => Expected::Nothing,
    }
}

fn snippet_item(label: &str, kind: CompletionItemKind, text: &str, detail: Option<String>) -> CompletionItem {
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
        items.push(snippet_item(
            kind.keyword().text(),
            CompletionItemKind::KEYWORD,
            &declaration_snippet(kind),
            Some(summary),
        ));
    }
    items
}

/// A built-in type for completion: labelled with its name and `label_tail`, inserting its name and
/// `arguments`, with `doc` as its documentation.
fn built_in_type_item(name: impl fmt::Display, label_tail: &str, arguments: &[Piece], doc: String) -> CompletionItem {
    let label = format!("{name}{label_tail}");
    let insert = if arguments.is_empty() { name.to_string() } else { format!("{name}({})", snippet(arguments)) };
    documented(snippet_item(&label, CompletionItemKind::KEYWORD, &insert, None), doc)
}

/// `item` with `doc`, in Markdown, as its documentation.
fn documented(item: CompletionItem, doc: String) -> CompletionItem {
    let documentation = Documentation::MarkupContent(MarkupContent { kind: MarkupKind::Markdown, value: doc });
    CompletionItem { documentation: Some(documentation), ..item }
}

/// A piece of what completion puts in a built-in type's parentheses: text written as it is, or a
/// value to fill in, offered with a default.
enum Piece {
    Text(&'static str),
    Value(String),
}

/// A value to fill in, offered as `default`.
fn value(default: impl fmt::Display) -> Piece {
    Piece::Value(default.to_string())
}

/// What completion puts in `built_in`'s parentheses; nothing when it takes no arguments.
fn built_in_type_arguments(built_in: BuiltInType) -> Vec<Piece> {
    use Piece::Text;
    match built_in {
        BuiltInType::Bool
        | BuiltInType::F32
        | BuiltInType::F64
        | BuiltInType::Vector
        | BuiltInType::Vec2
        | BuiltInType::Instance
        | BuiltInType::Handle => Vec::new(),
        BuiltInType::Int => vec![value(0), Text(".."), value(100)],
        BuiltInType::Float => vec![value(0), Text(".."), value(100), Text(", "), value("0.01")],
        BuiltInType::Rotation => vec![value("0.5")],
        BuiltInType::Unit => vec![value("0.25")],
        BuiltInType::CFrame => {
            vec![value(-1024), Text(".."), value(1024), Text(", "), value("0.01"), Text(", "), value("0.5")]
        }
        BuiltInType::String | BuiltInType::Ascii | BuiltInType::Buffer => vec![Text(".."), value(100)],
        BuiltInType::Map => {
            let byte = SizedInt { is_signed: false, width: 8 };
            vec![value(BuiltInType::String), Text(", "), value(byte), Text(", .."), value(100)]
        }
    }
}

/// `pieces` as a snippet, each value a numbered placeholder: `${1:0}..${2:100}`.
fn snippet(pieces: &[Piece]) -> String {
    let mut placeholders = 0;
    let mut written = String::new();
    for piece in pieces {
        match piece {
            Piece::Text(text) => written.push_str(text),
            Piece::Value(default) => {
                placeholders += 1;
                written.push_str(&format!("${{{placeholders}:{default}}}"));
            }
        }
    }
    written
}

/// `pieces` with each value its default: `0..100`.
fn defaults(pieces: &[Piece]) -> String {
    pieces
        .iter()
        .map(|piece| match piece {
            Piece::Text(text) => *text,
            Piece::Value(default) => default,
        })
        .collect()
}

/// The sized ints offered whatever is typed. Any supported width can be written, and one typed
/// is offered too.
const OFFERED_WIDTHS: [u64; 3] = [8, 16, 32];

fn ranged_vector_arguments() -> Vec<Piece> {
    vec![value(-1024), Piece::Text(".."), value(1024), Piece::Text(", "), value("0.01")]
}

/// The built-in types: the sized integers, each of `BuiltInType::ALL`, and the second way to
/// write a vector. `typed` is the word being typed, offered too when it is a sized int.
fn built_in_type_items(typed: Option<&str>) -> Vec<CompletionItem> {
    let mut items = Vec::new();
    // The sized integers are a family of names, so `ALL` does not list them.
    let mut sized: Vec<SizedInt> = [false, true]
        .into_iter()
        .flat_map(|is_signed| OFFERED_WIDTHS.map(|width| SizedInt { is_signed, width }))
        .collect();
    if let Some(typed) = typed.and_then(SizedInt::parse).filter(|typed| typed.is_supported())
        && !sized.contains(&typed)
    {
        sized.push(typed);
    }
    for int in sized {
        items.push(built_in_type_item(int, "", &[], sized_int_doc(int)));
    }
    for built_in in BuiltInType::ALL {
        items.push(built_in_type_item(built_in, "", &built_in_type_arguments(built_in), built_in_doc(built_in)));
    }
    let ranged_vector = ranged_vector_arguments();
    items.push(built_in_type_item(
        BuiltInType::Vector,
        "(min..max, step)",
        &ranged_vector,
        built_in_doc(BuiltInType::Vector),
    ));
    items.push(built_in_type_item(
        BuiltInType::Vec2,
        "(min..max, step)",
        &ranged_vector,
        built_in_doc(BuiltInType::Vec2),
    ));
    items
}

/// What goes inside `built_in`'s parentheses: a snippet of its arguments, or, for an Instance,
/// the classes it may name.
fn argument_items(built_in: BuiltInType) -> Vec<CompletionItem> {
    if built_in == BuiltInType::Instance {
        return INSTANCE_CLASSES
            .iter()
            .map(|class| CompletionItem {
                label: class.to_string(),
                kind: Some(CompletionItemKind::CLASS),
                ..CompletionItem::default()
            })
            .collect();
    }
    let arguments = match built_in {
        BuiltInType::Vector | BuiltInType::Vec2 => ranged_vector_arguments(),
        _ => built_in_type_arguments(built_in),
    };
    if arguments.is_empty() {
        return Vec::new();
    }
    let item = snippet_item(&defaults(&arguments), CompletionItemKind::SNIPPET, &snippet(&arguments), None);
    vec![documented(item, built_in_doc(built_in))]
}

/// What may follow a field's type: `?` and list brackets (when not already optional), plus valid
/// attributes.
fn after_type_items(context: &FieldContext) -> Vec<CompletionItem> {
    let mut items = if context.is_optional {
        Vec::new()
    } else {
        vec![
            snippet_item("?", CompletionItemKind::OPERATOR, "?", Some("optional: may be nil".to_string())),
            snippet_item("[..N]", CompletionItemKind::OPERATOR, "[..${1:8}]", Some("a list of at most N".to_string())),
            snippet_item("[N]", CompletionItemKind::OPERATOR, "[${1:4}]", Some("a list of exactly N".to_string())),
            snippet_item("[]", CompletionItemKind::OPERATOR, "[]", Some("a list of any length".to_string())),
        ]
    };
    for mut item in field_attribute_items(context) {
        item.label = format!("@{}", item.label);
        item.insert_text = item.insert_text.map(|text| format!("@{text}"));
        items.push(item);
    }
    items
}

/// The detail completion shows for a declared type, such as `struct: 24 bits`: its keyword, and
/// its size.
fn declaration_detail(schema: &SizedSchema, declaration: DeclaredName) -> Option<String> {
    let size = declaration_size(schema, declaration.name)?;
    Some(format!("{}: {size}", declaration.kind.keyword()))
}

/// The built-in types, then the enums, structs and unions the unit declares, each with its size
/// when the unit parses. `typed` is the word being typed.
fn type_items(files: &[SourceFile], typed: Option<&str>) -> Vec<CompletionItem> {
    let mut items = built_in_type_items(typed);
    let recovered = recover(files);
    let schema = parse_unit(&recovered.files(files)).ok().map(SizedSchema::new);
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

/// The snippet completion inserts for an attribute: its name, then a placeholder for each number
/// it takes, in parentheses.
fn attribute_snippet(attribute: AttributeName) -> String {
    if attribute.arguments() == 0 {
        return attribute.text().to_string();
    }
    let placeholders: Vec<String> = (1..=attribute.arguments()).map(|number| format!("${number}")).collect();
    format!("{}({})", attribute.text(), placeholders.join(", "))
}

fn event_attribute_items(context: &HeaderContext) -> Vec<CompletionItem> {
    let has = |attr| context.existing.contains(&attr);
    let has_weight = has(AttributeName::Hot) || has(AttributeName::Cold) || has(AttributeName::Weight);
    let fits = |&attr: &AttributeName| -> bool {
        if attr.place() != AttributePlace::Event || has(attr) {
            return false;
        }
        match attr {
            AttributeName::Delta => !context.is_function && !context.unreliable && !has(AttributeName::Batch),
            AttributeName::Sync => !context.is_function,
            AttributeName::Batch => !context.is_function && !has(AttributeName::Delta),
            AttributeName::Hot | AttributeName::Cold | AttributeName::Weight => !has_weight,
            _ => false,
        }
    };
    AttributeName::ALL.into_iter().filter(fits).map(attribute_item).collect()
}

fn field_attribute_items(context: &FieldContext) -> Vec<CompletionItem> {
    let has = |attr| context.existing.contains(&attr);
    let fits = |&attr: &AttributeName| -> bool {
        if attr.place() != AttributePlace::Field || has(attr) || has(AttributeName::View) {
            return false;
        }
        match attr {
            AttributeName::Utf8 | AttributeName::Finite => Some(attr) == context.check,
            AttributeName::Sorted => context.is_list && !has(AttributeName::Aligned) && !has(AttributeName::Soa),
            AttributeName::Distinct => context.is_list && !has(AttributeName::Soa),
            AttributeName::Soa => context.is_list && !has(AttributeName::Sorted) && !has(AttributeName::Distinct),
            AttributeName::Deep => context.is_list && has(AttributeName::Soa),
            AttributeName::View => context.is_list && context.in_event && context.existing.is_empty(),
            AttributeName::Aligned => context.is_list && !has(AttributeName::Sorted),
            _ => false,
        }
    };
    AttributeName::ALL.into_iter().filter(fits).map(attribute_item).collect()
}

fn attribute_item(attribute: AttributeName) -> CompletionItem {
    let detail = Some(attribute.summary().to_string());
    snippet_item(attribute.text(), CompletionItemKind::KEYWORD, &attribute_snippet(attribute), detail)
}

/// The word that ends at `cursor`, the one being typed.
fn word_at<'s>(tokens: &[SpannedToken<'s>], cursor: Span) -> Option<&'s str> {
    tokens
        .iter()
        .find(|spanned| spanned.span.line == cursor.line && spanned.span.column + token_width(spanned) == cursor.column)
        .and_then(|spanned| spanned.token.word())
}

/// Completion for what can be typed at `position`.
pub fn completions_unit(files: &[SourceFile], current: usize, position: Position) -> Vec<CompletionItem> {
    let Some(text) = files.get(current).map(|file| file.text) else { return Vec::new() };
    let Ok(tokens) = tokenize(text) else { return Vec::new() };
    let keyword_item = |keyword: Keyword, detail: &str| {
        snippet_item(keyword.text(), CompletionItemKind::KEYWORD, keyword.text(), Some(detail.to_string()))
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
            vec![snippet_item("->", CompletionItemKind::OPERATOR, "-> { $0 }", detail)]
        }
        Expected::Type => type_items(files, word_at(&tokens, span_at(text, position))),
        Expected::Arguments(built_in) => argument_items(built_in),
        Expected::AfterType(context) => after_type_items(&context),
        Expected::EventAttribute(context) => event_attribute_items(&context),
        Expected::FieldAttribute(context) => field_attribute_items(&context),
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
            completions_unit(&[SourceFile { name: "A.courier", text }], 0, Position::new(0, character))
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
        assert_eq!(
            labels(&complete("event Hit from Server @", 23)),
            ["delta", "sync", "batch", "hot", "cold", "weight"]
        );
        assert_eq!(labels(&complete("function Ask from Client @", 26)), ["hot", "cold", "weight"]);
        assert_eq!(
            labels(&complete("event Hit from Server unreliable @", 34)),
            ["sync", "batch", "hot", "cold", "weight"]
        );
        assert_eq!(labels(&complete("event Hit from Server @hot @delta @", 35)), ["sync"]);
        assert_eq!(
            labels(&complete("event Hit from Server { A: u8[] @", 33)),
            ["sorted", "distinct", "soa", "view", "aligned"]
        );
        assert_eq!(labels(&complete("event Hit from Server { A: u8[] @soa @", 38)), ["deep", "aligned"]);
        assert_eq!(
            labels(&complete("struct S { A: u8[] @", 20)),
            ["sorted", "distinct", "soa", "aligned"],
            "@view is only for events"
        );
        let strings = "event Hit from Server { A: string(..8)[] @";
        assert_eq!(labels(&complete(strings, 42)), ["sorted", "distinct", "soa", "view", "aligned", "utf8"]);
        let floats = "event Hit from Server { A: u8, B: vector @";
        assert_eq!(labels(&complete(floats, 42)), ["finite"]);
        assert!(complete("event Hit from Server { A: u8 @", 31).is_empty(), "no attributes fit bare u8");
    }

    #[test]
    fn a_declared_type_shows_its_size_and_an_attribute_inserts_its_arguments() {
        let files =
            [SourceFile { name: "A.courier", text: "struct Point { X: u8, Y: u8 }\nevent Hit from Server { A: u8 }" }];
        let types = completions_unit(&files, 0, Position::new(1, 27));
        let point = types.iter().find(|item| item.label == "Point").expect("the struct is offered");
        assert_eq!(point.detail.as_deref(), Some("struct: 16 bits"));
        let attributes = completions_unit(
            &[SourceFile { name: "A.courier", text: "event Hit from Server @" }],
            0,
            Position::new(0, 23),
        );
        let inserts: Vec<Option<&str>> = attributes.iter().map(|item| item.insert_text.as_deref()).collect();
        assert_eq!(
            inserts,
            [Some("delta"), Some("sync"), Some("batch"), Some("hot"), Some("cold"), Some("weight($1)")]
        );
    }

    #[test]
    fn after_a_functions_arguments_only_the_arrow_fits() {
        let complete = |text: &str, character: u32| {
            completions_unit(&[SourceFile { name: "A.courier", text }], 0, Position::new(0, character))
        };
        assert_eq!(labels(&complete("function Ask from Client { Q: u8 } ", 35)), ["->"]);
        assert_eq!(labels(&complete("function Ask from Client @hot { Q: u8 } ", 40)), ["->"]);
        let after_results = complete("function Ask from Client { Q: u8 } -> { A: u8 } ", 48);
        assert!(labels(&after_results).contains(&"event"), "a whole function is followed by a declaration");
    }

    #[test]
    fn inside_a_types_parentheses_its_arguments_fit() {
        let complete = |text: &str| {
            let end = text.len() as u32;
            completions_unit(&[SourceFile { name: "A.courier", text }], 0, Position::new(0, end))
        };
        let int = complete("event Hit from Server { A: int(");
        assert_eq!(labels(&int), ["0..100"]);
        assert_eq!(int[0].insert_text.as_deref(), Some("${1:0}..${2:100}"));
        assert_eq!(labels(&complete("event Hit from Server { A: float(")), ["0..100, 0.01"]);
        assert_eq!(labels(&complete("event Hit from Server { A: vector(")), ["-1024..1024, 0.01"]);
        assert_eq!(labels(&complete("event Hit from Server { A: vec2(")), ["-1024..1024, 0.01"]);
        assert_eq!(labels(&complete("event Hit from Server { A: string(")), ["..100"]);
        let classes = complete("event Hit from Server { A: Instance(Pa");
        assert!(labels(&classes).contains(&"Part") && labels(&classes).contains(&"Model"));
        assert!(complete("event Hit from Server { A: u8, B: Weapon(").is_empty(), "not a built-in type");
    }

    #[test]
    fn a_built_in_type_inserts_its_arguments() {
        let text = "event Hit from Server { A: ";
        let types = completions_unit(&[SourceFile { name: "A.courier", text }], 0, Position::new(0, text.len() as u32));
        let insert = |label: &str| {
            let item = types.iter().find(|item| item.label == label).expect("the type is offered");
            item.insert_text.clone().expect("an insert text")
        };
        assert_eq!(insert("bool"), "bool");
        assert_eq!(insert("u16"), "u16");
        assert_eq!(insert("cframe"), "cframe(${1:-1024}..${2:1024}, ${3:0.01}, ${4:0.5})");
        assert_eq!(insert("vector(min..max, step)"), "vector(${1:-1024}..${2:1024}, ${3:0.01})");
        assert_eq!(insert("unit"), "unit(${1:0.25})");
        assert_eq!(insert("map"), "map(${1:string}, ${2:u8}, ..${3:100})");
    }

    #[test]
    fn after_a_type_its_suffixes_fit_and_after_a_list_its_attributes() {
        let complete = |text: &str| {
            let end = text.len() as u32;
            completions_unit(&[SourceFile { name: "A.courier", text }], 0, Position::new(0, end))
        };
        assert_eq!(labels(&complete("event Hit from Server { A: u8 ")), ["?", "[..N]", "[N]", "[]"]);
        assert_eq!(labels(&complete("event Hit from Server { A: int(0..9) ")), ["?", "[..N]", "[N]", "[]"]);
        let list = complete("event Hit from Server { A: u8[..4] ");
        assert_eq!(labels(&list)[4..], ["@sorted", "@distinct", "@soa", "@view", "@aligned"]);
        assert_eq!(labels(&complete("event Hit from Server { A: f32 "))[4..], ["@finite"]);
        assert_eq!(labels(&complete("event Hit from Server { A: vec2 "))[4..], ["@finite"]);
        assert_eq!(labels(&complete("event Hit from Server { A: vector(0..9, 1) ")).len(), 4, "a quantized vector");
        assert_eq!(
            labels(&complete("event Hit from Server { A: string[..4]? ")),
            ["@sorted", "@distinct", "@soa", "@view", "@aligned", "@utf8"],
            "optional list gets attributes without invalid ? or []"
        );
        assert!(complete("event Hit from Server { A: u8? ").is_empty(), "bare optional takes no ? or []");
        assert!(complete("event Hit from Server { A: u8, ").is_empty(), "a new field's name");
    }

    #[test]
    fn a_typed_width_is_offered_with_its_doc() {
        let text = "event Hit from Server { A: u12";
        let items = completions_unit(&[SourceFile { name: "A.courier", text }], 0, Position::new(0, 30));
        let u12 = items.iter().find(|item| item.label == "u12").expect("the typed width");
        let Some(Documentation::MarkupContent(doc)) = &u12.documentation else { panic!("a doc") };
        assert!(doc.value.starts_with("`u12`: a whole number from 0 to 4095"), "{}", doc.value);
        assert!(!labels(&items).contains(&"u13"), "only the width typed");
        let text = "event Hit from Server { A: u33";
        let items = completions_unit(&[SourceFile { name: "A.courier", text }], 0, Position::new(0, 30));
        assert!(!labels(&items).contains(&"u33"), "a width the compiler refuses");
    }
}
