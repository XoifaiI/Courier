//! Quick fixes for the compiler errors that have an obvious edit (`fixes` lists them). The fix is
//! worked out again from the unit when the editor asks, so a diagnostic carries nothing for it.

use courier_compiler::Span;
use courier_compiler::schema::{
    AttributeName, AttributePlace, BuiltInType, DeclarationKind, Keyword, SchemaError, SizedInt, SourceFile,
    SpannedToken, Token,
};
use lsp_types::{
    CodeAction, CodeActionKind, DocumentChanges, OneOf, OptionalVersionedTextDocumentIdentifier, Range,
    TextDocumentEdit, TextEdit, Uri, WorkspaceEdit,
};

use crate::declarations::declarations;
use crate::recovery::{UnitError, recover};
use crate::source::{lsp_position, token_at, token_range, token_width, tokenize_unit};

/// A name this far or nearer from a misspelling, in letters added, removed or changed, is offered
/// in its place.
const MAX_DISTANCE: usize = 2;

/// The most names offered for one misspelt type, nearest first.
const MOST_SUGGESTED_NAMES: usize = 3;

/// One fix: what the editor lists, and the edits to the file.
struct Fix {
    title: String,
    edits: Vec<TextEdit>,
}

/// The file with the error, its tokens, and the index of the token the error is at.
struct Place<'t, 's> {
    text: &'s str,
    tokens: &'t [SpannedToken<'s>],
    index: usize,
}

impl Place<'_, '_> {
    /// The end of the token at `index`.
    fn end_of(&self, index: usize) -> lsp_types::Position {
        let spanned = &self.tokens[index];
        lsp_position(self.text, Span { column: spanned.span.column + token_width(spanned), ..spanned.span })
    }

    /// The source text of the tokens from `first` to `last`, when they are on one line.
    fn source(&self, first: usize, last: usize) -> Option<&str> {
        let (start, end) = (self.tokens[first].span, self.tokens[last].span);
        if start.line != end.line {
            return None;
        }
        let line = self.text.lines().nth(start.line as usize - 1)?;
        line.get(start.column as usize - 1..(end.column + token_width(&self.tokens[last])) as usize - 1)
    }

    /// Replaces the token at `index` with `new_text`.
    fn replace(&self, index: usize, new_text: String) -> TextEdit {
        TextEdit { range: token_range(self.text, self.tokens, self.tokens[index].span), new_text }
    }

    /// Removes the tokens from `first` to `last` and the space before them on their line.
    fn remove(&self, first: usize, last: usize) -> TextEdit {
        let start = match first.checked_sub(1) {
            Some(before) if self.tokens[before].span.line == self.tokens[first].span.line => self.end_of(before),
            _ => lsp_position(self.text, self.tokens[first].span),
        };
        TextEdit { range: Range { start, end: self.end_of(last) }, new_text: String::new() }
    }

    /// The index of the last token of the attribute whose `@` is at `at`: its name, or the `)`
    /// that closes its arguments.
    fn attribute_end(&self, at: usize) -> usize {
        let name = at + 1;
        if self.tokens.get(name + 1).map(|spanned| spanned.token) != Some(Token::Symbol("(")) {
            return name;
        }
        (name + 1..self.tokens.len()).find(|&index| self.tokens[index].token == Token::Symbol(")")).unwrap_or(name)
    }

    /// The header range `[declaration_keyword, '{')` around `from`.
    fn header_range(&self, from: usize) -> Option<(usize, usize)> {
        let header_end = (from..self.tokens.len()).find(|&index| self.tokens[index].token == Token::Symbol("{"))?;
        let header_start = (0..from)
            .rev()
            .find(|&index| matches!(self.tokens[index].token, Token::Keyword(Keyword::Declaration(_))))?;
        Some((header_start, header_end))
    }

    fn header_kind(&self, from: usize) -> Option<DeclarationKind> {
        let (start, _) = self.header_range(from)?;
        match self.tokens[start].token {
            Token::Keyword(Keyword::Declaration(kind)) => Some(kind),
            _ => None,
        }
    }

