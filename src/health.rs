//! what is wrong with a model: files it needs that are gone, very many triangles, no uvs.
//! what was read is remembered in health.db, which can be deleted without losing anything

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use rusqlite::Connection;

use crate::library::{File, Library};
use crate::thumbs::TIMEOUT;
use crate::thumbs::measure::Measured;
use crate::thumbs::worker::Worker;
use crate::{duplicates, links, packed};

/// the lowest limit the window offers; models below it are fine whatever was picked
pub const FEWEST_TRIANGLES: u64 = 100_000;

/// a model that has, or with a low limit may have, something wrong
#[derive(Clone, Debug)]
pub struct Report {
    pub file: Arc<File>,
    /// none for formats whose geometry is not read, such as .blend
    pub triangles: Option<u64>,
    /// how many of the triangles have no uvs
    pub bare: u64,
    /// names of the files it needs that are neither in the library nor on disk
    pub missing: Vec<String>,
    /// why it could not be read, then the rest is empty
    pub failed: Option<String>,
}

/// sent a few times a second
pub struct Progress {
    /// found since the last one
    pub found: Vec<Report>,
    pub checked: usize,
    /// of the checked ones, those whose content is not here: changed, offline or a git lfs stand-in
    pub skipped: usize,
    pub finished: bool,
}

/// whether this kind of model can be checked. .blend1 files are backups and left out
pub fn can_check(file: &File) -> bool {
    !file.missing
        && matches!(
            file.extension(),
            "fbx" | "obj" | "gltf" | "glb" | "stl" | "ply" | "dae" | "blend"
        )
}

const TICK: Duration = Duration::from_millis(200);
/// bump when models are read better, so that all of them are read again
const VERSION: i64 = 1;

type Read = Result<Measured, String>;

/// checks the files in order. `exe` is the app itself, started as a helper to read them
pub fn check(
    library: &Library,
    files: &[Arc<File>],
    data_dir: &Path,
    exe: PathBuf,
    stop: &AtomicBool,
    mut send: impl FnMut(Progress),
) {
    let stopped = || stop.load(Ordering::Relaxed);
    let (mut memory, rows) = Memory::open(data_dir);
    let names = Names::of(library);
    let threads = thread::available_parallelism().map_or(1, |n| (n.get() / 2).clamp(1, 4));
    let next = AtomicUsize::new(0);
    let (tx, rx) = mpsc::channel();
    let mut found = Vec::new();
    let (mut checked, mut skipped) = (0, 0);
    thread::scope(|scope| {
        for _ in 0..threads {
            let (tx, exe, next, rows) = (tx.clone(), exe.clone(), &next, &rows);
            scope.spawn(move || {
                let mut worker = Worker::new(exe, TIMEOUT);
                while !stop.load(Ordering::Relaxed)
                    && let Some(file) = files.get(next.fetch_add(1, Ordering::Relaxed))
                    && tx.send((file, read(file, rows, &mut worker))).is_ok()
                {}
            });
        }
        drop(tx);
        let mut told = Instant::now();
        while !stopped() {
            match rx.recv_timeout(TICK) {
                Ok((file, read)) => {
                    checked += 1;
                    match read {
                        Some((read, fresh)) => {
                            if fresh {
                                memory.remember(file, &read);
                            }
                            found.extend(names.report(file, read));
                        }
                        None => skipped += 1,
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if told.elapsed() >= TICK && !stopped() {
                send(Progress {
                    found: std::mem::take(&mut found),
                    checked,
                    skipped,
                    finished: false,
                });
                told = Instant::now();
            }
        }
    });
    if !stopped() {
        send(Progress {
            found,
            checked,
            skipped,
            finished: true,
        });
    }
}

// what a file holds and whether that is news, none when its content is not here
fn read(file: &File, rows: &HashMap<String, Row>, worker: &mut Worker) -> Option<(Read, bool)> {
    if !duplicates::readable(file) {
        return None;
    }
    if let Some(row) = rows.get(&file.path)
        && (row.size, row.modified) == (file.size, file.modified)
        && let Ok(read) = serde_json::from_str(&row.read)
    {
        return Some((read, false));
    }
    let read = worker.measure(&file.path)?;
    // written to while being read
    duplicates::unchanged(file).then_some((read, true))
}

/// the library's files by name, so that looking for what one model needs does not
/// walk all of them
struct Names<'a> {
    library: &'a Library,
    by_name: HashMap<u64, Vec<usize>>,
}

// of a name as windows compares it
fn key(name: &str) -> u64 {
    let mut hash = DefaultHasher::new();
    for byte in name.bytes() {
        hash.write_u8(byte.to_ascii_lowercase());
    }
    hash.finish()
}

impl Names<'_> {
    fn of(library: &Library) -> Names<'_> {
        let offline = |path: &str| {
            let path = Path::new(path);
            library.offline.iter().any(|root| path.starts_with(root))
        };
        let mut by_name: HashMap<u64, Vec<usize>> = HashMap::new();
        for (i, file) in library.files.iter().enumerate() {
            let zipped = packed::zip_in(&library.files, &file.path).is_some();
            if !zipped && (!file.missing || offline(&file.path)) {
                by_name.entry(key(file.name())).or_default().push(i);
            }
        }
        Names { library, by_name }
    }

    /// names of the needed files that are neither in the library nor on disk
    fn missing(&self, file: &File, stored: &[String]) -> Vec<String> {
        if stored.is_empty() {
            return Vec::new();
        }
        let mut near: Vec<usize> = stored
            .iter()
            .filter_map(|path| self.by_name.get(&key(path.rsplit('\\').next()?)))
            .flatten()
            .copied()
            .collect();
        // the library is sorted by path, so this is too
        near.sort_unstable();
        near.dedup();
        let near = near
            .iter()
            .map(|&i| self.library.files[i].clone())
            .collect();
        // links only looks at these two, and new would count folders for every model
        let near = Library {
            roots: self.library.roots.clone(),
            files: near,
            ..Library::default()
        };
        let unknown = links::missing(&near, file, stored);
        links::gone(Path::new(&file.path), stored, unknown)
    }

    /// none when nothing can be wrong with it
    fn report(&self, file: &Arc<File>, read: Read) -> Option<Report> {
        let mut report = Report {
            file: file.clone(),
            triangles: None,
            bare: 0,
            missing: Vec::new(),
            failed: None,
        };
        match read {
            Ok(measured) => {
                report.triangles = measured.triangles;
                report.bare = measured.bare;
                report.missing = self.missing(file, &measured.files);
            }
            Err(reason) => report.failed = Some(reason),
        }
        let wrong = report.failed.is_some()
            || !report.missing.is_empty()
            || report.bare > 0
            || report.triangles.is_some_and(|t| t >= FEWEST_TRIANGLES);
        wrong.then_some(report)
    }
}

