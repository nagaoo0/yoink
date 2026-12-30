//! files inside zip, rar and 7z archives, listed like any other. the path goes on
//! through the archive: D:\Lib\props.zip\Textures\wood.png

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, BufReader, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rar_reader::{Format, Method};
use sevenz_rust2::{BlockDecoder, EncoderMethod, Password};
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
/// how much of a solid archive is decoded to look at a file in it
const FARTHEST_LOOK: u64 = 256 << 20;
/// the most a rar or 7z decoder may take, for its dictionary
const MEMORY: u64 = 1 << 30;
/// the file that marks a shared folder as being filled, and when it last was used
const LOCK: &str = ".yoink-lock";

const PASSWORD: &str = "has a password";
const UNREADABLE: &str = "packed in a way Yoink cannot read";
/// what the 7z crate knows by name but not without its features
const NOT_BUILT_IN: [&str; 7] = [
    "ZSTD",
    "BROTLI",
    "LZ4",
    "LZS",
    "LIZARD",
    "DEFLATE",
    "DEFLATE64",
];
pub const TOO_MUCH: &str = "too much to unpack here";

static ON: AtomicBool = AtomicBool::new(true);

/// whether archives are looked into
pub fn set_on(on: bool) {
    ON.store(on, Ordering::Relaxed);
}

pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

fn known(path: &str) -> Option<&'static str> {
    let ends = |end: &str| {
        let at = path.len().checked_sub(end.len());
        at.and_then(|at| path.get(at..))
            .is_some_and(|tail| tail.eq_ignore_ascii_case(end))
    };
    [(".zip", "ZIP"), (".rar", "RAR"), (".7z", "7z")]
        .into_iter()
        .find_map(|(end, format)| ends(end).then_some(format))
}

pub fn is_archive(path: &str) -> bool {
    known(path).is_some()
}

/// what texts call it
pub fn format(path: &str) -> &'static str {
    known(path).unwrap_or("archive")
}

/// 2 for x.part2.rar
pub(crate) fn part(path: &str) -> Option<u32> {
    let stem = &path[..path
        .len()
        .checked_sub(4)
        .filter(|_| format(path) == "RAR")?];
    let (_, tail) = stem.rsplit_once('.')?;
    let (word, number) = tail.split_at_checked(4)?;
    word.eq_ignore_ascii_case("part")
        .then(|| number.parse().ok())?
}

/// the zip and the place in it. a folder can be called x.zip too, so only what
/// `zip_file` knows to be a file counts
pub fn find(path: &str, zip_file: impl Fn(&str) -> bool) -> Option<(&str, &str)> {
    path.match_indices('\\')
        .map(|(at, _)| (&path[..at], &path[at + 1..]))
        .find(|(zip, _)| is_archive(zip) && zip_file(zip))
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

/// the rar or 7z this is packed in, which is best read once for many files
pub(crate) fn solid_kind(path: &Path) -> Option<&str> {
    let (archive, _) = path.to_str().and_then(inside)?;
    (format(archive) != "ZIP").then_some(archive)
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
    /// its number in the archive
    at: usize,
    /// the place in the archive, with `\`
    inner: String,
    size: u64,
    /// seconds since the unix epoch
    modified: i64,
    /// why it cannot be unpacked
    barred: Option<&'static str>,
    /// entries of one run are decoded from its first on
    run: usize,
}

struct Archive {
    format: &'static str,
    reader: Reader,
    entries: Vec<Entry>,
    /// the files in it that are not among the entries, for their names
    unusable: Vec<String>,
}

enum Reader {
    Zip(ZipArchive<BufReader<fs::File>>),
    Rar(rar_reader::Archive<BufReader<fs::File>>),
    Seven(sevenz_rust2::Archive, BufReader<fs::File>),
}

/// writes the whole of one entry
type Pour<'a> = dyn FnMut(&mut dyn Write) -> io::Result<()> + 'a;

fn zip_error(e: ZipError) -> io::Error {
    match e {
        ZipError::Io(e) => e,
        ZipError::UnsupportedArchive(_) | ZipError::CompressionMethodNotSupported(_) => {
            io::Error::other(UNREADABLE)
        }
        e => io::Error::other(format!("damaged ZIP: {e}")),
    }
}

fn rar_error(e: rar_reader::Error) -> io::Error {
    use rar_reader::{Error, Unsupported};
    match e {
        Error::Io(e) | Error::Output(e) => e,
        Error::Unsupported(Unsupported::EncryptedHeaders | Unsupported::EncryptedData) => {
            io::Error::other("the RAR has a password")
        }
        Error::Unsupported(_) | Error::Limit(_) => io::Error::other(UNREADABLE),
        Error::MissingVolume(_) => io::Error::other("a part of the RAR is missing"),
        e => io::Error::other(e.to_string()),
    }
}

fn seven_error(e: sevenz_rust2::Error) -> io::Error {
    use sevenz_rust2::Error;
    let locked = || io::Error::other("the 7z has a password");
    match e {
        Error::PasswordRequired | Error::MaybeBadPassword(_) => locked(),
        // built without it, so it is one more unknown method
        Error::UnsupportedCompressionMethod(name) if name.contains("AES") => locked(),
        Error::UnsupportedCompressionMethod(_)
        | Error::Unsupported(_)
        | Error::ExternalUnsupported
        | Error::MaxMemLimited { .. } => io::Error::other(UNREADABLE),
        Error::Io(e, _) if e.raw_os_error().is_some() => e,
        // the crate only has debug texts for these
        _ => io::Error::other("damaged 7z"),
    }
}

fn read(path: &str) -> io::Result<Archive> {
    read_from(path, fs::File::open(path)?)
}

/// reads the list, not what is packed
fn read_from(path: &str, file: fs::File) -> io::Result<Archive> {
    match format(path) {
        "RAR" => read_rar(path, file),
        "7z" => read_seven(file),
        _ => read_zip(file),
    }
}

fn read_zip(file: fs::File) -> io::Result<Archive> {
    let archive = ZipArchive::new(BufReader::new(file)).map_err(zip_error)?;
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
                barred: entry.encrypted().then_some(PASSWORD),
                run: at,
            }),
            None => unusable.push(name.map_or_else(String::new, |n| n.to_string())),
        }
    }
    Ok(Archive {
        format: "ZIP",
        reader: Reader::Zip(archive),
        entries,
        unusable,
    })
}

