//! a library folder shared through a hidden .yoink folder in it. each PC appends to a log
//! of its own in there and reads the others', so there is no server
//!
//! the newest word on each fact (a tag on a file, a member, a link, a title, the stars,
//! label or origin of a file) wins. the indexer worker keeps only the stamp of that word,
//! the lists hold what it said

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::hash::{BuildHasher, RandomState};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use flate2::Compression;
use flate2::bufread::GzDecoder;
use flate2::write::GzEncoder;
use serde::{Deserialize, Serialize};
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW};

use crate::indexer::{Collection, Lists, Tag};
use crate::jsonfile;
use crate::library::prefix;
use crate::marks::{Give, Label, Mark};
use crate::origins::{Origin, Records};
use crate::store::Rows;

pub const DIR: &str = ".yoink";
/// how many files one line of a log names
const CHUNK: usize = 1000;
/// a later time is nonsense and counts as unknown, the same for every reader
const LATEST: u64 = 1 << 45;

static POLL: AtomicU64 = AtomicU64::new(3000);

/// how often a shared folder is read, shorter in tests
pub fn set_poll(time: Duration) {
    POLL.store(time.as_millis() as u64, Ordering::Relaxed);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// someone shares this folder, this PC has not joined
    Offered,
    On,
    /// no right to write in it
    ViewOnly,
    /// it cannot be reached, changes are sent later
    Offline,
}

#[derive(Clone, Debug)]
pub struct TeamFolder {
    pub path: String,
    pub state: State,
    /// names of everybody who has written, sorted
    pub people: Vec<String>,
    key: String,
    names: Arc<HashMap<u16, String>>,
}

impl Lists {
    /// when a file of a shared folder was last changed, in ms since 1970, and by whom.
    /// the time is 1 for what was there before anyone shared it
    pub fn changed_by(&self, path: &str) -> Option<(u64, &str)> {
        let (folder, rel) = self
            .team
            .iter()
            .find_map(|f| Some((f, below(&f.path, path)?)))?;
        let stamp = *self.changed.get(&hash(&["f", &folder.key, rel]))?;
        let name = folder.names.get(&writer_of(stamp));
        Some((stamp >> 18, name.map_or("", String::as_str)))
    }
}

/// one line of a log. what is not known is ignored, so newer versions can add to it
#[derive(Clone, Default, Serialize, Deserialize)]
struct Line {
    at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tags: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    link: Option<[String; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    collection: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    gone: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    on: Option<bool>,
    /// 0 to 5
    #[serde(skip_serializing_if = "Option::is_none")]
    stars: Option<u8>,
    /// a colour, or "none"
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    /// the entry of a file or folder, or "none" for no entry
    #[serde(skip_serializing_if = "Option::is_none")]
    origin: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    files: Option<Vec<String>>,
}

impl Line {
    fn files(&self) -> &[String] {
        self.files.as_deref().unwrap_or_default()
    }

    /// false for a path that could lead out of the folder
    fn usable(&self) -> bool {
        // the folder itself can have an origin
        let root = matches!(self.value(), Some(Given::Origin(_)));
        let link = self.link.iter().flatten();
        let mut paths = link.chain(self.files());
        paths.all(|path| safe(path) || root && path.is_empty())
            && self.link.as_ref().is_none_or(distinct)
    }

    /// the stars, label or origin it gives its files. none if it is about something
    /// else, or the value is one this version does not know
    fn value(&self) -> Option<Given> {
        let other = self.name.is_some()
            || self.tags.is_some()
            || self.link.is_some()
            || self.collection.is_some()
            || self.on.is_some();
        if other {
            None
        } else if let Some(stars) = self.stars {
            (stars <= 5).then_some(Given::Mark(Give::Stars(stars)))
        } else if let Some(label) = &self.label {
            let mut all = Label::ALL.into_iter();
            let found = all.find(|l| l.name().to_lowercase() == *label);
            (found.is_some() || label == "none").then_some(Given::Mark(Give::Label(found)))
        } else {
            let origin = self.origin.as_ref()?;
            if origin == "none" {
                return Some(Given::Origin(None));
            }
            let origin = Origin::deserialize(origin).ok()?;
            Some(Given::Origin(Some(origin)))
        }
    }
}

/// one of the three things a line can give to files
enum Given {
    Mark(Give),
    Origin(Option<Origin>),
}

impl Given {
    /// the line that says it, still without files
    fn line(&self) -> Line {
        let mut line = Line::default();
        match self {
            Given::Mark(Give::Stars(stars)) => line.stars = Some((*stars).min(5)),
            Given::Mark(Give::Label(label)) => {
                let name = label.map_or("none", Label::name);
                line.label = Some(name.to_lowercase());
            }
            Given::Origin(origin) => {
                line.origin = Some(match origin {
                    Some(origin) => serde_json::json!(origin),
                    None => "none".into(),
                });
            }
        }
        line
    }

    fn fact(&self, rel: &str) -> u64 {
        let kind = match self {
            Given::Mark(Give::Stars(_)) => "s",
            Given::Mark(Give::Label(_)) => "k",
            Given::Origin(_) => "o",
        };
        hash(&[kind, rel])
    }

    /// decides between two values with the same stamp, the same way on every PC
    fn rank(&self) -> u64 {
        hash(&[&serde_json::to_string(&self.line()).unwrap_or_default()])
    }
}

/// lines that give files their values, those given the same share them
fn value_lines(said: impl IntoIterator<Item = (String, Given)>) -> Vec<Line> {
    let mut same: BTreeMap<u64, (Line, Vec<String>)> = BTreeMap::new();
    for (rel, given) in said {
        let entry = same.entry(given.rank());
        entry
            .or_insert_with(|| (given.line(), Vec::new()))
            .1
            .push(rel);
    }
    same.into_values()
        .flat_map(|(line, files)| {
            chunked(files, |files| Line {
                files: Some(files),
                ..line.clone()
            })
        })
        .collect()
}

fn distinct(pair: &[String; 2]) -> bool {
    pair[0] != pair[1]
}

/// relative, and nothing in it that means anything else
fn safe(path: &str) -> bool {
    !path.contains([':', '/'])
        && path
            .split('\\')
            .all(|part| !matches!(part, "" | "." | ".."))
}

/// the place of `path` in a shared folder
fn below<'a>(folder: &str, path: &'a str) -> Option<&'a str> {
    let rest = path.strip_prefix(&prefix(folder))?;
    safe(rest).then_some(rest)
}

/// like `below`, and empty for the folder itself, which only an origin can be about
fn place<'a>(folder: &str, path: &'a str) -> Option<&'a str> {
    if path == folder {
        Some("")
    } else {
        below(folder, path)
    }
}

/// fnv-1a, the same on every PC and in every version
fn hash(parts: &[&str]) -> u64 {
    let bytes = parts.iter().flat_map(|p| p.bytes().chain([0]));
    bytes.fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    })
}

fn writer_bits(id: &str) -> u16 {
    let h = hash(&[id]);
    (h ^ h >> 16 ^ h >> 32 ^ h >> 48) as u16
}

/// later wins, then the writer, and what takes more away if even those are alike
fn stamp(at: u64, writer: u16, line: &Line) -> u64 {
    let at = if at > LATEST { 1 } else { at.max(1) };
    let rank = match line.on {
        _ if line.gone => 2,
        Some(false) => 1,
        _ => 0,
    };
    at << 18 | u64::from(writer) << 2 | rank
}

fn writer_of(stamp: u64) -> u16 {
    (stamp >> 2) as u16
}

/// `tag` in lowercase, made once for all its files
fn tag_fact(tag: &str, rel: &str) -> u64 {
    hash(&["t", tag, rel])
}

fn member_fact(cid: &str, rel: &str) -> u64 {
    hash(&["m", cid, rel])
}

fn link_fact(a: &str, b: &str) -> u64 {
    hash(&["l", a.min(b), a.max(b)])
}

fn title_fact(cid: &str) -> u64 {
    hash(&["c", cid])
}

