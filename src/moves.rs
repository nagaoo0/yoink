//! trial runs, moves and the undo log for coding agents

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use windows_sys::Win32::Storage::FileSystem::{
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};

use crate::library::{File, Library, prefix};
use crate::links;
use crate::packed;
use crate::repo;
use crate::unreal::{self, is_package};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Entry {
    pub from: String,
    pub to: String,
    /// the creation time of the item, which tells it from another one; old logs have none
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<u64>,
}

pub fn created(path: &str) -> Option<u64> {
    fs::symlink_metadata(path).ok().map(|m| m.creation_time())
}

impl Entry {
    /// whether what is at `path` can be the item this entry moved
    pub fn is_item(&self, path: &str) -> bool {
        self.created.is_none_or(|c| created(path) == Some(c))
    }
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
    /// what could not be checked, and what the moves mean for git
    pub warnings: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Batch {
    pub id: i64,
    pub time: i64,
    pub moves: Vec<Entry>,
    pub undone: bool,
    /// an undo of this one was started
    #[serde(default)]
    pub undoing: bool,
    /// folders this move had to create, deepest first
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub made: Vec<String>,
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
                // a colon here names a stream of a file or folder
                if part.to_string_lossy().contains(':') {
                    return None;
                }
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

/// what follows `folder` in a path strictly below it, from the separator on, ignoring case.
/// compared part by part, as the lowercase of a letter can have another length
pub fn below<'a>(path: &'a str, folder: &str) -> Option<&'a str> {
    let mut parts = path.split('\\');
    let mut at = 0;
    for want in folder.trim_end_matches('\\').split('\\') {
        let part = parts.next()?;
        if !part
            .chars()
            .flat_map(char::to_lowercase)
            .eq(want.chars().flat_map(char::to_lowercase))
        {
            return None;
        }
        at += part.len() + 1;
    }
    (at < path.len()).then(|| &path[at - 1..])
}

/// a clean path with the parts that exist spelled as on disk, the rest as given.
/// `cache` saves reading a folder again for its other entries
pub(crate) fn disk_spelling(path: &str, cache: &mut HashMap<String, String>) -> String {
    let Some((parent, name)) = path.rsplit_once('\\') else {
        return path.to_owned();
    };
    // a drive or a share is as far up as there is to look
    if name.is_empty()
        || parent.is_empty()
        || parent == "\\"
        || (parent.starts_with(r"\\") && parent[2..].split('\\').count() < 2)
    {
        return path.to_owned();
    }
    let lower = path.to_lowercase();
    if let Some(found) = cache.get(&lower) {
        return found.clone();
    }
    let parent = disk_spelling(parent, cache);
    let wanted = name.to_lowercase();
    let found = fs::read_dir(prefix(&parent)).ok().and_then(|dir| {
        dir.flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .find(|n| n.to_lowercase() == wanted)
    });
    let spelled = prefix(&parent) + found.as_deref().unwrap_or(name);
    cache.insert(lower, spelled.clone());
    spelled
}

/// the real path of the nearest folder of `path` that exists, itself included
pub(crate) fn real_folder(path: &str) -> Option<String> {
    Path::new(path)
        .ancestors()
        .find(|dir| dir.is_dir())
        .and_then(|dir| fs::canonicalize(dir).ok())
        .map(|real| real.to_string_lossy().into_owned())
}

/// whether `folder`, followed through junctions and links, is in a library folder
pub(crate) fn really_inside(folder: &str, roots: &[String]) -> bool {
    let Some(real) = real_folder(folder) else {
        return false;
    };
    roots
        .iter()
        .filter_map(|root| fs::canonicalize(root).ok())
        .any(|root| {
            let root = root.to_string_lossy();
            real.to_lowercase() == root.to_lowercase() || inside(&real, &root)
        })
}

