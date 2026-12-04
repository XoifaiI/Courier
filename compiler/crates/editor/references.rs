//! Where names are declared and used, across the files of a unit: go to definition, find
//! references and rename. A field name stands for itself alone; any other name is followed to
//! its declaration and every type that uses it.

use courier_compiler::Error;
use courier_compiler::Span;
use courier_compiler::schema::{SourceFile, SpannedToken, parse_unit, tokenize, tokenize_file};
use lsp_types::{
    AnnotatedTextEdit, DocumentChanges, GotoDefinitionResponse, Location, OneOf,
    OptionalVersionedTextDocumentIdentifier, Position, TextDocumentEdit, TextEdit, Uri, WorkspaceEdit,
};

use crate::declarations::{declarations, declared_kind, enclosing_field, is_field_name};
use crate::source::{lsp_range, name_at, span_at, token_at, tokenize_unit};

const NOT_RENAMEABLE: &str = "only a field or an enum, struct, union, event or function of this folder can be renamed";

/// Where a name appears: the index of its file in the unit, and its span there.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Occurrence {
    file: usize,
    span: Span,
}

/// The name at the cursor and every place a rename of it changes.
enum RenameTargets<'s> {
    /// A field's name, which stands for itself alone.
    Field { name: &'s str, occurrence: Occurrence },
    /// Any other name: every place in the unit that declares it or uses it as a type.
    Type { name: &'s str, occurrences: Vec<Occurrence> },
}

impl<'s> RenameTargets<'s> {
    fn name(&self) -> &'s str {
        match self {
            RenameTargets::Field { name, .. } | RenameTargets::Type { name, .. } => name,
        }
    }

    fn occurrences(&self) -> &[Occurrence] {
        match self {
            RenameTargets::Field { occurrence, .. } => std::slice::from_ref(occurrence),
            RenameTargets::Type { occurrences, .. } => occurrences,
        }
    }
}

/// Where the name at `position` is declared, in whichever file of the unit declares it. `uris`
/// holds each file's URI, in the order of `files`. A field name stands for itself, so it has none.
pub fn definition_unit(
    files: &[SourceFile],
    uris: &[Uri],
    current: usize,
    position: Position,
) -> Option<GotoDefinitionResponse> {
    let text = files.get(current)?.text;
    let tokens = tokenize(text).ok()?;
    let index = token_at(&tokens, span_at(text, position))?;
    if is_field_name(&tokens, index) {
        return None;
    }
    let name = tokens[index].token.word()?;
    for (file, file_tokens) in tokenize_unit(files).iter().enumerate() {
        for declaration in declarations(file_tokens) {
            if declaration.name != name {
                continue;
            }
            let range = lsp_range(files[file].text, declaration.span, name.len() as u32);
            return Some(GotoDefinitionResponse::Scalar(Location { uri: uris.get(file)?.clone(), range }));
        }
    }
    None
}

/// Every place in the unit that declares `name` or uses it as a type, leaving out field names.
fn type_occurrences(files: &[SourceFile], name: &str) -> Vec<Occurrence> {
    let mut occurrences = Vec::new();
    for (file, tokens) in tokenize_unit(files).iter().enumerate() {
        for (index, SpannedToken { token, span }) in tokens.iter().enumerate() {
            if token.word() != Some(name) {
                continue;
            }
            let is_declaration = declared_kind(tokens, index).is_some();
            let is_type = !is_field_name(tokens, index) && enclosing_field(tokens, index).is_some();
            if is_declaration || is_type {
                occurrences.push(Occurrence { file, span: *span });
            }
        }
    }
    occurrences
}

/// The name at `position` and the places that change with it. A field name is only the place it
/// is. Any other name must be at a declaration or a type a field uses, and then every such place
/// in the unit is given.
fn rename_targets<'s>(files: &[SourceFile<'s>], current: usize, position: Position) -> Option<RenameTargets<'s>> {
    let text = files.get(current)?.text;
    let tokens = tokenize_file(text, current as u32).ok()?;
    let index = name_at(text, &tokens, position)?;
    let SpannedToken { token, span } = tokens[index];
    let name = token.word()?;
    let here = Occurrence { file: current, span };
    if is_field_name(&tokens, index) {
        return Some(RenameTargets::Field { name, occurrence: here });
    }
    let occurrences = type_occurrences(files, name);
    occurrences.contains(&here).then_some(RenameTargets::Type { name, occurrences })
}