fn random() -> u64 {
    RandomState::new().hash_one((SystemTime::now(), std::process::id()))
}

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |d| d.as_millis() as u64)
}

// the log: gzip members one after another, each with json lines

/// one member for each line, so a reader can stop after any of them
fn encode(lines: &[Line]) -> Vec<u8> {
    let mut out = Vec::new();
    for line in lines {
        let mut gz = GzEncoder::new(&mut out, Compression::default());
        // writing to memory does not fail
        let _ = serde_json::to_writer(&mut gz, line);
        let _ = gz.write_all(b"\n");
        let _ = gz.finish();
    }
    out
}

struct Parsed {
    lines: Vec<Line>,
    /// how far whole members go
    end: usize,
    damaged: bool,
}

fn parse(bytes: &[u8]) -> Parsed {
    let mut out = Parsed {
        lines: Vec::new(),
        end: 0,
        damaged: false,
    };
    let mut rest = bytes;
    let mut text = Vec::new();
    while !rest.is_empty() {
        let mut gz = GzDecoder::new(rest);
        text.clear();
        match gz.read_to_end(&mut text) {
            Ok(_) => rest = gz.into_inner(),
            // still being written
            Err(e) if e.kind() == ErrorKind::UnexpectedEof => break,
            Err(_) => {
                out.damaged = true;
                break;
            }
        }
        out.end = bytes.len() - rest.len();
        let lines = text.split(|&b| b == b'\n');
        out.lines
            .extend(lines.filter_map(|line| serde_json::from_slice(line).ok()));
    }
    out
}

fn append(file: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut out = OpenOptions::new().append(true).create(true).open(file)?;
    out.write_all(bytes)?;
    out.sync_data()
}