/// a project file, a project's Content folder, or anything in its other needed folders.
/// read by the real path, so short names give the same answer
fn splits_a_project(path: &str, roots: &[String]) -> bool {
    let Ok(real) = fs::canonicalize(path) else {
        return false;
    };
    let is_project = |p: &Path| {
        p.extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("uproject"))
    };
    if real.is_file() && is_project(&real) {
        return true;
    }
    let roots: Vec<_> = roots
        .iter()
        .filter_map(|r| fs::canonicalize(r).ok())
        .collect();
    for dir in real.ancestors().skip(1) {
        let mut below = real.strip_prefix(dir).into_iter().flatten();
        let first = below.next().map(|p| p.to_string_lossy().to_lowercase());
        let needed = match first.as_deref() {
            Some("config" | "plugins" | "source") => true,
            Some("content") => below.next().is_none() && real.is_dir(),
            _ => false,
        };
        if needed && fs::read_dir(dir).is_ok_and(|d| d.flatten().any(|e| is_project(&e.path()))) {
            return true;
        }
        if roots.iter().any(|r| r == dir) {
            break;
        }
    }
    false
}

fn under_any(path: &str, roots: &[String]) -> bool {
    roots.iter().any(|root| inside(path, root))
}

fn inside(a: &str, b: &str) -> bool {
    below(a, b).is_some()
}

fn drive(path: &str) -> Option<String> {
    (path.len() >= 2).then(|| path[..2].to_lowercase())
}

pub(crate) fn touches_git(path: &str) -> bool {
    path.split('\\')
        .any(|part| part.eq_ignore_ascii_case(".git"))
}

/// whether what the path really leads to is in a .git folder, under whatever name
pub(crate) fn really_in_git(path: &str) -> bool {
    fs::canonicalize(path).is_ok_and(|real| touches_git(&real.to_string_lossy()))
}

