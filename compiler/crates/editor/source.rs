//! Where things are in a schema's text: converting between LSP positions and compiler spans, and
//! finding the token at a place.
//!
//! LSP positions count lines from zero and columns in UTF-16 units. The compiler's spans count
//! lines from one and columns in bytes from one.

use courier_compiler::Span;
use courier_compiler::schema::{SourceFile, SpannedToken, tokenize_file};
use lsp_types::{Position, Range};

/// One file's tokens, each with where it starts.
pub(crate) type FileTokens<'s> = Vec<SpannedToken<'s>>;

/// The byte offset at which each line of a text starts, to turn spans into byte offsets.
pub(crate) struct LineStarts {
    starts: Vec<usize>,
    length: usize,
}

impl LineStarts {
    pub(crate) fn new(text: &str) -> LineStarts {
        let starts = std::iter::once(0).chain(text.match_indices('\n').map(|(index, _)| index + 1)).collect();
        LineStarts { starts, length: text.len() }
    }

    /// The byte offset of a span's line and column, or the end of the text for a span past it.
    pub(crate) fn offset(&self, span: Span) -> usize {
        let Some(&start) = self.starts.get(span.line as usize - 1) else { return self.length };
        (start + span.column as usize - 1).min(self.length)
    }
}

/// The LSP position of a compiler span in `text`.
pub(crate) fn lsp_position(text: &str, span: Span) -> Position {
    let line = text.lines().nth(span.line as usize - 1).unwrap_or("");
    let byte_column = (span.column as usize - 1).min(line.len());
    let character = line.get(..byte_column).map_or(byte_column, |before| before.encode_utf16().count());
    Position { line: span.line - 1, character: character as u32 }
}

/// The compiler span, in file 0, of an LSP position in `text`. A position past the end of its line
/// is the end of the line.
pub(crate) fn span_at(text: &str, position: Position) -> Span {
    let line = text.lines().nth(position.line as usize).unwrap_or("");
    let mut utf16_column = 0;
    let mut byte_column = line.len();
    for (index, character) in line.char_indices() {
        if utf16_column >= position.character as usize {
            byte_column = index;
            break;
        }
        utf16_column += character.len_utf16();
    }
    Span { file: 0, line: position.line + 1, column: byte_column as u32 + 1 }
}

/// How many columns `spanned` takes in the source: at least one, so the end of a file can be
/// pointed at.
pub(crate) fn token_width(spanned: &SpannedToken) -> u32 {
    spanned.length.max(1)
}

/// The range of `length` columns from `span`, on its line.
pub(crate) fn lsp_range(text: &str, span: Span, length: u32) -> Range {
    let start = lsp_position(text, span);
    let end = lsp_position(text, Span { column: span.column + length, ..span });
    Range { start, end }
}

/// The range of the token that starts at `span`, or of one column when no token starts there.
pub(crate) fn token_range(text: &str, tokens: &[SpannedToken], span: Span) -> Range {
    let length = tokens.iter().find(|spanned| spanned.span == span).map_or(1, token_width);
    lsp_range(text, span, length)
}

/// The index of the token under `span`.
pub(crate) fn token_at(tokens: &[SpannedToken], span: Span) -> Option<usize> {
    tokens.iter().position(|spanned| {
        let start = spanned.span;
        start.line == span.line && start.column <= span.column && span.column < start.column + token_width(spanned)
    })
}

/// The index of the name, or keyword read as a name, under `position` or just before it, so a
/// cursor at the end of a word finds the word.
pub(crate) fn name_at(text: &str, tokens: &[SpannedToken], position: Position) -> Option<usize> {
    let span = span_at(text, position);
    tokens.iter().position(|spanned| {
        let start = spanned.span;
        spanned.token.word().is_some()
            && start.line == span.line
            && start.column <= span.column
            && span.column <= start.column + token_width(spanned)
    })
}

/// Each file's tokens, with spans naming the file by its index. A file that does not tokenize has
/// none.
pub(crate) fn tokenize_unit<'s>(files: &[SourceFile<'s>]) -> Vec<FileTokens<'s>> {
    files.iter().enumerate().map(|(index, file)| tokenize_file(file.text, index as u32).unwrap_or_default()).collect()
}

#[cfg(test)]
mod tests {
    use courier_compiler::schema::{Token, tokenize};

    use super::*;

    const HIT: &str = "event Hit from Server { Damage: u8 }";

    #[test]
    fn a_position_counts_utf16_units_where_a_span_counts_bytes() {
        // The emoji is four bytes and two UTF-16 units, so `b` is byte column 6 and character 3.
        let text = "x\na😀b";
        let b = Span { file: 0, line: 2, column: 6 };
        assert_eq!(lsp_position(text, b), Position::new(1, 3));
        assert_eq!(span_at(text, Position::new(1, 3)), b);
    }

    #[test]
    fn a_position_past_the_end_of_its_line_is_the_end_of_the_line() {
        assert_eq!(span_at("ab\ncd", Position::new(0, 40)), Span { file: 0, line: 1, column: 3 });
    }

    #[test]
    fn a_cursor_just_after_a_word_finds_the_word_but_no_token() {
        let tokens = tokenize(HIT).expect("the schema tokenizes");
        let after_hit = Position::new(0, 9);
        let found = name_at(HIT, &tokens, after_hit).expect("the word before the cursor");
        assert_eq!(tokens[found].token, Token::Name("Hit"));
        assert_eq!(token_at(&tokens, span_at(HIT, after_hit)), None, "the cursor is on the space");
    }

    #[test]
    fn a_token_covers_its_whole_text() {
        let tokens = tokenize(HIT).expect("the schema tokenizes");
        let damage = Span { file: 0, line: 1, column: 25 };
        assert_eq!(token_range(HIT, &tokens, damage), Range::new(Position::new(0, 24), Position::new(0, 30)));
        let step = "float(0..1, 0.10)";
        let tokens = tokenize(step).expect("the type tokenizes");
        let tenth = Span { file: 0, line: 1, column: 13 };
        assert_eq!(token_range(step, &tokens, tenth), Range::new(Position::new(0, 12), Position::new(0, 16)));
    }
}
