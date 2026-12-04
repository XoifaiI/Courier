//! The errors the editor marks: the compiler's first error in a unit, placed in the file and at the
//! token it is about.

use courier_compiler::Error;
use courier_compiler::layout;
use courier_compiler::schema::parse_unit;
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

/// The file and token index of the first declaration called `name`.
fn find_declaration(tokens: &[FileTokens], name: &str) -> Option<(usize, usize)> {
    for (file, file_tokens) in tokens.iter().enumerate() {
        for (index, (token, _)) in file_tokens.iter().enumerate().skip(1) {
            if token.word() == Some(name) && declared_kind(file_tokens, index).is_some() {
                return Some((file, index));
            }
        }
    }
    None
}

/// The file and range a layout error's path points at. The path is a declaration's name, then
/// field names, joined by `.`, with `[]` steps for an array's items. Each field is looked for
/// after the last one found, and one that is not found is skipped. A path whose declaration is
/// not found points at the top of the first file.
fn layout_error_range(files: &[(&str, &str)], tokens: &[FileTokens], path: &str) -> (usize, Range) {
    let mut steps = path.split('.');
    let Some(declared_name) = steps.next() else { return (0, Range::default()) };
    let Some((file, mut found)) = find_declaration(tokens, declared_name) else { return (0, Range::default()) };
    let tokens = &tokens[file];
    for step in steps.filter(|step| *step != "[]") {
        let field = (found + 1..tokens.len().saturating_sub(1))
            .find(|&index| tokens[index].0.word() == Some(step) && is_field_name(tokens, index));
        if let Some(field) = field {
            found = field;
        }
    }
    let (token, span) = &tokens[found];
    (file, lsp_range(files[file].1, *span, token_width(token)))
}

fn first_error(files: &[(&str, &str)]) -> Option<FileError> {
    let tokens = tokenize_unit(files);
    let schema = match parse_unit(files) {
        Ok(schema) => schema,
        Err(Error::Schema(span, problem)) => {
            let file = (span.file as usize).min(files.len().saturating_sub(1));
            let range = files.get(file).map_or_else(Range::default, |(_, text)| token_range(text, &tokens[file], span));
            return Some(FileError { file, range, message: problem.to_string() });
        }
        Err(other @ (Error::Layout { .. } | Error::TooManyLocals { .. } | Error::FunctionTooLarge { .. })) => {
            return Some(FileError::unplaced(other));
        }
    };
    match layout::layout(&schema) {
        Ok(_) => None,
        Err(Error::Layout { path, problem }) => {
            let (file, range) = layout_error_range(files, &tokens, &path);
            Some(FileError { file, range, message: format!("{path}: {problem}") })
        }
        Err(other @ (Error::Schema(..) | Error::TooManyLocals { .. } | Error::FunctionTooLarge { .. })) => {
            Some(FileError::unplaced(other))
        }
    }
}

/// The errors of each file of a unit, in the order the files were given. The compiler stops at the
/// first error, so at most one file gets one. An empty unit still gets one list.
pub fn diagnose_unit(files: &[(&str, &str)]) -> Vec<Vec<Diagnostic>> {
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
        let files = [("A.courier", "event Hit from Server { W: Weapon }"), ("B.courier", "enum Weapon { Sword, Bow }")];
        assert!(diagnose_unit(&files).iter().all(Vec::is_empty));
        let hovered = hover_unit(&files, 0, Position { line: 0, character: 28 }).expect("a hover on Weapon");
        let lsp_types::HoverContents::Markup(shown) = hovered.contents else { panic!("markdown") };
        assert!(shown.value.starts_with("**Weapon**"));
        let files = [("A.courier", "event Hit from Server { W: Weapon }"), ("B.courier", "enum Weapon { Sword }")];
        let found = diagnose_unit(&files);
        assert!(found[0].is_empty());
        assert_eq!(found[1][0].range.start, Position { line: 0, character: 5 });
    }
}
