//! What the editor marks: every error in a unit (`recovery`), each placed in the file and at the
//! token it is about, and the warnings (`warnings`) of the part of it that lays out.

use courier_compiler::layout::{self, LayoutFailure, PathStep};
use courier_compiler::schema::{SchemaFailure, SourceFile, parse_unit};
use lsp_types::{Diagnostic, DiagnosticSeverity, Range};

use crate::declarations::{UnitToken, declared_name_token, is_field_name};
use crate::recovery::{UnitError, recover};
use crate::source::{FileTokens, lsp_range, token_range, token_width, tokenize_unit};
use crate::warnings::warnings;

/// An error or warning, placed in the file it is in.
pub(crate) struct Finding {
    pub(crate) file: usize,
    pub(crate) range: Range,
    pub(crate) message: String,
    pub(crate) severity: DiagnosticSeverity,
}

impl Finding {
    fn error(file: usize, range: Range, message: String) -> Finding {
        Finding { file, range, message, severity: DiagnosticSeverity::ERROR }
    }

    /// An error with no place to point at, shown at the top of the first file.
    fn at_top(message: String) -> Finding {
        Finding::error(0, Range::default(), message)
    }
}

/// A layout error, placed where its path points: the declaration it names, then each field name
/// in turn. Each field is looked for after the last one found, and one that is not found is
/// skipped. A path whose declaration is not found points at the top of the first file.
fn layout_error(files: &[SourceFile], tokens: &[FileTokens], failure: &LayoutFailure) -> Finding {
    let message = failure.to_string();
    let mut steps = failure.path.iter();
    let Some(PathStep::Name(declared_name)) = steps.next() else { return Finding::at_top(message) };
    let Some(UnitToken { file, index: mut found }) = declared_name_token(tokens, declared_name) else {
        return Finding::at_top(message);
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
    Finding::error(file, lsp_range(files[file].text, spanned.span, token_width(spanned)), message)
}

/// A schema error, placed in its file at the token it is about.
fn schema_error(files: &[SourceFile], tokens: &[FileTokens], failure: &SchemaFailure) -> Finding {
    let message = failure.error.to_string();
    let file = failure.span.file as usize;
    let (Some(source), Some(file_tokens)) = (files.get(file), tokens.get(file)) else {
        return Finding::at_top(message);
    };
    Finding::error(file, token_range(source.text, file_tokens, failure.span), message)
}

/// The unit's errors, each placed in its file at the token it is about, then the warnings of the
/// part of it that lays out.
fn findings(files: &[SourceFile]) -> Vec<Finding> {
    let tokens = tokenize_unit(files);
    let recovered = recover(files);
    let mut found: Vec<Finding> = recovered
        .errors
        .iter()
        .map(|error| match error {
            UnitError::Schema(failure) => schema_error(files, &tokens, failure),
            UnitError::Layout(failure) => layout_error(files, &tokens, failure),
        })
        .collect();
    if recovered.lays_out
        && let Ok(schema) = parse_unit(&recovered.files(files))
        && let Ok(layout) = layout::layout(&schema)
    {
        found.extend(warnings(&tokens, &schema, &layout).into_iter().map(|warning| {
            let UnitToken { file, index } = warning.at;
            let spanned = &tokens[file][index];
            Finding {
                file,
                range: lsp_range(files[file].text, spanned.span, token_width(spanned)),
                message: warning.message,
                severity: DiagnosticSeverity::WARNING,
            }
        }));
    }
    found
}

/// The errors and warnings of each file of a unit, in the order the files were given. An empty
/// unit still gets one list.
pub fn diagnose_unit(files: &[SourceFile]) -> Vec<Vec<Diagnostic>> {
    let mut diagnostics = vec![Vec::new(); files.len().max(1)];
    for found in findings(files) {
        diagnostics[found.file].push(Diagnostic {
            range: found.range,
            severity: Some(found.severity),
            source: Some("courier".into()),
            message: found.message,
            ..Diagnostic::default()
        });
    }
    diagnostics
}

#[cfg(test)]
mod tests {
    use lsp_types::Position;

    use super::*;

    #[test]
    fn a_folder_is_read_as_one() {
        let files = [
            SourceFile { name: "A.courier", text: "event Hit from Server { W: Weapon }" },
            SourceFile { name: "B.courier", text: "enum Weapon { Sword, Bow }" },
        ];
        assert!(diagnose_unit(&files).iter().all(Vec::is_empty));
        let files = [
            SourceFile { name: "A.courier", text: "event Hit from Server { W: Weapon }" },
            SourceFile { name: "B.courier", text: "enum Weapon {}" },
        ];
        let found = diagnose_unit(&files);
        assert!(found[0].is_empty());
        assert_eq!(found[1][0].range.start, Position { line: 0, character: 5 });
    }

    #[test]
    fn every_error_is_marked_and_the_rest_still_warns() {
        let files = [
            SourceFile {
                name: "A.courier",
                text: "struct S { X: Missing }
event Big from Server unreliable { B: buffer(..2000) }",
            },
            SourceFile {
                name: "B.courier",
                text: "enum E {}
event Uses from Server { V: S }",
            },
        ];
        let found: Vec<Vec<(u32, Option<DiagnosticSeverity>)>> = diagnose_unit(&files)
            .into_iter()
            .map(|file| file.into_iter().map(|diagnostic| (diagnostic.range.start.line, diagnostic.severity)).collect())
            .collect();
        let (error, warning) = (Some(DiagnosticSeverity::ERROR), Some(DiagnosticSeverity::WARNING));
        assert_eq!(
            found,
            [vec![(0, error), (1, warning)], vec![(0, error)]],
            "Uses breaks only on S, so it is not marked"
        );
    }
}
