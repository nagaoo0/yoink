//! files inside zip archives, listed like any other. the path goes on through the
//! archive: D:\Lib\props.zip\Textures\wood.png

use std::collections::HashMap;
use std::fs;
use std::io::{self, BufReader, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, LocalFileTimeToFileTime};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST,
};
use windows_sys::Win32::System::WindowsProgramming::DosDateTimeToFileTime;
use zip::ZipArchive;
use zip::result::ZipError;

use crate::export::unique;
use crate::inbox::check_name;
use crate::library::File;
use crate::{links, scan};

const HOUR: Duration = Duration::from_secs(3600);
const WEEK: Duration = Duration::from_secs(7 * 24 * 3600);
/// how often what was listed is handed over, each time the library is published again
const BATCH: Duration = Duration::from_secs(10);
/// the largest packed file that is unpacked only to look at it
const LARGEST_LOOK: u64 = 1 << 30;

static ON: AtomicBool = AtomicBool::new(true);

/// whether zips are looked into
pub fn set_on(on: bool) {
    ON.store(on, Ordering::Relaxed);
}

pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

pub fn is_zip(path: &str) -> bool {
    let end = path.len().checked_sub(4).and_then(|at| path.get(at..));
    end.is_some_and(|end| end.eq_ignore_ascii_case(".zip"))
}

/// the zip and the place in it. a folder can be called x.zip too, so only what
/// `zip_file` knows to be a file counts
pub fn find(path: &str, zip_file: impl Fn(&str) -> bool) -> Option<(&str, &str)> {
    path.match_indices('\\')
        .map(|(at, _)| (&path[..at], &path[at + 1..]))
        .find(|(zip, _)| is_zip(zip) && zip_file(zip))
}

/// the zip a file of the library is packed in. `files` are sorted by path
pub fn zip_in<'a>(files: &[Arc<File>], path: &'a str) -> Option<&'a str> {
    let listed = |zip: &str| files.binary_search_by(|f| f.path.as_str().cmp(zip)).is_ok();
    find(path, listed).map(|(zip, _)| zip)
}

// the same, asking the disk
fn inside(path: &str) -> Option<(&str, &str)> {
    find(path, |zip| Path::new(zip).is_file())
}

/// what is on disk for this path: the zip it is packed in, or itself
pub fn container(path: &str) -> &str {
    inside(path).map_or(path, |(zip, _)| zip)
}

/// the file is there, or the zip it is packed in
pub fn exists(path: &Path) -> bool {
    path.is_file() || path.to_str().and_then(inside).is_some()
}

struct Entry {
    at: usize,
    /// the place in the zip, with `\`
    inner: String,
    size: u64,
    /// seconds since the unix epoch
    modified: i64,
    locked: bool,
}

struct Zip {
    archive: ZipArchive<BufReader<fs::File>>,
    entries: Vec<Entry>,
    /// the files in it that are not among the entries, for their names
    unusable: Vec<String>,
}

fn error(e: ZipError) -> io::Error {
    match e {
        ZipError::Io(e) => e,
        ZipError::UnsupportedArchive(_) | ZipError::CompressionMethodNotSupported(_) => {
            io::Error::other("packed in a way Yoink cannot read")
        }
        e => io::Error::other(format!("damaged ZIP: {e}")),
    }
}

fn read(path: &str) -> io::Result<Zip> {
    read_from(fs::File::open(path)?)
}

/// reads the list at the end of the zip, not what is packed
fn read_from(file: fs::File) -> io::Result<Zip> {
    let archive = ZipArchive::new(BufReader::new(file)).map_err(error)?;
    let (mut entries, mut unusable) = (Vec::new(), Vec::new());
    for at in 0..archive.len() {
        let Ok(entry) = archive.by_index_data(at) else {
            unusable.push(format!("file {}", at + 1));
            continue;
        };
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().ok();
        // enclosed_name drops a drive letter where it should refuse the name
        let inner = name
            .as_ref()
            .filter(|name| !name.contains(':'))
            .and_then(|_| safe(&entry.enclosed_name()?));
        match inner {
            Some(inner) => entries.push(Entry {
                at,
                inner,
                size: entry.size(),
                modified: entry.last_modified().map_or(0, seconds),
                locked: entry.encrypted(),
            }),
            None => unusable.push(name.map_or_else(String::new, |n| n.to_string())),
        }
    }
    Ok(Zip {
        archive,
        entries,
        unusable,
    })
}

