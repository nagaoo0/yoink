//! looks at the top of the downloads folder now and then

use std::collections::{HashMap, HashSet};
use std::fs::{self, Metadata};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM, FILE_SHARE_READ,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST,
};

use super::{Download, What, asset, check_name};
use crate::library::{File, Kind};
use crate::packed::{self, Refused};
use crate::{jsonfile, origins, scan};

const INTERVAL: Duration = Duration::from_secs(5);
/// endings of files a browser or download program is still writing
const UNFINISHED: [&str; 8] = [
    ".crdownload",
    ".part",
    ".partial",
    ".tmp",
    ".download",
    ".opdownload",
    ".!ut",
    ".aria2",
];

enum Msg {
    Dismiss(String),
    ShowAll,
}

/// looks for new downloads until dropped
pub struct Watch {
    // dropping it wakes the thread
    tx: Sender<Msg>,
    stop: Arc<AtomicBool>,
}

impl Watch {
    /// `found` gets the whole list each time it changes, newest first
    pub fn start(
        folder: PathBuf,
        data_dir: &Path,
        found: impl Fn(Vec<Arc<Download>>) + Send + 'static,
    ) -> Watch {
        Watch::every(INTERVAL, folder, data_dir, found)
    }

    fn every(
        interval: Duration,
        folder: PathBuf,
        data_dir: &Path,
        found: impl Fn(Vec<Arc<Download>>) + Send + 'static,
    ) -> Watch {
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let watch = Watch {
            tx,
            stop: stop.clone(),
        };
        let file = data_dir.join("inbox.json");
        // not joined: a read from a dead network drive can take very long
        thread::spawn(move || {
            // SAFETY: only changes the priority of this thread
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST) };
            let mut watcher = Watcher::new(interval, folder, file, stop.clone());
            while !stop.load(Ordering::Relaxed) {
                if let Some(list) = watcher.look()
                    && !stop.load(Ordering::Relaxed)
                {
                    found(list);
                }
                match rx.recv_timeout(interval) {
                    Ok(Msg::Dismiss(path)) => watcher.dismiss(&path),
                    Ok(Msg::ShowAll) => watcher.show_all(),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        });
        watch
    }

    /// leaves it where it is and out of the list from now on
    pub fn dismiss(&self, path: &str) {
        let _ = self.tx.send(Msg::Dismiss(path.to_owned()));
    }

    /// lists what was there before and what was dismissed too
    pub fn show_all(&self) {
        let _ = self.tx.send(Msg::ShowAll);
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// what is not offered, kept in inbox.json
#[derive(Default, Serialize, Deserialize)]
struct Seen {
    folder: String,
    /// when each item was created, by its name in lower case
    items: HashMap<String, u64>,
}

/// an item that is not in `Seen`
struct Item {
    /// its own size, time of change and time of creation
    stamp: (u64, u64, u64),
    /// of a folder: how many files, their size and the newest time
    inside: Option<(usize, u64, i64)>,
    /// since when it looks like this
    since: Instant,
    /// none until it has stopped changing, then what there is to offer
    looked: Option<Option<Arc<Download>>>,
}

struct Watcher {
    interval: Duration,
    folder: PathBuf,
    file: PathBuf,
    seen: Seen,
    /// a folder not seen before, whose items so far are not new
    fresh: bool,
    items: HashMap<String, Item>,
    listed: Vec<Arc<Download>>,
    stop: Arc<AtomicBool>,
}

fn skip(name: &str, lower: &str, meta: &Metadata, names: &HashSet<String>) -> bool {
    meta.file_attributes() & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0
        || meta.is_symlink()
        || (meta.is_file() && meta.len() == 0)
        || lower == "desktop.ini"
        || scan::skipped(name)
        || UNFINISHED
            .iter()
            .any(|end| lower.ends_with(end) || names.contains(&format!("{lower}{end}")))
}

/// whether nobody is writing to it
fn free(path: &str) -> bool {
    let opened = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path);
    !opened.is_err_and(|e| e.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32))
}

impl Watcher {
    fn new(interval: Duration, folder: PathBuf, file: PathBuf, stop: Arc<AtomicBool>) -> Watcher {
        let mut seen: Seen = jsonfile::load(&file);
        let name = folder.to_string_lossy();
        let fresh = seen.folder != name;
        if fresh {
            seen = Seen {
                folder: name.into_owned(),
                items: HashMap::new(),
            };
        }
        Watcher {
            interval,
            folder,
            file,
            seen,
            fresh,
            items: HashMap::new(),
            listed: Vec::new(),
            stop,
        }
    }