fn read_from(file: &Path, start: u64) -> io::Result<Vec<u8>> {
    let mut file = File::open(file)?;
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// cuts off a line that was only half written when the app stopped
fn trim(file: &Path) {
    let Ok(bytes) = fs::read(file) else { return };
    let end = parse(&bytes).end;
    if end < bytes.len()
        && let Ok(file) = OpenOptions::new().write(true).open(file)
    {
        let _ = file.set_len(end as u64);
    }
}

/// adds to the shared log what the local one has and it has not. the local one is the
/// truth, `lock` keeps the worker from appending while it is rewritten
fn push(local: &Path, shared: &Path, lock: &Mutex<()>) -> io::Result<()> {
    let there = fs::metadata(shared)?.len();
    let here = fs::metadata(local).map_or(0, |m| m.len());
    let tail = there.min(64);
    let fits = there <= here && {
        let mut ours = vec![0; tail as usize];
        let mut theirs = ours.clone();
        if tail > 0 {
            let mut file = File::open(local)?;
            file.seek(SeekFrom::Start(there - tail))?;
            file.read_exact(&mut ours)?;
            let mut file = File::open(shared)?;
            file.seek(SeekFrom::Start(there - tail))?;
            file.read_exact(&mut theirs)?;
        }
        ours == theirs
    };
    let from = if fits {
        there
    } else {
        // the data folder was restored, the folder joined again, or a copy was edited.
        // what others may have read stays where it is
        let mut theirs = fs::read(shared)?;
        theirs.truncate(parse(&theirs).end);
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        let ours = fs::read(local).unwrap_or_default();
        if !ours.starts_with(&theirs) {
            let mut all = theirs.clone();
            if !theirs.starts_with(&ours) {
                all.extend(ours);
            }
            let new = local.with_extension("new");
            fs::write(&new, all)?;
            fs::rename(new, local)?;
        }
        let file = OpenOptions::new().write(true).open(shared)?;
        file.set_len(theirs.len() as u64)?;
        theirs.len() as u64
    };
    // a PC that has said nothing has no local log
    if fs::metadata(local).map_or(0, |m| m.len()) > from {
        append(shared, &read_from(local, from)?)?;
    }
    Ok(())
}

// the thread of one shared folder, the only place that touches it

enum Cmd {
    Wake,
    Moved(String),
}

/// what a thread found
pub(crate) struct Report {
    key: String,
    /// each with the bits of who wrote it
    lines: Vec<(u16, Line)>,
    /// the first after a start, with every log whole
    first: bool,
    state: State,
    errors: Vec<String>,
    /// the folder could not be shared at all
    failed: bool,
}

#[derive(Default)]
struct Seen {
    offset: u64,
    /// size and time at which it was found damaged
    bad: Option<(u64, Option<SystemTime>)>,
    reported: bool,
}

struct Reader {
    folder: String,
    key: String,
    id: String,
    local: PathBuf,
    lock: Arc<Mutex<()>>,
    /// .yoink is still to be made
    create: bool,
    logs: HashMap<OsString, Seen>,
    state: Option<State>,
    started: bool,
}

impl Reader {
    fn run(mut self, rx: &Receiver<Cmd>, report: impl Fn(Report)) {
        loop {
            if let Some(found) = self.round() {
                report(found);
            }
            let poll = Duration::from_millis(POLL.load(Ordering::Relaxed));
            match rx.recv_timeout(poll) {
                Ok(first) => {
                    for cmd in std::iter::once(first).chain(rx.try_iter()) {
                        if let Cmd::Moved(folder) = cmd {
                            self.folder = folder;
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    let shared = self.own_shared();
                    if self.state == Some(State::On) {
                        let _ = push(&self.local, &shared, &self.lock);
                    }
                    return;
                }
            }
        }
    }

    fn own_shared(&self) -> PathBuf {
        Path::new(&self.folder)
            .join(DIR)
            .join(format!("{}.log", self.id))
    }

    fn round(&mut self) -> Option<Report> {
        let mut found = Report {
            key: self.key.clone(),
            lines: Vec::new(),
            first: false,
            state: State::Offline,
            errors: Vec::new(),
            failed: false,
        };
        let dir = Path::new(&self.folder).join(DIR);
        if self.create && !dir.is_dir() && Path::new(&self.folder).is_dir() {
            match fs::create_dir(&dir) {
                Ok(()) => hide(&dir),
                Err(e) => {
                    found.failed = true;
                    found
                        .errors
                        .push(format!("Can't share {}: {e}", self.folder));
                    return Some(found);
                }
            }
        }
        if let Ok(entries) = fs::read_dir(&dir) {
            self.create = false;
            found.state = self.exchange(entries, &mut found);
        }
        let changed = self.state != Some(found.state);
        self.state = Some(found.state);
        (changed || found.first || !found.lines.is_empty() || !found.errors.is_empty())
            .then_some(found)
    }

    fn exchange(&mut self, entries: fs::ReadDir, found: &mut Report) -> State {
        let shared = self.own_shared();
        let mut state = State::On;
        let opened = OpenOptions::new().append(true).create(true).open(&shared);
        match opened.map(drop) {
            Ok(()) => {
                if let Err(e) = push(&self.local, &shared, &self.lock) {
                    state = refused(&e);
                }
            }
            Err(e) => state = refused(&e),
        }
        if state == State::Offline {
            return state;
        }
        let own = format!("{}.log", self.id);
        if !self.started {
            self.started = true;
            found.first = true;
            let held = self.lock.lock().unwrap_or_else(|e| e.into_inner());
            let bytes = fs::read(&self.local).unwrap_or_default();
            drop(held);
            let bits = writer_bits(&self.id);
            let lines = parse(&bytes).lines.into_iter();
            found.lines.extend(lines.map(|line| (bits, line)));
        }
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(text) = name.to_str() else { continue };
            let Some(id) = text.strip_suffix(".log") else {
                continue;
            };
            if text.eq_ignore_ascii_case(&own) {
                continue;
            }
            let path = entry.path();
            let Ok(meta) = fs::metadata(&path) else {
                continue;
            };
            let seen = self.logs.entry(name.clone()).or_default();
            if !meta.is_file() || seen.bad == Some((meta.len(), meta.modified().ok())) {
                continue;
            }
            if meta.len() < seen.offset {
                seen.offset = 0;
            }
            if meta.len() == seen.offset {
                continue;
            }
            // tried again next round if it cannot be read now
            let Ok(bytes) = read_from(&path, seen.offset) else {
                continue;
            };
            let parsed = parse(&bytes);
            let bits = writer_bits(id);
            found
                .lines
                .extend(parsed.lines.into_iter().map(|line| (bits, line)));
            if !parsed.damaged {
                seen.offset += parsed.end as u64;
                seen.bad = None;
            } else if seen.offset > 0 {
                // written anew by its owner, perhaps: from the start next round
                seen.offset = 0;
            } else {
                seen.bad = Some((meta.len(), meta.modified().ok()));
                if !seen.reported {
                    seen.reported = true;
                    let damaged = format!("{} is damaged and left out", path.display());
                    found.errors.push(damaged);
                }
            }
        }
        state
    }
}

fn refused(e: &io::Error) -> State {
    match e.kind() {
        ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => State::ViewOnly,
        _ => State::Offline,
    }
}

fn hide(dir: &Path) {
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: a path ending in zero that lives through the call
    unsafe { SetFileAttributesW(wide.as_ptr(), FILE_ATTRIBUTE_HIDDEN) };
}

// what the indexer worker keeps

/// saved in team.json
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    id: String,
    name: String,
    /// the latest time seen in any log
    seen: u64,
    folders: Vec<Kept>,
    declined: Vec<String>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Kept {
    path: String,
    /// names the folder here, whatever its path becomes
    key: String,
    /// what was here before joining has been sent
    contributed: bool,
    view_only: bool,
}

struct Folder {
    kept: Kept,
    offline: bool,
    /// every log has been read once
    read: bool,
    /// per fact, the newest thing said about it
    stamps: HashMap<u64, u64>,
    /// the same for stars, labels and origins, with the rank of the value
    values: HashMap<u64, (u64, u64)>,
    /// collections deleted for good
    gone: HashSet<String>,
    /// members of collections whose title has not arrived
    waiting: HashMap<String, BTreeMap<String, bool>>,
    names: HashMap<u16, (u64, String)>,
    tx: Sender<Cmd>,
    lock: Arc<Mutex<()>>,
}

type Tell = Arc<dyn Fn(Report) + Send + Sync>;

#[derive(Default)]
pub(crate) struct Team {
    data: PathBuf,
    saved: Saved,
    folders: Vec<Folder>,
    /// source folders that someone shares
    offered: BTreeSet<String>,
    /// shared collections: the key of the folder and the id in its log
    collections: HashMap<i64, (String, String)>,
    /// per file, the newest stamp
    changed: Arc<HashMap<u64, u64>>,
    tell: Option<Tell>,
    errors: Vec<String>,
}

impl Team {
    pub(crate) fn load(
        data: &Path,
        lists: &mut Lists,
        collections: Vec<(i64, String, String)>,
        tell: impl Fn(Report) + Send + Sync + 'static,
    ) -> Team {
        let mut saved: Saved = jsonfile::load(&data.join("team.json"));
        let computer = std::env::var("COMPUTERNAME").unwrap_or_default();
        let computer: String = computer
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        let start = format!("{}-", if computer.is_empty() { "PC" } else { &computer });
        // a data folder copied from another computer must not write as that one
        if !saved.id.starts_with(&start) {
            saved.id = format!("{start}{:08x}", random() as u32);
        }
        let folders = std::mem::take(&mut saved.folders);
        let mut team = Team {
            data: data.to_owned(),
            saved,
            tell: Some(Arc::new(tell)),
            ..Team::default()
        };
        for kept in folders {
            team.open(kept);
        }
        for (id, key, cid) in collections {
            if team.folders.iter().any(|f| f.kept.key == key)
                && let Some(c) = lists.collections.iter_mut().find(|c| c.id == id)
            {
                c.shared = true;
                team.collections.insert(id, (key, cid));
            }
        }
        team.show(lists);
        team
    }

    fn local(&self, key: &str) -> PathBuf {
        let folder = self.data.join("team").join(key);
        folder.join(format!("{}.log", self.saved.id))
    }

    /// starts the thread of a joined folder
    fn open(&mut self, kept: Kept) {
        let local = self.local(&kept.key);
        if let Err(e) = fs::create_dir_all(local.parent().unwrap_or(&self.data)) {
            self.errors.push(format!("Can't save: {e}"));
        }
        trim(&local);
        let lock = Arc::new(Mutex::new(()));
        let (tx, rx) = mpsc::channel();
        let reader = Reader {
            folder: kept.path.clone(),
            key: kept.key.clone(),
            id: self.saved.id.clone(),
            local,
            lock: lock.clone(),
            create: !kept.contributed && !kept.view_only,
            logs: HashMap::new(),
            state: None,
            started: false,
        };
        if let Some(tell) = self.tell.clone() {
            // not joined: a read from a dead network drive can take very long
            thread::spawn(move || reader.run(&rx, |report| tell(report)));
        }
        self.folders.push(Folder {
            kept,
            offline: false,
            read: false,
            stamps: HashMap::new(),
            values: HashMap::new(),
            gone: HashSet::new(),
            waiting: HashMap::new(),
            names: HashMap::new(),
            tx,
            lock,
        });
    }

    fn save(&mut self) {
        self.saved.folders = self.folders.iter().map(|f| f.kept.clone()).collect();
        if let Err(e) = jsonfile::save(&self.data.join("team.json"), &self.saved) {
            self.errors.push(format!("Can't save team.json: {e}"));
        }
    }

    pub(crate) fn errors(&mut self) -> Vec<String> {
        std::mem::take(&mut self.errors)
    }

    /// puts the folders and who changed what into the lists
    pub(crate) fn show(&self, lists: &mut Lists) {
        let mut shown: Vec<TeamFolder> = self
            .folders
            .iter()
            .map(|folder| {
                let state = match () {
                    () if folder.offline => State::Offline,
                    () if folder.kept.view_only => State::ViewOnly,
                    () => State::On,
                };
                let names: HashMap<u16, String> = folder
                    .names
                    .iter()
                    .map(|(bits, (_, name))| (*bits, name.clone()))
                    .collect();
                let people: BTreeSet<&String> = names.values().collect();
                TeamFolder {
                    path: folder.kept.path.clone(),
                    state,
                    people: people.into_iter().cloned().collect(),
                    key: folder.kept.key.clone(),
                    names: Arc::new(names),
                }
            })
            .collect();
        let declined = |path: &str| {
            let lower = path.to_lowercase();
            self.saved
                .declined
                .iter()
                .any(|d| d.to_lowercase() == lower)
        };
        for path in &self.offered {
            if self.overlapping(path).is_none() && !declined(path) {
                shown.push(TeamFolder {
                    path: path.clone(),
                    state: State::Offered,
                    people: Vec::new(),
                    key: String::new(),
                    names: Arc::default(),
                });
            }
        }
        shown.sort_by(|a, b| a.path.cmp(&b.path));
        lists.team = Arc::new(shown);
        lists.changed = self.changed.clone();
    }

    /// true if that changes what is offered
    pub(crate) fn offer(&mut self, root: &str, on: bool) -> bool {
        if on {
            self.offered.insert(root.to_owned())
        } else {
            self.offered.remove(root)
        }
    }

    /// the joined folder that is this one, holds it or is inside it
    fn overlapping(&self, path: &str) -> Option<&str> {
        let new = prefix(path).to_lowercase();
        let paths = self.folders.iter().map(|f| f.kept.path.as_str());
        paths.into_iter().find(|old| {
            let old = prefix(old).to_lowercase();
            old.starts_with(&new) || new.starts_with(&old)
        })
    }

    fn position(&self, path: &str) -> Option<usize> {
        let lower = path.to_lowercase();
        self.folders
            .iter()
            .position(|f| f.kept.path.to_lowercase() == lower)
    }

    pub(crate) fn share(&mut self, path: &str, name: &str) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("Say what your team should call you".into());
        }
        let new_name = self.saved.name != name;
        name.clone_into(&mut self.saved.name);
        let at = self.position(path);
        if at.is_none() {
            if let Some(other) = self.overlapping(path) {
                return Err(format!(
                    "{other} is shared already, a shared folder can't be in another"
                ));
            }
            let lower = path.to_lowercase();
            self.saved.declined.retain(|d| d.to_lowercase() != lower);
            self.open(Kept {
                path: path.to_owned(),
                key: format!("{:016x}", random()),
                ..Kept::default()
            });
        }
        for i in 0..self.folders.len() {
            // a new name is said everywhere, a new folder hears the name
            if new_name || at.is_none() && i + 1 == self.folders.len() {
                let line = Line {
                    name: Some(name.to_owned()),
                    ..Line::default()
                };
                self.write(i, vec![line], None);
            }
        }
        self.save();
        Ok(())
    }

    /// stops sharing a folder. what is in the lists stays
    pub(crate) fn leave(&mut self, path: &str, lists: &mut Lists) -> Option<String> {
        let folder = self.folders.remove(self.position(path)?);
        let key = folder.kept.key.clone();
        drop(folder);
        self.collections.retain(|id, (of, _)| {
            if *of != key {
                return true;
            }
            if let Some(c) = lists.collections.iter_mut().find(|c| c.id == *id) {
                c.shared = false;
            }
            false
        });
        let _ = fs::remove_dir_all(self.data.join("team").join(&key));
        self.save();
        Some(key)
    }

    /// the joined folders that are at or below `root`
    pub(crate) fn within(&self, root: &str) -> Vec<String> {
        let below = prefix(root).to_lowercase();
        let paths = self.folders.iter().map(|f| &f.kept.path);
        paths
            .filter(|p| prefix(p).to_lowercase().starts_with(&below))
            .cloned()
            .collect()
    }

    pub(crate) fn decline(&mut self, path: &str) {
        self.saved.declined.push(path.to_owned());
        self.save();
    }

    /// refuses a change to files of a folder that this PC can only look at
    pub(crate) fn check<'a>(&self, files: impl IntoIterator<Item = &'a str>) -> Result<(), String> {
        let shut: Vec<&str> = self
            .folders
            .iter()
            .filter(|f| f.kept.view_only)
            .map(|f| f.kept.path.as_str())
            .collect();
        if shut.is_empty() {
            return Ok(());
        }
        for file in files {
            let holds = |s: &&&str| file == **s || file.starts_with(&prefix(s));
            if let Some(folder) = shut.iter().find(holds) {
                return Err(view_only(folder));
            }
        }
        Ok(())
    }

    /// refuses renaming or deleting a shared collection that this PC can only look at
    pub(crate) fn check_collection(&self, id: i64) -> Result<(), String> {
        match self.folder_of(id) {
            Some((i, _)) if self.folders[i].kept.view_only => {
                Err(view_only(&self.folders[i].kept.path))
            }
            _ => Ok(()),
        }
    }

    fn folder_of(&self, id: i64) -> Option<(usize, String)> {
        let (key, cid) = self.collections.get(&id)?;
        let i = self.folders.iter().position(|f| f.kept.key == *key)?;
        Some((i, cid.clone()))
    }

    /// stamps the lines, notes them, appends them to the own log and wakes the thread.
    /// `at` is 1 for what was there before joining
    fn write(&mut self, i: usize, mut lines: Vec<Line>, at: Option<u64>) {
        if lines.is_empty() || self.folders[i].kept.view_only {
            return;
        }
        let at = at.unwrap_or_else(|| now().max(self.saved.seen + 1).min(LATEST));
        let bits = writer_bits(&self.saved.id);
        for line in &mut lines {
            line.at = at;
            self.raise(i, bits, line);
        }
        let file = self.local(&self.folders[i].kept.key);
        let bytes = encode(&lines);
        let held = self.folders[i].lock.lock();
        let held = held.unwrap_or_else(|e| e.into_inner());
        if let Err(e) = append(&file, &bytes) {
            self.errors.push(format!("Can't save for the team: {e}"));
        }
        drop(held);
        let _ = self.folders[i].tx.send(Cmd::Wake);
        self.save();
    }

    /// splits files by the shared folder they are in, leaving out the rest
    fn by_folder(&self, files: &[String]) -> Vec<(usize, Vec<String>)> {
        let folders = self.folders.iter().enumerate();
        folders
            .filter_map(|(i, folder)| {
                let rel: Vec<String> = files
                    .iter()
                    .filter_map(|f| below(&folder.kept.path, f))
                    .map(str::to_owned)
                    .collect();
                (!rel.is_empty()).then_some((i, rel))
            })
            .collect()
    }

    /// files that got or lost a tag
    pub(crate) fn tagged(&mut self, tag: &str, files: &[String], on: bool) {
        for (i, rel) in self.by_folder(files) {
            let lines = chunked(rel, |files| Line {
                tags: Some(vec![tag.to_owned()]),
                on: Some(on),
                files: Some(files),
                ..Line::default()
            });
            self.write(i, lines, None);
        }
    }

    /// files that went into or out of a collection
    pub(crate) fn members(&mut self, id: i64, files: &[String], on: bool) {
        let Some((i, cid)) = self.folder_of(id) else {
            return;
        };
        let folder = &self.folders[i].kept.path;
        let rel = files.iter().filter_map(|f| below(folder, f));
        let lines = chunked(rel.map(str::to_owned).collect(), |files| Line {
            collection: Some(cid.clone()),
            on: Some(on),
            files: Some(files),
            ..Line::default()
        });
        self.write(i, lines, None);
    }

    /// files that got stars or a label
    pub(crate) fn marked(&mut self, give: Give, files: &[String]) {
        for (i, rel) in self.by_folder(files) {
            let said = rel.into_iter().map(|rel| (rel, Given::Mark(give)));
            self.write(i, value_lines(said), None);
        }
    }

    /// files and folders whose own origin entry changed
    pub(crate) fn origins(&mut self, paths: &[String], records: &Records) {
        for i in 0..self.folders.len() {
            let folder = &self.folders[i].kept.path;
            let said = paths.iter().filter_map(|path| {
                let rel = place(folder, path)?.to_owned();
                Some((rel, Given::Origin(records.origins.get(path).cloned())))
            });
            let lines = value_lines(said);
            self.write(i, lines, None);
        }
    }

    pub(crate) fn linked(&mut self, a: &str, b: &str, on: bool) {
        for i in 0..self.folders.len() {
            let folder = &self.folders[i].kept.path;
            let (Some(a), Some(b)) = (below(folder, a), below(folder, b)) else {
                continue;
            };
            let line = Line {
                link: Some([a.to_owned(), b.to_owned()]),
                on: Some(on),
                ..Line::default()
            };
            self.write(i, vec![line], None);
        }
    }

    pub(crate) fn renamed(&mut self, id: i64, name: &str) {
        let Some((i, cid)) = self.folder_of(id) else {
            return;
        };
        self.write(i, vec![title(cid, name)], None);
    }

    pub(crate) fn deleted(&mut self, id: i64) {
        let Some((i, cid)) = self.folder_of(id) else {
            return;
        };
        let line = Line {
            collection: Some(cid),
            gone: true,
            ..Line::default()
        };
        self.write(i, vec![line], None);
        self.collections.remove(&id);
        self.save();
    }

    /// shares a collection to the folder most of its files are in. the key and id to
    /// save, none if it was shared already
    pub(crate) fn share_collection(
        &mut self,
        collection: &Collection,
    ) -> Result<Option<(String, String)>, String> {
        if collection.query.is_some() {
            return Err(format!(
                "'{}' is a smart collection, which follows its saved search and can't be shared",
                collection.name
            ));
        }
        if self.collections.contains_key(&collection.id) {
            return Ok(None);
        }
        let files: Vec<String> = collection.files.iter().cloned().collect();
        let most = self
            .by_folder(&files)
            .into_iter()
            .max_by_key(|(_, rel)| rel.len());
        let Some((i, rel)) = most else {
            return Err("None of its files are in a shared folder".into());
        };
        let folder = &self.folders[i].kept;
        if folder.view_only {
            return Err(view_only(&folder.path));
        }
        let (key, cid) = (folder.key.clone(), format!("{:016x}", random()));
        self.collections
            .insert(collection.id, (key.clone(), cid.clone()));
        let mut lines = vec![title(cid.clone(), &collection.name)];
        lines.extend(chunked(rel, |files| Line {
            collection: Some(cid.clone()),
            on: Some(true),
            files: Some(files),
            ..Line::default()
        }));
        self.write(i, lines, None);
        Ok(Some((key, cid)))
    }

    /// files or folders have new paths: says so for every fact that goes with them.
    /// called while `lists` still has the old ones. true if a shared folder itself moved
    pub(crate) fn moved(&mut self, lists: &Lists, moved: &dyn Fn(&str) -> Option<String>) -> bool {
        let mut any = false;
        for i in 0..self.folders.len() {
            let old = self.folders[i].kept.path.clone();
            let new = moved(&old);
            let to = new.clone().unwrap_or_else(|| old.clone());
            // the place in the folder before and after, if that differs
            let change = |path: &str| {
                let after = moved(path)?;
                let was = below(&old, path).map(str::to_owned);
                let is = below(&to, &after).map(str::to_owned);
                (was != is).then_some((was, is))
            };
            let mut lines = Vec::new();
            let mut members = |line: &Line, files: &BTreeSet<String>| {
                let (mut off, mut on) = (BTreeSet::new(), BTreeSet::new());
                for (was, is) in files.iter().filter_map(|f| change(f)) {
                    off.extend(was);
                    on.extend(is);
                }
                // files that swap places keep what both had
                off.retain(|path| !on.contains(path));
                for (files, state) in [(off, false), (on, true)] {
                    lines.extend(chunked(files.into_iter().collect(), |files| Line {
                        on: Some(state),
                        files: Some(files),
                        ..line.clone()
                    }));
                }
            };
            for tag in &lists.tags {
                let line = Line {
                    tags: Some(vec![tag.name.clone()]),
                    ..Line::default()
                };
                members(&line, &tag.files);
            }
            for collection in &lists.collections {
                if let Some((of, cid)) = self.collections.get(&collection.id)
                    && *of == self.folders[i].kept.key
                {
                    let line = Line {
                        collection: Some(cid.clone()),
                        ..Line::default()
                    };
                    members(&line, &collection.files);
                }
            }
            let (mut gone, mut there) = (BTreeSet::new(), BTreeMap::new());
            for (a, b, linked) in lists.links.pairs().filter(|(a, b, _)| a < b) {
                let (after_a, after_b) = (moved(a), moved(b));
                if after_a.is_none() && after_b.is_none() {
                    continue;
                }
                let pair = |folder: &str, a: &str, b: &str| {
                    let (a, b) = (below(folder, a)?, below(folder, b)?);
                    (a != b).then(|| [a.min(b).to_owned(), a.max(b).to_owned()])
                };
                let was = pair(&old, a, b);
                let is = pair(
                    &to,
                    after_a.as_deref().unwrap_or(a),
                    after_b.as_deref().unwrap_or(b),
                );
                if was != is {
                    gone.extend(was);
                    there.extend(is.map(|pair| (pair, linked)));
                }
            }
            let (mut off, mut on) = (BTreeSet::new(), BTreeMap::new());
            for (path, mark) in lists.marks.iter() {
                if let Some((was, is)) = change(path) {
                    off.extend(was);
                    on.extend(is.map(|rel| (rel, *mark)));
                }
            }
            off.retain(|rel| !on.contains_key(rel));
            // both halves go along, and nothing is left behind
            on.extend(off.into_iter().map(|rel| (rel, Mark::default())));
            let mut said = Vec::new();
            for (rel, mark) in on {
                said.push((rel.clone(), Given::Mark(Give::Stars(mark.stars))));
                said.push((rel, Given::Mark(Give::Label(mark.label))));
            }
            let (mut off, mut on) = (BTreeSet::new(), BTreeMap::new());
            for (path, origin) in &lists.records.origins {
                let Some(after) = moved(path) else {
                    continue;
                };
                let was = place(&old, path).map(str::to_owned);
                let is = place(&to, &after).map(str::to_owned);
                if was != is {
                    off.extend(was);
                    on.extend(is.map(|rel| (rel, Some(origin.clone()))));
                }
            }
            off.retain(|rel| !on.contains_key(rel));
            on.extend(off.into_iter().map(|rel| (rel, None)));
            said.extend(on.into_iter().map(|(rel, o)| (rel, Given::Origin(o))));
            gone.retain(|pair| !there.contains_key(pair));
            let link = |pair, on, gone| Line {
                link: Some(pair),
                on: Some(on),
                gone,
                ..Line::default()
            };
            lines.extend(gone.into_iter().map(|pair| link(pair, false, true)));
            lines.extend(there.into_iter().map(|(pair, on)| link(pair, on, false)));
            lines.extend(value_lines(said));
            self.write(i, lines, None);
            if let Some(new) = new {
                let folder = &mut self.folders[i];
                folder.kept.path.clone_from(&new);
                let _ = folder.tx.send(Cmd::Moved(new));
                any = true;
            }
        }
        if any {
            self.save();
        }
        any
    }

    /// raises the stamps for what a line says, true if anything is newer than known
    fn raise(&mut self, i: usize, writer: u16, line: &Line) -> bool {
        if !line.usable() {
            return false;
        }
        let at = if line.at > LATEST { 1 } else { line.at };
        self.saved.seen = self.saved.seen.max(at);
        let folder = &mut self.folders[i];
        let said = stamp(at, writer, line);
        let mut newer = false;
        let mut raise = |fact: u64| {
            let kept = folder.stamps.entry(fact).or_default();
            newer |= said > *kept;
            *kept = said.max(*kept);
        };
        let mut files: Vec<&str> = Vec::new();
        if let Some(name) = &line.name {
            let old = folder.names.get(&writer);
            if old.is_none_or(|(when, old)| at > *when || at == *when && name > old) {
                folder.names.insert(writer, (at, name.clone()));
                newer = true;
            }
        } else if let Some(given) = line.value() {
            let said = (said, given.rank());
            for file in line.files() {
                let kept = folder.values.entry(given.fact(file)).or_default();
                newer |= said > *kept;
                *kept = said.max(*kept);
            }
            let inside = line.files().iter().filter(|f| !f.is_empty());
            files.extend(inside.map(String::as_str));
        } else if line.on.is_none() && line.collection.is_none() {
            // from a newer version
        } else if let Some(tags) = &line.tags {
            for tag in tags {
                let tag = tag.trim().to_lowercase();
                for file in line.files() {
                    raise(tag_fact(&tag, file));
                }
            }
            files.extend(line.files().iter().map(String::as_str));
        } else if let Some([a, b]) = &line.link {
            raise(link_fact(a, b));
            files.extend([a.as_str(), b.as_str()]);
        } else if let Some(cid) = &line.collection {
            if line.gone {
                newer |= folder.gone.insert(cid.clone());
            } else if line.title.is_some() {
                raise(title_fact(cid));
            } else if line.on.is_some() {
                for file in line.files() {
                    raise(member_fact(cid, file));
                }
                files.extend(line.files().iter().map(String::as_str));
            }
        }
        if !files.is_empty() {
            let changed = Arc::make_mut(&mut self.changed);
            for file in files {
                let kept = changed
                    .entry(hash(&["f", &folder.kept.key, file]))
                    .or_default();
                *kept = said.max(*kept);
            }
        }
        newer
    }

    /// merges what a thread found into the lists, never writing any of it out again.
    /// the rows to save, and whether anything shown changed
    pub(crate) fn apply(
        &mut self,
        report: Report,
        lists: &mut Lists,
        next_id: &mut i64,
    ) -> (Rows, bool) {
        let mut rows = Rows::default();
        let Some(i) = self.folders.iter().position(|f| f.kept.key == report.key) else {
            return (rows, false);
        };
        self.errors.extend(report.errors);
        if report.failed {
            let path = self.folders[i].kept.path.clone();
            self.leave(&path, lists);
            return (rows, true);
        }
        let folder = &mut self.folders[i];
        let was = (folder.offline, folder.kept.view_only, self.saved.seen);
        folder.offline = report.state == State::Offline;
        if !folder.offline {
            folder.kept.view_only = report.state == State::ViewOnly;
        }
        folder.read |= report.first;
        let mut dirty = (was.0, was.1) != (folder.offline, folder.kept.view_only);
        let saved = was.1 != folder.kept.view_only;

        // all stamps first, so that only what still counts is applied
        for (writer, line) in &report.lines {
            dirty |= self.raise(i, *writer, line);
        }
        let folder = &mut self.folders[i];
        let root = folder.kept.path.clone();
        let full = |rel: &str| format!("{}{rel}", prefix(&root));
        let usable = |(_, line): &&(u16, Line)| line.usable();

        // collections come and go before anything is put in them
        for (writer, line) in report.lines.iter().filter(usable) {
            let Some(cid) = &line.collection else {
                continue;
            };
            let key = &folder.kept.key;
            let id = self
                .collections
                .iter()
                .find(|(_, (of, known))| of == key && known == cid)
                .map(|(id, _)| *id);
            if folder.gone.contains(cid) {
                folder.waiting.remove(cid);
                if let Some(id) = id {
                    self.collections.remove(&id);
                    lists.collections.retain(|c| c.id != id);
                    rows.gone.push(id);
                    dirty = true;
                }
                continue;
            }
            let Some(title) = line.title.as_deref().map(str::trim) else {
                continue;
            };
            let said = stamp(line.at, *writer, line);
            if title.is_empty() || folder.stamps.get(&title_fact(cid)) != Some(&said) {
                continue;
            }
            let id = id.unwrap_or_else(|| {
                let id = *next_id;
                *next_id += 1;
                lists.collections.push(Collection {
                    id,
                    name: String::new(),
                    files: Arc::default(),
                    query: None,
                    shared: true,
                });
                self.collections.insert(id, (key.clone(), cid.clone()));
                id
            });
            let Some(at) = lists.collections.iter().position(|c| c.id == id) else {
                continue;
            };
            let name = free_name(&lists.collections, id, title);
            if lists.collections[at].name != name {
                lists.collections[at].name.clone_from(&name);
                rows.collections.push((id, name, key.clone(), cid.clone()));
                dirty = true;
            }
            for (rel, on) in folder.waiting.remove(cid).unwrap_or_default() {
                let files = Arc::make_mut(&mut lists.collections[at].files);
                let path = full(&rel);
                if on {
                    files.insert(path.clone());
                } else {
                    files.remove(&path);
                }
                rows.members.push((id, path, on));
                dirty = true;
            }
        }

        for (writer, line) in report.lines.iter().filter(usable) {
            let on = line.on == Some(true);
            let said = stamp(line.at, *writer, line);
            let winner = |fact: u64| folder.stamps.get(&fact) == Some(&said);
            if let (Some(tags), Some(_)) = (&line.tags, line.on) {
                for tag in tags.iter().map(|t| t.trim()).filter(|t| !t.is_empty()) {
                    let lower = tag.to_lowercase();
                    let paths = line.files().iter();
                    let paths = paths.filter(|f| winner(tag_fact(&lower, f)));
                    let paths: Vec<String> = paths.map(|f| full(f)).collect();
                    dirty |= put_tag(&mut lists.tags, tag, paths, on, &mut rows);
                }
            } else if let (Some([a, b]), Some(_)) = (&line.link, line.on) {
                if !winner(link_fact(a, b)) {
                    continue;
                }
                let (a, b) = (full(a), full(b));
                let old = lists
                    .links
                    .of(&a)
                    .find(|(other, _)| *other == b)
                    .map(|l| l.1);
                let new = (!line.gone).then_some(on);
                if old == new {
                    continue;
                }
                let links = Arc::make_mut(&mut lists.links);
                match new {
                    Some(linked) => links.set(&a, &b, linked),
                    None => links.remove(&a, &b),
                }
                rows.links.push((a, b, new));
                dirty = true;
            } else if let (Some(cid), None, Some(_)) = (&line.collection, &line.title, line.on) {
                if folder.gone.contains(cid) {
                    continue;
                }
                let paths = line.files().iter().filter(|f| winner(member_fact(cid, f)));
                let key = &folder.kept.key;
                let mut known = self.collections.iter();
                let id = known
                    .find(|(_, (of, known))| of == key && known == cid)
                    .map(|(id, _)| *id);
                let collection =
                    id.and_then(|id| lists.collections.iter_mut().find(|c| c.id == id));
                let Some(collection) = collection else {
                    let waiting = folder.waiting.entry(cid.clone()).or_default();
                    waiting.extend(paths.map(|f| (f.clone(), on)));
                    continue;
                };
                let paths: Vec<String> = paths
                    .map(|f| full(f))
                    .filter(|p| collection.files.contains(p) != on)
                    .collect();
                if paths.is_empty() {
                    continue;
                }
                let files = Arc::make_mut(&mut collection.files);
                for path in paths {
                    if on {
                        files.insert(path.clone());
                    } else {
                        files.remove(&path);
                    }
                    rows.members.push((collection.id, path, on));
                }
                dirty = true;
            } else if let Some(given) = line.value() {
                let said = (said, given.rank());
                for rel in line.files() {
                    if folder.values.get(&given.fact(rel)) == Some(&said) {
                        let path = if rel.is_empty() {
                            root.clone()
                        } else {
                            full(rel)
                        };
                        dirty |= put_value(lists, &given, path, &mut rows);
                    }
                }
            }
        }

        let folder = &self.folders[i];
        let join = folder.read && !folder.offline && !folder.kept.view_only;
        if join && !folder.kept.contributed {
            self.contribute(i, lists);
            self.save();
            dirty = true;
        } else if saved || was.2 != self.saved.seen {
            self.save();
        }
        (rows, dirty)
    }

    /// sends what was here before joining, as older than anything the team said
    fn contribute(&mut self, i: usize, lists: &Lists) {
        let folder = &self.folders[i];
        let root = &folder.kept.path;
        let unsaid = |fact: u64| !folder.stamps.contains_key(&fact);
        let mut tags: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for tag in &lists.tags {
            let lower = tag.name.to_lowercase();
            for rel in tag.files.iter().filter_map(|f| below(root, f)) {
                if unsaid(tag_fact(&lower, rel)) {
                    tags.entry(rel).or_default().push(&tag.name);
                }
            }
        }
        // files with the same tags share a line
        let mut sets: BTreeMap<Vec<&str>, Vec<String>> = BTreeMap::new();
        for (rel, tags) in tags {
            sets.entry(tags).or_default().push(rel.to_owned());
        }
        let mut lines = Vec::new();
        for (tags, files) in sets {
            lines.extend(chunked(files, |files| Line {
                tags: Some(tags.iter().map(|t| t.to_string()).collect()),
                on: Some(true),
                files: Some(files),
                ..Line::default()
            }));
        }
        for (a, b, linked) in lists.links.pairs().filter(|(a, b, _)| a < b) {
            if let (Some(a), Some(b)) = (below(root, a), below(root, b))
                && unsaid(link_fact(a, b))
            {
                lines.push(Line {
                    link: Some([a.to_owned(), b.to_owned()]),
                    on: Some(linked),
                    ..Line::default()
                });
            }
        }
        let mut said = Vec::new();
        for (path, mark) in lists.marks.iter() {
            let Some(rel) = below(root, path) else {
                continue;
            };
            let stars = (mark.stars > 0).then_some(Give::Stars(mark.stars));
            let label = mark.label.map(|l| Give::Label(Some(l)));
            for given in stars.into_iter().chain(label).map(Given::Mark) {
                if !folder.values.contains_key(&given.fact(rel)) {
                    said.push((rel.to_owned(), given));
                }
            }
        }
        for (path, origin) in &lists.records.origins {
            let given = Given::Origin(Some(origin.clone()));
            if let Some(rel) = place(root, path)
                && !folder.values.contains_key(&given.fact(rel))
            {
                said.push((rel.to_owned(), given));
            }
        }
        lines.extend(value_lines(said));
        self.write(i, lines, Some(1));
        self.folders[i].kept.contributed = true;
    }
}