/// refuses a path in the library that reaches its file under another name, such as a
/// short name or through a junction: the index, tags and undo know the real one only.
/// both sides are followed to the disk, so a library behind a junction is fine
pub(crate) fn real_name(path: &str, roots: &[String]) -> Result<(), String> {
    let Ok(real) = fs::canonicalize(path) else {
        return Ok(());
    };
    let real = real.to_string_lossy();
    let mut known = None;
    let mut inside_library = false;
    for root in roots {
        let Some(given) = below(path, root) else {
            continue;
        };
        inside_library = true;
        let Ok(real_root) = fs::canonicalize(root) else {
            continue;
        };
        if let Some(rest) = below(&real, &real_root.to_string_lossy()) {
            if rest.to_lowercase() == given.to_lowercase() {
                return Ok(());
            }
            known.get_or_insert_with(|| format!("{}{rest}", root.trim_end_matches('\\')));
        }
    }
    match known {
        Some(known) => Err(format!("{path} is another name for {known}; use that path")),
        None if inside_library => Err(format!(
            "{path} is reached through a link that leaves the library"
        )),
        None => Ok(()),
    }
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

/// sources by lowercased path: a path and its parents are looked up, so the cost
/// does not grow with the number of moves
pub(crate) struct Moved(HashMap<String, String>);

impl Moved {
    pub(crate) fn new(entries: &[Entry]) -> Moved {
        Moved(
            entries
                .iter()
                .map(|e| (e.from.to_lowercase(), e.to.clone()))
                .collect(),
        )
    }

    /// where the path goes, None when it stays
    pub(crate) fn get(&self, path: &str) -> Option<String> {
        let lower = path.to_lowercase();
        // lowercase never adds or takes a separator, so the two stay in step
        let ends = |p: &str| {
            let mut ends: Vec<usize> = p.match_indices('\\').map(|(i, _)| i).collect();
            ends.push(p.len());
            ends
        };
        ends(path)
            .into_iter()
            .zip(ends(&lower))
            .find_map(|(end, low)| {
                let to = self.0.get(&lower[..low])?;
                Some(format!("{to}{}", &path[end..]))
            })
    }
}

/// pairs of moves where a source or destination is equal to or inside one of the other's
fn overlaps(entries: &[Entry]) -> Vec<String> {
    let mut at: HashMap<String, Vec<(usize, bool)>> = HashMap::new();
    for (i, e) in entries.iter().enumerate() {
        at.entry(e.from.to_lowercase())
            .or_default()
            .push((i, false));
        at.entry(e.to.to_lowercase()).or_default().push((i, true));
    }
    let mut pairs = BTreeSet::new();
    for (i, e) in entries.iter().enumerate() {
        for path in [e.from.to_lowercase(), e.to.to_lowercase()] {
            let ends = path.match_indices('\\').map(|(end, _)| end);
            for end in ends.chain([path.len()]) {
                for &(j, _) in at.get(&path[..end]).into_iter().flatten() {
                    if i != j {
                        pairs.insert((i.min(j), i.max(j)));
                    }
                }
            }
        }
    }
    pairs
        .into_iter()
        .map(|(i, j)| {
            let (a, b) = (&entries[i], &entries[j]);
            format!(
                "moves overlap: {} -> {} and {} -> {}",
                a.from, a.to, b.from, b.to
            )
        })
        .collect()
}

/// how long one request may spend reading models
const CHECK_TIME: Duration = Duration::from_secs(15);

/// the stored paths read for one request, until its time is up
pub(crate) struct Check {
    until: Instant,
    read: HashMap<String, Vec<String>>,
    skipped: HashSet<String>,
}

impl Check {
    pub(crate) fn new() -> Check {
        Check {
            until: Instant::now() + CHECK_TIME,
            read: HashMap::new(),
            skipped: HashSet::new(),
        }
    }

    /// None once the time is up
    pub(crate) fn stored(&mut self, path: &str) -> Option<Vec<String>> {
        if Instant::now() >= self.until {
            self.skipped.insert(path.to_owned());
            return None;
        }
        let stored = self
            .read
            .entry(path.to_owned())
            .or_insert_with(|| links::stored(Path::new(path)));
        Some(stored.clone())
    }

    pub(crate) fn warning(&self) -> Option<String> {
        let missed = self
            .skipped
            .iter()
            .filter(|p| !self.read.contains_key(*p))
            .count();
        (missed > 0).then(|| {
            format!(
                "only {} of {} nearby models were checked in time",
                self.read.len(),
                self.read.len() + missed
            )
        })
    }
}

fn parent_of(path: &str) -> Option<&str> {
    path.rsplit_once('\\').map(|(parent, _)| parent)
}

/// the models that move, then those that stay under the folder above the folder of a
/// moved file (for a moved folder, the folder above it), nearest first.
/// a model elsewhere that names a file by its full path is not noticed
pub(crate) fn nearby<'a>(library: &'a Library, items: &[&str]) -> Vec<&'a Arc<File>> {
    let mut near: HashMap<String, u8> = HashMap::new();
    let mut moving = HashSet::new();
    for item in items {
        moving.insert(item.to_lowercase());
        let is_file = library
            .files
            .binary_search_by(|f| f.path.as_str().cmp(item))
            .is_ok();
        let mut folder = if is_file {
            parent_of(item)
        } else {
            Some(*item)
        };
        for rank in [1, 2] {
            let Some(at) = folder else { break };
            let best = near.entry(at.to_lowercase()).or_insert(rank);
            *best = rank.min(*best);
            folder = parent_of(at);
        }
    }
    let mut found: Vec<(u8, &Arc<File>)> = library
        .files
        .iter()
        .filter(|f| model_ext(&f.path) && packed::zip_in(&library.files, &f.path).is_none())
        .filter_map(|f| {
            let lower = f.path.to_lowercase();
            let mut rank = None;
            let ends = lower.match_indices('\\').map(|(end, _)| end);
            for end in ends.chain([lower.len()]) {
                let above = &lower[..end];
                if moving.contains(above) {
                    return Some((0, f));
                }
                if let Some(&r) = near.get(above) {
                    rank = Some(rank.map_or(r, |best: u8| best.min(r)));
                }
            }
            Some((rank?, f))
        })
        .collect();
    found.sort_by_key(|&(rank, _)| rank);
    found.into_iter().map(|(_, f)| f).collect()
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
    let mut spellings = HashMap::new();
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
        // folders that exist are taken as the disk spells them, the index and the tags
        // use that. the new last name stays as typed, so capitals can be changed
        let from = disk_spelling(&from, &mut spellings);
        let to = match to.rsplit_once('\\') {
            Some((parent, name)) if !name.is_empty() => {
                prefix(&disk_spelling(parent, &mut spellings)) + name
            }
            _ => to,
        };
        if from_raw.trim().is_empty() || to_raw.trim().is_empty() {
            problems.push("each move needs a source and a destination".into());
            continue;
        }
        let source = Path::new(&from);
        if !source.exists() {
            problems.push(format!("{from} does not exist on disk"));
            continue;
        }
        if source.is_symlink() {
            problems.push(format!(
                "{from} is a link or junction and is not moved; move what it points to"
            ));
        }
        if !under_any(&from, roots) {
            problems.push(format!("{from} is not inside the library"));
        }
        let existing = Path::new(&to).ancestors().find(|p| p.exists());
        let existing = existing.and_then(Path::to_str).unwrap_or_default();
        problems.extend(real_name(&from, roots).err());
        problems.extend(real_name(existing, roots).err());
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
        let real_ok = |path: &str| parent_of(path).is_none_or(|p| really_inside(p, roots));
        if under_any(&from, roots) && !real_ok(&from) {
            problems.push(format!(
                "{from} is reached through a link that leaves the library"
            ));
        }
        if under_any(&to, roots) && !real_ok(&to) {
            problems.push(format!(
                "{to} is reached through a link that leaves the library"
            ));
        }
        if splits_a_project(&from, roots) {
            problems.push(format!(
                "{from} belongs to an Unreal project; move the whole project folder"
            ));
        }
        if touches_git(&from)
            || touches_git(&to)
            || really_in_git(&from)
            || real_folder(&to).is_some_and(|real| touches_git(&real))
        {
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
        entries.push(Entry {
            from,
            to,
            created: None,
        });
    }
    finish(library, entries, problems, clashes)
}

