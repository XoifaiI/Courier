//! Splits schema text into tokens, each with the line and column it starts at. `--` starts a
//! comment that runs to the end of the line. Columns count bytes, from 1.

use super::keyword::Keyword;
use super::{SchemaError, SchemaFailure, Span};

/// One piece of schema text.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Token<'s> {
    /// A word of letters, digits and `_` that does not start with a digit, and is not a keyword.
    Name(&'s str),
    /// A word that is a keyword. It may still be read as a name (`Token::word`).
    Keyword(Keyword),
    /// A decimal number, which may start with `-` and have a fraction. It has no exponent.
    Number(f64),
    /// One of `SYMBOLS`.
    Symbol(&'static str),
    /// The end of the file. Always the last token, and only there.
    End,
}

impl<'s> Token<'s> {
    /// The token as an error message shows it.
    pub fn describe(&self) -> String {
        match self {
            Token::Name(name) => format!("\"{name}\""),
            Token::Keyword(keyword) => format!("\"{keyword}\""),
            Token::Number(number) => number.to_string(),
            Token::Symbol(symbol) => format!("\"{symbol}\""),
            Token::End => "end of file".to_string(),
        }
    }

    /// The text of a name or a keyword, which is what the grammar reads where it expects a name.
    /// `None` for any other token.
    pub fn word(&self) -> Option<&'s str> {
        match *self {
            Token::Name(name) => Some(name),
            Token::Keyword(keyword) => Some(keyword.text()),
            Token::Number(_) | Token::Symbol(_) | Token::End => None,
        }
    }
}

/// A token, where it starts, and how many bytes of the source it takes (none for the end).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpannedToken<'s> {
    pub token: Token<'s>,
    pub span: Span,
    pub length: u32,
}

/// Tried before numbers, so `->` is not read as a minus sign.
const SYMBOLS: [&str; 12] = ["..", "->", "{", "}", "(", ")", "[", "]", ":", ",", "?", "@"];

/// Tokenizes one file, whose spans name file 0.
pub fn tokenize(source: &str) -> Result<Vec<SpannedToken<'_>>, SchemaFailure> {
    tokenize_file(source, 0)
}

/// Tokenizes the text of one file of a unit; its spans name it by `file`.
///
/// # Errors
///
/// A character no token starts with, or a number that does not parse (a lone `-`).
pub fn tokenize_file(source: &str, file: u32) -> Result<Vec<SpannedToken<'_>>, SchemaFailure> {
    let bytes = source.as_bytes();
    // About one token per four bytes.
    let mut tokens = Vec::with_capacity(source.len() / 4);
    let mut index = 0;
    let mut line = 1;
    let mut line_start = 0;
    let span_at =
        |index: usize, line: u32, line_start: usize| Span { file, line, column: (index - line_start + 1) as u32 };

    while index < bytes.len() {
        let span = span_at(index, line, line_start);
        let byte = bytes[index];
        let rest = &source[index..];

        if byte == b'\n' {
            line += 1;
            index += 1;
            line_start = index;
        } else if byte.is_ascii_whitespace() {
            index += 1;
        } else if rest.starts_with("--") {
            index += rest.find('\n').unwrap_or(rest.len());
        } else if let Some(symbol) = SYMBOLS.iter().find(|symbol| rest.starts_with(**symbol)) {
            tokens.push(SpannedToken { token: Token::Symbol(symbol), span, length: symbol.len() as u32 });
            index += symbol.len();
        } else if starts_word(byte) {
            let length = rest.bytes().take_while(|byte| continues_word(*byte)).count();
            let word = &rest[..length];
            let token = match Keyword::from_text(word) {
                Some(keyword) => Token::Keyword(keyword),
                None => Token::Name(word),
            };
            tokens.push(SpannedToken { token, span, length: length as u32 });
            index += length;
        } else if byte.is_ascii_digit() || byte == b'-' {
            let length = number_length(rest.as_bytes());
            let text = &rest[..length];
            let number = text.parse().map_err(|_| SchemaError::NotANumber(text.to_string()).at(span))?;
            tokens.push(SpannedToken { token: Token::Number(number), span, length: length as u32 });
            index += length;
        } else {
            let character = rest.chars().next().expect("`rest` is not empty while `index` is inside `source`");
            return Err(SchemaError::UnexpectedCharacter(character).at(span));
        }
    }
    tokens.push(SpannedToken { token: Token::End, span: span_at(index, line, line_start), length: 0 });
    Ok(tokens)
}

/// Whether `text` is one whole word, which the lexer reads as a name or a keyword.
pub fn is_word(text: &str) -> bool {
    text.bytes().next().is_some_and(starts_word) && text.bytes().all(continues_word)
}

/// Whether a word may start with `byte`: an ASCII letter or `_`.
fn starts_word(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_'
}

/// Whether a word may go on with `byte`: an ASCII letter, digit or `_`.
fn continues_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// The length of the number at the start of `bytes`, whose first byte is a digit or `-`. A `.`
/// belongs to the number only when a digit follows it, so `1..5` reads as `1`, `..`, `5`.
fn number_length(bytes: &[u8]) -> usize {
    let digits_end = |from: usize| from + bytes[from..].iter().take_while(|byte| byte.is_ascii_digit()).count();
    let whole_end = digits_end(1);
    let has_fraction = bytes.get(whole_end) == Some(&b'.') && bytes.get(whole_end + 1).is_some_and(u8::is_ascii_digit);
    if has_fraction { digits_end(whole_end + 1) } else { whole_end }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(source: &str) -> Vec<Token<'_>> {
        tokenize(source).expect("valid source").into_iter().map(|spanned| spanned.token).collect()
    }

    #[test]
    fn ranges_split_from_numbers() {
        assert_eq!(kinds("1..5"), [Token::Number(1.0), Token::Symbol(".."), Token::Number(5.0), Token::End]);
        assert_eq!(kinds("-0.25..2"), [Token::Number(-0.25), Token::Symbol(".."), Token::Number(2.0), Token::End]);
    }

    #[test]
    fn comments_run_to_the_end_of_the_line() {
        assert_eq!(kinds("a -- b c\nd"), [Token::Name("a"), Token::Name("d"), Token::End]);
    }

    #[test]
    fn spans_count_lines_and_columns_from_one() {
        let tokens = tokenize("a\n  b").expect("valid source");
        assert_eq!(tokens[1].span, Span { file: 0, line: 2, column: 3 });
    }

    #[test]
    fn keywords_are_told_from_names() {
        assert_eq!(kinds("from From"), [Token::Keyword(Keyword::From), Token::Name("From"), Token::End]);
    }

    #[test]
    fn a_stray_character_is_refused() {
        assert!(matches!(tokenize("a $"), Err(SchemaFailure { error: SchemaError::UnexpectedCharacter('$'), .. })));
    }
}
