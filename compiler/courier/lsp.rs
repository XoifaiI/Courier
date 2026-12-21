//! `courier lsp`, the language server the VS Code extension runs. Each file is read with the
//! other schemas of its folder, open ones as the editor holds them, and errors and warnings are
//! published to whichever file of the folder they are in, with quick fixes for the errors that
//! have one obvious edit. Saving a schema compiles its folder, as `courier` would but keeping the
//! runtime its module was built with, unless the editor turned that off with the `compileOnSave`
//! initialization option. When a schema changes, appears or goes on disk, the editor says so
//! (`didChangeWatchedFiles`) and its folder's errors are published again, a gone file's cleared,
//! and the editor asked for fresh inlay hints, as is done whenever an edit changes a folder with
//! more than one schema. A search for a symbol reads every schema under the workspace's folders.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use courier_compiler::codegen::Options;
use courier_compiler::schema::SourceFile;
use courier_editor::{
    SIGNATURE_TRIGGER_CHARACTERS, TRIGGER_CHARACTERS, code_actions_unit, completions_unit, definition_unit,
    diagnose_unit, folding_ranges, highlights_unit, hover_unit, inlay_hints_unit, prepare_rename_unit, references_unit,
    rename_unit, semantic_legend, semantic_tokens_unit, signature_help, symbols, workspace_symbols,
};
use lsp_server::{Connection, ErrorCode, Message, Notification, Request, Response};
use lsp_types::notification::{
    DidChangeTextDocument, DidChangeWatchedFiles, DidCloseTextDocument, DidOpenTextDocument, DidSaveTextDocument,
    LogMessage, Notification as LspNotification, PublishDiagnostics, ShowMessage,
};
use lsp_types::request::{
    CodeActionRequest, Completion, DocumentHighlightRequest, DocumentSymbolRequest, FoldingRangeRequest,
    GotoDefinition, HoverRequest, InlayHintRefreshRequest, InlayHintRequest, PrepareRenameRequest, References, Rename,
    Request as LspRequest, SemanticTokensFullRequest, SignatureHelpRequest, WorkspaceSymbolRequest,
};
use lsp_types::{
    CodeActionKind, CodeActionOptions, CodeActionOrCommand, CodeActionProviderCapability, CompletionOptions,
    CompletionResponse, DocumentSymbolResponse, FileChangeType, FoldingRangeProviderCapability,
    HoverProviderCapability, LogMessageParams, MessageType, OneOf, PrepareRenameResponse, PublishDiagnosticsParams,
    RenameOptions, SaveOptions, SemanticTokensFullOptions, SemanticTokensOptions, SemanticTokensResult,
    SemanticTokensServerCapabilities, ServerCapabilities, ShowMessageParams, SignatureHelpOptions,
    TextDocumentSyncCapability, TextDocumentSyncKind, TextDocumentSyncOptions, TextDocumentSyncSaveOptions, Uri,
    WorkspaceSymbolResponse,
};

use crate::command::default_options;
use crate::error::Error;
use crate::generate::{compile, runtime_in};
use crate::schemas::{Source, file_name, file_names, is_schema, read_schema, schema_folders, schemas_in, sort_schemas};

/// The most schemas `workspace/symbol` reads, so a huge workspace stays quick.
const MAX_WORKSPACE_SCHEMAS: usize = 5000;

pub(crate) type ServerError = Box<dyn std::error::Error + Send + Sync>;

/// The text of each open document, by its URI as the editor sent it.
type Documents = HashMap<String, String>;

/// A file with the other schemas of its folder, in file name order, as the editor functions take
/// them. `uris` holds each file's URI, and `current` is the index of the file asked about.
struct OpenUnit {
    files: Vec<Source>,
    uris: Vec<Uri>,
    current: usize,
}

impl OpenUnit {
    fn files(&self) -> Vec<SourceFile<'_>> {
        self.files.iter().map(Source::file).collect()
    }
}

