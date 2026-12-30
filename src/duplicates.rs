//! files with the same content: by size first, then by hashes remembered in hashes.db,
//! which can be deleted without losing anything

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, Metadata};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rusqlite::Connection;
use sha2::{Digest, Sha256};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
};

use crate::library::{File, Library};
use crate::{indexer, lfs, moves, packed, scan};

/// files that are byte for byte the same, sorted by path
pub struct Group {
    /// taken from the content, so it holds while files come and go
    pub id: u64,
    pub size: u64,
    pub files: Vec<Arc<File>>,
}

impl Group {
    pub fn wasted(&self) -> u64 {
        wasted(self.size, self.files.len())
    }
}

fn wasted(size: u64, copies: usize) -> u64 {
    size.saturating_mul(copies.saturating_sub(1) as u64)
}

/// files that share a size, the most space to win back first
pub fn same_size(library: &Library, min_size: u64) -> Vec<Vec<Arc<File>>> {
    // by size and place in the library, which keeps each set in path order
    let mut sized: Vec<(u64, usize)> = library
        .files
        .iter()
        .enumerate()
        .filter(|(_, f)| !f.missing && f.size >= min_size.max(1))
        // copies in a zip cannot be deleted on their own
        .filter(|(_, f)| packed::zip_in(&library.files, &f.path).is_none())
        .map(|(i, f)| (f.size, i))
        .collect();
    sized.sort_unstable();
    let mut sets: Vec<Vec<Arc<File>>> = sized
        .chunk_by(|a, b| a.0 == b.0)
        .filter(|set| set.len() > 1)
        .map(|set| set.iter().map(|&(_, i)| library.files[i].clone()).collect())
        .collect();
    sets.sort_by_key(|set| Reverse(wasted(set[0].size, set.len())));
    sets
}

pub enum News {
    Found(Group),
    /// files checked, files in total
    Checked(usize, usize),
    Done,
}

// how much is read from each end for a first look
const END: usize = 64 * 1024;
const CHUNK: usize = 1024 * 1024;
const TICK: Duration = Duration::from_millis(100);

type Hash = [u8; 32];

/// reads the files that share a size and reports the ones that are the same
pub fn find(library: &Library, data_dir: &Path, stop: &AtomicBool, mut send: impl FnMut(News)) {
    let stopped = || stop.load(Ordering::Relaxed);
    let sets = same_size(library, 0);
    let total = sets.iter().map(Vec::len).sum();
    let mut hashes = Hashes::open(data_dir);
    let mut buf = vec![0; CHUNK];
    let mut checked = 0;
    send(News::Checked(checked, total));
    let mut told = Instant::now();
    for set in &sets {
        let mut samples: BTreeMap<Hash, Vec<&Arc<File>>> = BTreeMap::new();
        for file in set {
            if stopped() {
                return;
            }
            if readable(file)
                && let Some(hash) = hashes.sample(file, &mut buf)
            {
                samples.entry(hash).or_default().push(file);
            }
            checked += 1;
            if told.elapsed() >= TICK {
                send(News::Checked(checked, total));
                told = Instant::now();
            }
        }
        for same in samples.into_values().filter(|same| same.len() > 1) {
            let mut fulls: BTreeMap<Hash, Vec<&Arc<File>>> = BTreeMap::new();
            for file in same {
                if let Some(hash) = hashes.full(file, &mut buf, stop) {
                    fulls.entry(hash).or_default().push(file);
                }
                if stopped() {
                    return;
                }
            }
            for (hash, mut files) in fulls {
                if files.len() < 2 {
                    continue;
                }
                // two names of one file are not two copies: deleting one could delete both
                let mut seen = HashSet::new();
                files.retain(|f| identity(&f.path).is_some_and(|id| seen.insert(id)));
                if files.len() > 1 {
                    send(News::Found(Group {
                        id: u64::from_le_bytes(hash[..8].try_into().unwrap()),
                        size: files[0].size,
                        files: files.into_iter().cloned().collect(),
                    }));
                }
            }
        }
    }
    if stopped() {
        return;
    }
    hashes.forget_unused();
    send(News::Checked(total, total));
    send(News::Done);
}

fn as_indexed(file: &File, meta: &Metadata) -> bool {
    let now = scan::file(String::new(), meta);
    meta.is_file() && (now.size, now.modified) == (file.size, file.modified)
}

/// on disk it still has the indexed size and modified seconds
pub fn unchanged(file: &File) -> bool {
    fs::symlink_metadata(&file.path).is_ok_and(|meta| as_indexed(file, &meta))
}