struct Row {
    size: u64,
    modified: i64,
    /// `Read` as json
    read: String,
}

/// what health.db remembers; without it everything is read again.
/// rows stay when a run does not ask for them, as most runs cover one folder
struct Memory {
    db: Option<Connection>,
    unsaved: Vec<(String, Row)>,
}

fn load(data_dir: &Path) -> rusqlite::Result<(Connection, HashMap<String, Row>)> {
    let db = Connection::open(data_dir.join("health.db"))?;
    db.execute_batch("pragma journal_mode = wal; pragma synchronous = off;")?;
    let version: i64 = db.query_row("pragma user_version", (), |row| row.get(0))?;
    if version != VERSION {
        db.execute_batch(&format!(
            "drop table if exists health; pragma user_version = {VERSION};"
        ))?;
    }
    db.execute_batch(
        "create table if not exists health (
             path text primary key, size integer not null, modified integer not null,
             read text not null
         ) without rowid;",
    )?;
    let rows = db
        .prepare("select path, size, modified, read from health")?
        .query_map((), |row| {
            let known = Row {
                size: row.get::<_, i64>(1)? as u64,
                modified: row.get(2)?,
                read: row.get(3)?,
            };
            Ok((row.get(0)?, known))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok((db, rows))
}

impl Memory {
    fn open(data_dir: &Path) -> (Memory, HashMap<String, Row>) {
        let (db, rows) = match load(data_dir) {
            Ok((db, rows)) => (Some(db), rows),
            Err(_) => (None, HashMap::new()),
        };
        let unsaved = Vec::new();
        (Memory { db, unsaved }, rows)
    }

    fn remember(&mut self, file: &File, read: &Read) {
        let Ok(read) = serde_json::to_string(read) else {
            return;
        };
        let row = Row {
            size: file.size,
            modified: file.modified,
            read,
        };
        self.unsaved.push((file.path.clone(), row));
        if self.unsaved.len() >= 500 {
            self.save();
        }
    }

    fn save(&mut self) {
        let rows = std::mem::take(&mut self.unsaved);
        let Some(db) = &mut self.db else { return };
        // a row that is not saved is only read again
        let _ = (|| {
            let tx = db.transaction()?;
            let mut put = tx.prepare("insert or replace into health values (?1, ?2, ?3, ?4)")?;
            for (path, row) in &rows {
                put.execute((path, row.size as i64, row.modified, &row.read))?;
            }
            drop(put);
            tx.commit()
        })();
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        self.save();
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, process};

    use super::*;

    #[test]
    fn what_can_be_checked() {
        let can = |name: &str| can_check(&File::new(format!("C:\\a\\{name}"), 1, 1));
        assert!(can("a.FBX") && can("a.blend") && can("a.dae"));
        assert!(!can("a.blend1") && !can("a.png") && !can("fbx"));
        let mut gone = File::new("C:\\a\\a.obj".into(), 1, 1);
        gone.missing = true;
        assert!(!can_check(&gone));
    }

    #[test]
    fn needed_files_are_looked_for_in_the_library_and_on_disk() {
        let dir = std::env::temp_dir().join(format!("yoink-health-{}", process::id()));
        fs::create_dir_all(dir.join("textures")).unwrap();
        fs::write(dir.join("beside.png"), "x").unwrap();
        let root = dir.to_string_lossy().replace('/', "\\");
        let file = |name: &str| Arc::new(File::new(format!("{root}\\{name}"), 1, 1));
        // the texture is in the index only, under another case
        let mut files = vec![file("a.fbx"), file("textures\\Wood.PNG")];
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let library = Library::new(vec![root.clone()], files);
        let stored = [
            "D:\\old\\wood.png",
            "beside.png",
            "gone.png",
            "E:\\gone.png",
        ]
        .map(str::to_owned);
        let names = Names::of(&library);
        assert_eq!(names.missing(&file("a.fbx"), &stored), ["gone.png"]);
        assert!(names.missing(&file("a.fbx"), &[]).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