    fn save(&self) {
        if let Some(dir) = self.file.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let _ = jsonfile::save(&self.file, &self.seen);
    }

    fn dismiss(&mut self, path: &str) {
        let path = Path::new(path);
        let (Some(name), Ok(meta)) = (path.file_name(), fs::symlink_metadata(path)) else {
            return;
        };
        let name = name.to_string_lossy().to_lowercase();
        self.seen.items.insert(name, meta.creation_time());
        self.save();
    }

    fn show_all(&mut self) {
        self.fresh = false;
        self.seen.items.clear();
        self.save();
    }

    /// the new list, if it changed
    fn look(&mut self) -> Option<Vec<Arc<Download>>> {
        // a drive that is gone says nothing about what was on it
        let entries = fs::read_dir(&self.folder).ok()?;
        let mut there = Vec::new();
        for entry in entries {
            let entry = entry.ok()?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let lower = name.to_lowercase();
            there.push((name, lower, entry.metadata().ok()?));
        }
        let names: HashSet<String> = there.iter().map(|t| t.1.clone()).collect();
        let known = self.seen.items.len();
        self.seen.items.retain(|name, _| names.contains(name));
        let mut changed = self.seen.items.len() != known;
        there.retain(|(name, lower, meta)| !skip(name, lower, meta, &names));
        if self.fresh {
            let all = there
                .iter()
                .map(|(_, lower, meta)| (lower.clone(), meta.creation_time()));
            self.seen.items = all.collect();
            self.fresh = false;
            changed = true;
        }
        if changed {
            self.save();
        }

        let mut before = std::mem::take(&mut self.items);
        let mut list = Vec::new();
        for (name, lower, meta) in there {
            if self.seen.items.get(&lower) == Some(&meta.creation_time()) {
                continue;
            }
            let path = self.folder.join(&name);
            // what the listing says of a file being written can be old
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            let Some(path) = path.to_str() else {
                continue;
            };
            let stamp = (meta.len(), meta.last_write_time(), meta.creation_time());
            let same = before.remove(&lower).filter(|item| item.stamp == stamp);
            let mut item = same.unwrap_or_else(|| Item {
                stamp,
                inside: None,
                since: Instant::now(),
                looked: None,
            });
            if item.looked.is_none() {
                self.settle(&mut item, path, &name, &meta);
            }
            if let Some(Some(download)) = &item.looked {
                list.push((item.stamp.2, download.clone()));
            }
            self.items.insert(lower, item);
        }
        list.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.path.cmp(&b.1.path)));
        let list: Vec<Arc<Download>> = list.into_iter().map(|(_, download)| download).collect();
        let same = list.len() == self.listed.len()
            && list
                .iter()
                .zip(&self.listed)
                .all(|(a, b)| Arc::ptr_eq(a, b));
        (!same).then(|| {
            self.listed.clone_from(&list);
            list
        })
    }

    /// looks into an item once it is as it was a look ago and nobody is writing it
    fn settle(&self, item: &mut Item, path: &str, name: &str, meta: &Metadata) {
        let mut files = Vec::new();
        if meta.is_dir() {
            files = scan::scan(Path::new(path), "", &self.stop).files;
            let inside = (
                files.len(),
                files.iter().map(|f| f.size).sum(),
                files.iter().map(|f| f.modified).max().unwrap_or(0),
            );
            if item.inside != Some(inside) {
                item.inside = Some(inside);
                item.since = Instant::now();
            }
        }
        if item.since.elapsed() < self.interval || self.stop.load(Ordering::Relaxed) {
            return;
        }
        let busy = if meta.is_dir() {
            !files.iter().all(|f| free(&f.path))
        } else {
            !free(path)
        };
        if busy {
            item.since = Instant::now();
            return;
        }
        let download = if meta.is_dir() {
            folder(path, name, files)
        } else {
            single(path, name, meta)
        };
        item.looked = Some(download.map(Arc::new));
    }
}

fn folder(path: &str, name: &str, files: Vec<File>) -> Option<Download> {
    files.iter().any(|f| asset(f.kind)).then(|| Download {
        path: path.to_owned(),
        what: What::Folder,
        size: files.iter().map(|f| f.size).sum(),
        files: files.into_iter().map(Arc::new).collect(),
        name: library_name(name, What::Folder),
        from: page(path),
        note: None,
    })
}