/// whether both have the same bytes right now
pub fn same_content(a: &str, b: &str) -> io::Result<bool> {
    let (a, b) = (fs::File::open(a)?, fs::File::open(b)?);
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    let mut a = BufReader::with_capacity(CHUNK, a);
    let mut b = BufReader::with_capacity(CHUNK, b);
    loop {
        let (x, y) = (a.fill_buf()?, b.fill_buf()?);
        let n = x.len().min(y.len());
        if n == 0 {
            return Ok(x.len() == y.len());
        }
        if x[..n] != y[..n] {
            return Ok(false);
        }
        a.consume(n);
        b.consume(n);
    }
}

/// whether deleting `gone` (files or folders) leaves this file, also when one of them
/// reaches it under another name, through a junction for example
pub fn survives(path: &str, gone: &[String]) -> bool {
    fs::canonicalize(path).is_ok_and(|real| {
        !gone
            .iter()
            .filter_map(|g| fs::canonicalize(g).ok())
            .any(|g| real.starts_with(g))
    })
}

// as indexed, and its content is really here
pub(crate) fn readable(file: &File) -> bool {
    // offline, recall on open, recall on data access: reading would download it
    const AWAY: u32 = 0x1000 | 0x40000 | 0x400000;
    fs::symlink_metadata(&file.path).is_ok_and(|meta| {
        as_indexed(file, &meta)
            && meta.file_attributes() & AWAY == 0
            && lfs::stand_in(file.path.as_ref(), meta.len()).is_none()
    })
}

// volume serial and file index, the same for every name of one file on disk
fn identity(path: &str) -> Option<(u32, u64)> {
    // asking for no access is enough, and is far quicker than opening it to read
    let file = fs::OpenOptions::new().access_mode(0).open(path).ok()?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open and info is a live value of the type asked for
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return None;
    }
    let index = u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow);
    // some network drives give none
    (index != 0).then_some((info.dwVolumeSerialNumber, index))
}

// both ends, or all of a file no longer than the two
fn hash_ends(path: &str, size: u64, buf: &mut [u8]) -> io::Result<Hash> {
    let mut file = fs::File::open(path)?;
    let mut hash = Sha256::new();
    if size <= 2 * END as u64 {
        let all = &mut buf[..size as usize];
        file.read_exact(all)?;
        hash.update(all);
    } else {
        let end = &mut buf[..END];
        file.read_exact(end)?;
        hash.update(&end);
        file.seek(SeekFrom::End(-(END as i64)))?;
        file.read_exact(end)?;
        hash.update(&end);
    }
    Ok(hash.finalize().into())
}

// none when told to stop
fn hash_all(path: &str, buf: &mut [u8], stop: &AtomicBool) -> io::Result<Option<Hash>> {
    let mut file = fs::File::open(path)?;
    let mut hash = Sha256::new();
    while !stop.load(Ordering::Relaxed) {
        match file.read(buf)? {
            0 => return Ok(Some(hash.finalize().into())),
            n => hash.update(&buf[..n]),
        }
    }
    Ok(None)
}

struct Known {
    size: u64,
    modified: i64,
    sample: Hash,
    full: Option<Hash>,
    used: bool,
}

/// what hashes.db remembers; without it everything is read again
struct Hashes {
    db: Option<Connection>,
    rows: HashMap<String, Known>,
    unsaved: Vec<String>,
}