/// none for a name that windows cannot hold as it is, or that scans skip
fn safe(path: &Path) -> Option<String> {
    let parts = path.components().map(|c| match c {
        Component::Normal(part) => part.to_str(),
        _ => None,
    });
    let parts: Vec<&str> = parts.collect::<Option<_>>()?;
    let fine = |part: &&str| {
        !part.ends_with(['.', ' '])
            && !part.contains(|c: char| c.is_control() || r#":*?"<>|"#.contains(c))
            && !scan::skipped(part)
    };
    (!parts.is_empty() && parts.iter().all(fine)).then(|| parts.join("\\"))
}

// a zip holds the time of the clock where it was made, taken to be this one
fn seconds(time: zip::DateTime) -> i64 {
    let (mut local, mut utc) = (FILETIME::default(), FILETIME::default());
    // SAFETY: two live values for windows to read and write
    let ok = unsafe {
        DosDateTimeToFileTime(time.datepart(), time.timepart(), &mut local) != 0
            && LocalFileTimeToFileTime(&local, &mut utc) != 0
    };
    // in ticks of 100 ns since 1601
    let ticks = i64::from(utc.dwHighDateTime) << 32 | i64::from(utc.dwLowDateTime);
    if ok {
        ticks / 10_000_000 - 11_644_473_600
    } else {
        0
    }
}

/// what is in a zip, as files of the library, sorted by path
pub fn list(zip: &File) -> io::Result<Vec<File>> {
    Ok(look(zip)?.0)
}

/// the same, and whether every file needs a password
pub(crate) fn look(zip: &File) -> io::Result<(Vec<File>, bool)> {
    let entries = read(&zip.path)?.entries;
    let locked = !entries.is_empty() && entries.iter().all(|e| e.locked);
    let mut files: Vec<File> = entries
        .into_iter()
        .map(|e| File::new(format!("{}\\{}", zip.path, e.inner), e.size, e.modified))
        .collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files.dedup_by(|a, b| a.path == b.path);
    Ok((files, locked))
}

/// the files and folders made so far. unless kept, they are removed again
#[derive(Default)]
pub(crate) struct Made {
    pub files: Vec<PathBuf>,
    folders: Vec<PathBuf>,
}

impl Made {
    /// fails if it is there already
    pub fn folder(&mut self, path: &Path) -> io::Result<()> {
        fs::create_dir(path)?;
        self.folders.push(path.to_path_buf());
        Ok(())
    }

    /// makes whatever is missing of the way to this folder
    pub fn folders_to(&mut self, path: &Path) -> io::Result<()> {
        if path.is_dir() {
            return Ok(());
        }
        if let Some(parent) = path.parent() {
            self.folders_to(parent)?;
        }
        self.folder(path)
    }

    /// fails if it is there already, so nothing is ever written over
    pub fn file(&mut self, path: &Path) -> io::Result<fs::File> {
        let file = fs::File::create_new(path)?;
        self.files.push(path.to_path_buf());
        Ok(file)
    }

    pub fn keep(&mut self) {
        self.files.clear();
        self.folders.clear();
    }
}

impl Drop for Made {
    fn drop(&mut self) {
        for file in &self.files {
            let _ = fs::remove_file(file);
        }
        // the inner ones first, and only the empty ones go
        for folder in self.folders.iter().rev() {
            let _ = fs::remove_dir(folder);
        }
    }
}

/// io::copy that counts the bytes into `done` and gives up once `stop` is set
pub(crate) fn pour(
    from: &mut impl Read,
    to: &mut impl Write,
    done: &AtomicU64,
    stop: &AtomicBool,
) -> io::Result<u64> {
    let mut buffer = vec![0; 1 << 20];
    let mut total = 0;
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(io::Error::other("stopped"));
        }
        let n = from.read(&mut buffer)?;
        if n == 0 {
            return Ok(total);
        }
        to.write_all(&buffer[..n])?;
        done.fetch_add(n as u64, Ordering::Relaxed);
        total += n as u64;
    }
}

/// the note windows keeps on where a file came from
pub(crate) fn zone(path: &str) -> Option<Vec<u8>> {
    fs::read(format!("{path}:Zone.Identifier")).ok()
}

/// not every drive can hold the note, so a failure is left at that
pub(crate) fn set_zone(path: &Path, zone: Option<&[u8]>) {
    if let (Some(zone), Some(path)) = (zone, path.to_str()) {
        let _ = fs::write(format!("{path}:Zone.Identifier"), zone);
    }
}

