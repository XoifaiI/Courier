//! The errors the editor marks: the compiler's first error in a unit, placed in the file and at the
//! token it is about.

use courier_compiler::layout::{self, LayoutFailure, PathStep};
use courier_compiler::schema::{SchemaFailure, SourceFile, SpannedToken, parse_unit};
use lsp_types::{Diagnostic, DiagnosticSeverity, Range};

use crate::declarations::{declared_kind, is_field_name};
use crate::source::{FileTokens, lsp_range, token_range, token_width, tokenize_unit};

/// The first error in a unit, placed in the file it is in.
struct FileError {
    file: usize,
    range: Range,
    message: String,
}

impl FileError {
    /// An error with no place to point at, shown at the top of the first file.
    fn at_top(message: String) -> FileError {
        FileError { file: 0, range: Range::default(), message }
    }
}

/// A token of a unit: the index of its file, and its index among that file's tokens.
struct UnitToken {
    file: usize,
    index: usize,
}

/// The first declaration called `name`.
fn find_declaration(tokens: &[FileTokens], name: &str) -> Option<UnitToken> {
    for (file, file_tokens) in tokens.iter().enumerate() {
        for (index, SpannedToken { token, .. }) in file_tokens.iter().enumerate().skip(1) {
            if token.word() == Some(name) && declared_kind(file_tokens, index).is_some() {
                return Some(UnitToken { file, index });
            }
        }
    }
    None
}

/// A layout error, placed where its path points: the declaration it names, then each field name
/// in turn. Each field is looked for after the last one found, and one that is not found is
/// skipped. A path whose declaration is not found points at the top of the first file.
fn layout_error(files: &[SourceFile], tokens: &[FileTokens], failure: &LayoutFailure) -> FileError {
    let message = failure.to_string();
    let mut steps = failure.path.iter();
    let Some(PathStep::Name(declared_name)) = steps.next() else { return FileError::at_top(message) };
    let Some(UnitToken { file, index: mut found }) = find_declaration(tokens, declared_name) else {
        return FileError::at_top(message);
    };
    let tokens = &tokens[file];
    for step in steps {
        let PathStep::Name(step) = step else { continue };
        let field = (found + 1..tokens.len().saturating_sub(1))
            .find(|&index| tokens[index].token.word() == Some(step) && is_field_name(tokens, index));
        if let Some(field) = field {
            found = field;
        }
    }
    let spanned = &tokens[found];
    FileError { file, range: lsp_range(files[file].text, spanned.span, token_width(spanned)), message }
}

/// A schema error, placed in its file at the token it is about.
fn schema_error(files: &[SourceFile], tokens: &[FileTokens], failure: &SchemaFailure) -> FileError {
    let message = failure.error.to_string();
    let file = failure.span.file as usize;
    let (Some(source), Some(file_tokens)) = (files.get(file), tokens.get(file)) else {
        return FileError::at_top(message);
    };
    FileError { file, range: token_range(source.text, file_tokens, failure.span), message }
}

/// The unit's first error: the compiler's, placed in its file at the token it is about.
fn first_error(files: &[SourceFile]) -> Option<FileError> {
    let tokens = tokenize_unit(files);
    let schema = match parse_unit(files) {
        Ok(schema) => schema,
        Err(failure) => return Some(schema_error(files, &tokens, &failure)),
    };
    layout::layout(&schema).err().map(|failure| layout_error(files, &tokens, &failure))
}

/// The errors of each file of a unit, in the order the files were given. The compiler stops at the
/// first error, so at most one file gets one. An empty unit still gets one list.
pub fn diagnose_unit(files: &[SourceFile]) -> Vec<Vec<Diagnostic>> {
    let mut diagnostics = vec![Vec::new(); files.len().max(1)];
    let Some(error) = first_error(files) else { return diagnostics };
    diagnostics[error.file].push(Diagnostic {
        range: error.range,
        severity: Some(DiagnosticSeverity::ERROR),
        source: Some("courier".into()),
        message: error.message,
        ..Diagnostic::default()
    });
    diagnostics
}

#[cfg(test)]
mod tests {
    use lsp_types::Position;

    use super::*;
    use crate::hover_unit;

    #[test]
    fn a_folder_is_read_as_one() {
        let files = [
            SourceFile { name: "A.courier", text: "event Hit from Server { W: Weapon }" },
            SourceFile { name: "B.courier", text: "enum Weapon { Sword, Bow }" },
        ];
        assert!(diagnose_unit(&files).iter().all(Vec::is_empty));
        let hovered = hover_unit(&files, 0, Position { line: 0, character: 28 }).expect("a hover on Weapon");
        let lsp_types::HoverContents::Markup(shown) = hovered.contents else { panic!("markdown") };
        assert!(shown.value.starts_with("**Weapon**"));
        let files = [
            SourceFile { name: "A.courier", text: "event Hit from Server { W: Weapon }" },
            SourceFile { name: "B.courier", text: "enum Weapon {}" },
        ];
        let found = diagnose_unit(&files);
        assert!(found[0].is_empty());
        assert_eq!(found[1][0].range.start, Position { line: 0, character: 5 });
    }
}