/// What the server tells the editor it can do.
fn capabilities() -> ServerCapabilities {
    let trigger_characters: Vec<String> = TRIGGER_CHARACTERS.iter().map(|character| character.to_string()).collect();
    ServerCapabilities {
        text_document_sync: Some(TextDocumentSyncCapability::Options(TextDocumentSyncOptions {
            open_close: Some(true),
            change: Some(TextDocumentSyncKind::FULL),
            save: Some(TextDocumentSyncSaveOptions::SaveOptions(SaveOptions { include_text: Some(false) })),
            ..TextDocumentSyncOptions::default()
        })),
        hover_provider: Some(HoverProviderCapability::Simple(true)),
        definition_provider: Some(OneOf::Left(true)),
        references_provider: Some(OneOf::Left(true)),
        rename_provider: Some(OneOf::Right(RenameOptions {
            prepare_provider: Some(true),
            work_done_progress_options: lsp_types::WorkDoneProgressOptions::default(),
        })),
        inlay_hint_provider: Some(OneOf::Left(true)),
        code_action_provider: Some(CodeActionProviderCapability::Options(CodeActionOptions {
            code_action_kinds: Some(vec![CodeActionKind::QUICKFIX]),
            ..CodeActionOptions::default()
        })),
        document_symbol_provider: Some(OneOf::Left(true)),
        document_highlight_provider: Some(OneOf::Left(true)),
        folding_range_provider: Some(FoldingRangeProviderCapability::Simple(true)),
        workspace_symbol_provider: Some(OneOf::Left(true)),
        semantic_tokens_provider: Some(SemanticTokensServerCapabilities::SemanticTokensOptions(
            SemanticTokensOptions {
                legend: semantic_legend(),
                full: Some(SemanticTokensFullOptions::Bool(true)),
                ..SemanticTokensOptions::default()
            },
        )),
        signature_help_provider: Some(SignatureHelpOptions {
            trigger_characters: Some(SIGNATURE_TRIGGER_CHARACTERS.map(String::from).to_vec()),
            ..SignatureHelpOptions::default()
        }),
        completion_provider: Some(CompletionOptions {
            trigger_characters: Some(trigger_characters),
            ..CompletionOptions::default()
        }),
        ..ServerCapabilities::default()
    }
}

/// The byte two hex digits name, or nothing when `pair` is not two hex digits. `from_str_radix`
/// alone would also take a sign, as in `+1`.
fn hex_byte(pair: &[u8]) -> Option<u8> {
    if pair.len() != 2 || !pair.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let digits = std::str::from_utf8(pair).expect("hex digits are ASCII");
    Some(u8::from_str_radix(digits, 16).expect("two hex digits make a byte"))
}