/// what macs add, which nobody misses
fn junk(name: &str) -> bool {
    name.split(['/', '\\'])
        .any(|part| part == "__MACOSX" || part == ".DS_Store" || part.starts_with("._"))
}

/// unpacks everything into `folder`, which is new and empty. one folder around it all
/// is left out. returns the files that were not unpacked, each with why
pub(crate) fn unpack_all(
    zip: &str,
    folder: &Path,
    made: &mut Made,
    done: &AtomicU64,
    stop: &AtomicBool,
) -> io::Result<Vec<(String, &'static str)>> {
    // nobody may change it meanwhile
    let file = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(zip)?;
    let Zip {
        mut archive,
        mut entries,
        unusable,
    } = read_from(file)?;
    let mut left_out: Vec<(String, &str)> = unusable
        .into_iter()
        .filter(|name| !junk(name))
        .map(|name| (name, "a name that cannot be used"))
        .collect();
    entries.retain(|e| !junk(&e.inner));
    let top = entries.first().and_then(|e| e.inner.split_once('\\'));
    let top = top.map(|(top, _)| format!("{top}\\"));
    let around = top.filter(|top| entries.iter().all(|e| e.inner.starts_with(top)));
    let skip = around.map_or(0, |top| top.len());
    let zone = zone(zip);
    // by lower case, so that files go into a folder as it was first spelled
    let mut folders: HashMap<String, PathBuf> = HashMap::new();
    for entry in entries {
        if entry.locked {
            left_out.push((entry.inner, "has a password"));
            continue;
        }
        // windows takes a name like NUL for a device, and writing there loses it
        if entry
            .inner
            .split('\\')
            .any(|part| check_name(part).is_err())
        {
            left_out.push((entry.inner, "a name that cannot be used"));
            continue;
        }
        let mut parts: Vec<&str> = entry.inner[skip..].split('\\').collect();
        let name = parts.pop().unwrap_or_default();
        let mut to = folder.to_path_buf();
        for part in parts {
            to.push(part);
            let key = to.to_string_lossy().to_lowercase();
            match folders.get(&key) {
                Some(first) => to.clone_from(first),
                None => {
                    made.folders_to(&to)?;
                    folders.insert(key, to.clone());
                }
            }
        }
        to.push(name);
        if to.symlink_metadata().is_ok() {
            left_out.push((entry.inner, "the same name twice"));
            continue;
        }
        let mut from = archive.by_index(entry.at).map_err(error)?;
        let mut out = made.file(&to)?;
        let n = pour(&mut (&mut from).take(entry.size), &mut out, done, stop)?;
        // reading to the end is also what checks the crc
        if n != entry.size || from.read(&mut [0])? != 0 {
            return Err(io::Error::other("damaged ZIP: a size is wrong"));
        }
        set_zone(&to, zone.as_deref());
        // after the note, as writing that changes the time
        if let Ok(secs @ 1..) = u64::try_from(entry.modified) {
            out.set_modified(UNIX_EPOCH + Duration::from_secs(secs))?;
        }
    }
    Ok(left_out)
}

/// writes one entry below `folder`, unless it is there already
fn write(
    archive: &mut ZipArchive<BufReader<fs::File>>,
    entry: &Entry,
    folder: &Path,
) -> io::Result<()> {
    let to = folder.join(&entry.inner);
    if to
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() == entry.size)
    {
        return Ok(());
    }
    if entry.locked {
        return Err(io::Error::other("in a ZIP with a password"));
    }
    let mut from = archive.by_index(entry.at).map_err(error)?;
    fs::create_dir_all(to.parent().unwrap_or(folder))?;
    // under another name until it is whole
    let part = folder.join(format!("{:x}.part", unique()));
    let written = fs::File::create_new(&part)
        .and_then(|mut out| {
            // never more than the zip says, which a zip bomb does not keep to
            let n = io::copy(&mut (&mut from).take(entry.size), &mut out)?;
            if n != entry.size || from.read(&mut [0])? != 0 {
                return Err(io::Error::other("damaged ZIP: a size is wrong"));
            }
            match u64::try_from(entry.modified) {
                Ok(secs) if secs > 0 => out.set_modified(UNIX_EPOCH + Duration::from_secs(secs)),
                _ => Ok(()),
            }
        })
        .and_then(|()| fs::rename(&part, &to));
    if written.is_err() {
        let _ = fs::remove_file(&part);
    }
    written
}

