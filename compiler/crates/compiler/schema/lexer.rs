//! Splits schema text into tokens, each with the line and column it starts at. `--` starts a
//! comment that runs to the end of the line. Columns count bytes from the start of the line.

use super::keyword::Keyword;
use crate::error::{SchemaError, Span};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Token<'s> {
    /// A word of letters, digits and `_` that does not start with a digit, and is not a keyword.
    Name(&'s str),
    /// A word that is a keyword. It may still be read as a name (`Token::word`).
    Keyword(Keyword),
    /// A decimal number, which may start with `-` and have a fraction. It has no exponent.
    Number(f64),
    /// The text between two double quotes on one line, without them.
    Text(&'s str),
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
            Token::Text(text) => format!("\"{text}\""),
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
            Token::Number(_) | Token::Text(_) | Token::Symbol(_) | Token::End => None,
        }
    }
}

/// Tried before numbers, so `->` is not read as a minus sign.
const SYMBOLS: [&str; 13] = ["..", "->", "{", "}", "(", ")", "[", "]", ":", ",", "?", "=", "@"];

/// Tokenizes one file, whose spans name file 0.
pub fn tokenize(source: &str) -> Result<Vec<(Token<'_>, Span)>, (Span, SchemaError)> {
    tokenize_file(source, 0)
}

/// Tokenizes the text of one file of a unit; its spans name it by `file`.
///
/// # Errors
///
/// A character no token starts with, a number that does not parse (a lone `-`), or text with no
/// closing quote on its line.
pub fn tokenize_file(source: &str, file: u32) -> Result<Vec<(Token<'_>, Span)>, (Span, SchemaError)> {
    let bytes = source.as_bytes();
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
        } else if byte == b'"' {
            let text = &rest[1..];
            let length = match text.find(['"', '\n']) {
                Some(end) if text.as_bytes()[end] == b'"' => end,
                _ => return Err((span, SchemaError::UnterminatedText)),
            };
            tokens.push((Token::Text(&text[..length]), span));
            index += length + 2;
        } else if let Some(symbol) = SYMBOLS.iter().find(|symbol| rest.starts_with(**symbol)) {
            tokens.push((Token::Symbol(symbol), span));
            index += symbol.len();
        } else if byte.is_ascii_alphabetic() || byte == b'_' {
            let length = rest.bytes().take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_').count();
            let word = &rest[..length];
            let token = match Keyword::from_text(word) {
                Some(keyword) => Token::Keyword(keyword),
                None => Token::Name(word),
            };
            tokens.push((token, span));
            index += length;
        } else if byte.is_ascii_digit() || byte == b'-' {
            let length = number_length(rest.as_bytes());
            let text = &rest[..length];
            let number = text.parse().map_err(|_| (span, SchemaError::NotANumber(text.to_string())))?;
            tokens.push((Token::Number(number), span));
            index += length;
        } else {
            let character = rest.chars().next().expect("`rest` is not empty while `index` is inside `source`");
            return Err((span, SchemaError::UnexpectedCharacter(character)));
        }
    }
    tokens.push((Token::End, span_at(index, line, line_start)));
    Ok(tokens)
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
        tokenize(source).expect("valid source").into_iter().map(|(token, _)| token).collect()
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
        assert_eq!(tokens[1].1, Span { file: 0, line: 2, column: 3 });
    }

    #[test]
    fn text_runs_between_quotes() {
        assert_eq!(kinds("x = \"a.b\""), [Token::Name("x"), Token::Symbol("="), Token::Text("a.b"), Token::End]);
        assert!(matches!(tokenize("\"a\nb\""), Err((_, SchemaError::UnterminatedText))));
    }

    #[test]
    fn keywords_are_told_from_names() {
        assert_eq!(kinds("from From"), [Token::Keyword(Keyword::From), Token::Name("From"), Token::End]);
    }

    #[test]
    fn a_stray_character_is_refused() {
        assert!(matches!(tokenize("a $"), Err((_, SchemaError::UnexpectedCharacter('$')))));
    }
}
