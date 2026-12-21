//! Where names are declared and used, across the files of a unit: go to definition, find
//! references and rename. A field name, an enum's value and a union's variant each stand for
//! themselves alone; any other name is followed to its declaration and every type that uses it.

use courier_compiler::Span;
use courier_compiler::schema::{SourceFile, SpannedToken, is_word, parse_unit, tokenize, tokenize_file};
use lsp_types::{
    AnnotatedTextEdit, DocumentChanges, DocumentHighlight, DocumentHighlightKind, GotoDefinitionResponse, Location,
    OneOf, OptionalVersionedTextDocumentIdentifier, Position, Range, TextDocumentEdit, TextEdit, Uri, WorkspaceEdit,
};

use crate::declarations::{
    NameUse, declarations, declared_kind, enclosing_field, is_attribute_name, is_field_name, is_instance_class,
    name_use,
};
use crate::source::{LineStarts, lsp_range, name_at, span_at, token_at, token_range, tokenize_unit};

const NOT_RENAMEABLE: &str = "only a field, an enum's value, a union's variant or an enum, struct, union, event or function of this folder can be renamed";

/// Where a name appears: the index of its file in the unit, its span there, and whether it is
/// where its thing is declared rather than a use of it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Occurrence {
    file: usize,
    span: Span,
    declares: bool,
}

/// The name at the cursor and every place a rename of it changes.
enum RenameTargets<'s> {
    /// A field's name, an enum's value or a union's variant, which stands for itself alone.
    Alone { name: &'s str, occurrence: Occurrence },
    /// Any other name: every place in the unit that declares it or uses it as a type.
    Type { name: &'s str, occurrences: Vec<Occurrence> },
}

impl<'s> RenameTargets<'s> {
    fn name(&self) -> &'s str {
        match self {
            RenameTargets::Alone { name, .. } | RenameTargets::Type { name, .. } => name,
        }
    }

    fn occurrences(&self) -> &[Occurrence] {
        match self {
            RenameTargets::Alone { occurrence, .. } => std::slice::from_ref(occurrence),
            RenameTargets::Type { occurrences, .. } => occurrences,
        }
    }

    /// The places in the file with index `file`.
    fn in_file(&self, file: usize) -> impl Iterator<Item = &Occurrence> {
        self.occurrences().iter().filter(move |occurrence| occurrence.file == file)
    }
}

/// Where the name at `position` is declared, in whichever file of the unit declares it. `uris`
/// holds each file's URI, in the order of `files`. A field name stands for itself, so it has none;
/// an enum's value or a union's variant is declared where it is.
pub fn definition_unit(
    files: &[SourceFile],
    uris: &[Uri],
    current: usize,
    position: Position,
) -> Option<GotoDefinitionResponse> {
    let text = files.get(current)?.text;
    let tokens = tokenize(text).ok()?;
    let index = token_at(&tokens, span_at(text, position))?;
    if is_field_name(&tokens, index) || is_instance_class(&tokens, index) || is_attribute_name(&tokens, index) {
        return None;
    }
    let name = tokens[index].token.word()?;
    if let Some(NameUse::Member { .. }) = name_use(&tokens, index) {
        let range = token_range(text, &tokens, tokens[index].span);
        return Some(GotoDefinitionResponse::Scalar(Location { uri: uris.get(current)?.clone(), range }));
    }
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
        for (index, SpannedToken { token, span, .. }) in tokens.iter().enumerate() {
            if token.word() != Some(name) {
                continue;
            }
            let declares = declared_kind(tokens, index).is_some();
            let is_type = !is_field_name(tokens, index)
                && !is_instance_class(tokens, index)
                && !is_attribute_name(tokens, index)
                && enclosing_field(tokens, index).is_some();
            if declares || is_type {
                occurrences.push(Occurrence { file, span: *span, declares });
            }
        }
    }
    occurrences
}