    fn unreliable_near(&self, from: usize) -> Option<usize> {
        let (header_start, header_end) = self.header_range(from)?;
        (header_start..header_end).find(|&index| self.tokens[index].token == Token::Keyword(Keyword::Unreliable))
    }

    fn header_attribute_near(&self, from: usize, attribute: AttributeName) -> Option<usize> {
        let (header_start, header_end) = self.header_range(from)?;
        (header_start..header_end).find(|&index| {
            self.tokens[index].token == Token::Symbol("@")
                && self.tokens.get(index + 1).and_then(|next| next.token.word()) == Some(attribute.text())
        })
    }

    fn insert_before(&self, index: usize, new_text: String) -> TextEdit {
        let start = lsp_position(self.text, self.tokens[index].span);
        TextEdit { range: Range { start, end: start }, new_text }
    }
}

/// How many letters must be added, removed or changed to turn `from` into `to`, ignoring case.
fn distance(from: &str, to: &str) -> usize {
    let (from, to): (Vec<char>, Vec<char>) =
        (from.to_lowercase().chars().collect(), to.to_lowercase().chars().collect());
    let mut previous: Vec<usize> = (0..=to.len()).collect();
    for (row, &letter) in from.iter().enumerate() {
        let mut current = vec![row + 1; to.len() + 1];
        for (column, &other) in to.iter().enumerate() {
            let changed = previous[column] + usize::from(letter != other);
            current[column + 1] = changed.min(previous[column + 1] + 1).min(current[column] + 1);
        }
        previous = current;
    }
    previous[to.len()]
}

/// The candidates nearest `written`, nearest first, when any is within `MAX_DISTANCE` and nearer
/// than half its length.
fn nearest<'c>(written: &str, candidates: impl IntoIterator<Item = &'c str>) -> Vec<&'c str> {
    let mut near: Vec<(usize, &str)> = candidates
        .into_iter()
        .filter(|&candidate| candidate != written)
        .map(|candidate| (distance(written, candidate), candidate))
        .filter(|&(distance, _)| distance <= MAX_DISTANCE && distance * 2 < written.len())
        .collect();
    near.sort();
    near.dedup();
    let Some(&(best, _)) = near.first() else { return Vec::new() };
    near.into_iter().filter(|&(distance, _)| distance == best).map(|(_, candidate)| candidate).collect()
}

/// A fix that replaces the token at the error with each of `names`.
fn change_to(place: &Place, names: Vec<&str>) -> Vec<Fix> {
    let fix = |name: &str| Fix {
        title: format!("Change to `{name}`"),
        edits: vec![place.replace(place.index, name.to_string())],
    };
    names.into_iter().map(fix).collect()
}

/// A fix that removes the tokens from `first` to `last`.
fn remove(place: &Place, first: usize, last: usize) -> Option<Fix> {
    let shown = place.source(first, last)?;
    Some(Fix { title: format!("Remove `{shown}`"), edits: vec![place.remove(first, last)] })
}

/// A fix that swaps the two sides of the first `..` after the error, when the left one is larger.
fn swap_range(place: &Place) -> Option<Fix> {
    let tokens = place.tokens;
    let dots =
        (place.index..tokens.len().min(place.index + 4)).find(|&index| tokens[index].token == Token::Symbol(".."))?;
    let (Token::Number(min), Token::Number(max)) = (tokens.get(dots - 1)?.token, tokens.get(dots + 1)?.token) else {
        return None;
    };
    if min <= max {
        return None;
    }
    let (min_text, max_text) = (place.source(dots - 1, dots - 1)?, place.source(dots + 1, dots + 1)?);
    Some(Fix {
        title: format!("Swap to `{max_text}..{min_text}`"),
        edits: vec![place.replace(dots - 1, max_text.to_string()), place.replace(dots + 1, min_text.to_string())],
    })
}

