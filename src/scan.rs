use std::fs::{self, Metadata};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::UNIX_EPOCH;

use crate::library::File;

#[derive(Default)]
pub struct Scan {
    pub files: Vec<File>,
    /// folders and entries that could not be read, so nothing is known about them
    pub failed: Vec<String>,
}

static IGNORED: std::sync::OnceLock<std::sync::RwLock<Vec<String>>> = std::sync::OnceLock::new();

pub fn set_ignored(names: Vec<String>) {
    let list = IGNORED.get_or_init(|| std::sync::RwLock::new(Vec::new()));
    *list.write().unwrap_or_else(|e| e.into_inner()) = names
        .into_iter()
        .map(|n| n.trim().to_lowercase())
        .filter(|n| !n.is_empty())
        .collect();
}

pub fn skipped(name: &str) -> bool {
    name == "__MACOSX"
        || name.eq_ignore_ascii_case(".git")
        || name.eq_ignore_ascii_case(crate::team::DIR)
        || name.starts_with("._")
        || name.eq_ignore_ascii_case("$RECYCLE.BIN")
        || name.eq_ignore_ascii_case("System Volume Information")
        || IGNORED.get().is_some_and(|l| {
            l.read()
                .is_ok_and(|l| l.iter().any(|n| n.eq_ignore_ascii_case(name)))
        })
}

pub fn file(path: String, meta: &Metadata) -> File {
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs() as i64);
    File::new(path, meta.len(), modified)
}

/// walks a folder without following symlinks or junctions below it, leaving out `own`
/// (lowercase); `stop` abandons the walk, the result is then incomplete
pub fn scan(dir: &Path, own: &str, stop: &AtomicBool) -> Scan {
    let mut out = Scan::default();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let failed = || dir.to_string_lossy().into_owned();
        let Ok(entries) = fs::read_dir(&dir) else {
            out.failed.push(failed());
            continue;
        };
        for entry in entries {
            if stop.load(Ordering::Relaxed) {
                return out;
            }
            let Ok(entry) = entry else {
                out.failed.push(failed());
                break;
            };
            if skipped(&entry.file_name().to_string_lossy()) {
                continue;
            }
            let path = entry.path();
            // a name that is not valid unicode cannot be stored as it is
            let Some(text) = path.to_str() else {
                out.failed.push(path.to_string_lossy().into_owned());
                continue;
            };
            match entry.metadata() {
                Ok(meta) if meta.is_symlink() => {}
                Ok(meta) if meta.is_dir() => {
                    if text.to_lowercase() != own {
                        pending.push(path);
                    }
                }
                Ok(meta) => out.files.push(file(text.to_owned(), &meta)),
                Err(_) => out.failed.push(text.to_owned()),
            }
        }
    }
    out
}