/// the rest of a plan, which needs the library and nearby models only
fn finish(
    library: &Library,
    mut entries: Vec<Entry>,
    mut problems: Vec<String>,
    clashes: Vec<String>,
) -> Plan {
    // no two moves may overlap, and destinations must differ
    problems.extend(overlaps(&entries));
    entries
        .dedup_by(|a, b| a.from.eq_ignore_ascii_case(&b.from) && a.to.eq_ignore_ascii_case(&b.to));

    let map = Moved::new(&entries);
    let mut moved = library
        .files
        .iter()
        .filter(|f| packed::zip_in(&library.files, &f.path).is_none())
        .filter_map(|f| Some((PathBuf::from(&f.path), PathBuf::from(map.get(&f.path)?))));
    // enough to tell whether git lfs rules get lost
    let some: Vec<repo::Move> = moved.by_ref().take(200).collect();
    let moving = some.len() + moved.count();
    let mut lost = Vec::new();
    let mut check = Check::new();
    if problems.is_empty() {
        let sources: Vec<&str> = entries.iter().map(|e| e.from.as_str()).collect();
        let near = nearby(library, &sources);
        problems.extend(split_pack(library, &map, &near, &mut check));
        if problems.is_empty() {
            lost = lost_textures(library, &map, &near, &mut check);
        }
    }
    let mut warnings: Vec<String> = check.warning().into_iter().collect();
    if problems.is_empty() {
        warnings.extend(git_warnings(&entries, some));
    }
    let code = code_of(&entries);
    Plan {
        dry_run: true,
        code,
        ready: problems.is_empty() && clashes.is_empty(),
        moving,
        entries,
        problems,
        clashes,
        lost_textures: lost,
        warnings,
    }
}

/// how long a plan waits for git
const GIT_TIME: Duration = Duration::from_secs(3);

/// what the moves mean for the git repos around them
fn git_warnings(entries: &[Entry], files: Vec<repo::Move>) -> Vec<String> {
    let moves: Vec<repo::Move> = entries
        .iter()
        .map(|e| (e.from.clone().into(), e.to.clone().into()))
        .collect();
    let (tx, rx) = mpsc::channel();
    // on a thread of its own, a slow drive can hang even without git
    thread::spawn(move || tx.send(repo::move_warnings(&moves, &files, GIT_TIME)));
    rx.recv_timeout(GIT_TIME + Duration::from_secs(1))
        .unwrap_or_else(|_| vec!["git could not be checked in time".into()])
}

/// lowercase names a stored path can use for these files; packages go without extension
pub(crate) fn names_of<'a>(paths: impl Iterator<Item = &'a str>) -> HashSet<String> {
    let mut names = HashSet::new();
    for path in paths {
        let name = path.rsplit('\\').next().unwrap_or(path).to_lowercase();
        if is_package(&name)
            && let Some((stem, _)) = name.rsplit_once('.')
        {
            names.insert(stem.to_owned());
        }
        names.insert(name);
    }
    names
}