fn view_only(folder: &str) -> String {
    format!("{folder} is view only: you have no right to write in its {DIR} folder")
}

fn title(cid: String, name: &str) -> Line {
    Line {
        collection: Some(cid),
        title: Some(name.to_owned()),
        ..Line::default()
    }
}

fn chunked(files: Vec<String>, line: impl Fn(Vec<String>) -> Line) -> Vec<Line> {
    files
        .chunks(CHUNK)
        .map(|chunk| line(chunk.to_vec()))
        .collect()
}

/// the title, marked if another collection has it
fn free_name(collections: &[Collection], id: i64, title: &str) -> String {
    let taken: HashSet<String> = collections
        .iter()
        .filter(|c| c.id != id)
        .map(|c| c.name.to_lowercase())
        .collect();
    let marked = (2..).map(|n| format!("{title} (team {n})"));
    [title.to_owned(), format!("{title} (team)")]
        .into_iter()
        .chain(marked)
        .find(|name| !taken.contains(&name.to_lowercase()))
        .unwrap_or_default()
}

/// puts a tag on files or takes it off, true if that changed anything
fn put_tag(tags: &mut Vec<Tag>, name: &str, paths: Vec<String>, on: bool, rows: &mut Rows) -> bool {
    let lower = name.to_lowercase();
    let found = tags.iter().position(|t| t.name.to_lowercase() == lower);
    let held = |p: &String| found.is_some_and(|i| tags[i].files.contains(p));
    let paths: Vec<String> = paths.into_iter().filter(|p| held(p) != on).collect();
    if paths.is_empty() {
        return false;
    }
    let i = found.unwrap_or_else(|| {
        tags.push(Tag {
            name: name.to_owned(),
            files: Arc::default(),
        });
        tags.len() - 1
    });
    let name = tags[i].name.clone();
    let files = Arc::make_mut(&mut tags[i].files);
    for path in paths {
        if on {
            files.insert(path.clone());
        } else {
            files.remove(&path);
        }
        rows.tags.push((name.clone(), path, on));
    }
    if files.is_empty() {
        tags.remove(i);
    }
    true
}