/// the entry a model means by a name it holds: seen from its folder, else one of that name
fn meant<'a>(entries: &'a [Entry], dir: &str, stored: &str) -> Option<&'a Entry> {
    let mut parts: Vec<&str> = dir.split('\\').collect();
    let mut relative = !stored.contains(':') && !stored.starts_with('\\');
    for part in stored.split('\\') {
        match part {
            ".." => relative &= parts.pop().is_some(),
            "." => {}
            part => parts.push(part),
        }
    }
    parts.retain(|p| !p.is_empty());
    let wanted = parts.join("\\").to_lowercase();
    let name = |path: &str| path.rsplit('\\').next().unwrap_or(path).to_lowercase();
    let there = entries
        .iter()
        .find(|e| relative && e.inner.to_lowercase() == wanted);
    there.or_else(|| {
        let wanted = name(stored);
        entries.iter().find(|e| name(&e.inner) == wanted)
    })
}

/// unpacks one entry below `folder`, and for a model the files it names
fn unpack(zip: &mut Zip, inner: &str, folder: &Path, named: bool) -> io::Result<()> {
    let Zip {
        archive, entries, ..
    } = zip;
    let main = entries.iter().find(|e| e.inner == inner);
    let gone = || io::Error::new(io::ErrorKind::NotFound, "no longer in the ZIP");
    write(archive, main.ok_or_else(gone)?, folder)?;
    let ext = Path::new(inner).extension().unwrap_or_default();
    let model = ["fbx", "obj", "gltf", "glb"]
        .iter()
        .any(|m| ext.eq_ignore_ascii_case(m));
    if !named || !model {
        return Ok(());
    }
    let dir = inner.rfind('\\').map_or("", |at| &inner[..at]);
    // twice: the textures of an obj only show once its mtl is there
    for _ in 0..2 {
        for stored in links::stored(&folder.join(inner)) {
            if let Some(entry) = meant(entries, dir, &stored) {
                // the model is still worth having without it
                let _ = write(archive, entry, folder);
            }
        }
    }
    Ok(())
}

fn root() -> PathBuf {
    std::env::temp_dir().join("yoink-zip")
}

/// a file as it can be read: itself, or a temporary copy of a packed one, which
/// lasts as long as this
pub struct Real {
    path: PathBuf,
    /// the temp folder and the zip it was filled from
    temp: Option<(PathBuf, PathBuf)>,
}

impl Real {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// what the library calls a file found at or beside `path`
    pub fn original(&self, file: &Path) -> PathBuf {
        let packed = self.temp.as_ref().and_then(|(folder, zip)| {
            let inner = file.strip_prefix(folder).ok()?;
            Some(zip.join(inner))
        });
        packed.unwrap_or_else(|| file.to_path_buf())
    }
}

impl Drop for Real {
    fn drop(&mut self) {
        if let Some((folder, _)) = &self.temp {
            let _ = fs::remove_dir_all(folder);
        }
    }
}

/// the file at this path to look at, and for a packed model the files it names beside it
pub fn open(path: &Path) -> io::Result<Real> {
    temporary(path, true, LARGEST_LOOK)
}

/// the same for a copy, of any size
pub fn open_whole(path: &Path) -> io::Result<Real> {
    temporary(path, true, u64::MAX)
}

pub fn open_alone(path: &Path) -> io::Result<Real> {
    temporary(path, false, u64::MAX)
}

fn temporary(path: &Path, named: bool, largest: u64) -> io::Result<Real> {
    let Some((zip, inner)) = path.to_str().and_then(inside) else {
        return Ok(Real {
            path: path.to_path_buf(),
            temp: None,
        });
    };
    let folder = root().join(format!("t-{:x}", unique()));
    // made first, so that a failure removes the folder too
    let real = Real {
        path: folder.join(inner),
        temp: Some((folder.clone(), zip.into())),
    };
    let mut zip = read(zip)?;
    if zip
        .entries
        .iter()
        .any(|e| e.inner == inner && e.size > largest)
    {
        return Err(io::Error::other("too big to preview inside a ZIP"));
    }
    unpack(&mut zip, inner, &folder, named)?;
    Ok(real)
}