/// The name at `position` and the places that change with it. A field name, an enum's value or a
/// union's variant is only the place it is. Any other name must be at a declaration or a type a field uses, and then every such place
/// in the unit is given.
fn rename_targets<'s>(files: &[SourceFile<'s>], current: usize, position: Position) -> Option<RenameTargets<'s>> {
    let text = files.get(current)?.text;
    let tokens = tokenize_file(text, current as u32).ok()?;
    let index = name_at(text, &tokens, position)?;
    let SpannedToken { token, span, .. } = tokens[index];
    let name = token.word()?;
    // A field's name, an enum's value or a union's variant is where it is declared.
    if is_field_name(&tokens, index) || matches!(name_use(&tokens, index), Some(NameUse::Member { .. })) {
        let occurrence = Occurrence { file: current, span, declares: true };
        return Some(RenameTargets::Alone { name, occurrence });
    }
    let occurrences = type_occurrences(files, name);
    let is_here = |occurrence: &Occurrence| occurrence.file == current && occurrence.span == span;
    occurrences.iter().any(is_here).then_some(RenameTargets::Type { name, occurrences })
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

/// The places in the current file where the name at `position` appears, as references give them,
/// for the editor to highlight; the declaration is marked as written, the rest as read.
pub fn highlights_unit(files: &[SourceFile], current: usize, position: Position) -> Vec<DocumentHighlight> {
    let Some(targets) = rename_targets(files, current, position) else { return Vec::new() };
    let length = targets.name().len() as u32;
    targets
        .in_file(current)
        .map(|occurrence| DocumentHighlight {
            range: lsp_range(files[current].text, occurrence.span, length),
            kind: Some(if occurrence.declares { DocumentHighlightKind::WRITE } else { DocumentHighlightKind::READ }),
        })
        .collect()
}

/// `text` with the `old_len` bytes at each span replaced by `new_text`.
fn replace_spans(text: &str, spans: &[Span], old_len: usize, new_text: &str) -> String {
    let lines = LineStarts::new(text);
    let mut offsets: Vec<usize> = spans.iter().map(|&span| lines.offset(span)).collect();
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
        let spans: Vec<Span> = targets.in_file(file).map(|occurrence| occurrence.span).collect();
        renamed_texts.push(replace_spans(source.text, &spans, targets.name().len(), new_name));
    }
    let renamed_files: Vec<SourceFile> =
        files.iter().zip(&renamed_texts).map(|(source, text)| SourceFile { name: source.name, text }).collect();
    let Err(failure) = parse_unit(&renamed_files) else { return Ok(()) };
    Err(format!("renaming \"{}\" to \"{new_name}\" would break the schema: {}", targets.name(), failure.error))
}

/// The edits that rename every occurrence, grouped by file.
fn rename_edit(files: &[SourceFile], uris: &[Uri], targets: &RenameTargets, new_name: &str) -> WorkspaceEdit {
    let length = targets.name().len() as u32;
    let mut documents: Vec<TextDocumentEdit> = Vec::new();
    for (file, uri) in uris.iter().enumerate().take(files.len()) {
        let edits: Vec<OneOf<TextEdit, AnnotatedTextEdit>> = targets
            .in_file(file)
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

/// The places a rename of the name at `position` changes, when it can be renamed: a field, or a
/// name some file of the unit declares.
fn renameable_targets<'s>(files: &[SourceFile<'s>], current: usize, position: Position) -> Option<RenameTargets<'s>> {
    let targets = rename_targets(files, current, position)?;
    match &targets {
        RenameTargets::Type { occurrences, .. } if !occurrences.iter().any(|occurrence| occurrence.declares) => None,
        RenameTargets::Type { .. } | RenameTargets::Alone { .. } => Some(targets),
    }
}