/// gives a file or folder what the team said, true if that changed anything
fn put_value(lists: &mut Lists, given: &Given, path: String, rows: &mut Rows) -> bool {
    match given {
        Given::Mark(give) => {
            let was = lists.marks.get(&path).copied().unwrap_or_default();
            let mut mark = was;
            give.apply(&mut mark);
            if mark == was {
                return false;
            }
            let marks = Arc::make_mut(&mut lists.marks);
            if mark == Mark::default() {
                marks.remove(&path);
            } else {
                marks.insert(path.clone(), mark);
            }
            rows.marks.push((path, mark));
        }
        Given::Origin(origin) => {
            if lists.records.origins.get(&path) == origin.as_ref() {
                return false;
            }
            let origins = &mut Arc::make_mut(&mut lists.records).origins;
            match origin {
                Some(origin) => origins.insert(path.clone(), origin.clone()),
                None => origins.remove(&path),
            };
            rows.origins.push((path, origin.clone()));
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(test: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/unit-test")
            .join(format!("{}-team-{test}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn named(name: &str) -> Line {
        Line {
            at: 5,
            name: Some(name.to_owned()),
            ..Line::default()
        }
    }

    fn names(parsed: &Parsed) -> Vec<&str> {
        parsed
            .lines
            .iter()
            .filter_map(|l| l.name.as_deref())
            .collect()
    }

    #[test]
    fn a_torn_tail_waits_wherever_it_is_cut() {
        let first = encode(&[named("Ana")]);
        let mut all = first.clone();
        all.extend(encode(&[named("Ben")]));
        for cut in first.len()..all.len() {
            let parsed = parse(&all[..cut]);
            assert!(!parsed.damaged, "cut at {cut}");
            assert_eq!(parsed.end, first.len(), "cut at {cut}");
            assert_eq!(names(&parsed), ["Ana"]);
        }
        assert_eq!(names(&parse(&all)), ["Ana", "Ben"]);
    }

    #[test]
    fn damage_is_told_from_a_torn_tail_and_unknown_things_are_skipped() {
        assert!(parse(b"this is no gzip at all").damaged);
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(b"{\"at\":1,\"rating\":5}\nnot json\n{\"at\":2,\"name\":\"Ana\",\"new\":1}\n")
            .unwrap();
        let parsed = parse(&gz.finish().unwrap());
        assert!(!parsed.damaged);
        assert_eq!(names(&parsed), ["Ana"]);
        assert_eq!(parsed.lines.len(), 2);
    }

    #[test]
    fn paths_that_lead_elsewhere_are_refused() {
        for bad in [
            "", r"\a", r"C:\a", r"..\a", r"a\..\b", r".\a", "a/b", r"a\\b", r"a\", "a:s",
        ] {
            assert!(!safe(bad), "{bad}");
        }
        assert!(safe(r"Props\a..b\.hidden"));
    }

    #[test]
    fn pushing_completes_a_torn_copy_and_repairs_a_different_one() {
        let dir = temp("push");
        let (local, shared) = (dir.join("local.log"), dir.join("shared.log"));
        let lock = Mutex::new(());
        let ours = encode(&[named("Ana"), named("Ben")]);
        fs::write(&local, &ours).unwrap();
        fs::write(&shared, &ours[..ours.len() - 7]).unwrap();
        push(&local, &shared, &lock).unwrap();
        assert_eq!(fs::read(&shared).unwrap(), ours);

        // restored from an older backup: the shared one has more
        fs::write(&local, "").unwrap();
        push(&local, &shared, &lock).unwrap();
        assert_eq!(fs::read(&local).unwrap(), ours);

        // both went their own way, with a torn end in the shared one
        let mut theirs = ours.clone();
        theirs.extend(&encode(&[named("Cem")])[..9]);
        fs::write(&shared, &theirs).unwrap();
        fs::write(&local, encode(&[named("Dee")])).unwrap();
        push(&local, &shared, &lock).unwrap();
        let both = fs::read(&shared).unwrap();
        assert_eq!(both, fs::read(&local).unwrap());
        assert!(both.starts_with(&ours));
        assert_eq!(names(&parse(&both)), ["Ana", "Ben", "Dee"]);
    }

    /// a team that has joined one folder, with no thread
    fn member(data: &Path, id: &str, folder: &str) -> Team {
        let mut team = Team {
            data: data.to_owned(),
            ..Team::default()
        };
        team.saved.id = id.to_owned();
        team.saved.name = id.to_owned();
        team.open(Kept {
            path: folder.to_owned(),
            key: id.to_owned(),
            ..Kept::default()
        });
        team
    }

    fn report(key: &str, lines: Vec<(u16, Line)>) -> Report {
        Report {
            key: key.to_owned(),
            lines,
            first: false,
            state: State::On,
            errors: Vec::new(),
            failed: false,
        }
    }

    type Told = (
        BTreeMap<String, Vec<String>>,
        Vec<String>,
        Vec<String>,
        Vec<String>,
    );

    fn told(lists: &Lists) -> Told {
        let tags = lists.tags.iter().map(|t| {
            let files = t.files.iter().cloned().collect();
            (t.name.to_lowercase(), files)
        });
        let links = lists
            .links
            .pairs()
            .map(|(a, b, on)| format!("{a} {b} {on}"));
        let collections = lists
            .collections
            .iter()
            .map(|c| format!("{} {:?}", c.name, c.files));
        let marks = lists.marks.iter().map(|m| format!("{m:?}"));
        let origins = lists.records.origins.iter().map(|o| format!("{o:?}"));
        let values = marks.chain(origins).collect();
        (
            tags.collect(),
            links.collect(),
            collections.collect(),
            values,
        )
    }

    #[test]
    fn any_order_of_arrival_ends_the_same() {
        let dir = temp("order");
        // a little generator, so that a failure can be run again
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut roll = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n) as usize
        };
        let files = ["a", "b", "c"];
        for _ in 0..200 {
            let mut lines = Vec::new();
            for _ in 0..40 {
                // few times and writers, so that ties happen
                let (writer, at) = (roll(3) as u16, 1 + roll(6) as u64);
                let (a, b) = (files[roll(3)].to_owned(), files[roll(3)].to_owned());
                let cid = ["x", "y"][roll(2)].to_owned();
                let mut line = Line {
                    at,
                    on: Some(roll(2) == 0),
                    ..Line::default()
                };
                match roll(13) {
                    0..3 => {
                        line.tags = Some(vec![["wood", "Old"][roll(2)].into()]);
                        line.files = Some(vec![a, b]);
                    }
                    3 | 4 => {
                        line.link = Some([a, b]);
                        line.gone = line.on == Some(false) && roll(2) == 0;
                    }
                    5 | 6 => {
                        line.collection = Some(cid);
                        line.files = Some(vec![a]);
                    }
                    7 => {
                        line = title(cid.clone(), &format!("title {cid} {at} {writer}"));
                        line.at = at;
                    }
                    9..13 => {
                        let given = match roll(3) {
                            0 => Given::Mark(Give::Stars(roll(3) as u8)),
                            1 => Given::Mark(Give::Label([None, Some(Label::Red)][roll(2)])),
                            _ => Given::Origin(match roll(3) {
                                0 => None,
                                n => Some(Origin {
                                    licence: ["", "CC0"][n - 1].into(),
                                    ..Origin::default()
                                }),
                            }),
                        };
                        let root = matches!(given, Given::Origin(_)) && roll(3) == 0;
                        line = Line {
                            at,
                            files: Some(vec![if root { String::new() } else { a }, b]),
                            ..given.line()
                        };
                    }
                    _ => {
                        line = Line {
                            at,
                            collection: Some(cid),
                            gone: roll(4) == 0,
                            ..Line::default()
                        };
                    }
                }
                lines.push((writer, line));
            }
            let mut ends = Vec::new();
            for _ in 0..4 {
                let mut team = member(&dir, "me", r"D:\Lib");
                let (mut lists, mut next) = (Lists::default(), 1);
                let mut left = lines.clone();
                while !left.is_empty() {
                    let some = (0..1 + roll(5))
                        .map_while(|_| {
                            (!left.is_empty()).then(|| left.remove(roll(left.len() as u64)))
                        })
                        .collect();
                    team.apply(report("me", some), &mut lists, &mut next);
                }
                let mut end = told(&lists);
                // a title is unique per writer and time here, so names are too
                end.2.sort();
                end.1.sort();
                ends.push(end);
            }
            for end in &ends[1..] {
                assert_eq!(*end, ends[0]);
            }
        }
    }

    #[test]
    fn values_are_spelled_out_and_unknown_ones_ignored() {
        let spelled = |given: Given| serde_json::to_string(&given.line()).unwrap();
        assert_eq!(
            spelled(Given::Mark(Give::Stars(0))),
            r#"{"at":0,"stars":0}"#
        );
        assert_eq!(
            spelled(Given::Mark(Give::Label(None))),
            r#"{"at":0,"label":"none"}"#
        );
        assert_eq!(spelled(Given::Origin(None)), r#"{"at":0,"origin":"none"}"#);
        let read = |text: &str| serde_json::from_str::<Line>(text).unwrap().value();
        for unknown in [
            r#"{"at":1,"stars":6}"#,
            r#"{"at":1,"label":"pink"}"#,
            r#"{"at":1,"origin":"later"}"#,
            r#"{"at":1,"origin":{"source":"","licence":"","sell":"Maybe"}}"#,
        ] {
            assert!(read(unknown).is_none(), "{unknown}");
        }
        let root = |line: &str| serde_json::from_str::<Line>(line).unwrap().usable();
        assert!(root(r#"{"at":1,"origin":"none","files":[""]}"#));
        assert!(!root(r#"{"at":1,"stars":1,"files":[""]}"#));
        assert!(!root(r#"{"at":1,"origin":"none","files":[".."]}"#));
    }

    fn memory() -> (usize, usize) {
        use windows_sys::Win32::System::ProcessStatus::{
            GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let mut counters = PROCESS_MEMORY_COUNTERS::default();
        let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        // SAFETY: a live struct of the size that is given
        unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) };
        (
            counters.WorkingSetSize >> 20,
            counters.PeakWorkingSetSize >> 20,
        )
    }

    #[test]
    #[ignore = "a timing, run with --release --ignored --nocapture"]
    fn seven_hundred_thousand_files_with_three_tags() {
        use std::time::Instant;
        let dir = temp("large");
        let root = r"D:\Lib";
        let files: BTreeSet<String> = (0..700_000)
            .map(|i| {
                format!(
                    r"{root}\Packs\pack{:03}\textures\tex_{i:06}_albedo.png",
                    i / 5000
                )
            })
            .collect();
        let files = Arc::new(files);
        let mut lists = Lists {
            tags: ["wood", "old", "outdoor"]
                .map(|name| Tag {
                    name: name.into(),
                    files: files.clone(),
                })
                .into(),
            ..Lists::default()
        };
        println!("with the lists: {} MB", memory().0);

        let mut ana = member(&dir.join("a"), "ana", root);
        let clock = Instant::now();
        ana.contribute(0, &lists);
        println!("join, written on the worker: {:?}", clock.elapsed());
        let log = ana.local("ana");
        let size = fs::metadata(&log).unwrap().len();
        println!("log: {:.1} MB", size as f64 / 1e6);

        let clock = Instant::now();
        let bytes = fs::read(&log).unwrap();
        let bits = writer_bits("ana");
        let lines = parse(&bytes).lines.into_iter().map(|l| (bits, l));
        let mut first = report("ben", lines.collect());
        first.first = true;
        println!("read and parsed on the thread: {:?}", clock.elapsed());
        let again = report("ben", first.lines.clone());

        let mut ben = member(&dir.join("b"), "ben", root);
        let mut store = crate::store::Store::open(&dir.join("b")).unwrap();
        let (mut empty, mut next) = (Lists::default(), 1);
        let before = memory().0;
        let clock = Instant::now();
        let (rows, _) = ben.apply(first, &mut empty, &mut next);
        println!(
            "first round of a new PC on the worker: {:?}",
            clock.elapsed()
        );
        let clock = Instant::now();
        store.merge(&rows).unwrap();
        println!("and saving it to the index: {:?}", clock.elapsed());
        drop(rows);
        println!("kept after it: {} MB more", memory().0 - before);
        assert_eq!(empty.tags.len(), 3);
        assert!(empty.tags.iter().all(|t| t.files.len() == 700_000));

        let clock = Instant::now();
        let (rows, _) = ben.apply(again, &mut empty, &mut next);
        println!("first round after a restart: {:?}", clock.elapsed());
        assert!(rows.tags.is_empty());

        lists.tags.truncate(1);
        let one = vec![files.iter().next().unwrap().clone()];
        ana.show(&mut lists);
        let clock = Instant::now();
        ana.tagged("new", &one, true);
        ana.show(&mut lists);
        println!("one tag afterwards: {:?}", clock.elapsed());
        println!("peak: {} MB", memory().1);
        drop(store);
        fs::remove_dir_all(dir).unwrap();
    }
}
