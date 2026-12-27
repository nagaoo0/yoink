//! trial runs, moves and the undo log for coding agents

use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};

use crate::library::{File, Library, prefix};
use crate::links;
use crate::unreal::is_package;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Entry {
    pub from: String,
    pub to: String,
}

#[derive(Serialize)]
pub struct Plan {
    pub dry_run: bool,
    pub code: String,
    pub ready: bool,
    pub moving: usize,
    pub entries: Vec<Entry>,
    pub problems: Vec<String>,
    pub clashes: Vec<String>,
    pub lost_textures: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Batch {
    pub id: i64,
    pub time: i64,
    pub moves: Vec<Entry>,
    pub undone: bool,
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// absolute, backslashes, no . or .. inside, no trailing slash except drive root
pub fn clean_path(path: &str) -> Option<String> {
    let raw = path.trim().trim_matches('"').replace('/', "\\");
    if raw.is_empty() {
        return None;
    }
    let absolute = std::path::absolute(&raw).ok()?;
    let mut out = String::new();
    for component in absolute.components() {
        match component {
            Component::Prefix(prefix) => out.push_str(&prefix.as_os_str().to_string_lossy()),
            Component::RootDir => out.push('\\'),
            Component::CurDir => {}
            Component::ParentDir => {
                let cut = out.rfind('\\').filter(|&i| i > 2)?;
                out.truncate(cut);
            }
            Component::Normal(part) => {
                if !out.is_empty() && !out.ends_with('\\') {
                    out.push('\\');
                }
                out.push_str(&part.to_string_lossy());
            }
        }
    }
    while out.ends_with('\\') && out.len() > 3 {
        out.pop();
    }
    if out.as_bytes().get(1) == Some(&b':') {
        out[..1].make_ascii_uppercase();
    }
    Some(out)
}

fn under(path: &str, root: &str) -> bool {
    path.to_lowercase()
        .starts_with(&prefix(root).to_lowercase())
}

fn under_any(path: &str, roots: &[String]) -> bool {
    roots.iter().any(|root| under(path, root))
}

fn inside(a: &str, b: &str) -> bool {
    a.to_lowercase().starts_with(&(prefix(b).to_lowercase()))
}

fn drive(path: &str) -> Option<String> {
    (path.len() >= 2).then(|| path[..2].to_lowercase())
}

fn touches_git(path: &str) -> bool {
    path.split('\\')
        .any(|part| part.eq_ignore_ascii_case(".git"))
}

fn clashes_with_git(a: &str, b: &str) -> bool {
    touches_git(a) || touches_git(b)
}

fn unreal_inside(path: &str, roots: &[String]) -> bool {
    if is_package(path) || path.to_lowercase().ends_with(".umap") {
        return true;
    }
    let lower = path.to_lowercase();
    roots.iter().any(|root| {
        let root_lower = prefix(root).to_lowercase();
        if let Some(rest) = lower.strip_prefix(&root_lower) {
            rest.split('\\').any(|part| part == "content")
        } else {
            false
        }
    })
}

fn count_files(library: &Library, from: &str) -> usize {
    let files = &library.files;
    let at = files.partition_point(|f| f.path.as_str() < from);
    let mut total = 0;
    for file in &files[at..] {
        if file.path == from || inside(&file.path, from) {
            total += 1;
        } else {
            break;
        }
    }
    total
}

fn map_path(path: &str, entries: &[Entry]) -> String {
    for entry in entries {
        if path == entry.from {
            return entry.to.clone();
        }
        if inside(path, &entry.from) {
            let rest = &path[entry.from.len()..];
            return format!("{}{rest}", entry.to);
        }
    }
    path.to_owned()
}

fn code_of(entries: &[Entry]) -> String {
    let mut pairs: Vec<String> = entries
        .iter()
        .map(|e| format!("{}\0{}", e.from.to_lowercase(), e.to.to_lowercase()))
        .collect();
    pairs.sort();
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in pairs.join("\n").as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

pub(crate) fn model_ext(path: &str) -> bool {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "obj"
            | "fbx"
            | "gltf"
            | "glb"
            | "dae"
            | "blend"
            | "blend1"
            | "usd"
            | "usda"
            | "usdc"
            | "uasset"
            | "umap"
            | "ma"
            | "mb"
    )
}

/// what would happen if these moves were made; nothing on disk changes
pub fn plan(library: &Library, raw: &[(String, String)]) -> Plan {
    let mut problems = Vec::new();
    let mut clashes = Vec::new();
    let mut entries = Vec::new();
    let roots = &library.roots;
    if raw.is_empty() {
        problems.push("no moves given".into());
    }
    for (from_raw, to_raw) in raw {
        let Some(from) = clean_path(from_raw) else {
            problems.push(format!("not a usable path: '{from_raw}'"));
            continue;
        };
        let Some(to) = clean_path(to_raw) else {
            problems.push(format!("not a usable path: '{to_raw}'"));
            continue;
        };
        // a file path is taken as the index spells it
        let from = library
            .files
            .binary_search_by(|f| f.path.as_str().cmp(from.as_str()))
            .ok()
            .map(|i| library.files[i].path.clone())
            .unwrap_or(from);
        if from_raw.trim().is_empty() || to_raw.trim().is_empty() {
            problems.push("each move needs a source and a destination".into());
            continue;
        }
        let source = Path::new(&from);
        if !source.exists() {
            problems.push(format!("{from} does not exist on disk"));
            continue;
        }
        if !under_any(&from, roots) {
            problems.push(format!("{from} is not inside the library"));
        }
        if !under_any(&to, roots) {
            problems.push(format!("{to} would be outside the library"));
        }
        if roots
            .iter()
            .any(|root| root.eq_ignore_ascii_case(&from) || inside(root, &from))
        {
            problems.push(format!("{from} is a library folder and cannot be moved"));
        }
        if drive(&from) != drive(&to) {
            problems.push(format!(
                "{from} -> {to}: moving to another drive is not allowed"
            ));
        }
        if from.eq_ignore_ascii_case(&to) && from != to {
            // changing only the spelling of a name is fine
        } else if Path::new(&to).exists() {
            clashes.push(format!("{to} already exists"));
        }
        if clashes_with_git(&from, &to) {
            problems.push(format!("{from} -> {to}: a .git folder is never touched"));
        }
        if unreal_inside(&from, roots) {
            problems.push(format!(
                "{from} is inside an Unreal project or asset pack; move the whole project or pack folder as one"
            ));
        }
        if source.is_dir() && inside(&to, &from) {
            problems.push(format!("{from} cannot be moved into itself ({to})"));
        }
        entries.push(Entry { from, to });
    }
    // no two moves may overlap, and destinations must differ
    for i in 0..entries.len() {
        for j in i + 1..entries.len() {
            let (a, b) = (&entries[i], &entries[j]);
            let overlap =
                |x: &str, y: &str| x.eq_ignore_ascii_case(y) || inside(x, y) || inside(y, x);
            if overlap(&a.from, &b.from)
                || overlap(&a.from, &b.to)
                || overlap(&a.to, &b.from)
                || overlap(&a.to, &b.to)
            {
                problems.push(format!(
                    "moves overlap: {} -> {} and {} -> {}",
                    a.from, a.to, b.from, b.to
                ));
            }
        }
    }
    entries
        .dedup_by(|a, b| a.from.eq_ignore_ascii_case(&b.from) && a.to.eq_ignore_ascii_case(&b.to));

    let moving: usize = entries.iter().map(|e| count_files(library, &e.from)).sum();
    let lost_textures = if problems.is_empty() {
        lost_textures(library, &entries)
    } else {
        Vec::new()
    };
    let code = code_of(&entries);
    Plan {
        dry_run: true,
        code,
        ready: problems.is_empty() && clashes.is_empty(),
        moving,
        entries,
        problems,
        clashes,
        lost_textures,
    }
}

fn lost_textures(library: &Library, entries: &[Entry]) -> Vec<String> {
    let mapped: Vec<Arc<File>> = library
        .files
        .iter()
        .map(|file| {
            let new_path = map_path(&file.path, entries);
            if new_path == file.path {
                return file.clone();
            }
            let mut moved = File::new(new_path, file.size, file.modified);
            if let Some(class) = &file.class {
                moved.set_class(class.clone());
            }
            Arc::new(moved)
        })
        .collect();
    let after = Library::new(library.roots.clone(), mapped);
    let mut warnings = Vec::new();
    for entry in entries {
        let candidates: Vec<&Arc<File>> = if Path::new(&entry.from).is_file() {
            library
                .files
                .iter()
                .filter(|f| f.path == entry.from)
                .collect()
        } else {
            library
                .files
                .iter()
                .filter(|f| inside(&f.path, &entry.from))
                .collect()
        };
        for file in candidates {
            if !model_ext(&file.path) {
                continue;
            }
            let new_path = map_path(&file.path, entries);
            if new_path == file.path {
                continue;
            }
            let stored = links::stored(Path::new(&file.path));
            if stored.is_empty() {
                continue;
            }
            let before = links::missing(library, file, &stored);
            let Some(new_file) = after.files.iter().find(|f| f.path == new_path) else {
                continue;
            };
            let missing: Vec<String> = links::missing(&after, new_file, &stored)
                .into_iter()
                .filter(|p| !before.contains(p))
                .collect();
            if !missing.is_empty() {
                warnings.push(format!("{} would lose: {}", file.path, missing.join(", ")));
            }
        }
    }
    warnings
}

fn wide(path: &str) -> Vec<u16> {
    std::ffi::OsStr::new(path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// renames one file or folder; Windows refuses an existing destination or another drive
pub fn rename(from: &str, to: &str) -> Result<(), String> {
    if let Some(parent) = Path::new(to).parent() {
        fs::create_dir_all(parent).map_err(|e| format!("cannot make {}: {e}", parent.display()))?;
    }
    let (from_w, to_w) = (wide(from), wide(to));
    // SAFETY: both are terminated wide strings that live for the call
    let ok = unsafe { MoveFileExW(from_w.as_ptr(), to_w.as_ptr(), MOVEFILE_WRITE_THROUGH) };
    if ok == 0 {
        Err(format!(
            "cannot move {from} to {to}: {}",
            std::io::Error::last_os_error()
        ))
    } else {
        Ok(())
    }
}

fn log_file(data_dir: &Path) -> PathBuf {
    data_dir.join("moves.json")
}

pub fn load_log(data_dir: &Path) -> Vec<Batch> {
    fs::read(log_file(data_dir))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_log(data_dir: &Path, log: &[Batch]) -> Result<(), String> {
    let new = data_dir.join("moves.json.new");
    let bytes =
        serde_json::to_vec_pretty(log).map_err(|e| format!("cannot write the move log: {e}"))?;
    fs::write(&new, bytes).map_err(|e| format!("cannot write the move log: {e}"))?;
    fs::rename(&new, log_file(data_dir)).map_err(|e| format!("cannot write the move log: {e}"))
}

pub fn next_batch(log: &[Batch], moves: Vec<Entry>) -> Batch {
    Batch {
        id: log.iter().map(|b| b.id).max().unwrap_or(0) + 1,
        time: now(),
        moves,
        undone: false,
    }
}

pub fn reverse(entries: &[Entry]) -> Vec<Entry> {
    entries
        .iter()
        .rev()
        .map(|e| Entry {
            from: e.to.clone(),
            to: e.from.clone(),
        })
        .collect()
}

/// checks an undo can run before changing anything
pub fn undo_problems(entries: &[Entry]) -> Vec<String> {
    let mut problems = Vec::new();
    for entry in entries {
        if !Path::new(&entry.from).exists() {
            problems.push(format!("{} is no longer there", entry.from));
        }
        if Path::new(&entry.to).exists() {
            problems.push(format!("{} already exists again", entry.to));
        }
    }
    problems
}