/// real files for other programs, which may read them at any later time. packed ones
/// are unpacked with the files they name, and kept for a week
pub fn keep(files: &[PathBuf]) -> io::Result<Vec<PathBuf>> {
    let mut last: Option<(&str, Zip)> = None;
    let mut kept = Vec::new();
    for file in files {
        let Some((zip, inner)) = file.to_str().and_then(inside) else {
            kept.push(file.clone());
            continue;
        };
        let meta = fs::metadata(zip)?;
        let state = format!("{zip}|{}|{:?}", meta.len(), meta.modified().ok());
        let hash = Sha256::digest(state.as_bytes());
        let name: String = hash[..8].iter().map(|b| format!("{b:02x}")).collect();
        let folder = root().join(name);
        // the list of a big zip takes a while to read
        let mut open = match last.take() {
            Some((path, open)) if path == zip => open,
            _ => read(zip)?,
        };
        unpack(&mut open, inner, &folder, true)?;
        last = Some((zip, open));
        kept.push(folder.join(inner));
    }
    Ok(kept)
}

/// removes the temporary copies nobody needs any more
pub fn sweep() {
    sweep_in(&root(), SystemTime::now());
}

fn sweep_in(root: &Path, now: SystemTime) {
    for entry in fs::read_dir(root).into_iter().flatten().flatten() {
        let temporary = entry.file_name().to_string_lossy().starts_with("t-");
        let keep = if temporary { HOUR } else { WEEK };
        // the type of a link is not a folder, so a link is never followed
        let old = entry.metadata().is_ok_and(|m| {
            m.is_dir()
                && m.modified()
                    .is_ok_and(|t| now.duration_since(t).is_ok_and(|age| age > keep))
        });
        if old {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// each zip with what is in it
pub(crate) type Listed = Vec<(Arc<File>, Vec<File>)>;

/// lists the zips sent to it until the sender is dropped or `stop` is set
pub(crate) fn lister(
    stop: Arc<AtomicBool>,
    done: impl Fn(Listed) + Send + 'static,
) -> mpsc::Sender<Arc<File>> {
    let (tx, jobs) = mpsc::channel();
    // not joined: a read from a dead network drive can take very long
    thread::spawn(move || work(&jobs, &stop, done));
    tx
}

fn work(jobs: &Receiver<Arc<File>>, stop: &AtomicBool, done: impl Fn(Listed)) {
    // SAFETY: only changes the priority of this thread
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST) };
    sweep();
    while let Ok(first) = jobs.recv() {
        let mut found = Listed::new();
        let mut since = Instant::now();
        for zip in std::iter::once(first).chain(jobs.try_iter()) {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            // one that cannot be read now is tried again at the next start
            let files = std::panic::catch_unwind(|| list(&zip).ok());
            if let Some(files) = files.ok().flatten() {
                found.push((zip, files));
            }
            if since.elapsed() >= BATCH {
                done(std::mem::take(&mut found));
                since = Instant::now();
            }
        }
        if !found.is_empty() {
            done(found);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Temp {
            let folder = std::env::temp_dir().join(format!("yoink-packed-{:x}", unique()));
            fs::create_dir_all(&folder).unwrap();
            Temp(folder)
        }

        fn zip(&self, name: &str, files: &[(&str, &str)]) -> File {
            let path = self.0.join(name);
            let mut out = zip::ZipWriter::new(fs::File::create(&path).unwrap());
            for (name, content) in files {
                let options = zip::write::SimpleFileOptions::default();
                out.start_file(*name, options).unwrap();
                out.write_all(content.as_bytes()).unwrap();
            }
            out.finish().unwrap();
            File::new(path.to_str().unwrap().to_owned(), 1, 1)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_path_splits_after_the_zip() {
        let path = r"D:\a.ZIP\b.zip\c.png";
        assert_eq!(find(path, |_| true), Some((r"D:\a.ZIP", r"b.zip\c.png")));
        // the outer one may be a folder
        let inner = find(path, |zip| zip.ends_with("b.zip"));
        assert_eq!(inner, Some((r"D:\a.ZIP\b.zip", "c.png")));
        assert_eq!(find(r"D:\a.zip", |_| true), None);
        assert!(is_zip("x.Zip") && !is_zip("zip") && !is_zip("x.zipx"));
    }

    #[test]
    fn listing_leaves_out_unsafe_and_skipped_names() {
        let temp = Temp::new();
        let names = [
            "Textures/wood.png",
            "../up.png",
            "/rooted/../../up.png",
            "a:stream",
            "what?.png",
            "dot./a.png",
            "trail /a.png",
            ".git/config",
        ];
        let zip = temp.zip("a.zip", &names.map(|n| (n, "four")));
        let files = list(&zip).unwrap();
        let [file] = &files[..] else {
            panic!("{:?}", files.iter().map(|f| &f.path).collect::<Vec<_>>());
        };
        assert_eq!(file.path, format!(r"{}\Textures\wood.png", zip.path));
        assert_eq!(file.size, 4);
        assert!(file.modified > 0);
    }

    #[test]
    fn a_model_comes_with_the_files_it_names_and_goes_when_dropped() {
        let temp = Temp::new();
        let zip = temp.zip(
            "a.zip",
            &[
                ("models/box.obj", "mtllib ../materials/box.mtl\n"),
                ("materials/box.mtl", "newmtl a\nmap_Kd D:/art/Wood.PNG\n"),
                ("textures/wood.png", "wood"),
            ],
        );
        let obj = PathBuf::from(format!(r"{}\models\box.obj", zip.path));
        let real = open(&obj).unwrap();
        let folder = real.temp.as_ref().unwrap().0.clone();
        assert!(real.path().is_file());
        assert!(folder.join(r"materials\box.mtl").is_file());
        assert!(folder.join(r"textures\wood.png").is_file());
        assert_eq!(real.original(real.path()), obj);
        drop(real);
        assert!(!folder.exists());

        let alone = open_alone(&obj).unwrap();
        let folder = &alone.temp.as_ref().unwrap().0;
        assert!(!folder.join("materials").exists());
    }

    #[test]
    fn a_password_is_said_to_be_why() {
        let temp = Temp::new();
        let zip = temp.zip("a.zip", &[("a.txt", "secret")]);
        // the writer cannot set a password, so mark the entry as having one
        let mut bytes = fs::read(&zip.path).unwrap();
        for at in 0..bytes.len() - 4 {
            match &bytes[at..at + 4] {
                b"PK\x03\x04" => bytes[at + 6] |= 1,
                b"PK\x01\x02" => bytes[at + 8] |= 1,
                _ => {}
            }
        }
        fs::write(&zip.path, bytes).unwrap();
        assert_eq!(list(&zip).unwrap().len(), 1);
        let path = PathBuf::from(format!(r"{}\a.txt", zip.path));
        let error = open(&path).err().unwrap();
        assert_eq!(error.to_string(), "in a ZIP with a password");
    }

    #[test]
    fn a_big_file_is_copied_out_but_not_unpacked_to_look_at() {
        let temp = Temp::new();
        let zip = temp.zip("a.zip", &[("a.txt", "packed")]);
        let path = PathBuf::from(format!(r"{}\a.txt", zip.path));
        let error = temporary(&path, true, 5).err().unwrap();
        assert_eq!(error.to_string(), "too big to preview inside a ZIP");
        assert!(open_whole(&path).unwrap().path().is_file());
    }

    #[test]
    fn a_folder_can_be_called_like_a_zip() {
        let temp = Temp::new();
        let folder = temp.0.join("x.zip");
        fs::create_dir(&folder).unwrap();
        let file = folder.join("a.txt");
        fs::write(&file, "a").unwrap();
        assert!(exists(&file));
        assert_eq!(container(file.to_str().unwrap()), file.to_str().unwrap());
        assert_eq!(open(&file).unwrap().path(), file);
    }

    #[test]
    fn kept_copies_are_used_again() {
        let temp = Temp::new();
        let zip = temp.zip("a.zip", &[("a.txt", "packed")]);
        let packed = PathBuf::from(format!(r"{}\a.txt", zip.path));
        let plain = temp.0.join("plain.txt");
        let files = [plain.clone(), packed];
        let kept = keep(&files).unwrap();
        assert_eq!(kept[0], plain);
        assert_eq!(fs::read_to_string(&kept[1]).unwrap(), "packed");
        // of the same size, so it is taken to be the same file
        fs::write(&kept[1], "edited").unwrap();
        assert_eq!(keep(&files).unwrap(), kept);
        assert_eq!(fs::read_to_string(&kept[1]).unwrap(), "edited");
        fs::remove_dir_all(kept[1].parent().unwrap()).unwrap();
    }

    #[test]
    fn sweeping_removes_only_old_copies() {
        let temp = Temp::new();
        let [short, long] = ["t-1", "kept"].map(|name| temp.0.join(name));
        fs::create_dir(&short).unwrap();
        fs::create_dir(&long).unwrap();
        let now = SystemTime::now();
        sweep_in(&temp.0, now);
        assert!(short.exists() && long.exists());
        sweep_in(&temp.0, now + 2 * HOUR);
        assert!(!short.exists() && long.exists());
        sweep_in(&temp.0, now + WEEK + HOUR);
        assert!(!long.exists());
    }
}