/// a file, which may be an archive
fn single(path: &str, name: &str, meta: &Metadata) -> Option<Download> {
    let itself = scan::file(path.to_owned(), meta);
    let mut what = What::File;
    let mut note = None;
    let mut files = Vec::new();
    if packed::is_archive(name) {
        let format = packed::format(name);
        // the crates should not panic, but the thread must not die if one does
        let packed = std::panic::catch_unwind(|| packed::look(&itself));
        let later = packed::part(name).is_some_and(|n| n > 1);
        match packed.unwrap_or_else(|_| Err(std::io::Error::other(format!("damaged {format}")))) {
            // a later part of a rar, which goes with its first one
            Ok((_, Some(_))) | Err(_) if later => return None,
            Ok((_, Some(refused))) => {
                let or_move =
                    "Unpack it yourself and the folder shows up here, or move it as it is.";
                note = Some(match refused {
                    Refused::Password => {
                        format!("Everything in this {format} has a password. {or_move}")
                    }
                    Refused::Unreadable => {
                        format!("This {format} is packed in a way Yoink cannot read. {or_move}")
                    }
                    Refused::Parts => "This RAR comes in several parts. Unpack it yourself and \
                        the folder shows up here. Moving it takes only the first part."
                        .to_owned(),
                });
            }
            Ok((inside, None)) => {
                what = What::Archive;
                files = inside;
            }
            Err(e) => {
                note = Some(format!(
                    "Yoink can't read this {format} ({e}). Download it again, or move it as it is."
                ));
            }
        }
    } else if itself.kind == Kind::Archive {
        let format = itself.extension().to_uppercase();
        note = Some(format!(
            "Yoink can't unpack {format} files. Unpack it yourself and the folder shows up here, or move it as it is."
        ));
    }
    if what == What::File {
        files = vec![itself];
    }
    if note.is_none() && !files.iter().any(|f| asset(f.kind)) {
        return None;
    }
    Some(Download {
        path: path.to_owned(),
        what,
        files: files.into_iter().map(Arc::new).collect(),
        size: meta.len(),
        name: library_name(name, what),
        from: page(path),
        note,
    })
}

/// without the ending of what gets unpacked and the " (1)" a browser adds
fn library_name(name: &str, what: What) -> String {
    let (mut stem, mut ending) = (name, "");
    if what == What::File {
        if let Some(at) = name.rfind('.').filter(|&at| at > 0) {
            (stem, ending) = name.split_at(at);
        }
    } else if packed::is_archive(name) {
        stem = &name[..name.rfind('.').unwrap_or(name.len())];
    }
    if let Some((before, number)) = stem.strip_suffix(')').and_then(|s| s.rsplit_once(" ("))
        // longer is more likely a year
        && (1..=3).contains(&number.len())
        && number.bytes().all(|b| b.is_ascii_digit())
    {
        stem = before;
    }
    let stem = stem.trim().trim_end_matches(['.', ' ']);
    let stem = if stem.is_empty() { "Download" } else { stem };
    let mut name = format!("{stem}{ending}");
    if check_name(&name).is_err() {
        name.insert(stem.len(), '_');
    }
    name
}

