//! Error recovery: every error of a unit, and the part of it that still parses and lays out. The
//! compiler stops at its first error, so the unit is compiled again with the declaration that
//! error is in blanked out, until it compiles. Blanking keeps every line and column, so the spans
//! of what is left, and of each error, are those of the files as written. A declaration whose only
//! error is a type that was blanked out is blanked too, without an error of its own: the error is
//! the blanked type's.
//!
//! What hover, inlay hints and warnings show comes from what is left, so a declaration that is
//! fine keeps them while another is wrong.

use std::collections::HashSet;

use courier_compiler::Span;
use courier_compiler::layout::{self, LayoutFailure, PathStep};
use courier_compiler::schema::{
    Keyword, SchemaError, SchemaFailure, SourceFile, Token, parse_unit, replying_function, tokenize_file,
};

use crate::declarations::declared_kind;
use crate::source::LineStarts;

/// One error the compiler found.
pub(crate) enum UnitError {
    Schema(SchemaFailure),
    Layout(LayoutFailure),
}

/// A unit's errors, and its files with the declarations they are in blanked out.
pub(crate) struct Recovered {
    pub(crate) errors: Vec<UnitError>,
    texts: Vec<String>,
    /// Whether what is left lays out. It parses, unless an error could not be put in a
    /// declaration, which leaves nothing.
    pub(crate) lays_out: bool,
}

impl Recovered {
    /// The unit's files with the broken declarations blanked out, named as `files` are.
    pub(crate) fn files<'r>(&'r self, files: &[SourceFile<'r>]) -> Vec<SourceFile<'r>> {
        named_like(files, &self.texts)
    }
}

/// `texts` as files named as `files` are.
fn named_like<'t>(files: &[SourceFile<'t>], texts: &'t [String]) -> Vec<SourceFile<'t>> {
    files.iter().zip(texts).map(|(file, text)| SourceFile { name: file.name, text }).collect()
}

/// A declaration as written: its file, the byte range from its keyword to the end of its last
/// token, and its name.
struct Chunk {
    file: usize,
    start: usize,
    end: usize,
    name: Option<String>,
}

/// Each file's declarations, by their keywords at the top level. Tokens before a file's first
/// declaration are a chunk of their own, with no name.
fn chunks(texts: &[String]) -> Vec<Chunk> {
    let mut found = Vec::new();
    for (file, text) in texts.iter().enumerate() {
        let Ok(tokens) = tokenize_file(text, file as u32) else { continue };
        let lines = LineStarts::new(text);
        let mut depth = 0usize;
        let mut starts = Vec::new();
        for (index, spanned) in tokens.iter().enumerate() {
            match spanned.token {
                Token::Symbol("{") => depth += 1,
                Token::Symbol("}") => depth = depth.saturating_sub(1),
                // A keyword that is itself a declaration's name, as in `event union`, starts none.
                Token::Keyword(Keyword::Declaration(_)) if depth == 0 && declared_kind(&tokens, index).is_none() => {
                    starts.push(index);
                }
                _ => {}
            }
        }
        let last = tokens.len().saturating_sub(1);
        if starts.first().is_some_and(|&first| first > 0) || (starts.is_empty() && last > 0) {
            starts.insert(0, 0);
        }
        for (position, &start) in starts.iter().enumerate() {
            let end_token = starts.get(position + 1).map_or(last, |&next| next);
            // The end of the token before the next chunk, or the end of the file.
            let end = match end_token.checked_sub(1).filter(|&before| before >= start && end_token != last) {
                Some(before) => lines.offset(tokens[before].span) + tokens[before].length as usize,
                None => text.len(),
            };
            let name = tokens
                .get(start + 1)
                .filter(|_| matches!(tokens[start].token, Token::Keyword(Keyword::Declaration(_))))
                .and_then(|next| next.token.word())
                .map(str::to_string);
            found.push(Chunk { file, start: lines.offset(tokens[start].span), end, name });
        }
    }
    found
}

/// Turns the bytes of `text` from `start` to `end` to spaces, keeping its line breaks, and says
/// whether any was not blank already.
fn blank(text: &mut String, start: usize, end: usize) -> bool {
    if text[start..end].chars().all(char::is_whitespace) {
        return false;
    }
    let blanked: String = text[start..end]
        .chars()
        .map(|character| if character == '\n' || character == '\r' { character } else { ' ' })
        .collect();
    // A multi-byte character becomes one space: pad to keep the bytes after it in place.
    let padded = format!("{blanked:<width$}", width = end - start);
    text.replace_range(start..end, &padded);
    true
}

/// The chunk a schema error at `span` is in: the last that starts at or before it in its file.
fn chunk_at(chunks: &[Chunk], texts: &[String], span: Span) -> Option<usize> {
    let file = span.file as usize;
    let at = LineStarts::new(texts.get(file)?).offset(span);
    chunks.iter().rposition(|chunk| chunk.file == file && chunk.start <= at)
}

/// The chunk that declares `name`, or the function whose reply event it names.
fn chunk_named(chunks: &[Chunk], name: &str) -> Option<usize> {
    let declares = |wanted: &str| chunks.iter().position(|chunk| chunk.name.as_deref() == Some(wanted));
    declares(name).or_else(|| declares(replying_function(name)?))
}

/// A unit being recovered: its texts as blanked so far, the errors found, and the names of the
/// declarations blanked.
struct Recovering {
    texts: Vec<String>,
    errors: Vec<UnitError>,
    blanked_names: HashSet<String>,
}