/// whether any stored path ends in one of the names, a cheap test before resolving
pub(crate) fn mentions(stored: &[String], names: &HashSet<String>) -> bool {
    stored.iter().any(|p| {
        let name = p.rsplit('\\').next().unwrap_or(p);
        names.contains(&name.to_lowercase())
    })
}

/// two paths without the folders they share, so how they lie to each other
fn apart(a: &str, b: &str) -> (String, String) {
    let (a, b) = (a.to_lowercase(), b.to_lowercase());
    let shared: usize = a
        .split_inclusive('\\')
        .zip(b.split_inclusive('\\'))
        .take_while(|(x, y)| x == y)
        .map(|(x, _)| x.len())
        .sum();
    (a[shared..].to_owned(), b[shared..].to_owned())
}

/// a package that moves without one it needs or is needed by, or away from it
fn split_pack(
    library: &Library,
    map: &Moved,
    near: &[&Arc<File>],
    check: &mut Check,
) -> Option<String> {
    let moves = |path: &str| {
        map.get(path)
            .is_some_and(|to| !to.eq_ignore_ascii_case(path))
    };
    let moving = names_of(
        near.iter()
            .filter(|f| is_package(f.name()) && moves(&f.path))
            .map(|f| f.path.as_str()),
    );
    if moving.is_empty() {
        return None;
    }
    // by name, so that each stored path is looked up among a few files only
    let mut named: HashMap<String, Vec<Arc<File>>> = HashMap::new();
    for file in library.files.iter().filter(|f| is_package(f.name())) {
        if let Some((stem, _)) = file.name().rsplit_once('.') {
            named
                .entry(stem.to_lowercase())
                .or_default()
                .push(file.clone());
        }
    }
    for file in near.iter().filter(|f| is_package(f.name())) {
        let goes = moves(&file.path);
        let Some(stored) = check.stored(&file.path) else {
            continue;
        };
        if !goes && !mentions(&stored, &moving) {
            continue;
        }
        for want in &stored {
            let name = want.rsplit('\\').next().unwrap_or(want).to_lowercase();
            let Some(candidates) = named.get(&name) else {
                continue;
            };
            let wanted = want.replace('\\', "/");
            let Some(other) = unreal::resolve(&wanted, &file.path, candidates) else {
                continue;
            };
            let goes_too = moves(&other.path);
            if goes && goes_too {
                let now = |path: &str| map.get(path).unwrap_or_default();
                if apart(&file.path, &other.path) != apart(&now(&file.path), &now(&other.path)) {
                    return Some(format!(
                        "{} and {} need each other and would end up differently placed; move the folder that holds both",
                        file.path, other.path
                    ));
                }
            }
            if goes_too != goes {
                let (mover, stayer) = if goes {
                    (&file.path, &other.path)
                } else {
                    (&other.path, &file.path)
                };
                return Some(format!(
                    "{mover} moves but {stayer} stays, and one needs the other; move them together"
                ));
            }
        }
    }
    None
}

fn lost_textures(
    library: &Library,
    map: &Moved,
    near: &[&Arc<File>],
    check: &mut Check,
) -> Vec<String> {
    let moved = names_of(
        library
            .files
            .iter()
            .filter(|f| map.get(&f.path).is_some_and(|to| to != f.path))
            .map(|f| f.path.as_str()),
    );
    let mut warnings = Vec::new();
    if moved.is_empty() {
        return warnings;
    }
    // the library as it would be, built only if some model could be affected
    let mut after: Option<Library> = None;
    for file in near {
        let new_path = map.get(&file.path).filter(|to| *to != file.path);
        // packages only need packages, which split_pack has looked at
        if new_path.is_none() && is_package(file.name()) {
            continue;
        }
        let Some(stored) = check.stored(&file.path) else {
            continue;
        };
        // a model that stays only matters if it names something that moves
        if stored.is_empty() || (new_path.is_none() && !mentions(&stored, &moved)) {
            continue;
        }
        let after = after.get_or_insert_with(|| {
            let mut files: Vec<Arc<File>> = library
                .files
                .iter()
                .map(|file| {
                    let Some(to) = map.get(&file.path) else {
                        return file.clone();
                    };
                    let mut moved = File::new(to, file.size, file.modified);
                    if let Some(class) = &file.class {
                        moved.set_class(class.clone());
                    }
                    Arc::new(moved)
                })
                .collect();
            files.sort_by(|a, b| a.path.cmp(&b.path));
            Library::new(library.roots.clone(), files)
        });
        let before = links::missing(library, file, &stored);
        let new_path = new_path.unwrap_or_else(|| file.path.clone());
        let Ok(at) = after.files.binary_search_by(|f| f.path.cmp(&new_path)) else {
            continue;
        };
        let missing: Vec<String> = links::missing(after, &after.files[at], &stored)
            .into_iter()
            .filter(|p| !before.contains(p))
            .collect();
        if !missing.is_empty() {
            warnings.push(format!("{} would lose: {}", file.path, missing.join(", ")));
        }
    }
    warnings
}