/// The range of the name at `position` when it can be renamed, so the editor offers a rename only
/// there.
pub fn prepare_rename_unit(files: &[SourceFile], current: usize, position: Position) -> Option<Range> {
    renameable_targets(files, current, position)?;
    let text = files.get(current)?.text;
    let tokens = tokenize(text).ok()?;
    let index = name_at(text, &tokens, position)?;
    Some(token_range(text, &tokens, tokens[index].span))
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
    let targets = renameable_targets(files, current, position).ok_or(NOT_RENAMEABLE)?;
    if !is_word(new_name) {
        return Err(format!("\"{new_name}\" is not a name; use letters, digits and _, not starting with a digit"));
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
            SourceFile { name: "A.courier", text: "event Hit from Server { W: Weapon, L: Weapon[..2] }" },
            SourceFile {
                name: "B.courier",
                text: "enum Weapon { Sword, Bow }\nunion U { Weapon, Other { Weapon: u8 } }",
            },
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
        assert!(rename(Position::new(0, 28), "A B").is_err());
        assert_eq!(counts(rename(Position::new(0, 28), "_Arm").expect("a name may start with _")), [2, 1]);
        assert_eq!(counts(rename(Position::new(0, 24), "Main").expect("a field rename")), [1]);
        let sword = |new_name: &str| rename_unit(&files, &uris, 1, Position::new(0, 16), new_name);
        assert_eq!(counts(sword("Spear").expect("an enum value renames alone")), [1]);
        assert!(sword("Bow").is_err(), "a value already in the enum");
        assert_eq!(references_unit(&files, &uris, 1, Position::new(0, 16)).len(), 1);
    }

    #[test]
    fn an_enum_value_or_variant_is_its_own_definition_and_hovers_with_its_tag() {
        let text = "enum W { Sword, Bow }
union U { Dot, Circle { R: u8 } }";
        let files = [SourceFile { name: "A.courier", text }];
        let uris: Vec<Uri> = vec!["file:///a.courier".parse().expect("a uri")];
        let Some(GotoDefinitionResponse::Scalar(bow)) = definition_unit(&files, &uris, 0, Position::new(0, 17)) else {
            panic!("a definition")
        };
        assert_eq!(bow.range, Range::new(Position::new(0, 16), Position::new(0, 19)));
        let hover = |line: u32, character: u32| match crate::hover_unit(&files, 0, Position::new(line, character)) {
            Some(lsp_types::Hover { contents: lsp_types::HoverContents::Markup(shown), .. }) => shown.value,
            _ => panic!("a hover"),
        };
        assert_eq!(hover(0, 17), "**Bow**: name 2 of 2 of `W`, sent as 1, or 2 where it is optional");
        assert_eq!(
            hover(1, 17),
            "**Circle**: variant 2 of 2 of `U`, sent as 1, or 2 where it is optional
- `Circle`: 8 bits"
        );
    }

    #[test]
    fn a_type_that_appears_once_is_renamed_only_when_declared() {
        let files = [SourceFile { name: "A.courier", text: "event Hit from Server { W: u8, X: Missing }" }];
        let uris: Vec<Uri> = vec!["file:///a.courier".parse().expect("a uri")];
        let rename = |character: u32| rename_unit(&files, &uris, 0, Position::new(0, character), "Byte").err();
        assert_eq!(rename(27).as_deref(), Some(NOT_RENAMEABLE), "u8 is built in");
        assert_eq!(rename(36).as_deref(), Some(NOT_RENAMEABLE), "Missing is declared nowhere");
        assert_eq!(rename(24), None, "a field is renamed where it is");
    }

    #[test]
    fn a_field_name_goes_nowhere_even_when_a_type_has_its_name() {
        let files = [SourceFile {
            name: "A.courier",
            text: "struct Weapon { X: u8 }\nevent Hit from Server { Weapon: Weapon }",
        }];
        let uris: Vec<Uri> = vec!["file:///a.courier".parse().expect("a uri")];
        assert_eq!(definition_unit(&files, &uris, 0, Position::new(1, 25)), None, "the field");
        assert!(definition_unit(&files, &uris, 0, Position::new(1, 33)).is_some(), "the type after it");
    }

    #[test]
    fn only_a_renameable_name_offers_a_rename() {
        let text = "struct Part { X: u8 }\nevent Hit from Server { P: Part, Q: u8, R: Missing }";
        let files = [SourceFile { name: "A.courier", text }];
        let prepare = |line: u32, character: u32| prepare_rename_unit(&files, 0, Position::new(line, character));
        let range =
            |line: u32, start: u32, end: u32| Some(Range::new(Position::new(line, start), Position::new(line, end)));
        assert_eq!(prepare(0, 9), range(0, 7, 11), "a declared struct");
        assert_eq!(prepare(1, 28), range(1, 27, 31), "a use of it");
        assert_eq!(prepare(1, 24), range(1, 24, 25), "a field");
        assert_eq!(prepare(1, 37), None, "a built-in type");
        assert_eq!(prepare(1, 44), None, "a type declared nowhere");
        assert_eq!(prepare(1, 16), None, "a keyword");
    }

    #[test]
    fn an_instances_class_is_not_a_struct_of_the_same_name() {
        let text = "struct Part { X: u8 }\nevent Hit from Server { P: Part, I: Instance(Part) }";
        let files = [SourceFile { name: "A.courier", text }];
        let uris: Vec<Uri> = vec!["file:///a.courier".parse().expect("a uri")];
        assert_eq!(references_unit(&files, &uris, 0, Position::new(0, 8)).len(), 2, "the struct and the field type");
        assert_eq!(definition_unit(&files, &uris, 0, Position::new(1, 46)), None, "the class goes nowhere");
        assert!(rename_unit(&files, &uris, 0, Position::new(1, 46), "Piece").is_err(), "the class is not renamed");
        let edit = rename_unit(&files, &uris, 0, Position::new(0, 8), "Piece").expect("the struct is renamed");
        let Some(DocumentChanges::Edits(documents)) = edit.document_changes else { panic!("edits") };
        assert_eq!(documents[0].edits.len(), 2, "Instance(Part) keeps its class");
    }

    #[test]
    fn a_name_is_highlighted_where_it_appears_in_the_file() {
        let text = "enum W { A }
struct S { X: W, Y: W? }";
        let files = [SourceFile { name: "A.courier", text }];
        let found: Vec<(u32, Option<DocumentHighlightKind>)> = highlights_unit(&files, 0, Position::new(1, 14))
            .into_iter()
            .map(|highlight| (highlight.range.start.line, highlight.kind))
            .collect();
        let (write, read) = (Some(DocumentHighlightKind::WRITE), Some(DocumentHighlightKind::READ));
        assert_eq!(found, [(0, write), (1, read), (1, read)]);
        assert_eq!(highlights_unit(&files, 0, Position::new(1, 11)).len(), 1, "a field alone");
    }

    #[test]
    fn an_attribute_name_is_not_a_type_of_the_same_name() {
        let text = "struct view { X: u8 }\nevent Hit from Server { V: view, A: u8[..4] @view }";
        let files = [SourceFile { name: "A.courier", text }];
        let uris: Vec<Uri> = vec!["file:///a.courier".parse().expect("a uri")];
        assert_eq!(references_unit(&files, &uris, 0, Position::new(0, 8)).len(), 2, "the struct and the field type");
        assert_eq!(definition_unit(&files, &uris, 0, Position::new(1, 46)), None, "the attribute goes nowhere");
        assert_eq!(prepare_rename_unit(&files, 0, Position::new(1, 46)), None, "the attribute is not renameable");
        assert!(rename_unit(&files, &uris, 0, Position::new(1, 46), "View").is_err());
        let edit = rename_unit(&files, &uris, 0, Position::new(0, 8), "View").expect("the struct is renamed");
        let Some(DocumentChanges::Edits(documents)) = edit.document_changes else { panic!("edits") };
        assert_eq!(documents[0].edits.len(), 2, "@view stays untouched");
    }
}
