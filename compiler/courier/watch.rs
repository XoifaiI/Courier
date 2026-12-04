//! `courier watch`: compiling every folder of schemas again whenever its schemas change.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use courier_compiler::codegen::Options;

use crate::generate::compile_and_report;
use crate::schemas::{schema_folders, schemas_in, tidy_path};

/// How often `courier watch` looks for folders that hold schemas.
const RESCAN_INTERVAL: Duration = Duration::from_secs(2);

/// How often `courier watch` checks the schemas of the folders it knows.
const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Each schema's path, and when it was last changed if that can be read.
type Snapshot = Vec<(PathBuf, Option<SystemTime>)>;

/// A folder `courier watch` compiles, and its schemas as they were when it last did.
struct WatchedFolder {
    output: PathBuf,
    snapshot: Snapshot,
}

/// The schemas as they are now.
fn snapshot(schemas: &[PathBuf]) -> Snapshot {
    schemas
        .iter()
        .map(|path| (path.clone(), std::fs::metadata(path).and_then(|metadata| metadata.modified()).ok()))
        .collect()
}

/// Compiles each folder of schemas whenever its schemas change, appear or go, until the process is
/// stopped. A folder found once stays watched.
pub(crate) fn watch(options: &Options) -> ! {
    println!("watching for changes; stop with Ctrl+C");
    let mut watched: BTreeMap<PathBuf, WatchedFolder> = BTreeMap::new();
    let mut last_scan: Option<Instant> = None;
    loop {
        if last_scan.is_none_or(|scanned| scanned.elapsed() >= RESCAN_INTERVAL) {
            last_scan = Some(Instant::now());
            for folder in schema_folders() {
                let output = tidy_path(&folder);
                watched.entry(folder).or_insert(WatchedFolder { output, snapshot: Vec::new() });
            }
        }
        for (folder, watched_folder) in &mut watched {
            let schemas = schemas_in(folder);
            let current = snapshot(&schemas);
            if current == watched_folder.snapshot {
                continue;
            }
            watched_folder.snapshot = current;
            if schemas.is_empty() {
                println!("{} holds no schema now; what it compiled to is left as it is", folder.display());
            } else {
                compile_and_report(options, &schemas, &watched_folder.output);
            }
        }
        thread::sleep(POLL_INTERVAL);
    }
}