/// what the index holds below a folder: files, bytes and the newest change
pub fn folder_total(library: &Library, folder: &str) -> (usize, u64, i64) {
    let below = prefix(folder);
    let start = library.files.partition_point(|f| f.path < below);
    library.files[start..]
        .iter()
        .take_while(|f| f.path.starts_with(&below))
        // what is packed takes no room of its own
        .filter(|f| packed::zip_in(&library.files, &f.path).is_none())
        .fold((0, 0, 0), |(count, size, newest), f| {
            (count + 1, size + f.size, newest.max(f.modified))
        })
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
    rename_raw(from, to).map_err(|e| format!("cannot move {from} to {to}: {e}"))
}

/// the same with the error of windows, and no folders made
pub(crate) fn rename_raw(from: &str, to: &str) -> std::io::Result<()> {
    let (from_w, to_w) = (wide(from), wide(to));
    // SAFETY: both are terminated wide strings that live for the call
    let ok = unsafe { MoveFileExW(from_w.as_ptr(), to_w.as_ptr(), MOVEFILE_WRITE_THROUGH) };
    if ok == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn log_file(data_dir: &Path) -> PathBuf {
    data_dir.join("moves.json")
}

/// an empty log if there is none yet; one that cannot be read is never overwritten
pub fn load_log(data_dir: &Path) -> Result<Vec<Batch>, String> {
    let path = log_file(data_dir);
    let fail = |e: String| format!("cannot read the move log {}: {e}", path.display());
    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| fail(e.to_string())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(fail(e.to_string())),
    }
}

pub fn save_log(data_dir: &Path, log: &[Batch]) -> Result<(), String> {
    let new = data_dir.join("moves.json.new");
    let bytes =
        serde_json::to_vec_pretty(log).map_err(|e| format!("cannot write the move log: {e}"))?;
    // on the disk before it takes the old log's place, or a power cut can leave neither
    fs::File::create(&new)
        .and_then(|mut file| file.write_all(&bytes).and_then(|()| file.sync_all()))
        .map_err(|e| format!("cannot write the move log: {e}"))?;
    let (from, to) = (
        wide(&new.to_string_lossy()),
        wide(&log_file(data_dir).to_string_lossy()),
    );
    let flags = MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH;
    // SAFETY: both are terminated wide strings that live for the call
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), flags) } == 0 {
        let e = std::io::Error::last_os_error();
        return Err(format!("cannot write the move log: {e}"));
    }
    Ok(())
}

/// the number of the last move, when these moves are that one and the disk shows it done.
/// the raw list is asked, a trial drops the moves whose source is gone
pub(crate) fn already_made(log: &[Batch], code: &str, raw: &[(String, String)]) -> Option<i64> {
    let last = log
        .last()
        .filter(|b| !b.undone && code_of(&b.moves) == code)?;
    let asked_to: Vec<String> = raw.iter().filter_map(|(_, to)| clean_path(to)).collect();
    let name = |path: &str| path.rsplit('\\').next().unwrap_or(path).to_owned();
    let mut spellings = HashMap::new();
    let done = last.moves.iter().all(|e| {
        // the code ignores capitals, a move back to the old ones is a new move
        let asked = asked_to
            .iter()
            .any(|to| to.to_lowercase() == e.to.to_lowercase() && name(to) == name(&e.to));
        asked
            && if e.from.to_lowercase() == e.to.to_lowercase() {
                disk_spelling(&e.from, &mut spellings) == e.to
            } else {
                !Path::new(&e.from).exists() && Path::new(&e.to).exists()
            }
    });
    done.then_some(last.id)
}

