//! Everything `courier` can fail with, worded the way it is printed.

use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("usage:\n{}", crate::command::USAGE)]
    Usage,
    #[error(
        "this courier was built without the editor extension; run `npm run package` in editors/vscode, then build again"
    )]
    NoExtension,
    #[error(
        "found no VS Code, Cursor or Windsurf command line; in VS Code, run \"Shell Command: Install 'code' command in PATH\" from the command palette, then try again"
    )]
    NoEditor,
    #[error("could not read {path}: {source}")]
    Read { path: PathBuf, source: std::io::Error },
    #[error("{schema}:{problem}\n{excerpt}")]
    Schema { schema: String, problem: courier_compiler::schema::SchemaFailure, excerpt: String },
    #[error("{folder}: {problem}")]
    Compile { folder: String, problem: courier_compiler::Error },
    #[error("could not write {path}: {source}")]
    Write { path: PathBuf, source: std::io::Error },
    #[error("could not remove {path}: {source}")]
    Remove { path: PathBuf, source: std::io::Error },
    #[error(
        "{path} is not one Courier wrote, so it was left alone; keep the schemas in a folder of their own, which becomes the module"
    )]
    NotOurs { path: PathBuf },
    #[error("{0} holds no .courier file")]
    NoSchemas(PathBuf),
    #[error("no .courier file here, so there is nothing to compile")]
    NothingToCompile,
    #[error("courier lsp: {0}")]
    Lsp(crate::lsp::ServerError),
}
