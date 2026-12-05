//! Finding schemas on disk: the folders that hold them, each folder's schemas in file name order,
//! and the units a compile target names.

use std::path::{Component, Path, PathBuf};

use courier_compiler::schema::SourceFile;

use crate::command::Target;
use crate::error::Error;

/// Folders never searched for schemas, besides hidden ones.
const SKIPPED_FOLDERS: [&str; 4] = ["node_modules", "Packages", "DevPackages", "target"];

/// A folder's schemas, compiled together into `output`.
pub(crate) struct Unit {
    pub(crate) schemas: Vec<PathBuf>,
    pub(crate) output: PathBuf,
}

/// A schema read in: its file name and its text.
pub(crate) struct Source {
    pub(crate) name: String,
    pub(crate) text: String,
}

impl Source {
    /// The schema as the compiler and editor functions take it.
    pub(crate) fn file(&self) -> SourceFile<'_> {
        SourceFile { name: &self.name, text: &self.text }
    }
}

/// The text of the schema at `path`, without the byte order mark some editors put first, which
/// the editor's own copy of an open file does not have either.
pub(crate) fn read_schema(path: &Path) -> std::io::Result<String> {
    let text = std::fs::read_to_string(path)?;
    Ok(match text.strip_prefix('\u{feff}') {
        Some(rest) => rest.to_string(),
        None => text,
    })
}

/// Whether `path` names a schema: a `.courier` file.
pub(crate) fn is_schema(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "courier")
}

/// Whether `path` is a schema on disk: a `.courier` file, or a link to one, and not a folder that
/// happens to be named like one.
fn is_schema_file(path: &Path) -> bool {
    is_schema(path) && path.is_file()
}

/// The file name of `path`, or an empty string for a path that has none.
pub(crate) fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(String::new, |name| name.to_string_lossy().into_owned())
}

/// The schemas' file names, joined with commas.
pub(crate) fn file_names(schemas: &[PathBuf]) -> String {
    let names: Vec<String> = schemas.iter().map(|path| file_name(path)).filter(|name| !name.is_empty()).collect();
    names.join(", ")
}

/// The folder `path` is in, or an empty path for a path that has none.
fn folder_of(path: &Path) -> PathBuf {
    path.parent().map_or_else(PathBuf::new, Path::to_path_buf)
}

/// `path` without `.` components or `name/..` pairs, or `.` when nothing is left. It works on the
/// text alone, without asking the file system.
pub(crate) fn tidy_path(path: &Path) -> PathBuf {
    let mut tidied = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir if matches!(tidied.components().next_back(), Some(Component::Normal(_))) => {
                tidied.pop();
            }
            other => tidied.push(other),
        }
    }
    if tidied.as_os_str().is_empty() { PathBuf::from(".") } else { tidied }
}

/// Puts one folder's schemas in the order they are compiled in, which decides their ids: by path,
/// which in one folder is by file name. A schema listed twice is kept once.
pub(crate) fn sort_schemas(schemas: &mut Vec<PathBuf>) {
    schemas.sort();
    schemas.dedup();
}

/// The schemas in `folder`, in the order they are compiled in (`sort_schemas`). An unreadable
/// folder has none.
pub(crate) fn schemas_in(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder) else { return Vec::new() };
    let mut schemas: Vec<PathBuf> =
        entries.flatten().map(|entry| entry.path()).filter(|path| is_schema_file(path)).collect();
    sort_schemas(&mut schemas);
    schemas
}

/// Adds `folder` and every folder below it that holds a schema to `found`, skipping hidden folders
/// and `SKIPPED_FOLDERS`. A link to a folder (a symbolic link, or a junction on Windows) is not
/// followed: one that points back up would send the search round the loop until the path grew
/// too long to open, finding the same folders again under a longer name each time, and one that
/// points elsewhere would compile that folder under a second name.
fn find_schema_folders(folder: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    let mut has_schema = false;
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        // An entry's own type, unlike `Path::is_dir`, does not follow a link: a link to a folder
        // is neither a folder nor a file here.
        let Ok(file_type) = entry.file_type() else { continue };
        if file_type.is_dir() {
            if !name.starts_with('.') && !SKIPPED_FOLDERS.contains(&name.as_str()) {
                find_schema_folders(&path, found);
            }
        } else if is_schema_file(&path) {
            has_schema = true;
        }
    }
    if has_schema {
        found.push(folder.to_path_buf());
    }
}

/// Every folder from `root` down that holds a schema, sorted.
pub(crate) fn schema_folders(root: &Path) -> Vec<PathBuf> {
    let mut folders = Vec::new();
    find_schema_folders(root, &mut folders);
    folders.sort();
    folders
}

/// The units `target` names, each with where it is written.
///
/// # Errors
///
/// `Error::NoSchemas` when a path names a folder with no schema in it.
pub(crate) fn units(target: &Target) -> Result<Vec<Unit>, Error> {
    match target {
        Target::EveryFolder => Ok(schema_folders(Path::new("."))
            .into_iter()
            .map(|folder| Unit { schemas: schemas_in(&folder), output: tidy_path(&folder) })
            .collect()),
        Target::Path { input, output } => {
            let (schemas, folder) = if input.is_dir() {
                (schemas_in(input), input.clone())
            } else {
                (vec![input.clone()], folder_of(input))
            };
            if schemas.is_empty() {
                return Err(Error::NoSchemas(input.clone()));
            }
            let output = output.clone().unwrap_or_else(|| tidy_path(&folder));
            Ok(vec![Unit { schemas, output }])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_schema_is_read_without_its_byte_order_mark() {
        let path = std::env::temp_dir().join(format!("courier-bom-test-{}.courier", std::process::id()));
        std::fs::write(&path, "\u{feff}event Hit from Client {}\n").expect("written");
        let text = read_schema(&path).expect("read");
        let _ = std::fs::remove_file(&path);
        assert_eq!(text, "event Hit from Client {}\n");
    }

    /// Makes `link` a link to the folder `target`: a symbolic link, or on Windows a junction,
    /// which needs no administrator rights where a symbolic link does.
    fn link_folder(target: &Path, link: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).expect("a symbolic link can be made in the temp folder");
        #[cfg(windows)]
        {
            let made =
                std::process::Command::new("cmd").arg("/C").arg("mklink").arg("/J").arg(link).arg(target).output();
            assert!(made.is_ok_and(|output| output.status.success()), "a junction can be made in the temp folder");
        }
    }

    #[test]
    fn the_search_skips_linked_folders_and_folders_named_like_schemas() {
        let root = std::env::temp_dir().join(format!("courier-schemas-test-{}", std::process::id()));
        let schemas = root.join("schemas");
        // What a run that failed before cleaning up left behind; there is usually nothing.
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(schemas.join("folder.courier")).expect("the temp folder can be written");
        std::fs::write(schemas.join("a.courier"), "").expect("the temp folder can be written");
        // A link back up to the root: followed, it would find the schemas again at every turn.
        link_folder(&root, &schemas.join("loop"));

        let mut found = Vec::new();
        find_schema_folders(&root, &mut found);
        let in_folder = schemas_in(&schemas);
        std::fs::remove_dir_all(&root).expect("the temp folder can be removed");

        assert_eq!(found, std::slice::from_ref(&schemas), "the linked folder is not searched");
        assert_eq!(in_folder, [schemas.join("a.courier")], "a folder named like a schema is no schema");
    }
}