pub fn next_batch(log: &[Batch], mut moves: Vec<Entry>) -> Batch {
    let mut made = Vec::new();
    for entry in &mut moves {
        entry.created = created(&entry.from);
        let missing = Path::new(&entry.to).ancestors().skip(1);
        let missing = missing.take_while(|p| !p.exists()).filter_map(Path::to_str);
        made.extend(missing.map(str::to_owned));
    }
    made.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    made.dedup();
    Batch {
        made,
        id: log.iter().map(|b| b.id).max().unwrap_or(0) + 1,
        time: now(),
        moves,
        undone: false,
        undoing: false,
    }
}

pub fn reverse(entries: &[Entry]) -> Vec<Entry> {
    entries
        .iter()
        .rev()
        .map(|e| Entry {
            from: e.to.clone(),
            to: e.from.clone(),
            created: e.created,
        })
        .collect()
}

/// removes the folders a move made, as far as they are empty
pub fn remove_made(made: &[String], roots: &[String]) {
    for dir in made {
        let lower = dir.to_lowercase();
        let holds_a_root = roots
            .iter()
            .any(|root| root.to_lowercase() == lower || below(root, dir).is_some());
        // and only where the log says it is, not wherever a junction leads
        if !holds_a_root && really_inside(dir, roots) && real_name(dir, roots).is_ok() {
            // this refuses a folder that holds anything
            let _ = fs::remove_dir(dir);
        }
    }
}

/// renames each entry. after a failure the ones already done are put back; the flag
/// says whether every one of them went back
pub fn carry_out(
    entries: &[Entry],
    mut rename: impl FnMut(&str, &str) -> Result<(), String>,
) -> Result<(), (String, bool)> {
    for (i, entry) in entries.iter().enumerate() {
        if let Err(e) = rename(&entry.from, &entry.to) {
            let mut all_back = true;
            for done in entries[..i].iter().rev() {
                all_back &= rename(&done.to, &done.from).is_ok();
            }
            return Err((e, all_back));
        }
    }
    Ok(())
}

/// the newest later move, not undone, that touches a path of this batch
pub fn newer_on_top(log: &[Batch], at: usize) -> Option<i64> {
    let ours: Vec<String> = log[at]
        .moves
        .iter()
        .flat_map(|e| [e.from.to_lowercase(), e.to.to_lowercase()])
        .collect();
    let touches = |path: &str| {
        let path = path.to_lowercase();
        ours.iter()
            .any(|o| *o == path || inside(&path, o) || inside(o, &path))
    };
    log[at + 1..]
        .iter()
        .rev()
        .filter(|b| !b.undone)
        .find(|b| b.moves.iter().any(|e| touches(&e.from) || touches(&e.to)))
        .map(|b| b.id)
}