fn load(data_dir: &Path) -> rusqlite::Result<(Connection, HashMap<String, Known>)> {
    let db = Connection::open(data_dir.join("hashes.db"))?;
    db.execute_batch(
        "pragma journal_mode = wal;
         pragma synchronous = off;
         create table if not exists hashes (
             path text primary key, size integer not null, modified integer not null,
             sample blob not null, full blob
         ) without rowid;",
    )?;
    let rows = db
        .prepare("select path, size, modified, sample, full from hashes")?
        .query_map((), |row| {
            let known = Known {
                size: row.get::<_, i64>(1)? as u64,
                modified: row.get(2)?,
                sample: row.get(3)?,
                full: row.get(4)?,
                used: false,
            };
            Ok((row.get(0)?, known))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok((db, rows))
}

impl Hashes {
    fn open(data_dir: &Path) -> Hashes {
        let (db, rows) = match load(data_dir) {
            Ok((db, rows)) => (Some(db), rows),
            Err(_) => (None, HashMap::new()),
        };
        Hashes {
            db,
            rows,
            unsaved: Vec::new(),
        }
    }

    fn known(&mut self, file: &File) -> Option<&mut Known> {
        let known = self.rows.get_mut(&file.path)?;
        let same = (known.size, known.modified) == (file.size, file.modified);
        known.used |= same;
        same.then_some(known)
    }

    fn sample(&mut self, file: &File, buf: &mut [u8]) -> Option<Hash> {
        if let Some(known) = self.known(file) {
            return Some(known.sample);
        }
        let sample = hash_ends(&file.path, file.size, buf).ok()?;
        // written to while being read
        if !unchanged(file) {
            return None;
        }
        let known = Known {
            size: file.size,
            modified: file.modified,
            sample,
            full: (file.size <= 2 * END as u64).then_some(sample),
            used: true,
        };
        self.rows.insert(file.path.clone(), known);
        self.changed(file);
        Some(sample)
    }

    // after sample, which made the row
    fn full(&mut self, file: &File, buf: &mut [u8], stop: &AtomicBool) -> Option<Hash> {
        if let Some(full) = self.known(file)?.full {
            return Some(full);
        }
        let full = hash_all(&file.path, buf, stop).ok()??;
        if !unchanged(file) {
            return None;
        }
        self.known(file)?.full = Some(full);
        self.changed(file);
        Some(full)
    }

    fn changed(&mut self, file: &File) {
        self.unsaved.push(file.path.clone());
        if self.unsaved.len() >= 500 {
            self.save();
        }
    }

    fn save(&mut self) {
        let paths = std::mem::take(&mut self.unsaved);
        let Some(db) = &mut self.db else { return };
        // a row that is not saved is only read again
        let _ = (|| {
            let tx = db.transaction()?;
            let mut put =
                tx.prepare("insert or replace into hashes values (?1, ?2, ?3, ?4, ?5)")?;
            for path in &paths {
                let k = &self.rows[path];
                put.execute((path, k.size as i64, k.modified, k.sample, k.full))?;
            }
            drop(put);
            tx.commit()
        })();
    }

    // after a whole run: files that are gone or no longer share a size
    fn forget_unused(&mut self) {
        self.save();
        let Some(db) = &mut self.db else { return };
        let _ = (|| {
            let tx = db.transaction()?;
            let mut remove = tx.prepare("delete from hashes where path = ?1")?;
            for (path, _) in self.rows.iter().filter(|(_, k)| !k.used) {
                remove.execute([path])?;
            }
            drop(remove);
            tx.commit()
        })();
    }
}

impl Drop for Hashes {
    fn drop(&mut self) {
        self.save();
    }
}

/// why a copy may be needed where it is
#[derive(Default)]
pub struct Notes {
    pub used_by: Vec<String>,
    /// the folder of the unreal project it is in
    pub project: Option<String>,
}

/// notes for each path, and a warning when not every model could be read
pub fn notes(library: &Library, paths: &[String]) -> (Vec<Notes>, Option<String>) {
    let mut check = moves::Check::new();
    let mut projects = HashMap::new();
    let notes = indexer::used_by(library, paths, &mut check)
        .into_iter()
        .zip(paths)
        .map(|(used_by, path)| Notes {
            used_by,
            project: project(path, &mut projects),
        })
        .collect();
    (notes, check.warning())
}

fn holds_project(folder: &Path) -> bool {
    fs::read_dir(folder).is_ok_and(|entries| {
        entries.flatten().any(|e| {
            let path = e.path();
            path.extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("uproject"))
                && path.is_file()
        })
    })
}

fn project(path: &str, known: &mut HashMap<PathBuf, bool>) -> Option<String> {
    Path::new(path)
        .ancestors()
        .skip(1)
        .find(|folder| {
            *known
                .entry(folder.to_path_buf())
                .or_insert_with(|| holds_project(folder))
        })
        .map(|folder| folder.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::Synonyms;
    use crate::tools;

    struct Dir(PathBuf);

    impl Dir {
        fn new(test: &str) -> Dir {
            let dir = std::env::temp_dir().join(format!("yoink-dup-{test}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Dir(dir)
        }

        fn write(&self, name: &str, content: &[u8]) -> String {
            let path = self.0.join(name);
            fs::write(&path, content).unwrap();
            path.to_string_lossy().replace('/', "\\")
        }

        fn library(&self, paths: &[&str]) -> Library {
            let mut files: Vec<Arc<File>> = paths
                .iter()
                .map(|p| Arc::new(scan::file(p.to_string(), &fs::metadata(p).unwrap())))
                .collect();
            files.sort_by(|a, b| a.path.cmp(&b.path));
            Library::new(vec![self.0.to_string_lossy().into_owned()], files)
        }

        // the names in each group, and whether the run got to its end
        fn find(&self, library: &Library) -> (Vec<Vec<String>>, bool) {
            let (mut groups, mut done) = (Vec::new(), false);
            find(
                library,
                &self.0,
                &AtomicBool::new(false),
                |news| match news {
                    News::Found(g) => {
                        groups.push(g.files.iter().map(|f| f.name().to_owned()).collect())
                    }
                    News::Done => done = true,
                    News::Checked(..) => {}
                },
            );
            (groups, done)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn same_content_is_one_group_and_the_most_wasted_comes_first() {
        let dir = Dir::new("same");
        let paths = [
            dir.write("a", b"hello"),
            dir.write("b", b"hello"),
            dir.write("c", b"hello"),
            dir.write("d", b"other"),
            dir.write("e", &[7; 100]),
            dir.write("f", &[7; 100]),
            dir.write("g", b""),
            dir.write("h", b""),
        ];
        let lib = dir.library(&paths.each_ref().map(String::as_str));
        let (groups, done) = dir.find(&lib);
        assert_eq!(groups, [vec!["e", "f"], vec!["a", "b", "c"]]);
        assert!(done);
        let sizes: Vec<u64> = same_size(&lib, 0).iter().map(|s| s[0].size).collect();
        assert_eq!(sizes, [100, 5]);
        assert_eq!(same_size(&lib, 6).len(), 1);
        // the command line reports sizes alone, without opening anything
        let snapshot = tools::Snapshot {
            library: lib,
            lists: Default::default(),
            synonyms: Arc::new(Synonyms::new(&[])),
        };
        let found = tools::duplicates(&snapshot, 1, 1);
        assert_eq!((found.groups, found.wasted), (2, 100 + 3 * 5));
        assert_eq!(found.items.len(), 1);
    }

    #[test]
    fn big_files_that_differ_in_the_middle_are_not_copies() {
        let dir = Dir::new("middle");
        let mut content = vec![1; 3 * END];
        let a = dir.write("a", &content);
        let c = dir.write("c", &content);
        content[3 * END / 2] = 2;
        let b = dir.write("b", &content);
        let (groups, _) = dir.find(&dir.library(&[&a, &b, &c]));
        assert_eq!(groups, [["a", "c"]]);
    }

    #[test]
    fn a_hard_link_is_not_a_copy() {
        let dir = Dir::new("link");
        let a = dir.write("a", b"hello");
        let b = a.replace("\\a", "\\b");
        fs::hard_link(&a, &b).unwrap();
        assert!(dir.find(&dir.library(&[&a, &b])).0.is_empty());
        let c = dir.write("c", b"hello");
        assert_eq!(dir.find(&dir.library(&[&a, &b, &c])).0, [["a", "c"]]);
    }

    #[test]
    fn a_copy_only_stays_when_it_is_outside_what_goes() {
        let dir = Dir::new("stays");
        fs::create_dir(dir.0.join("sub")).unwrap();
        let a = dir.write("a", b"hello");
        let b = dir.write("sub\\b", b"hello");
        let sub = b.trim_end_matches("\\b").to_owned();
        assert!(survives(&a, &[b.clone(), sub.clone()]));
        assert!(!survives(&b, std::slice::from_ref(&sub)));
        // the same file by a longer way round
        assert!(!survives(&a, &[format!("{sub}\\..\\a")]));
        assert!(!survives("gone", &[]));
        assert!(same_content(&a, &b).unwrap());
        dir.write("a", b"hellO");
        assert!(!same_content(&a, &b).unwrap());
    }

    #[test]
    fn missing_and_changed_files_and_lfs_stand_ins_are_left_out() {
        let dir = Dir::new("changed");
        let pointer = b"version https://git-lfs.github.com/spec/v1\nsize 9\n";
        let paths = [
            dir.write("a", b"hello"),
            dir.write("b", b"hello"),
            dir.write("c", b"hello"),
            dir.write("d", b"hello"),
            dir.write("p", pointer),
            dir.write("q", pointer),
        ];
        let lib = dir.library(&paths.each_ref().map(String::as_str));
        fs::remove_file(&paths[2]).unwrap();
        dir.write("d", b"hello, longer");
        assert_eq!(dir.find(&lib).0, [["a", "b"]]);
    }

    #[test]
    fn a_second_run_takes_the_hashes_from_the_cache() {
        let dir = Dir::new("cache");
        let a = dir.write("a", b"hello");
        let b = dir.write("b", b"hello");
        let lib = dir.library(&[&a, &b]);
        assert_eq!(dir.find(&lib).0.len(), 1);
        let db = Connection::open(dir.0.join("hashes.db")).unwrap();
        let sql = "update hashes set sample = ?1, full = ?1 where path = ?2";
        assert_eq!(db.execute(sql, ([9u8; 32], &a)).unwrap(), 1);
        assert!(dir.find(&lib).0.is_empty());
        // a row no run asks for is dropped
        dir.find(&dir.library(&[&a]));
        let rows: i64 = db
            .query_row("select count(*) from hashes", (), |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 0);
    }

    #[test]
    fn a_stopped_run_says_nothing_more() {
        let dir = Dir::new("stop");
        let a = dir.write("a", b"hello");
        let b = dir.write("b", b"hello");
        let stop = AtomicBool::new(true);
        let mut more = 0;
        find(&dir.library(&[&a, &b]), &dir.0, &stop, |news| {
            more += usize::from(!matches!(news, News::Checked(0, _)));
        });
        assert_eq!(more, 0);
    }
}
