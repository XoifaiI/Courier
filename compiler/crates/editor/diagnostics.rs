//! The errors the editor marks: the compiler's first error in a unit, placed in the file and at the
//! token it is about.

use courier_compiler::Error;
use courier_compiler::layout;
use courier_compiler::schema::{SourceFile, SpannedToken, parse_unit};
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
    /// An error the compiler gives no place for, shown at the top of the first file.
    fn unplaced(error: Error) -> FileError {
        FileError { file: 0, range: Range::default(), message: error.to_string() }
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

/// A layout error, placed where its path points. The path is a declaration's name, then field
/// names, joined by `.`, with `[]` steps for an array's items. Each field is looked for after the
/// last one found, and one that is not found is skipped. A path whose declaration is not found
/// points at the top of the first file.
fn layout_error(files: &[SourceFile], tokens: &[FileTokens], path: &str, message: String) -> FileError {
    let declared_name = path.split('.').next().unwrap_or(path);
    let Some(UnitToken { file, index: mut found }) = find_declaration(tokens, declared_name) else {
        return FileError { file: 0, range: Range::default(), message };
    };
    let tokens = &tokens[file];
    for step in path.split('.').skip(1).filter(|step| *step != "[]") {
        let field = (found + 1..tokens.len().saturating_sub(1))
            .find(|&index| tokens[index].token.word() == Some(step) && is_field_name(tokens, index));
        if let Some(field) = field {
            found = field;
        }
    }
    let SpannedToken { token, span } = &tokens[found];
    FileError { file, range: lsp_range(files[file].text, *span, token_width(token)), message }
}

/// The unit's first error: the compiler's, placed in its file at the token it is about.
fn first_error(files: &[SourceFile]) -> Option<FileError> {
    let tokens = tokenize_unit(files);
    let schema = match parse_unit(files) {
        Ok(schema) => schema,
        Err(Error::Schema(span, problem)) => {
            let file = (span.file as usize).min(files.len().saturating_sub(1));
            let range =
                files.get(file).map_or_else(Range::default, |source| token_range(source.text, &tokens[file], span));
            return Some(FileError { file, range, message: problem.to_string() });
        }
        Err(other @ (Error::Layout { .. } | Error::TooManyLocals { .. } | Error::FunctionTooLarge { .. })) => {
            return Some(FileError::unplaced(other));
        }
    };
    match layout::layout(&schema) {
        Ok(_) => None,
        Err(Error::Layout { path, problem }) => Some(layout_error(files, &tokens, &path, format!("{path}: {problem}"))),
        Err(other @ (Error::Schema(..) | Error::TooManyLocals { .. } | Error::FunctionTooLarge { .. })) => {
            Some(FileError::unplaced(other))
        }
    }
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
            SourceFile::new("A.courier", "event Hit from Server { W: Weapon }"),
            SourceFile::new("B.courier", "enum Weapon { Sword, Bow }"),
        ];
        assert!(diagnose_unit(&files).iter().all(Vec::is_empty));
        let hovered = hover_unit(&files, 0, Position { line: 0, character: 28 }).expect("a hover on Weapon");
        let lsp_types::HoverContents::Markup(shown) = hovered.contents else { panic!("markdown") };
        assert!(shown.value.starts_with("**Weapon**"));
        let files = [
            SourceFile::new("A.courier", "event Hit from Server { W: Weapon }"),
            SourceFile::new("B.courier", "enum Weapon { Sword }"),
        ];
        let found = diagnose_unit(&files);
        assert!(found[0].is_empty());
        assert_eq!(found[1][0].range.start, Position { line: 0, character: 5 });
    }
}