/// the page it was downloaded from
fn page(path: &str) -> Option<String> {
    let zone = packed::zone(path)?;
    origins::zone_source(&String::from_utf8_lossy(&zone))
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::Receiver;

    use super::*;
    use crate::inbox::testing::Temp;
    use crate::packed::testing;

    const QUICK: Duration = Duration::from_millis(100);

    fn watch(temp: &Temp) -> (Watch, Receiver<Vec<Arc<Download>>>) {
        let (tx, rx) = mpsc::channel();
        let found = move |list| {
            let _ = tx.send(list);
        };
        let watch = Watch::every(QUICK, temp.0.join("Downloads"), &temp.0.join("data"), found);
        (watch, rx)
    }

    fn next(rx: &Receiver<Vec<Arc<Download>>>) -> Vec<String> {
        let list = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let mut names: Vec<String> = list.iter().map(|d| d.name.clone()).collect();
        names.sort();
        names
    }

    fn quiet(rx: &Receiver<Vec<Arc<Download>>>) {
        let more = rx.recv_timeout(QUICK * 6);
        assert!(more.is_err(), "{more:?}");
    }

    #[test]
    fn only_new_and_finished_downloads_are_listed_until_asked_for_all() {
        let temp = Temp::new();
        temp.file("Downloads\\old.fbx", "old");
        let (watcher, rx) = watch(&temp);
        quiet(&rx);
        temp.zip(
            "Downloads\\Barrels (1).zip",
            &[("Barrels\\barrel.fbx", "barrel")],
        );
        temp.file("Downloads\\Kit\\Textures\\wood.png", "wood");
        for name in [
            "half.fbx.crdownload",
            "empty.fbx",
            "other.fbx",
            "other.fbx.part",
            "manual.pdf",
            "docs\\readme.txt",
        ] {
            let content = if name == "empty.fbx" { "" } else { "x" };
            temp.file(&format!("Downloads\\{name}"), content);
        }
        assert_eq!(next(&rx), ["Barrels", "Kit"]);
        quiet(&rx);

        temp.file("Downloads\\Rocks.tar", "tar");
        let list = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let rar = list.iter().find(|d| d.name == "Rocks.tar").unwrap();
        assert!(rar.note.as_ref().unwrap().contains("unpack TAR files"));
        assert_eq!(list.len(), 3);
        let zip = list.iter().find(|d| d.what == What::Archive).unwrap();
        assert_eq!(
            zip.files[0].path,
            format!("{}\\Barrels\\barrel.fbx", zip.path)
        );

        watcher.dismiss(&rar.path);
        assert_eq!(next(&rx), ["Barrels", "Kit"]);
        drop(watcher);

        // dismissed and seen stay away after a restart, the rest is still new
        let (watcher, rx) = watch(&temp);
        assert_eq!(next(&rx), ["Barrels", "Kit"]);
        quiet(&rx);
        watcher.show_all();
        let all = next(&rx);
        assert_eq!(all, ["Barrels", "Kit", "Rocks.tar", "old.fbx"]);
    }

    #[test]
    fn a_rar_in_parts_gets_a_note_and_only_its_first_part_is_listed() {
        let temp = Temp::new();
        for n in 0..2 {
            let part = temp.path(&format!("Downloads\\Kit.part{}.rar", n + 1));
            fs::create_dir_all(temp.0.join("Downloads")).unwrap();
            fs::write(part, testing::rar(&[("a.fbx", "a")], false, Some(n))).unwrap();
        }
        let (watcher, rx) = watch(&temp);
        watcher.show_all();
        let list = loop {
            let list = rx.recv_timeout(Duration::from_secs(10)).unwrap();
            if !list.is_empty() {
                break list;
            }
        };
        assert_eq!(list.len(), 1);
        assert!(list[0].path.ends_with("Kit.part1.rar"));
        assert_eq!(list[0].what, What::File);
        let note = list[0].note.as_ref().unwrap();
        assert!(
            note.starts_with("This RAR comes in several parts."),
            "{note}"
        );
    }

    #[test]
    fn a_file_is_not_listed_while_it_is_written() {
        let temp = Temp::new();
        temp.file("Downloads\\first.txt", "x");
        let (_watcher, rx) = watch(&temp);
        quiet(&rx);
        let path = temp.path("Downloads\\big.fbx");
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        std::io::Write::write_all(&mut file, b"half").unwrap();
        quiet(&rx);
        drop(file);
        assert_eq!(next(&rx), ["big.fbx"]);
        fs::remove_file(path).unwrap();
        assert_eq!(next(&rx), Vec::<String>::new());
    }

    #[test]
    fn names_lose_what_the_browser_and_the_zip_add() {
        assert_eq!(library_name("Barrels (12).ZIP", What::Archive), "Barrels");
        assert_eq!(library_name("rock (1).fbx", What::File), "rock.fbx");
        assert_eq!(
            library_name("Town (2019).zip", What::Archive),
            "Town (2019)"
        );
        assert_eq!(library_name("a. .zip", What::Archive), "a");
        assert_eq!(library_name("con.zip", What::Archive), "con_");
        assert_eq!(library_name("Rocks (2).7z", What::Archive), "Rocks");
        assert_eq!(library_name("Rocks.RAR", What::Archive), "Rocks");
        assert_eq!(library_name(" (1).zip", What::Archive), "Download");
    }
}