fn read_rar(path: &str, file: fs::File) -> io::Result<Archive> {
    let mut limits = rar_reader::Limits::default();
    limits.max_memory = MEMORY;
    limits.max_entry_size = u64::MAX;
    limits.max_total_size = u64::MAX;
    let volume = |index| {
        let Some(path) = rar_reader::volume_path(Path::new(path), index) else {
            return Ok(None);
        };
        match fs::File::open(path) {
            Ok(file) => Ok(Some(BufReader::new(file))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    };
    let rar = rar_reader::Archive::with_volumes(BufReader::new(file), volume, limits)
        .map_err(rar_error)?;
    // a later part can start with a whole file, which the reader cannot tell from a first one
    if rar.is_multi_volume() && part(path).is_some_and(|n| n > 1) {
        return Err(rar_error(rar_reader::Error::NotFirstVolume));
    }
    let (mut entries, mut unusable) = (Vec::new(), Vec::new());
    let mut stream = 0;
    for (at, entry) in rar.entries().iter().enumerate() {
        let packed = entry.method != Method::Store;
        // the same rule the reader finds the start of a solid stream by
        let follows = packed && entry.packed_size > 0 && rar.format() == Format::Rar5;
        let run = if follows && rar.is_solid() && entry.solid {
            stream
        } else {
            if follows {
                stream = at;
            }
            at
        };
        if entry.is_dir() || entry.file_version.is_some() {
            continue;
        }
        let inner = safe(Path::new(&entry.name)).filter(|_| !entry.is_link());
        let Some(inner) = inner else {
            unusable.push(entry.name.clone());
            continue;
        };
        let unreadable = packed
            && match rar.format() {
                Format::Rar4 => entry.solid || entry.unpack_version < 29,
                // above 50 is what rar 7 added
                _ => entry.unpack_version > 50,
            };
        entries.push(Entry {
            at,
            inner,
            size: entry.size,
            modified: entry.modified.map_or(0, |t| {
                if t.utc {
                    t.unix_seconds()
                } else {
                    from_local(t.unix_seconds())
                }
            }),
            barred: if entry.encrypted {
                Some(PASSWORD)
            } else {
                unreadable.then_some(UNREADABLE)
            },
            run,
        });
    }
    Ok(Archive {
        format: "RAR",
        reader: Reader::Rar(rar),
        entries,
        unusable,
    })
}

fn read_seven(file: fs::File) -> io::Result<Archive> {
    let mut source = BufReader::new(file);
    let limit = (MEMORY >> 10) as usize;
    let seven =
        sevenz_rust2::Archive::read_with_memory_limit(&mut source, &Password::empty(), limit)
            .map_err(seven_error)?;
    let (mut entries, mut unusable) = (Vec::new(), Vec::new());
    for (at, entry) in seven.files.iter().enumerate() {
        if entry.is_directory || entry.is_anti_item {
            continue;
        }
        let Some(inner) = safe(Path::new(&entry.name)) else {
            unusable.push(entry.name.clone());
            continue;
        };
        let block = seven.stream_map.file_block_index[at];
        let coders = block.map_or(&[][..], |b| &seven.blocks[b].coders);
        let readable = coders.iter().all(|coder| {
            EncoderMethod::by_id(coder.encoder_method_id())
                .is_some_and(|method| !NOT_BUILT_IN.contains(&method.name()))
        });
        let modified = u64::from(entry.last_modified_date) / 10_000_000;
        entries.push(Entry {
            at,
            inner,
            size: entry.size,
            modified: if entry.has_last_modified_date {
                modified as i64 - 11_644_473_600
            } else {
                0
            },
            barred: if seven.is_file_encrypted(at) {
                Some(PASSWORD)
            } else {
                (!readable).then_some(UNREADABLE)
            },
            run: block.unwrap_or(seven.blocks.len() + at),
        });
    }
    Ok(Archive {
        format: "7z",
        reader: Reader::Seven(seven, source),
        entries,
        unusable,
    })
}

impl Entry {
    fn check(&self, format: &str) -> io::Result<()> {
        match self.barred {
            None => Ok(()),
            Some(PASSWORD) => Err(io::Error::other(format!("in a {format} with a password"))),
            Some(why) => Err(io::Error::other(why)),
        }
    }
}

/// all of `from`, which has to be `size` long
fn exactly(from: &mut dyn Read, size: u64, out: &mut dyn Write, format: &str) -> io::Result<()> {
    // never more than the archive says, which a zip bomb does not keep to
    let mut chunks = BufReader::with_capacity(1 << 16, (&mut *from).take(size));
    let n = io::copy(&mut chunks, out)?;
    // reading to the end is also what checks the crc
    if n != size || from.read(&mut [0])? != 0 {
        return Err(io::Error::other(format!(
            "damaged {format}: a size is wrong"
        )));
    }
    Ok(())
}

impl Archive {
    /// the unpacked bytes that have to be decoded to get these entries
    fn cost(&self, wanted: &[usize]) -> u64 {
        let mut last = HashMap::new();
        for &i in wanted {
            let at = last.entry(self.entries[i].run).or_insert(i);
            *at = i.max(*at);
        }
        let needed = self
            .entries
            .iter()
            .enumerate()
            .filter(|(i, e)| last.get(&e.run).is_some_and(|last| i <= last));
        needed.fold(0, |sum, (_, e)| sum.saturating_add(e.size))
    }

    /// everything is unpacked through here. `wanted` are places in `entries`, in order, and
    /// each run is decoded only once. `visit` gets each with what writes it, which is also
    /// where a failure of that one file shows. an error from `visit` ends it all
    fn pour_each(
        &mut self,
        wanted: &[usize],
        visit: &mut dyn FnMut(usize, &Entry, &mut Pour) -> io::Result<()>,
    ) -> io::Result<()> {
        let Archive {
            format,
            reader,
            entries,
            ..
        } = self;
        match reader {
            Reader::Zip(zip) => {
                for &i in wanted {
                    let entry = &entries[i];
                    visit(i, entry, &mut |out| {
                        entry.check(format)?;
                        let mut from = zip.by_index(entry.at).map_err(zip_error)?;
                        exactly(&mut from, entry.size, out, format)
                    })?;
                }
            }
            Reader::Rar(rar) => {
                for &i in wanted {
                    let entry = &entries[i];
                    visit(i, entry, &mut |out| {
                        entry.check(format)?;
                        if rar.extract(entry.at, out).map_err(rar_error)? != entry.size {
                            return Err(io::Error::other("damaged RAR: a size is wrong"));
                        }
                        Ok(())
                    })?;
                }
            }
            Reader::Seven(seven, source) => {
                // empty files have no block, and barred ones are not worth decoding for
                let (packed, alone): (Vec<usize>, Vec<usize>) = wanted.iter().partition(|&&i| {
                    entries[i].barred.is_none() && entries[i].run < seven.blocks.len()
                });
                for i in alone {
                    visit(i, &entries[i], &mut |_| entries[i].check(format))?;
                }
                for block in packed.chunk_by(|&a, &b| entries[a].run == entries[b].run) {
                    pour_block(seven, source, entries, block, visit)?;
                }
            }
        }
        Ok(())
    }
}

/// `pour_each` for the wanted entries of one 7z block
fn pour_block(
    seven: &sevenz_rust2::Archive,
    source: &mut BufReader<fs::File>,
    entries: &[Entry],
    mut wanted: &[usize],
    visit: &mut dyn FnMut(usize, &Entry, &mut Pour) -> io::Result<()>,
) -> io::Result<()> {
    let block = entries[wanted[0]].run;
    let mut at = seven.stream_map.block_first_file_index[block];
    let (mut broke, mut ended) = (None, None);
    let password = Password::empty();
    let limit = (MEMORY >> 10) as usize;
    let decoder = BlockDecoder::new_with_memory_limit(1, limit, block, seven, &password, source);
    let read = decoder.for_each_entries(&mut |_, from| {
        let here = at;
        at += 1;
        let Some((&i, rest)) = wanted.split_first() else {
            return Ok(false);
        };
        let entry = &entries[i];
        // what is left unread is decoded before the next one
        if entry.at != here {
            return Ok(true);
        }
        wanted = rest;
        let visited = visit(i, entry, &mut |out| {
            exactly(from, entry.size, out, "7z").inspect_err(|e| broke = Some(e.to_string()))
        });
        ended = visited.err();
        Ok(ended.is_none() && broke.is_none() && !wanted.is_empty())
    });
    if let Some(e) = ended {
        return Err(e);
    }
    let why = broke
        .or_else(|| read.err().map(|e| seven_error(e).to_string()))
        .unwrap_or_else(|| "damaged 7z".into());
    for &i in wanted {
        visit(i, &entries[i], &mut |_| Err(io::Error::other(why.clone())))?;
    }
    Ok(())
}

/// none for a name that windows cannot hold as it is, or that scans skip
fn safe(path: &Path) -> Option<String> {
    let parts = path.components().filter(|c| *c != Component::CurDir);
    let parts = parts.map(|c| match c {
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
    let mut local = FILETIME::default();
    // SAFETY: a live value for windows to write
    let ok = unsafe { DosDateTimeToFileTime(time.datepart(), time.timepart(), &mut local) != 0 };
    // in ticks of 100 ns since 1601
    let ticks = i64::from(local.dwHighDateTime) << 32 | i64::from(local.dwLowDateTime);
    if ok {
        from_local(ticks / 10_000_000 - 11_644_473_600)
    } else {
        0
    }
}

/// seconds of this computer's clock as seconds since the unix epoch, 0 if it cannot be
fn from_local(seconds: i64) -> i64 {
    let ticks = (seconds + 11_644_473_600) * 10_000_000;
    let local = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut utc = FILETIME::default();
    // SAFETY: two live values for windows to read and write
    if unsafe { LocalFileTimeToFileTime(&local, &mut utc) } == 0 {
        return 0;
    }
    let ticks = i64::from(utc.dwHighDateTime) << 32 | i64::from(utc.dwLowDateTime);
    ticks / 10_000_000 - 11_644_473_600
}

/// what is in an archive, as files of the library, sorted by path
pub fn list(zip: &File) -> io::Result<Vec<File>> {
    Ok(files(zip, read(&zip.path)?.entries))
}

fn files(zip: &File, entries: Vec<Entry>) -> Vec<File> {
    let mut files: Vec<File> = entries
        .into_iter()
        .map(|e| File::new(format!("{}\\{}", zip.path, e.inner), e.size, e.modified))
        .collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files.dedup_by(|a, b| a.path == b.path);
    files
}

/// why an archive is not one to unpack
#[derive(Debug, PartialEq)]
pub(crate) enum Refused {
    Password,
    Unreadable,
    Parts,
}

/// what is in it for the inbox, or why it cannot unpack it
pub(crate) fn look(zip: &File) -> io::Result<(Vec<File>, Option<Refused>)> {
    let archive = match read(&zip.path) {
        Ok(archive) => archive,
        Err(e) => {
            let refused = match e.to_string().as_str() {
                "the RAR has a password" | "the 7z has a password" => Refused::Password,
                "a part of the RAR is missing" => Refused::Parts,
                _ => return Err(e),
            };
            return Ok((Vec::new(), Some(refused)));
        }
    };
    let entries = &archive.entries;
    let any = |why| entries.iter().any(|e| e.barred == Some(why));
    let refused = if matches!(&archive.reader, Reader::Rar(rar) if rar.is_multi_volume()) {
        Some(Refused::Parts)
    } else if any(PASSWORD)
        && entries
            .iter()
            // 7z gives an empty file none
            .all(|e| e.size == 0 || e.barred == Some(PASSWORD))
    {
        Some(Refused::Password)
    } else {
        (archive.format != "ZIP" && any(UNREADABLE)).then_some(Refused::Unreadable)
    };
    Ok((files(zip, archive.entries), refused))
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

/// counts what goes through into `done` and fails once `stop` is set
struct Counted<'a> {
    to: &'a mut fs::File,
    done: &'a AtomicU64,
    stop: &'a AtomicBool,
}

impl Write for Counted<'_> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if self.stop.load(Ordering::Relaxed) {
            return Err(io::Error::other("stopped"));
        }
        let n = self.to.write(buffer)?;
        self.done.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.to.flush()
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
    let mut archive = read_from(zip, file)?;
    let mut left_out: Vec<(String, &str)> = std::mem::take(&mut archive.unusable)
        .into_iter()
        .filter(|name| !junk(name))
        .map(|name| (name, "a name that cannot be used"))
        .collect();
    archive.entries.retain(|e| !junk(&e.inner));
    let entries = &archive.entries;
    let top = entries.first().and_then(|e| e.inner.split_once('\\'));
    let top = top.map(|(top, _)| format!("{top}\\"));
    let around = top.filter(|top| entries.iter().all(|e| e.inner.starts_with(top)));
    let skip = around.map_or(0, |top| top.len());
    let zone = zone(zip);
    // by lower case, so that files go into a folder as it was first spelled
    let mut folders: HashMap<String, PathBuf> = HashMap::new();
    let all: Vec<usize> = (0..entries.len()).collect();
    archive.pour_each(&all, &mut |_, entry, pour| {
        if let Some(why) = entry.barred {
            left_out.push((entry.inner.clone(), why));
            return Ok(());
        }
        // windows takes a name like NUL for a device, and writing there loses it
        if entry
            .inner
            .split('\\')
            .any(|part| check_name(part).is_err())
        {
            left_out.push((entry.inner.clone(), "a name that cannot be used"));
            return Ok(());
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
            left_out.push((entry.inner.clone(), "the same name twice"));
            return Ok(());
        }
        let mut out = made.file(&to)?;
        pour(&mut Counted {
            to: &mut out,
            done,
            stop,
        })?;
        set_zone(&to, zone.as_deref());
        // after the note, as writing that changes the time
        set_modified(&out, entry.modified)
    })?;
    Ok(left_out)
}

fn set_modified(file: &fs::File, secs: i64) -> io::Result<()> {
    match u64::try_from(secs) {
        Ok(secs @ 1..) => file.set_modified(UNIX_EPOCH + Duration::from_secs(secs)),
        _ => Ok(()),
    }
}

fn there(entry: &Entry, folder: &Path) -> bool {
    let to = folder.join(&entry.inner).metadata();
    to.is_ok_and(|m| m.is_file() && m.len() == entry.size)
}

fn put(entry: &Entry, folder: &Path, pour: &mut Pour) -> io::Result<()> {
    let to = folder.join(&entry.inner);
    fs::create_dir_all(to.parent().unwrap_or(folder))?;
    // under another name until it is whole
    let part = folder.join(format!("{:x}.part", unique()));
    let written = fs::File::create_new(&part)
        .and_then(|mut out| {
            pour(&mut out)?;
            set_modified(&out, entry.modified)
        })
        .and_then(|()| fs::rename(&part, &to));
    if written.is_err() {
        let _ = fs::remove_file(&part);
    }
    written
}

/// writes those of `wanted` that are not below `folder` yet, and says which failed
fn write(
    archive: &mut Archive,
    mut wanted: Vec<usize>,
    folder: &Path,
) -> HashMap<usize, io::Error> {
    wanted.sort_unstable();
    wanted.dedup();
    wanted.retain(|&i| !there(&archive.entries[i], folder));
    let mut failed = HashMap::new();
    // only an error from the visitor ends it, and this one has none
    let _ = archive.pour_each(&wanted, &mut |i, entry, pour| {
        if let Err(e) = put(entry, folder, pour) {
            failed.insert(i, e);
        }
        Ok(())
    });
    failed
}

/// the entry a model means by a name it holds: seen from its folder, else one of that name
fn meant(entries: &[Entry], dir: &str, stored: &str) -> Option<usize> {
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
        .position(|e| relative && e.inner.to_lowercase() == wanted);
    there.or_else(|| {
        let wanted = name(stored);
        entries.iter().position(|e| name(&e.inner) == wanted)
    })
}

fn again(e: &io::Error) -> io::Error {
    io::Error::new(e.kind(), e.to_string())
}

/// unpacks these entries below `folder`, and for the models among them the files they
/// name, unless one of those costs more than `most`. one result for each of `inners`
fn unpack(
    archive: &mut Archive,
    inners: &[&str],
    folder: &Path,
    named: bool,
    most: u64,
) -> Vec<io::Result<()>> {
    let mut places = HashMap::new();
    for (i, entry) in archive.entries.iter().enumerate() {
        places.entry(entry.inner.as_str()).or_insert(i);
    }
    let found: Vec<Option<usize>> = inners.iter().map(|i| places.get(i).copied()).collect();
    let failed = write(archive, found.iter().flatten().copied().collect(), folder);
    let model = |inner: &&&str| {
        let ext = Path::new(inner).extension().unwrap_or_default();
        ["fbx", "obj", "gltf", "glb"]
            .iter()
            .any(|m| ext.eq_ignore_ascii_case(m))
    };
    // twice: the textures of an obj only show once its mtl is there
    for _ in 0..if named { 2 } else { 0 } {
        let mut wanted = Vec::new();
        for inner in inners.iter().filter(model) {
            let dir = inner.rfind('\\').map_or("", |at| &inner[..at]);
            for stored in links::stored(&folder.join(inner)) {
                let entry = meant(&archive.entries, dir, &stored);
                wanted.extend(entry.filter(|&i| archive.cost(&[i]) <= most));
            }
        }
        // a model is still worth having without them
        write(archive, wanted, folder);
    }
    let gone = || {
        let what = format!("no longer in the {}", archive.format);
        io::Error::new(io::ErrorKind::NotFound, what)
    };
    let result = |i: Option<usize>| match failed.get(&i.ok_or_else(gone)?) {
        Some(e) => Err(again(e)),
        None => Ok(()),
    };
    found.into_iter().map(result).collect()
}

fn root() -> PathBuf {
    std::env::temp_dir().join("yoink-zip")
}

/// a folder of unpacked files
struct Copies {
    folder: PathBuf,
    /// the archive it was filled from
    from: PathBuf,
    /// shared ones stay for the sweep
    delete: bool,
}

impl Drop for Copies {
    fn drop(&mut self) {
        if self.delete {
            let _ = fs::remove_dir_all(&self.folder);
        }
    }
}

/// a file as it can be read: itself, or a temporary copy of a packed one, which
/// lasts at least as long as this
pub struct Real {
    path: PathBuf,
    temp: Option<Arc<Copies>>,
}

impl Real {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// what the library calls a file found at or beside `path`
    pub fn original(&self, file: &Path) -> PathBuf {
        let packed = self.temp.as_ref().and_then(|copies| {
            let inner = file.strip_prefix(&copies.folder).ok()?;
            Some(copies.from.join(inner))
        });
        packed.unwrap_or_else(|| file.to_path_buf())
    }
}

fn plain(path: &Path) -> Real {
    Real {
        path: path.to_path_buf(),
        temp: None,
    }
}

/// the file at this path to look at, and for a packed model the files it names beside it
pub fn open(path: &Path) -> io::Result<Real> {
    preview(path, LARGEST_LOOK, FARTHEST_LOOK)
}

/// the same for a copy, of any size
pub fn open_whole(path: &Path) -> io::Result<Real> {
    open_one(path, true)
}

pub fn open_alone(path: &Path) -> io::Result<Real> {
    open_one(path, false)
}

fn open_one(path: &Path, named: bool) -> io::Result<Real> {
    let mut real = open_all(std::slice::from_ref(&path), named);
    real.pop().unwrap_or_else(|| Ok(plain(path)))
}

/// the packed ones among these, by archive: the place in `paths` and the place inside
fn by_archive<P: AsRef<Path>>(paths: &[P]) -> Vec<(&str, Vec<(usize, &str)>)> {
    let mut groups: Vec<(&str, Vec<(usize, &str)>)> = Vec::new();
    for (at, path) in paths.iter().enumerate() {
        let Some((archive, inner)) = path.as_ref().to_str().and_then(inside) else {
            continue;
        };
        match groups.iter_mut().find(|(a, _)| *a == archive) {
            Some((_, wanted)) => wanted.push((at, inner)),
            None => groups.push((archive, vec![(at, inner)])),
        }
    }
    groups
}

/// `open_whole` or `open_alone` for many, reading each archive once
pub fn open_all<P: AsRef<Path>>(paths: &[P], named: bool) -> Vec<io::Result<Real>> {
    let mut real: Vec<io::Result<Real>> = paths.iter().map(|p| Ok(plain(p.as_ref()))).collect();
    for (archive, wanted) in by_archive(paths) {
        // made first, so that a failure removes the folder too
        let copies = Arc::new(Copies {
            folder: root().join(format!("t-{:x}", unique())),
            from: archive.into(),
            delete: true,
        });
        let inners: Vec<&str> = wanted.iter().map(|&(_, inner)| inner).collect();
        let done = match read(archive) {
            Ok(mut open) => unpack(&mut open, &inners, &copies.folder, named, u64::MAX),
            Err(e) => inners.iter().map(|_| Err(again(&e))).collect(),
        };
        for ((at, inner), done) in wanted.into_iter().zip(done) {
            real[at] = done.map(|()| Real {
                path: copies.folder.join(inner),
                temp: Some(copies.clone()),
            });
        }
    }
    real
}

/// the folder under `root` for copies of the archive as it is now
fn folder_name(archive: &str) -> io::Result<String> {
    let meta = fs::metadata(archive)?;
    let state = format!("{archive}|{}|{:?}", meta.len(), meta.modified().ok());
    let hash = Sha256::digest(state.as_bytes());
    Ok(hash[..8].iter().map(|b| format!("{b:02x}")).collect())
}

fn preview(path: &Path, largest: u64, farthest: u64) -> io::Result<Real> {
    let Some((zip, inner)) = path.to_str().and_then(inside) else {
        return Ok(plain(path));
    };
    let mut archive = read(zip)?;
    let at = archive.entries.iter().position(|e| e.inner == inner);
    let run = at.map(|i| archive.entries[i].run);
    let shared = archive
        .entries
        .iter()
        .filter(|e| Some(e.run) == run)
        .nth(1)
        .is_some();
    let name = if shared {
        format!("s-{}", folder_name(zip)?)
    } else {
        format!("t-{:x}", unique())
    };
    let copies = Arc::new(Copies {
        folder: root().join(name),
        from: zip.into(),
        delete: !shared,
    });
    let folder = &copies.folder;
    if let Some(i) = at {
        let entry = &archive.entries[i];
        if shared {
            fill(&mut archive, i, folder, farthest)?;
        } else if entry.size > largest {
            let why = format!("too big to preview inside a {}", archive.format);
            return Err(io::Error::other(why));
        }
    }
    for done in unpack(&mut archive, &[inner], folder, true, farthest) {
        done?;
    }
    Ok(Real {
        path: folder.join(inner),
        temp: Some(copies),
    })
}

/// makes sure entry `i` of a solid run is in the shared `folder`. all that has to be
/// decoded on the way stays there too, for the next looks
fn fill(archive: &mut Archive, i: usize, folder: &Path, farthest: u64) -> io::Result<()> {
    fs::create_dir_all(folder)?;
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(folder.join(LOCK))?;
    // first, so that the sweep leaves it alone
    lock.set_modified(SystemTime::now())?;
    if there(&archive.entries[i], folder) {
        return Ok(());
    }
    if archive.cost(&[i]) > farthest {
        let why = format!("too far inside a {} to preview", archive.format);
        return Err(io::Error::other(why));
    }
    // another worker may be filling it, and get to this file long before it is done
    while lock.try_lock().is_err() {
        if there(&archive.entries[i], folder) {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(100));
    }
    if there(&archive.entries[i], folder) {
        return Ok(());
    }
    let run = archive.entries[i].run;
    let mut cost: u64 = 0;
    let near = archive
        .entries
        .iter()
        .enumerate()
        .filter(|(_, e)| e.run == run)
        .take_while(|(_, e)| {
            cost = cost.saturating_add(e.size);
            cost <= farthest
        });
    let near = near.map(|(j, _)| j).collect();
    match write(archive, near, folder).remove(&i) {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// real files for other programs, which may read them at any later time. packed ones
/// are unpacked with the files they name, and kept for a week. fails with `TOO_MUCH`
/// if more than `most` bytes would have to be decoded
pub fn keep(files: &[PathBuf], most: u64) -> io::Result<Vec<PathBuf>> {
    let mut kept = files.to_vec();
    let mut jobs = Vec::new();
    let mut cost: u64 = 0;
    for (zip, wanted) in by_archive(files) {
        let folder = root().join(folder_name(zip)?);
        let archive = read(zip)?;
        let inners: HashSet<&str> = wanted.iter().map(|&(_, inner)| inner).collect();
        let missing: Vec<usize> = (0..archive.entries.len())
            .filter(|&i| inners.contains(archive.entries[i].inner.as_str()))
            .filter(|&i| !there(&archive.entries[i], &folder))
            .collect();
        cost = cost.saturating_add(archive.cost(&missing));
        jobs.push((archive, folder, wanted));
    }
    if cost > most {
        return Err(io::Error::other(TOO_MUCH));
    }
    for (mut archive, folder, wanted) in jobs {
        let inners: Vec<&str> = wanted.iter().map(|&(_, inner)| inner).collect();
        for done in unpack(&mut archive, &inners, &folder, true, most) {
            done?;
        }
        for (at, inner) in wanted {
            kept[at] = folder.join(inner);
        }
    }
    Ok(kept)
}

/// removes the temporary copies nobody needs any more
pub fn sweep() {
    sweep_in(&root(), SystemTime::now());
}

fn sweep_in(root: &Path, now: SystemTime) {
    for entry in fs::read_dir(root).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let shared = name.starts_with("s-");
        let keep = if shared || name.starts_with("t-") {
            HOUR
        } else {
            WEEK
        };
        // the type of a link is not a folder, so a link is never followed
        if !entry.metadata().is_ok_and(|m| m.is_dir()) {
            continue;
        }
        // a folder's own time does not show writes further down, so shared ones are touched
        let lock = entry.path().join(LOCK);
        let used = fs::metadata(&lock)
            .ok()
            .filter(|_| shared)
            .map_or_else(|| entry.metadata(), Ok);
        let old = used
            .and_then(|m| m.modified())
            .is_ok_and(|t| now.duration_since(t).is_ok_and(|age| age > keep));
        let held = shared
            && fs::File::options()
                .write(true)
                .open(lock)
                .is_ok_and(|lock| lock.try_lock().is_err());
        if old && !held {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// each archive with what is in it
pub(crate) type Listed = Vec<(Arc<File>, Vec<File>)>;

/// lists the archives sent to it until the sender is dropped or `stop` is set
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
    loop {
        // copies for looking go while the app runs, not only at the next start
        let first = match jobs.recv_timeout(HOUR) {
            Ok(first) => first,
            Err(RecvTimeoutError::Timeout) => {
                sweep();
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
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

/// rar and 7z files to test with
#[cfg(test)]
pub(crate) mod testing {
    use std::fs;
    use std::io::Cursor;
    use std::path::Path;

    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, SourceReader};

    fn vints(out: &mut Vec<u8>, numbers: &[u64]) {
        for &(mut n) in numbers {
            while n > 127 {
                out.push(n as u8 | 128);
                n >>= 7;
            }
            out.push(n as u8);
        }
    }

    fn crc(bytes: &[u8]) -> [u8; 4] {
        let mut crc = flate2::Crc::new();
        crc.update(bytes);
        crc.sum().to_le_bytes()
    }

    fn header(out: &mut Vec<u8>, body: &[u8]) {
        let mut sized = Vec::new();
        vints(&mut sized, &[body.len() as u64]);
        sized.extend(body);
        out.extend(crc(&sized));
        out.extend(sized);
    }

    /// a rar 5 of stored files. with `solid` they claim to be compressed instead, each
    /// going on from the first, which is enough to list them. `volume` is its number in a
    /// set of several
    pub fn rar(files: &[(&str, &str)], solid: bool, volume: Option<u64>) -> Vec<u8> {
        let mut out = b"Rar!\x1a\x07\x01\x00".to_vec();
        let mut main = vec![1, 0];
        let flags = u64::from(solid) * 4;
        match volume {
            None => vints(&mut main, &[flags]),
            Some(0) => vints(&mut main, &[flags | 1]),
            Some(n) => vints(&mut main, &[flags | 3, n]),
        }
        header(&mut out, &main);
        for (i, (name, content)) in files.iter().enumerate() {
            let size = content.len() as u64;
            let mut body = Vec::new();
            vints(&mut body, &[2, 2, size, 4, size, 0]);
            body.extend(crc(content.as_bytes()));
            let method = if solid { 3 << 7 } else { 0 };
            let follows = if solid && i > 0 { 0x40 } else { 0 };
            vints(&mut body, &[method | follows, 0, name.len() as u64]);
            body.extend(name.as_bytes());
            header(&mut out, &body);
            out.extend(content.as_bytes());
        }
        header(&mut out, &[5, 0, 0]);
        out
    }

    /// a rar whose list is encrypted
    pub fn locked_rar() -> Vec<u8> {
        let mut out = b"Rar!\x1a\x07\x01\x00".to_vec();
        header(&mut out, &[4, 0, 0, 0, 0]);
        out
    }

    /// a 7z with everything in one solid block
    pub fn seven(path: &Path, files: &[(&str, &str)]) {
        let mut out = ArchiveWriter::new(fs::File::create(path).unwrap()).unwrap();
        let (full, empty): (Vec<&(&str, &str)>, Vec<_>) =
            files.iter().partition(|f| !f.1.is_empty());
        let entries = full.iter().map(|f| ArchiveEntry::new_file(f.0)).collect();
        let content = |f: &&(&str, &str)| SourceReader::new(Cursor::new(f.1.as_bytes().to_vec()));
        out.push_archive_entries(entries, full.iter().map(content).collect())
            .unwrap();
        for f in empty {
            let entry = ArchiveEntry::new_file(f.0);
            out.push_archive_entry(entry, None::<&[u8]>).unwrap();
        }
        out.finish().unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{locked_rar, rar, seven};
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

    fn of(path: &Path) -> File {
        File::new(path.to_str().unwrap().to_owned(), 1, 1)
    }

    impl Temp {
        fn rar(&self, name: &str, bytes: Vec<u8>) -> File {
            let path = self.0.join(name);
            fs::write(&path, bytes).unwrap();
            of(&path)
        }

        fn seven(&self, name: &str, files: &[(&str, &str)]) -> File {
            let path = self.0.join(name);
            seven(&path, files);
            of(&path)
        }
    }

    fn inner(archive: &File, name: &str) -> PathBuf {
        PathBuf::from(format!(r"{}\{name}", archive.path))
    }

    fn text(real: &io::Result<Real>) -> String {
        match real {
            Ok(real) => fs::read_to_string(real.path()).unwrap(),
            Err(e) => format!("error: {e}"),
        }
    }

    const FILES: [(&str, &str); 4] = [
        ("Textures/wood.png", "wood"),
        ("Textures/stone.png", "stones"),
        ("empty.txt", ""),
        ("last.txt", "the last one"),
    ];

    #[test]
    fn rar_and_7z_are_listed_like_zip() {
        let temp = Temp::new();
        let archives = [
            temp.zip("a.zip", &FILES),
            temp.rar("a.rar", rar(&FILES, false, None)),
            temp.seven("a.7z", &FILES),
        ];
        for archive in archives {
            let listed: Vec<(String, u64)> = list(&archive)
                .unwrap()
                .iter()
                .map(|f| (f.path[archive.path.len() + 1..].to_owned(), f.size))
                .collect();
            let names = [
                (r"Textures\stone.png", 6),
                (r"Textures\wood.png", 4),
                ("empty.txt", 0),
                ("last.txt", 12),
            ];
            assert_eq!(
                listed,
                names.map(|(n, s)| (n.to_owned(), s)),
                "{}",
                archive.path
            );
            let wanted = FILES.map(|(name, _)| inner(&archive, &name.replace('/', "\\")));
            let real = open_all(&wanted, false);
            let contents: Vec<String> = real.iter().map(text).collect();
            assert_eq!(contents, FILES.map(|f| f.1), "{}", archive.path);
        }
    }

    #[test]
    fn a_solid_run_costs_all_that_is_before_the_last_wanted() {
        let temp = Temp::new();
        let archives = [
            temp.seven("a.7z", &FILES),
            temp.rar("a.rar", rar(&FILES, true, None)),
        ];
        for archive in archives {
            let open = read(&archive.path).unwrap();
            let at = |name: &str| open.entries.iter().position(|e| e.inner == name).unwrap();
            assert_eq!(open.cost(&[at(r"Textures\wood.png")]), 4);
            assert_eq!(open.cost(&[at(r"Textures\stone.png")]), 10);
            let two = [at(r"Textures\wood.png"), at("last.txt")];
            assert_eq!(open.cost(&two), 22, "{}", archive.path);
        }
        let zip = temp.zip("a.zip", &FILES);
        assert_eq!(read(&zip.path).unwrap().cost(&[1]), 6);
    }

    #[test]
    fn looking_into_a_solid_archive_fills_a_folder_that_is_used_again() {
        let temp = Temp::new();
        let archive = temp.seven("a.7z", &FILES);
        let stone = inner(&archive, r"Textures\stone.png");
        let real = open(&stone).unwrap();
        let folder = real.temp.as_ref().unwrap().folder.clone();
        assert!(
            folder
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("s-")
        );
        assert_eq!(fs::read_to_string(real.path()).unwrap(), "stones");
        assert_eq!(real.original(real.path()), stone);
        drop(real);
        // the whole run is there now, and of the same size is taken to be the same file
        let last = folder.join("last.txt");
        assert_eq!(fs::read_to_string(&last).unwrap(), "the last one");
        fs::write(&last, "another text").unwrap();
        let real = open(&inner(&archive, "last.txt"));
        assert_eq!(text(&real), "another text");
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_file_too_far_into_a_solid_archive_is_not_unpacked_to_look_at() {
        let temp = Temp::new();
        let archive = temp.seven("a.7z", &FILES);
        let last = inner(&archive, "last.txt");
        let error = preview(&last, u64::MAX, 10).err().unwrap();
        assert_eq!(error.to_string(), "too far inside a 7z to preview");
        let real = preview(&inner(&archive, r"Textures\wood.png"), u64::MAX, 10).unwrap();
        let folder = &real.temp.as_ref().unwrap().folder;
        assert!(folder.join(r"Textures\stone.png").is_file());
        assert!(!folder.join("last.txt").exists());
        // a copy has no limit
        assert_eq!(text(&open_whole(&last)), "the last one");
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn kept_copies_stop_at_the_most_asked_for() {
        let temp = Temp::new();
        let archive = temp.seven("a.7z", &FILES);
        let files = [inner(&archive, "last.txt")];
        let error = keep(&files, 10).unwrap_err();
        assert_eq!(error.to_string(), TOO_MUCH);
        let kept = keep(&files, 22).unwrap();
        assert_eq!(fs::read_to_string(&kept[0]).unwrap(), "the last one");
        fs::remove_dir_all(kept[0].parent().unwrap()).unwrap();
    }

    #[test]
    fn a_rar_with_a_hidden_list_says_it_has_a_password() {
        let temp = Temp::new();
        let archive = temp.rar("a.rar", locked_rar());
        let error = list(&archive).unwrap_err();
        assert_eq!(error.to_string(), "the RAR has a password");
        let (files, refused) = look(&archive).unwrap();
        assert!(files.is_empty());
        assert_eq!(refused, Some(Refused::Password));
    }

    #[test]
    fn a_set_of_volumes_is_listed_from_its_first() {
        let temp = Temp::new();
        let first = temp.rar("a.part1.rar", rar(&[("a.txt", "a")], false, Some(0)));
        let second = temp.rar("a.part2.rar", rar(&[("b.txt", "b")], false, Some(1)));
        let (files, refused) = look(&first).unwrap();
        assert_eq!((files.len(), refused), (1, Some(Refused::Parts)));
        assert!(list(&second).is_err());
        assert_eq!(part(&second.path), Some(2));
        assert_eq!(part("x.part2.zip"), None);
    }

    #[test]
    fn one_broken_file_in_a_rar_does_not_fail_the_others() {
        let temp = Temp::new();
        let mut bytes = rar(&FILES, false, None);
        let at = bytes.windows(6).position(|w| w == b"stones").unwrap();
        bytes[at] = b'S';
        let archive = temp.rar("a.rar", bytes);
        let wanted = [r"Textures\wood.png", r"Textures\stone.png", "last.txt"];
        let real = open_all(&wanted.map(|name| inner(&archive, name)), false);
        assert_eq!(text(&real[0]), "wood");
        assert_eq!(text(&real[1]), "error: checksum mismatch in extracted data");
        assert_eq!(text(&real[2]), "the last one");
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
        assert!(is_archive("x.Zip") && is_archive("x.RAR") && is_archive("x.7z"));
        assert!(!is_archive("zip") && !is_archive("x.zipx"));
        assert_eq!(format("x.7Z"), "7z");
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
        let folder = real.temp.as_ref().unwrap().folder.clone();
        assert!(real.path().is_file());
        assert!(folder.join(r"materials\box.mtl").is_file());
        assert!(folder.join(r"textures\wood.png").is_file());
        assert_eq!(real.original(real.path()), obj);
        drop(real);
        assert!(!folder.exists());

        let alone = open_alone(&obj).unwrap();
        let folder = &alone.temp.as_ref().unwrap().folder;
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
        let error = preview(&path, 5, u64::MAX).err().unwrap();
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
        let kept = keep(&files, u64::MAX).unwrap();
        assert_eq!(kept[0], plain);
        assert_eq!(fs::read_to_string(&kept[1]).unwrap(), "packed");
        // of the same size, so it is taken to be the same file
        fs::write(&kept[1], "edited").unwrap();
        assert_eq!(keep(&files, u64::MAX).unwrap(), kept);
        assert_eq!(fs::read_to_string(&kept[1]).unwrap(), "edited");
        fs::remove_dir_all(kept[1].parent().unwrap()).unwrap();
    }

    #[test]
    fn sweeping_removes_only_old_copies() {
        let temp = Temp::new();
        let [short, shared, held, long] =
            ["t-1", "s-1", "s-2", "kept"].map(|name| temp.0.join(name));
        for folder in [&short, &shared, &held, &long] {
            fs::create_dir(folder).unwrap();
        }
        fs::File::create(shared.join(LOCK)).unwrap();
        let lock = fs::File::create(held.join(LOCK)).unwrap();
        lock.lock().unwrap();
        let now = SystemTime::now();
        sweep_in(&temp.0, now);
        assert!(short.exists() && shared.exists() && long.exists());
        sweep_in(&temp.0, now + 2 * HOUR);
        assert!(!short.exists() && !shared.exists() && held.exists() && long.exists());
        sweep_in(&temp.0, now + WEEK + HOUR);
        assert!(!long.exists());
    }
}