impl Recovering {
    /// Blanks the declaration a layout error names. Says whether anything was blanked.
    fn blank_for_layout(&mut self, failure: LayoutFailure) -> bool {
        let all = chunks(&self.texts);
        let found = failure.path.first().and_then(|step| match step {
            PathStep::Name(name) => chunk_named(&all, name),
            PathStep::Item => None,
        });
        self.errors.push(UnitError::Layout(failure));
        found.is_some_and(|found| self.blank_chunk(&all[found]))
    }

    /// Blanks the declaration a schema error is in, or the character it is about when the file
    /// does not tokenize. An unknown type that names a declaration blanked before is no error of
    /// its own. Says whether anything was blanked.
    fn blank_for_schema(&mut self, failure: SchemaFailure) -> bool {
        let span = failure.span;
        if let SchemaError::UnexpectedCharacter(character) = failure.error {
            // The file does not tokenize, so it has no chunks: blank the character alone.
            let text = &mut self.texts[span.file as usize];
            let start = LineStarts::new(text).offset(span);
            self.errors.push(UnitError::Schema(failure));
            return blank(text, start, (start + character.len_utf8()).min(text.len()));
        }
        let all = chunks(&self.texts);
        let found = chunk_at(&all, &self.texts, span);
        let follows_blanked =
            matches!(&failure.error, SchemaError::UnknownType(name) if self.blanked_names.contains(name));
        if found.is_none() || !follows_blanked {
            self.errors.push(UnitError::Schema(failure));
        }
        found.is_some_and(|found| self.blank_chunk(&all[found]))
    }

    /// Blanks `chunk`, keeping its name. Says whether it was not blank already.
    fn blank_chunk(&mut self, chunk: &Chunk) -> bool {
        if let Some(name) = &chunk.name {
            self.blanked_names.insert(name.clone());
        }
        blank(&mut self.texts[chunk.file], chunk.start, chunk.end)
    }
}

/// Every error of the unit, found by compiling it again with each broken declaration blanked out.
pub(crate) fn recover(files: &[SourceFile]) -> Recovered {
    let texts = files.iter().map(|file| file.text.to_string()).collect();
    let mut state = Recovering { texts, errors: Vec::new(), blanked_names: HashSet::new() };
    // Each round blanks a chunk or a character, or stops, so the rounds end.
    let lays_out = loop {
        let blanked = match parse_unit(&named_like(files, &state.texts)) {
            Ok(schema) => match layout::layout(&schema) {
                Ok(_) => break true,
                Err(failure) => state.blank_for_layout(failure),
            },
            Err(failure) => state.blank_for_schema(failure),
        };
        if !blanked {
            break false;
        }
    };
    Recovered { errors: state.errors, texts: state.texts, lays_out }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each error recovering `text` finds, as `line:column message` for a schema error, what is
    /// left of it, and whether that lays out.
    fn messages(text: &str) -> (Vec<String>, String, bool) {
        let files = [SourceFile { name: "A.courier", text }];
        let recovered = recover(&files);
        let messages = recovered
            .errors
            .iter()
            .map(|error| match error {
                UnitError::Schema(failure) => {
                    format!("{}:{} {}", failure.span.line, failure.span.column, failure.error)
                }
                UnitError::Layout(failure) => failure.to_string(),
            })
            .collect();
        (messages, recovered.texts[0].clone(), recovered.lays_out)
    }

    #[test]
    fn each_declaration_is_a_chunk_and_junk_before_the_first_is_one_too() {
        let texts = ["x enum A { B }\nevent union from Server {}\nstruct S { X: u8 }".to_string()];
        let names: Vec<Option<String>> = chunks(&texts).into_iter().map(|chunk| chunk.name).collect();
        assert_eq!(names, [None, Some("A".into()), Some("union".into()), Some("S".into())]);
    }

    #[test]
    fn every_broken_declaration_is_found_and_the_rest_kept() {
        let text =
            "struct A { X: Missing }\nevent Fine from Server { Y: u8 }\nenum E { }\nevent Uses from Server { Z: A }";
        let (found, left, lays_out) = messages(text);
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found[0].starts_with("1:15 unknown type \"Missing\""), "{found:?}");
        assert!(found[1].starts_with("3:6 an enum needs at least one value"), "{found:?}");
        assert!(lays_out);
        assert_eq!(left.lines().nth(1), Some("event Fine from Server { Y: u8 }"), "a fine declaration is kept");
        assert!(
            left.lines().nth(3).is_some_and(|line| line.trim().is_empty()),
            "Uses only breaks on A, so it goes silently"
        );
        assert_eq!(left.len(), text.len(), "blanking keeps every byte's place");
    }

    #[test]
    fn a_character_that_does_not_tokenize_is_blanked_and_a_layout_error_found_after() {
        let (found, left, lays_out) =
            messages("event A from Server { X: u8 } $\nevent B from Server unreliable { I: Instance }");
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found[0].contains("unexpected character '$'"), "{found:?}");
        assert!(found[1].contains("cannot carry Instances"), "{found:?}");
        assert!(lays_out);
        assert!(left.starts_with("event A from Server { X: u8 }  \n"));
    }

    #[test]
    fn a_layout_error_in_a_reply_blanks_its_function() {
        let text =
            "enum One { A }\nfunction Ask from Client {} -> { M: map(One, One) }\nevent Fine from Server { X: u8 }";
        let (found, left, lays_out) = messages(text);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("a map entry must carry at least one bit"), "{found:?}");
        assert!(lays_out);
        assert!(left.lines().nth(1).is_some_and(|line| line.trim().is_empty()), "{left}");
        assert_eq!(left.lines().nth(2), Some("event Fine from Server { X: u8 }"));
    }

    #[test]
    fn a_unit_with_no_error_is_kept_whole() {
        let text = "event A from Server { X: u8 }";
        let (found, left, lays_out) = messages(text);
        assert!(found.is_empty() && lays_out);
        assert_eq!(left, text);
    }
}
