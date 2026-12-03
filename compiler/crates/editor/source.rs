//! Where things are in a schema's text: converting between LSP positions and compiler spans, and
//! finding the token at a place.
//!
//! LSP positions count lines from zero and columns in UTF-16 units. The compiler's spans count
//! lines from one and columns in bytes from one.

use courier_compiler::Span;
use courier_compiler::schema::{Token, tokenize_file};
use lsp_types::{Position, Range};

/// One file's tokens, each with where it starts.
pub(crate) type FileTokens<'s> = Vec<(Token<'s>, Span)>;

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

/// How many columns `token` takes in the source. A text token counts its quotes; a number is
/// measured as Rust prints it, which can differ from how it was written.
pub(crate) fn token_width(token: &Token) -> u32 {
    match token {
        Token::Name(name) => name.len() as u32,
        Token::Keyword(keyword) => keyword.text().len() as u32,
        Token::Text(text) => text.len() as u32 + 2,
        Token::Symbol(symbol) => symbol.len() as u32,
        Token::Number(number) => number.to_string().len() as u32,
        Token::End => 1,
    }
}

/// The range of `length` columns from `span`, on its line.
pub(crate) fn lsp_range(text: &str, span: Span, length: u32) -> Range {
    let start = lsp_position(text, span);
    let end = lsp_position(text, Span { column: span.column + length, ..span });
    Range { start, end }
}

/// The range of the token that starts at `span`, or of one column when no token starts there.
pub(crate) fn token_range(text: &str, tokens: &[(Token, Span)], span: Span) -> Range {
    let length = tokens.iter().find(|(_, start)| *start == span).map_or(1, |(token, _)| token_width(token));
    lsp_range(text, span, length)
}

/// The index of the token under `span`.
pub(crate) fn token_at(tokens: &[(Token, Span)], span: Span) -> Option<usize> {
    tokens.iter().position(|(token, start)| {
        start.line == span.line && start.column <= span.column && span.column < start.column + token_width(token)
    })
}

/// The index of the name, or keyword read as a name, under `position` or just before it, so a
/// cursor at the end of a word finds the word.
pub(crate) fn name_at(text: &str, tokens: &[(Token, Span)], position: Position) -> Option<usize> {
    let span = span_at(text, position);
    tokens.iter().position(|(token, start)| {
        token.word().is_some()
            && start.line == span.line
            && start.column <= span.column
            && span.column <= start.column + token_width(token)
    })
}

/// Each file's tokens, with spans naming the file by its index. A file that does not tokenize has
/// none.
pub(crate) fn tokenize_unit<'s>(files: &[(&str, &'s str)]) -> Vec<FileTokens<'s>> {
    files.iter().enumerate().map(|(index, (_, text))| tokenize_file(text, index as u32).unwrap_or_default()).collect()
}

#[cfg(test)]
mod tests {
    use courier_compiler::schema::tokenize;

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
        assert_eq!(tokens[found].0, Token::Name("Hit"));
        assert_eq!(token_at(&tokens, span_at(HIT, after_hit)), None, "the cursor is on the space");
    }

    #[test]
    fn a_token_covers_its_whole_text() {
        let tokens = tokenize(HIT).expect("the schema tokenizes");
        let damage = Span { file: 0, line: 1, column: 25 };
        assert_eq!(token_range(HIT, &tokens, damage), Range::new(Position::new(0, 24), Position::new(0, 30)));
        assert_eq!(token_width(&Token::Text("ab")), 4, "a text token counts its quotes");
    }
}