/// which of the way back still has to be done, which entries to leave because another item
/// is in their old place, and what stands in the way of the rest.
/// a batch that stopped halfway has entries that are home already
pub fn undo_plan(back: &[Entry]) -> (Vec<Entry>, Vec<Entry>, Vec<String>) {
    let mut todo = Vec::new();
    let mut skipped = Vec::new();
    let mut problems = Vec::new();
    for entry in back {
        let (here, home) = (
            Path::new(&entry.from).exists(),
            Path::new(&entry.to).exists(),
        );
        // windows finds a file under either spelling of its name
        let only_case =
            entry.from != entry.to && entry.from.to_lowercase() == entry.to.to_lowercase();
        match (here, home) {
            (true, false) => todo.push(entry.clone()),
            (true, true) if only_case => todo.push(entry.clone()),
            (false, true) if entry.is_item(&entry.to) => {}
            (false, true) => skipped.push(entry.clone()),
            (true, true) => problems.push(format!("{} already exists again", entry.to)),
            (false, false) => problems.push(format!("{} is no longer there", entry.from)),
        }
    }
    (todo, skipped, problems)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(from: &str, to: &str) -> Entry {
        Entry {
            from: from.into(),
            to: to.into(),
            created: None,
        }
    }

    #[test]
    fn a_folder_made_anew_is_not_the_one_that_was_moved() {
        let dir = std::env::temp_dir().join(format!("yoink-anew-{}", std::process::id()));
        fs::create_dir_all(dir.join("Kit")).unwrap();
        let home = dir.join("Kit").to_string_lossy().into_owned();
        let log = serde_json::json!({"from": dir.join("away").to_string_lossy(), "to": home});
        let old: Entry = serde_json::from_value(log).unwrap();
        let new = Entry {
            created: Some(1),
            ..old.clone()
        };
        // an entry of an old log has nothing to tell by
        let (todo, skipped, problems) = undo_plan(&[old, new.clone()]);
        assert!(todo.is_empty() && problems.is_empty());
        assert_eq!(skipped, [new]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[ignore = "a timing, run with --ignored --nocapture"]
    fn five_thousand_moves_in_a_million_files() {
        let root = r"D:\Lib".to_owned();
        let mut paths: Vec<String> = (0..1_000_000)
            .map(|i| format!(r"{root}\pack{:03}\set{:02}\tex_{i}.png", i / 10_000, i % 50))
            .collect();
        paths.sort_unstable();
        let entries: Vec<Entry> = paths
            .iter()
            .step_by(200)
            .map(|p| entry(p, &p.replace(r"\Lib\", r"\Lib\sorted\")))
            .collect();
        assert_eq!(entries.len(), 5000);
        let files = paths.iter().map(|p| Arc::new(File::new(p.clone(), 1, 1)));
        let library = Library::new(vec![root], files.collect());
        let clock = Instant::now();
        let plan = finish(&library, entries, Vec::new(), Vec::new());
        println!("plan without its disk checks: {:?}", clock.elapsed());
        assert!(plan.ready);
        assert_eq!(plan.moving, 5000);
    }

    #[test]
    fn overlapping_moves_are_named_in_order() {
        let found = overlaps(&[
            entry(r"D:\a\x", r"D:\b\x"),
            entry(r"D:\c", r"D:\d"),
            entry(r"D:\c\y", r"D:\a"),
        ]);
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found[0].contains(r"D:\b\x") && found[0].contains(r"D:\c\y"));
        assert!(found[1].contains(r"D:\d") && found[1].contains(r"D:\c\y"));
    }

    #[test]
    fn a_check_out_of_time_says_how_far_it_got() {
        let mut check = Check::new();
        assert!(check.stored(r"Z:\a.obj").is_some());
        check.until = Instant::now();
        assert!(check.stored(r"Z:\b.obj").is_none());
        assert_eq!(
            check.warning().unwrap(),
            "only 1 of 2 nearby models were checked in time"
        );
    }

    #[test]
    fn only_models_near_a_moved_file_are_read() {
        let mut paths = [
            r"D:\L\a\b\t.png",
            r"D:\L\a\b\here.obj",
            r"D:\L\a\c\beside.obj",
            r"D:\L\z\far.obj",
        ];
        paths.sort_unstable();
        let files = paths.map(|p| Arc::new(File::new(p.into(), 1, 1)));
        let library = Library::new(vec![r"D:\L".into()], files.to_vec());
        let near: Vec<&str> = nearby(&library, &[r"D:\L\a\b\t.png"])
            .iter()
            .map(|f| f.name())
            .collect();
        assert_eq!(near, ["here.obj", "beside.obj"]);
    }

    #[test]
    fn a_failed_move_says_whether_everything_went_back() {
        let entries = [entry("a", "b"), entry("c", "d")];
        let run = |refused: &[&str]| {
            carry_out(&entries, |from, _| {
                if refused.contains(&from) {
                    Err("no".into())
                } else {
                    Ok(())
                }
            })
        };
        assert_eq!(run(&[]), Ok(()));
        assert_eq!(run(&["c"]), Err(("no".into(), true)));
        assert_eq!(run(&["c", "b"]), Err(("no".into(), false)));
    }

    #[test]
    fn paths_are_compared_by_their_parts() {
        assert_eq!(below(r"D:\Lib\İİ\a.png", r"d:\lib"), Some(r"\İİ\a.png"));
        assert_eq!(below(r"D:\İ\a", r"D:\İ"), Some(r"\a"));
        assert_eq!(below(r"D:\Lib\a", "D:\\"), Some(r"\Lib\a"));
        assert_eq!(below(r"D:\Library", r"D:\Lib"), None);
        assert_eq!(below(r"D:\Lib", r"D:\Lib"), None);
    }
}
