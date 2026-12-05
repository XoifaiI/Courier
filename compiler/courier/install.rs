//! `courier vscode`: installing the bundled editor extension into every VS Code style editor found.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use crate::error::Error;

/// The packaged extension, when `build.rs` found one to bundle.
#[cfg(vsix)]
const EXTENSION: Option<&[u8]> = Some(include_bytes!(env!("COURIER_VSIX")));
#[cfg(not(vsix))]
const EXTENSION: Option<&[u8]> = None;

/// An editor `courier vscode` installs the extension into.
struct Editor {
    /// Its command line, looked for on `PATH`.
    command: &'static str,
    name: &'static str,
    /// Where macOS keeps its command line inside the app.
    mac_path: &'static str,
}

const EDITORS: [Editor; 4] = [
    Editor {
        command: "code",
        name: "VS Code",
        mac_path: "/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code",
    },
    Editor {
        command: "code-insiders",
        name: "VS Code Insiders",
        mac_path: "/Applications/Visual Studio Code - Insiders.app/Contents/Resources/app/bin/code",
    },
    Editor {
        command: "cursor",
        name: "Cursor",
        mac_path: "/Applications/Cursor.app/Contents/Resources/app/bin/cursor",
    },
    Editor {
        command: "windsurf",
        name: "Windsurf",
        mac_path: "/Applications/Windsurf.app/Contents/Resources/app/bin/windsurf",
    },
];

/// The editor's command line: on `PATH`, or on macOS inside the editor's app.
fn find_editor(editor: &Editor) -> Option<PathBuf> {
    if let Some(path) = find_on_path(editor.command) {
        return Some(path);
    }
    if !cfg!(target_os = "macos") {
        return None;
    }
    let path = PathBuf::from(editor.mac_path);
    path.is_file().then_some(path)
}

/// `command` in a folder on `PATH`; on Windows, as a `.cmd` or `.exe` file.
fn find_on_path(command: &str) -> Option<PathBuf> {
    let extensions: &[&str] = if cfg!(windows) { &["cmd", "exe"] } else { &[""] };
    let path = std::env::var_os("PATH")?;
    for folder in std::env::split_paths(&path) {
        for extension in extensions {
            let candidate = folder.join(command).with_extension(extension);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Installs the extension file `vsix` with the editor at `path`, printing what happened, and
/// returns whether it installed.
fn install_into(path: &Path, name: &str, vsix: &Path) -> bool {
    let output = std::process::Command::new(path).arg("--install-extension").arg(vsix).arg("--force").output();
    match output {
        Ok(output) if output.status.success() => {
            println!("installed the Courier extension in {name}");
            true
        }
        Ok(output) => {
            eprintln!("{name} could not install it: {}", String::from_utf8_lossy(&output.stderr).trim());
            false
        }
        Err(problem) => {
            eprintln!("could not run {}: {problem}", path.display());
            false
        }
    }
}

/// Installs the extension into every editor found.
pub(crate) fn install_extension() -> Result<ExitCode, Error> {
    let extension = EXTENSION.ok_or(Error::NoExtension)?;
    let mut editors: Vec<(PathBuf, &str)> = Vec::new();
    for editor in &EDITORS {
        if let Some(path) = find_editor(editor) {
            editors.push((path, editor.name));
        }
    }
    if editors.is_empty() {
        return Err(Error::NoEditor);
    }
    let vsix = std::env::temp_dir().join(format!("courier-{}.vsix", env!("CARGO_PKG_VERSION")));
    std::fs::write(&vsix, extension).map_err(|source| Error::Write { path: vsix.clone(), source })?;
    let mut failed = false;
    for (path, name) in editors {
        failed |= !install_into(&path, name, &vsix);
    }
    // A copy left in the temporary folder does no harm, so failing to remove it is not reported.
    std::fs::remove_file(&vsix).ok();
    Ok(if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS })
}