/// Every place the name at `position` appears, as a rename would change it. `uris` holds each
/// file's URI, in the order of `files`.
pub fn references_unit(files: &[SourceFile], uris: &[Uri], current: usize, position: Position) -> Vec<Location> {
    let Some(targets) = rename_targets(files, current, position) else { return Vec::new() };
    let length = targets.name().len() as u32;
    let mut locations = Vec::new();
    for occurrence in targets.occurrences() {
        let Some(uri) = uris.get(occurrence.file) else { continue };
        let range = lsp_range(files[occurrence.file].text, occurrence.span, length);
        locations.push(Location { uri: uri.clone(), range });
    }
    locations
}

/// Whether a file of the unit declares `name`.
fn is_declared(files: &[SourceFile], name: &str) -> bool {
    for tokens in tokenize_unit(files) {
        if declarations(&tokens).iter().any(|declaration| declaration.name == name) {
            return true;
        }
    }
    false
}

/// Whether `name` can be given to a field or declaration: a letter, then letters, digits and `_`,
/// all ASCII.
fn is_valid_name(name: &str) -> bool {
    name.bytes().next().is_some_and(|byte| byte.is_ascii_alphabetic())
        && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

/// `text` with the `old_len` bytes at each span replaced by `new_text`.
fn replace_spans(text: &str, spans: &[Span], old_len: usize, new_text: &str) -> String {
    let line_starts: Vec<usize> =
        std::iter::once(0).chain(text.match_indices('\n').map(|(index, _)| index + 1)).collect();
    let mut offsets: Vec<usize> = spans
        .iter()
        .filter_map(|span| line_starts.get(span.line as usize - 1).map(|start| start + span.column as usize - 1))
        .collect();
    offsets.sort_unstable();
    let mut replaced = text.to_string();
    // From the end, so each replacement leaves the offsets before it where they were.
    for offset in offsets.into_iter().rev() {
        replaced.replace_range(offset..offset + old_len, new_text);
    }
    replaced
}

/// Refuses a rename that would stop a unit that parses now from parsing.
fn check_rename_parses(files: &[SourceFile], targets: &RenameTargets, new_name: &str) -> Result<(), String> {
    if parse_unit(files).is_err() {
        return Ok(());
    }
    let mut renamed_texts: Vec<String> = Vec::with_capacity(files.len());
    for (file, source) in files.iter().enumerate() {
        let spans: Vec<Span> = targets
            .occurrences()
            .iter()
            .filter(|occurrence| occurrence.file == file)
            .map(|occurrence| occurrence.span)
            .collect();
        renamed_texts.push(replace_spans(source.text, &spans, targets.name().len(), new_name));
    }
    let renamed_files: Vec<SourceFile> =
        files.iter().zip(&renamed_texts).map(|(source, text)| SourceFile::new(source.name, text)).collect();
    let Err(error) = parse_unit(&renamed_files) else { return Ok(()) };
    let problem = match error {
        Error::Schema(_, problem) => problem.to_string(),
        other @ (Error::Layout { .. } | Error::TooManyLocals { .. } | Error::FunctionTooLarge { .. }) => {
            other.to_string()
        }
    };
    Err(format!("renaming \"{}\" to \"{new_name}\" would break the schema: {problem}", targets.name()))
}

/// The edits that rename every occurrence, grouped by file.
fn rename_edit(files: &[SourceFile], uris: &[Uri], targets: &RenameTargets, new_name: &str) -> WorkspaceEdit {
    let length = targets.name().len() as u32;
    let mut documents: Vec<TextDocumentEdit> = Vec::new();
    for (file, uri) in uris.iter().enumerate().take(files.len()) {
        let edits: Vec<OneOf<TextEdit, AnnotatedTextEdit>> = targets
            .occurrences()
            .iter()
            .filter(|occurrence| occurrence.file == file)
            .map(|occurrence| {
                let range = lsp_range(files[file].text, occurrence.span, length);
                OneOf::Left(TextEdit { range, new_text: new_name.to_string() })
            })
            .collect();
        if !edits.is_empty() {
            let text_document = OptionalVersionedTextDocumentIdentifier { uri: uri.clone(), version: None };
            documents.push(TextDocumentEdit { text_document, edits });
        }
    }
    WorkspaceEdit { document_changes: Some(DocumentChanges::Edits(documents)), ..WorkspaceEdit::default() }
}

/// What renaming the name at `position` to `new_name` changes: every place `references_unit`
/// gives. `uris` holds each file's URI, in the order of `files`.
///
/// # Errors
///
/// A message for the user when the name is not one that can be renamed (a built-in type, or one
/// no file of the unit declares), `new_name` is not a valid name, or the unit parses now but would
/// not after the rename.
pub fn rename_unit(
    files: &[SourceFile],
    uris: &[Uri],
    current: usize,
    position: Position,
    new_name: &str,
) -> Result<WorkspaceEdit, String> {
    let targets = rename_targets(files, current, position).ok_or(NOT_RENAMEABLE)?;
    if let RenameTargets::Type { name, .. } = &targets
        && !is_declared(files, name)
    {
        return Err(NOT_RENAMEABLE.to_string());
    }
    if !is_valid_name(new_name) {
        return Err(format!("\"{new_name}\" is not a name; use letters, digits and _, starting with a letter"));
    }
    check_rename_parses(files, &targets, new_name)?;
    Ok(rename_edit(files, uris, &targets, new_name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renaming_a_type_follows_it_across_files() {
        let files = [
            SourceFile::new("A.courier", "event Hit from Server { W: Weapon, L: Weapon[..2] }"),
            SourceFile::new("B.courier", "enum Weapon { Sword, Bow }\nunion U { Weapon, Other { Weapon: u8 } }"),
        ];
        let uris: Vec<Uri> = ["file:///a.courier", "file:///b.courier"].map(|uri| uri.parse().expect("a uri")).to_vec();
        assert_eq!(references_unit(&files, &uris, 1, Position::new(0, 6)).len(), 3);
        let counts = |edit: WorkspaceEdit| match edit.document_changes {
            Some(DocumentChanges::Edits(documents)) => documents.iter().map(|document| document.edits.len()).collect(),
            _ => Vec::new(),
        };
        let rename = |position: Position, new_name: &str| rename_unit(&files, &uris, 0, position, new_name);
        assert_eq!(counts(rename(Position::new(0, 28), "Arm").expect("a valid rename")), [2, 1]);
        assert!(rename(Position::new(0, 28), "Hit").is_err());
        assert!(rename(Position::new(0, 28), "1x").is_err());
        assert_eq!(counts(rename(Position::new(0, 24), "Main").expect("a field rename")), [1]);
        assert!(rename_unit(&files, &uris, 1, Position::new(0, 16), "X").is_err());
    }

    #[test]
    fn a_type_that_appears_once_is_renamed_only_when_declared() {
        let files = [SourceFile::new("A.courier", "event Hit from Server { W: u8, X: Missing }")];
        let uris: Vec<Uri> = vec!["file:///a.courier".parse().expect("a uri")];
        let rename = |character: u32| rename_unit(&files, &uris, 0, Position::new(0, character), "Byte").err();
        assert_eq!(rename(27).as_deref(), Some(NOT_RENAMEABLE), "u8 is built in");
        assert_eq!(rename(36).as_deref(), Some(NOT_RENAMEABLE), "Missing is declared nowhere");
        assert_eq!(rename(24), None, "a field is renamed where it is");
    }

    #[test]
    fn a_field_name_goes_nowhere_even_when_a_type_has_its_name() {
        let files = [SourceFile::new("A.courier", "struct Weapon { X: u8 }\nevent Hit from Server { Weapon: Weapon }")];
        let uris: Vec<Uri> = vec!["file:///a.courier".parse().expect("a uri")];
        assert_eq!(definition_unit(&files, &uris, 0, Position::new(1, 25)), None, "the field");
        assert!(definition_unit(&files, &uris, 0, Position::new(1, 33)).is_some(), "the type after it");
    }
}