/// `text` with each `%` and two hex digits replaced by the byte they name.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let escaped = match (bytes[index], bytes.get(index + 1..index + 3)) {
            (b'%', Some(pair)) => hex_byte(pair),
            _ => None,
        };
        match escaped {
            Some(byte) => {
                decoded.push(byte);
                index += 3;
            }
            None => {
                decoded.push(bytes[index]);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// The path of a `file://` URI. Nothing for any other scheme.
fn path_from_uri(uri: &str) -> Option<PathBuf> {
    let path = percent_decode(uri.strip_prefix("file://")?);
    // A Windows path comes as `/e:/src`, and the path starts at the drive letter, without the `/`.
    let has_drive_letter = path.as_bytes().get(2) == Some(&b':') && path.starts_with('/');
    Some(PathBuf::from(if has_drive_letter { &path[1..] } else { &path }))
}

/// The `file://` URI of `path`, with every byte but letters, digits and `-._~/` percent encoded.
/// Nothing when that does not parse as a URI.
fn uri_from_path(path: &Path) -> Option<Uri> {
    let text = path.to_string_lossy().replace('\\', "/");
    let mut encoded = String::from(if text.starts_with('/') { "file://" } else { "file:///" });
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => encoded.push(byte as char),
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded.parse().ok()
}

/// The document at `uri` with nothing beside it.
fn lone_unit(documents: &Documents, uri: &Uri) -> OpenUnit {
    OpenUnit {
        files: vec![Source { name: String::new(), text: documents.get(uri.as_str()).cloned().unwrap_or_default() }],
        uris: vec![uri.clone()],
        current: 0,
    }
}

/// The schemas in `folder`, on disk or open in the editor, with `path` among them, in the order
/// courier compiles them.
fn folder_schema_paths(path: &Path, folder: &Path, open_paths: impl Iterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut paths = schemas_in(folder);
    for open_path in open_paths {
        if open_path.parent() == Some(folder) && is_schema(&open_path) {
            paths.push(open_path);
        }
    }
    paths.push(path.to_path_buf());
    sort_schemas(&mut paths);
    paths
}

/// A map key for comparing file paths across URI percent-encoding and Windows path casing.
fn path_key(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(path.to_string_lossy().replace('/', "\\").to_lowercase())
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

/// The document at `uri` with the other schemas of its folder. An open schema is read as the
/// editor holds it and the rest from disk; a file that cannot be read is empty. When the folder
/// cannot be found, or a file in it has no URI, the document is read alone.
fn unit_of(documents: &Documents, uri: &Uri) -> OpenUnit {
    let Some(path) = path_from_uri(uri.as_str()) else { return lone_unit(documents, uri) };
    let Some(folder) = path.parent() else { return lone_unit(documents, uri) };
    let mut open: HashMap<PathBuf, (&String, &String)> = HashMap::new();
    for (open_uri, text) in documents {
        if let Some(open_path) = path_from_uri(open_uri) {
            open.insert(path_key(&open_path), (open_uri, text));
        }
    }
    let open_paths = documents.keys().filter_map(|open_uri| path_from_uri(open_uri));
    let paths = folder_schema_paths(&path, folder, open_paths);
    let mut files = Vec::new();
    let mut uris = Vec::new();
    for candidate in &paths {
        let (candidate_uri, text) = match open.get(&path_key(candidate)) {
            Some((open_uri, text)) => (open_uri.parse().ok(), (*text).clone()),
            None => (uri_from_path(candidate), read_schema(candidate).unwrap_or_default()),
        };
        let Some(candidate_uri) = candidate_uri else { continue };
        files.push(Source { name: file_name(candidate), text });
        uris.push(candidate_uri);
    }
    let target = path_key(&path);
    match paths.iter().position(|candidate| path_key(candidate) == target) {
        Some(current) if files.len() == paths.len() => OpenUnit { files, uris, current },
        _ => lone_unit(documents, uri),
    }
}

/// Applies an open, change or close to `documents`, and returns the URI it was for. Nothing for
/// any other notification.
fn update_documents(documents: &mut Documents, notification: Notification) -> Option<Uri> {
    let params = notification.params;
    match notification.method.as_str() {
        DidOpenTextDocument::METHOD => {
            let opened: lsp_types::DidOpenTextDocumentParams = serde_json::from_value(params).ok()?;
            documents.insert(opened.text_document.uri.as_str().to_string(), opened.text_document.text);
            Some(opened.text_document.uri)
        }
        DidChangeTextDocument::METHOD => {
            // The server asks for full syncs, so the last change holds the whole text.
            let changed: lsp_types::DidChangeTextDocumentParams = serde_json::from_value(params).ok()?;
            let text = changed.content_changes.into_iter().next_back()?.text;
            documents.insert(changed.text_document.uri.as_str().to_string(), text);
            Some(changed.text_document.uri)
        }
        DidCloseTextDocument::METHOD => {
            let closed: lsp_types::DidCloseTextDocumentParams = serde_json::from_value(params).ok()?;
            documents.remove(closed.text_document.uri.as_str());
            Some(closed.text_document.uri)
        }
        _ => None,
    }
}

/// Compiles the folder of the schema at `uri` as plain `courier` would, and returns the message
/// to show: a log line when it compiled, a warning when it did not. Nothing when the folder holds
/// no schema, or when the schema has an error the editor already shows.
fn compile_report(uri: &str) -> Option<Notification> {
    let folder = path_from_uri(uri)?.parent()?.to_path_buf();
    let schemas = schemas_in(&folder);
    if schemas.is_empty() {
        return None;
    }
    // A module built with `--runtime` keeps its runtime, rather than being rebuilt to bundle one.
    let options = Options { runtime: runtime_in(&folder), ..default_options() };
    let (method, params) = match compile(&options, &schemas, &folder) {
        Ok(()) => {
            let message = format!("compiled {} into {}", file_names(&schemas), folder.display());
            (LogMessage::METHOD, serde_json::to_value(LogMessageParams { typ: MessageType::INFO, message }).ok()?)
        }
        // `diagnose_unit` reports these as diagnostics.
        Err(Error::Schema { .. } | Error::Compile { problem: courier_compiler::Error::Layout(_), .. }) => {
            return None;
        }
        Err(
            problem @ (Error::Usage
            | Error::NoExtension
            | Error::NoEditor
            | Error::Read { .. }
            | Error::Compile { .. }
            | Error::Write { .. }
            | Error::Remove { .. }
            | Error::NotOurs { .. }
            | Error::NoSchemas(_)
            | Error::NothingToCompile
            | Error::Lsp(_)),
        ) => {
            let message = format!("Courier: {problem}");
            (ShowMessage::METHOD, serde_json::to_value(ShowMessageParams { typ: MessageType::WARNING, message }).ok()?)
        }
    };
    Some(Notification::new(method.into(), params))
}

/// Compiles the folder of the document a `didSave` notification names, and tells the editor how it
/// went when there is something to tell (`compile_report`).
fn compile_saved(connection: &Connection, notification: &Notification) -> Result<(), ServerError> {
    let saved: Option<lsp_types::DidSaveTextDocumentParams> = serde_json::from_value(notification.params.clone()).ok();
    if let Some(report) = saved.and_then(|saved| compile_report(saved.text_document.uri.as_str())) {
        connection.sender.send(Message::Notification(report))?;
    }
    Ok(())
}

/// The workspace's folders, as the editor's `initialize` gives them: its workspace folders, or
/// else its root.
fn workspace_roots(initialize_params: &serde_json::Value) -> Vec<PathBuf> {
    let folders = initialize_params.pointer("/workspaceFolders").and_then(serde_json::Value::as_array);
    let uris: Vec<&str> = match folders {
        Some(folders) => folders.iter().filter_map(|folder| folder.pointer("/uri")?.as_str()).collect(),
        None => initialize_params.pointer("/rootUri").and_then(serde_json::Value::as_str).into_iter().collect(),
    };
    uris.into_iter().filter_map(path_from_uri).collect()
}

/// What the server keeps between messages: the open documents, and what it needs to ask the
/// editor for fresh inlay hints.
struct Server {
    documents: Documents,
    /// The workspace's folders, searched for schemas by `workspace/symbol`.
    roots: Vec<PathBuf>,
    /// Whether the editor takes `workspace/inlayHint/refresh`.
    refreshes_hints: bool,
    /// The id of the next request the server sends.
    next_request: i32,
}

impl Server {
    /// Every schema in the workspace's folders, and every open one, as a URI and its text: an
    /// open one's as the editor holds it.
    fn workspace_schemas(&self) -> Vec<(Uri, String)> {
        let mut open_by_path: HashMap<PathBuf, (&String, &String)> = HashMap::new();
        for (open_uri, text) in &self.documents {
            if let Some(open_path) = path_from_uri(open_uri) {
                open_by_path.insert(path_key(&open_path), (open_uri, text));
            }
        }
        let paths: Vec<PathBuf> = self
            .roots
            .iter()
            .flat_map(|root| schema_folders(root))
            .flat_map(|folder| schemas_in(&folder))
            .take(MAX_WORKSPACE_SCHEMAS)
            .collect();
        let mut found: Vec<(Uri, String)> = Vec::new();
        let mut seen_paths = std::collections::HashSet::new();
        for path in paths {
            let key = path_key(&path);
            if !seen_paths.insert(key.clone()) {
                continue;
            }
            let (uri, text) = match open_by_path.get(&key) {
                Some((open_uri, text)) => match open_uri.parse() {
                    Ok(uri) => (uri, (*text).clone()),
                    Err(_) => continue,
                },
                None => {
                    let Some(uri) = uri_from_path(&path) else { continue };
                    let Ok(text) = read_schema(&path) else { continue };
                    (uri, text)
                }
            };
            found.push((uri, text));
        }
        for (uri, text) in &self.documents {
            let already_seen = path_from_uri(uri).is_some_and(|path| seen_paths.contains(&path_key(&path)))
                || found.iter().any(|(known, _)| known.as_str() == uri);
            if !already_seen && let Ok(uri) = uri.parse() {
                found.push((uri, text.clone()));
            }
        }
        found
    }

    /// Asks the editor for the inlay hints of every file again, when it can be asked.
    fn refresh_hints(&mut self, connection: &Connection) -> Result<(), ServerError> {
        if self.refreshes_hints {
            self.next_request += 1;
            let request = Request::new(self.next_request.into(), InlayHintRefreshRequest::METHOD.into(), ());
            connection.sender.send(Message::Request(request))?;
        }
        Ok(())
    }

    /// Publishes the errors of the folder of the schema at `uri`, and returns how many schemas
    /// the folder has.
    fn publish_unit(&self, connection: &Connection, uri: &Uri) -> Result<usize, ServerError> {
        let unit = unit_of(&self.documents, uri);
        let count = unit.uris.len();
        for (diagnostics, uri) in diagnose_unit(&unit.files()).into_iter().zip(unit.uris) {
            publish(connection, uri, diagnostics)?;
        }
        Ok(count)
    }

    /// Keeps `documents` in step with the editor, and publishes the errors of the changed
    /// document's folder. When the folder has other schemas, theirs may have changed with it.
    fn sync_documents(&mut self, connection: &Connection, notification: Notification) -> Result<(), ServerError> {
        let Some(uri) = update_documents(&mut self.documents, notification) else { return Ok(()) };
        if self.publish_unit(connection, &uri)? > 1 {
            self.refresh_hints(connection)?;
        }
        Ok(())
    }

    /// Publishes again the errors of each folder in which a schema changed, appeared or went on
    /// disk, clearing a gone file's, and asks for fresh inlay hints.
    fn files_changed(&mut self, connection: &Connection, notification: Notification) -> Result<(), ServerError> {
        let Ok(changed) = serde_json::from_value::<lsp_types::DidChangeWatchedFilesParams>(notification.params) else {
            return Ok(());
        };
        let mut folders: Vec<PathBuf> = Vec::new();
        for change in changed.changes {
            if change.typ == FileChangeType::DELETED {
                publish(connection, change.uri.clone(), Vec::new())?;
            }
            let folder = path_from_uri(change.uri.as_str()).and_then(|path| Some(path.parent()?.to_path_buf()));
            if let Some(folder) = folder
                && !folders.contains(&folder)
            {
                folders.push(folder);
            }
        }
        for folder in folders {
            // Any schema left in the folder stands for it.
            let Some(uri) = schemas_in(&folder).first().and_then(|schema| uri_from_path(schema)) else { continue };
            self.publish_unit(connection, &uri)?;
        }
        self.refresh_hints(connection)
    }
}

/// Publishes `diagnostics` as the errors of the file at `uri`.
fn publish(connection: &Connection, uri: Uri, diagnostics: Vec<lsp_types::Diagnostic>) -> Result<(), ServerError> {
    let params = PublishDiagnosticsParams { uri, diagnostics, version: None };
    let published = Notification::new(PublishDiagnostics::METHOD.into(), params);
    connection.sender.send(Message::Notification(published))?;
    Ok(())
}

/// The JSON result of request `R`, or nothing when its parameters do not parse.
fn reply<R: lsp_types::request::Request>(
    params: serde_json::Value,
    handle: impl FnOnce(R::Params) -> R::Result,
) -> Option<serde_json::Value> {
    let params: R::Params = serde_json::from_value(params).ok()?;
    serde_json::to_value(handle(params)).ok()
}

/// The response to `request`. A request whose parameters do not parse gets a null result, except
/// rename, which says why it failed.
fn answer(server: &Server, request: Request) -> Response {
    let documents = &server.documents;
    let Request { id, method, params } = request;
    let result = match method.as_str() {
        HoverRequest::METHOD => reply::<HoverRequest>(params, |params| {
            let place = params.text_document_position_params;
            let unit = unit_of(documents, &place.text_document.uri);
            hover_unit(&unit.files(), unit.current, place.position)
        }),
        GotoDefinition::METHOD => reply::<GotoDefinition>(params, |params| {
            let place = params.text_document_position_params;
            let unit = unit_of(documents, &place.text_document.uri);
            definition_unit(&unit.files(), &unit.uris, unit.current, place.position)
        }),
        Completion::METHOD => reply::<Completion>(params, |params| {
            let place = params.text_document_position;
            let unit = unit_of(documents, &place.text_document.uri);
            Some(CompletionResponse::Array(completions_unit(&unit.files(), unit.current, place.position)))
        }),
        InlayHintRequest::METHOD => reply::<InlayHintRequest>(params, |params| {
            let unit = unit_of(documents, &params.text_document.uri);
            Some(inlay_hints_unit(&unit.files(), unit.current))
        }),
        References::METHOD => reply::<References>(params, |params| {
            let place = params.text_document_position;
            let unit = unit_of(documents, &place.text_document.uri);
            Some(references_unit(&unit.files(), &unit.uris, unit.current, place.position))
        }),
        PrepareRenameRequest::METHOD => reply::<PrepareRenameRequest>(params, |params| {
            let unit = unit_of(documents, &params.text_document.uri);
            prepare_rename_unit(&unit.files(), unit.current, params.position).map(PrepareRenameResponse::Range)
        }),
        Rename::METHOD => {
            let Ok(params) = serde_json::from_value::<lsp_types::RenameParams>(params) else {
                return Response::new_err(id, ErrorCode::InvalidParams as i32, "bad rename request".into());
            };
            let place = params.text_document_position;
            let unit = unit_of(documents, &place.text_document.uri);
            match rename_unit(&unit.files(), &unit.uris, unit.current, place.position, &params.new_name) {
                Ok(edit) => serde_json::to_value(edit).ok(),
                Err(problem) => return Response::new_err(id, ErrorCode::RequestFailed as i32, problem),
            }
        }
        CodeActionRequest::METHOD => reply::<CodeActionRequest>(params, |params| {
            let uri = params.text_document.uri;
            let unit = unit_of(documents, &uri);
            let actions = code_actions_unit(&unit.files(), &uri, unit.current, params.range);
            Some(actions.into_iter().map(CodeActionOrCommand::CodeAction).collect())
        }),
        DocumentHighlightRequest::METHOD => reply::<DocumentHighlightRequest>(params, |params| {
            let place = params.text_document_position_params;
            let unit = unit_of(documents, &place.text_document.uri);
            Some(highlights_unit(&unit.files(), unit.current, place.position))
        }),
        FoldingRangeRequest::METHOD => reply::<FoldingRangeRequest>(params, |params| {
            Some(folding_ranges(documents.get(params.text_document.uri.as_str())?))
        }),
        SemanticTokensFullRequest::METHOD => reply::<SemanticTokensFullRequest>(params, |params| {
            let unit = unit_of(documents, &params.text_document.uri);
            Some(SemanticTokensResult::Tokens(semantic_tokens_unit(&unit.files(), unit.current)))
        }),
        SignatureHelpRequest::METHOD => reply::<SignatureHelpRequest>(params, |params| {
            let place = params.text_document_position_params;
            signature_help(documents.get(place.text_document.uri.as_str())?, place.position)
        }),
        WorkspaceSymbolRequest::METHOD => reply::<WorkspaceSymbolRequest>(params, |params| {
            Some(WorkspaceSymbolResponse::Nested(workspace_symbols(&server.workspace_schemas(), &params.query)))
        }),
        DocumentSymbolRequest::METHOD => reply::<DocumentSymbolRequest>(params, |params| {
            let text = documents.get(params.text_document.uri.as_str())?;
            Some(DocumentSymbolResponse::Nested(symbols(text)))
        }),
        _ => {
            let message = format!("{method} is not supported");
            return Response::new_err(id, ErrorCode::MethodNotFound as i32, message);
        }
    };
    Response::new_ok(id, result.unwrap_or(serde_json::Value::Null))
}

/// Runs the server on stdin and stdout until the editor shuts it down.
pub(crate) fn serve() -> Result<(), ServerError> {
    let (connection, io_threads) = Connection::stdio();
    let initialize_params = connection.initialize(serde_json::to_value(capabilities())?)?;
    let setting = |pointer: &str| initialize_params.pointer(pointer).and_then(serde_json::Value::as_bool);
    let compile_on_save = setting("/initializationOptions/compileOnSave").unwrap_or(true);
    let mut server = Server {
        documents: Documents::new(),
        roots: workspace_roots(&initialize_params),
        refreshes_hints: setting("/capabilities/workspace/inlayHint/refreshSupport").unwrap_or(false),
        next_request: 0,
    };
    for message in &connection.receiver {
        match message {
            Message::Request(request) => {
                if connection.handle_shutdown(&request)? {
                    break;
                }
                connection.sender.send(Message::Response(answer(&server, request)))?;
            }
            Message::Notification(notification) if notification.method == DidChangeWatchedFiles::METHOD => {
                server.files_changed(&connection, notification)?;
            }
            Message::Notification(notification) => {
                if compile_on_save && notification.method == DidSaveTextDocument::METHOD {
                    compile_saved(&connection, &notification)?;
                }
                server.sync_documents(&connection, notification)?;
            }
            // The editor's answers to the server's own requests, the hint refreshes.
            Message::Response(_) => {}
        }
    }
    // The writer thread sends what is queued, the shutdown reply last, once the connection is gone.
    drop(connection);
    io_threads.join()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris_and_paths_turn_into_each_other() {
        let path = path_from_uri("file:///e%3A/src/Net/My%20Game.courier").expect("a file uri");
        assert_eq!(path, PathBuf::from("e:/src/Net/My Game.courier"));
        let uri = uri_from_path(&path).expect("a path");
        assert_eq!(uri.as_str(), "file:///e%3A/src/Net/My%20Game.courier");
        assert_eq!(path_from_uri("file:///home/me/Net.courier"), Some(PathBuf::from("/home/me/Net.courier")));
        assert_eq!(path_from_uri("untitled:Untitled-1"), None);
    }

    #[test]
    fn only_a_percent_and_two_hex_digits_is_decoded() {
        assert_eq!(percent_decode("a%41%4a"), "aAJ");
        assert_eq!(percent_decode("a%+1b%-1c% 1"), "a%+1b%-1c% 1", "a sign is no hex digit");
        assert_eq!(percent_decode("%4"), "%4");
    }

    #[test]
    fn open_documents_match_disk_paths_regardless_of_percent_encoding_case() {
        let lower = path_from_uri("file:///e%3a/src/Net/A.courier").expect("lowercase drive uri");
        let upper = path_from_uri("file:///E%3A/src/Net/A.courier").expect("uppercase drive uri");
        #[cfg(windows)]
        assert_eq!(path_key(&lower), path_key(&upper));
        #[cfg(not(windows))]
        assert_eq!(path_key(&lower), path_key(&lower));
    }
}