/// The fixes for `error` at `place`. `unit_tokens` holds every file's tokens, for the names the
/// unit declares.
fn fixes<'s>(error: &SchemaError, place: &Place<'_, 's>, unit_tokens: &[Vec<SpannedToken<'s>>]) -> Vec<Fix> {
    let tokens = place.tokens;
    let at = place.index;
    let is_symbol = |index: usize, symbol: &'static str| {
        tokens.get(index).is_some_and(|spanned| spanned.token == Token::Symbol(symbol))
    };
    match error {
        SchemaError::UnknownType(name) => {
            let mut candidates: Vec<&str> =
                unit_tokens.iter().flat_map(|file| declarations(file)).map(|declared| declared.name).collect();
            candidates.extend(BuiltInType::ALL.map(BuiltInType::text));
            let mut names = nearest(name, candidates);
            // A sized int written in capitals, such as `U8`.
            let lower = name.to_lowercase();
            if names.is_empty() && SizedInt::parse(&lower).is_some_and(SizedInt::is_supported) {
                return change_to(place, vec![&lower]);
            }
            names.truncate(MOST_SUGGESTED_NAMES);
            change_to(place, names)
        }
        SchemaError::UnknownAttribute { name, place: attribute_place } if is_symbol(at, "@") => {
            let is_function =
                *attribute_place == AttributePlace::Event && place.header_kind(at) == Some(DeclarationKind::Function);
            let allowed = AttributeName::ALL.into_iter().filter(|attribute| {
                attribute.place() == *attribute_place
                    && (!is_function
                        || !matches!(attribute, AttributeName::Delta | AttributeName::Sync | AttributeName::Batch))
            });
            let names = nearest(name, allowed.map(AttributeName::text).collect::<Vec<_>>());
            let name_place = Place { index: at + 1, ..*place };
            change_to(&name_place, names)
        }
        SchemaError::OptionalTwice if is_symbol(at, "?") => remove(place, at, at).into_iter().collect(),
        SchemaError::OptionalElements if at > 0 && is_symbol(at - 1, "?") => {
            remove(place, at - 1, at - 1).into_iter().collect()
        }
        SchemaError::OptionalMapValues => {
            // The `?` at the map's own depth after its first `,`: the value's.
            let mut depth = 0usize;
            let mut after_key = false;
            for (index, spanned) in tokens.iter().enumerate().skip(at + 1) {
                match spanned.token {
                    Token::Symbol("(" | "[") => depth += 1,
                    Token::Symbol(")" | "]") if depth <= 1 => break,
                    Token::Symbol(")" | "]") => depth -= 1,
                    Token::Symbol(",") if depth == 1 => after_key = true,
                    Token::Symbol("?") if depth == 1 && after_key => {
                        return remove(place, index, index).into_iter().collect();
                    }
                    _ => {}
                }
            }
            Vec::new()
        }
        SchemaError::DeltaUnreliable if is_symbol(at, "@") => {
            let unreliable = place.unreliable_near(at).and_then(|index| remove(place, index, index));
            [remove(place, at, at + 1), unreliable].into_iter().flatten().collect()
        }
        SchemaError::BatchDelta if is_symbol(at, "@") => {
            let delta = place
                .header_attribute_near(at, AttributeName::Delta)
                .and_then(|index| remove(place, index, place.attribute_end(index)));
            [remove(place, at, place.attribute_end(at)), delta].into_iter().flatten().collect()
        }
        SchemaError::DeepWithoutSoa if is_symbol(at, "@") => {
            let add_soa =
                Fix { title: "Add `@soa`".to_string(), edits: vec![place.insert_before(at, "@soa ".to_string())] };
            [Some(add_soa), remove(place, at, place.attribute_end(at))].into_iter().flatten().collect()
        }
        SchemaError::DeltaFunction
        | SchemaError::SyncFunction
        | SchemaError::BatchFunction
        | SchemaError::WeightTwice
        | SchemaError::ViewPlace
        | SchemaError::ViewWith
        | SchemaError::AlignedWith
        | SchemaError::CheckedView
        | SchemaError::ListAttribute(_)
        | SchemaError::Utf8Values
        | SchemaError::FiniteValues
        | SchemaError::Repeated { kind: "attribute", .. }
            if is_symbol(at, "@") =>
        {
            remove(place, at, place.attribute_end(at)).into_iter().collect()
        }
        SchemaError::UnreliableInstances(_) => {
            place.unreliable_near(at).and_then(|index| remove(place, index, index)).into_iter().collect()
        }
        SchemaError::IntWidth(_) => match tokens[at].token.word().and_then(|word| word.chars().next()) {
            Some(sign @ ('u' | 'i')) => {
                let widest = SizedInt { is_signed: sign == 'i', width: SizedInt::MAX_WIDTH }.to_string();
                change_to(place, vec![&widest])
            }
            _ => Vec::new(),
        },
        SchemaError::KeywordField(name) => {
            let mut letters = name.chars();
            let capital: String =
                letters.next().map(|first| first.to_uppercase().chain(letters).collect()).unwrap_or_default();
            change_to(place, vec![&capital])
        }
        SchemaError::IntRange { .. } | SchemaError::Size { .. } | SchemaError::QuantizedRange { .. } => {
            swap_range(place).into_iter().collect()
        }
        _ => Vec::new(),
    }
}

/// Whether two ranges share a position.
fn overlaps(first: Range, second: Range) -> bool {
    first.start <= second.end && second.start <= first.end
}

/// The quick fixes for the unit's errors in the current file, whose URI is `uri`, whose ranges
/// meet `range`.
pub fn code_actions_unit(files: &[SourceFile], uri: &Uri, current: usize, range: Range) -> Vec<CodeAction> {
    let Some(text) = files.get(current).map(|file| file.text) else { return Vec::new() };
    let unit_tokens = tokenize_unit(files);
    let tokens = &unit_tokens[current];
    let mut found = Vec::new();
    for error in recover(files).errors {
        let UnitError::Schema(failure) = error else { continue };
        let span = failure.span;
        if span.file as usize != current || !overlaps(token_range(text, tokens, span), range) {
            continue;
        }
        let Some(index) = token_at(tokens, span) else { continue };
        found.extend(fixes(&failure.error, &Place { text, tokens, index }, &unit_tokens));
    }
    let only = found.len() == 1;
    found
        .into_iter()
        .map(|fix| CodeAction {
            title: fix.title,
            kind: Some(CodeActionKind::QUICKFIX),
            edit: Some(WorkspaceEdit {
                document_changes: Some(DocumentChanges::Edits(vec![TextDocumentEdit {
                    text_document: OptionalVersionedTextDocumentIdentifier { uri: uri.clone(), version: None },
                    edits: fix.edits.into_iter().map(OneOf::Left).collect(),
                }])),
                ..WorkspaceEdit::default()
            }),
            is_preferred: Some(only),
            ..CodeAction::default()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use courier_compiler::schema::parse_unit;

    use lsp_types::Position;

    use super::*;

    /// `text` with `edits` made, for a text of one line.
    fn edited(text: &str, edits: &[TextEdit]) -> String {
        let mut edits = edits.to_vec();
        edits.sort_by_key(|edit| std::cmp::Reverse(edit.range.start.character));
        let mut result = text.to_string();
        for edit in edits {
            result
                .replace_range(edit.range.start.character as usize..edit.range.end.character as usize, &edit.new_text);
        }
        result
    }

    /// Each fix offered for the error of the one file `text`, by title, with the text it makes.
    fn fixed(text: &str) -> Vec<(String, String)> {
        let uri = Uri::from_str("file:///A.courier").expect("a uri");
        let whole = Range::new(Position::new(0, 0), Position::new(0, text.len() as u32));
        let actions = code_actions_unit(&[SourceFile { name: "A.courier", text }], &uri, 0, whole);
        actions
            .into_iter()
            .map(|action| {
                let Some(DocumentChanges::Edits(documents)) = action.edit.and_then(|edit| edit.document_changes) else {
                    panic!("edits to documents")
                };
                let [document] = &documents[..] else { panic!("edits to one document") };
                assert_eq!(document.text_document.uri, uri);
                let edits: Vec<TextEdit> = document
                    .edits
                    .iter()
                    .map(|edit| match edit {
                        OneOf::Left(edit) => edit.clone(),
                        OneOf::Right(annotated) => annotated.text_edit.clone(),
                    })
                    .collect();
                (action.title, edited(text, &edits))
            })
            .collect()
    }

    /// The one fix offered for `text`, which must make it parse.
    fn only_fix(text: &str) -> (String, String) {
        let [fix] = &fixed(text)[..] else { panic!("one fix for {text}: {:?}", fixed(text)) };
        let parsed = parse_unit(&[SourceFile { name: "A.courier", text: &fix.1 }]);
        assert!(parsed.is_ok(), "{} parses: {:?}", fix.1, parsed.err());
        fix.clone()
    }

    #[test]
    fn a_misspelt_name_changes_to_the_nearest_one() {
        let fixes = [
            (
                "event A from Server { X: Weapn } enum Weapon { Sword }",
                "Change to `Weapon`",
                "event A from Server { X: Weapon } enum Weapon { Sword }",
            ),
            ("event A from Server { X: strng }", "Change to `string`", "event A from Server { X: string }"),
            ("event A from Server { X: U8 }", "Change to `u8`", "event A from Server { X: u8 }"),
            ("event A from Server { X: u8[] @sortd }", "Change to `sorted`", "event A from Server { X: u8[] @sorted }"),
            ("event A from Server @hott { X: u8 }", "Change to `hot`", "event A from Server @hot { X: u8 }"),
        ];
        for (text, title, result) in fixes {
            assert_eq!(only_fix(text), (title.to_string(), result.to_string()), "{text}");
        }
        assert!(fixed("event A from Server { X: Zebra }").is_empty(), "nothing near");
    }

    #[test]
    fn what_cannot_be_written_there_is_removed() {
        let fixes = [
            ("event A from Server { X: u8?? }", "Remove `?`", "event A from Server { X: u8? }"),
            ("event A from Server { X: u8?[] }", "Remove `?`", "event A from Server { X: u8[] }"),
            ("event A from Server { X: map(u8, u8?) }", "Remove `?`", "event A from Server { X: map(u8, u8) }"),
            (
                "event A from Server { X: map(float(0..1, 0.5), u8?, ..4) }",
                "Remove `?`",
                "event A from Server { X: map(float(0..1, 0.5), u8, ..4) }",
            ),
            (
                "function A from Server @delta { X: u8 } -> { Y: u8 }",
                "Remove `@delta`",
                "function A from Server { X: u8 } -> { Y: u8 }",
            ),
            (
                "function A from Server @sync { X: u8 } -> { Y: u8 }",
                "Remove `@sync`",
                "function A from Server { X: u8 } -> { Y: u8 }",
            ),
            (
                "function A from Server @batch { X: u8 } -> { Y: u8 }",
                "Remove `@batch`",
                "function A from Server { X: u8 } -> { Y: u8 }",
            ),
            ("struct S { X: u8[..4] @view }", "Remove `@view`", "struct S { X: u8[..4] }"),
            (
                "event A from Server { X: u8[..4] @sorted @aligned }",
                "Remove `@aligned`",
                "event A from Server { X: u8[..4] @sorted }",
            ),
            (
                "event A from Server { X: f32[..4] @view @finite }",
                "Remove `@view`",
                "event A from Server { X: f32[..4] @finite }",
            ),
            ("event A from Server { X: u8 @sorted }", "Remove `@sorted`", "event A from Server { X: u8 }"),
            ("event A from Server { X: u8 @utf8 }", "Remove `@utf8`", "event A from Server { X: u8 }"),
            ("event A from Server { X: u8 @finite }", "Remove `@finite`", "event A from Server { X: u8 }"),
            ("event A from Server @hot @hot { X: u8 }", "Remove `@hot`", "event A from Server @hot { X: u8 }"),
            (
                "event A from Server unreliable { X: Instance }",
                "Remove `unreliable`",
                "event A from Server { X: Instance }",
            ),
            ("event A from Server @hot @cold { X: u8 }", "Remove `@cold`", "event A from Server @hot { X: u8 }"),
            (
                "event A from Server @hot @weight(2) { X: u8 }",
                "Remove `@weight(2)`",
                "event A from Server @hot { X: u8 }",
            ),
        ];
        for (text, title, result) in fixes {
            assert_eq!(only_fix(text), (title.to_string(), result.to_string()), "{text}");
        }
        let both = fixed("event A from Server unreliable @delta { X: u8 }");
        let titles: Vec<&str> = both.iter().map(|(title, _)| title.as_str()).collect();
        assert_eq!(titles, ["Remove `@delta`", "Remove `unreliable`"]);
        assert_eq!(both[1].1, "event A from Server @delta { X: u8 }");

        let batch_delta = fixed("event A from Server @delta @batch { X: u8 }");
        assert_eq!(
            batch_delta,
            [
                ("Remove `@batch`".to_string(), "event A from Server @delta { X: u8 }".to_string()),
                ("Remove `@delta`".to_string(), "event A from Server @batch { X: u8 }".to_string()),
            ]
        );

        let deep = fixed("struct P { X: u8 } event A from Server { Ps: P[..4] @deep }");
        assert_eq!(
            deep,
            [
                (
                    "Add `@soa`".to_string(),
                    "struct P { X: u8 } event A from Server { Ps: P[..4] @soa @deep }".to_string()
                ),
                ("Remove `@deep`".to_string(), "struct P { X: u8 } event A from Server { Ps: P[..4] }".to_string()),
            ]
        );
        assert!(
            fixed("function A from Server @batc { X: u8 } -> { Y: u8 }").is_empty(),
            "function ignores event-only typos"
        );
    }

    #[test]
    fn a_width_a_keyword_field_and_a_backwards_range_are_put_right() {
        let fixes = [
            ("event A from Server { X: u40 }", "Change to `u32`", "event A from Server { X: u32 }"),
            ("event A from Server { X: i33 }", "Change to `i32`", "event A from Server { X: i32 }"),
            ("event A from Server { end: u8 }", "Change to `End`", "event A from Server { End: u8 }"),
            ("event A from Server { X: int(9..-2) }", "Swap to `-2..9`", "event A from Server { X: int(-2..9) }"),
            ("event A from Server { X: string(9..2) }", "Swap to `2..9`", "event A from Server { X: string(2..9) }"),
            (
                "event A from Server { X: float(1..0, 0.5) }",
                "Swap to `0..1`",
                "event A from Server { X: float(0..1, 0.5) }",
            ),
        ];
        for (text, title, result) in fixes {
            assert_eq!(only_fix(text), (title.to_string(), result.to_string()), "{text}");
        }
    }

    #[test]
    fn a_fix_is_offered_only_where_the_error_is() {
        let text = "event A from Server { X: U8 }\nevent B from Server { Y: u8 }";
        let uri = Uri::from_str("file:///A.courier").expect("a uri");
        let files = [SourceFile { name: "A.courier", text }];
        let elsewhere = Range::new(Position::new(1, 3), Position::new(1, 3));
        assert!(code_actions_unit(&files, &uri, 0, elsewhere).is_empty());
        let on = Range::new(Position::new(0, 26), Position::new(0, 26));
        assert_eq!(code_actions_unit(&files, &uri, 0, on).len(), 1);
    }
}
