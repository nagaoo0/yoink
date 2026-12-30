//! moves or unpacks what the user said yes to. nothing is ever written over, and on
//! any failure the download stays as it was

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::SystemTime;

use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION, ERROR_NOT_SAME_DEVICE, ERROR_SHARING_VIOLATION,
};
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

use super::{Moved, Order, What};
use crate::export::{free_space, numbered};
use crate::format::size_label;
use crate::indexer::spelled_inside;
use crate::library::File;
use crate::moves::{below, rename_raw};
use crate::packed::{self, Made};
use crate::{recycle, scan};

/// moves or unpacks. `done` counts bytes, `stop` gives up and takes back what was written
pub fn carry_out(
    order: &Order,
    roots: &[String],
    done: &AtomicU64,
    stop: &AtomicBool,
) -> Result<Moved, String> {
    carry(order, roots, done, stop).map_err(|e| {
        if stop.load(Ordering::Relaxed) {
            "Stopped. Nothing was moved.".to_owned()
        } else {
            e
        }
    })
}

/// why the name cannot be used
pub(crate) fn check_name(name: &str) -> Result<(), String> {
    let stem = name.split('.').next().unwrap_or_default();
    let stem = stem.trim_end().to_ascii_uppercase();
    let port = stem.strip_prefix("COM").or(stem.strip_prefix("LPT"));
    let port = port.is_some_and(|n| {
        let mut digits = n.chars();
        digits.next().is_some_and(|c| "0123456789¹²³".contains(c)) && digits.next().is_none()
    });
    if name.trim().is_empty() {
        Err("Give it a name.".into())
    } else if name.contains(|c: char| c.is_control() || r#"<>:"/\|?*"#.contains(c)) {
        Err(r#"A name can't contain < > : " / \ | ? * or line breaks."#.into())
    } else if name.ends_with(['.', ' ']) {
        Err("A name can't end with a dot or a space.".into())
    } else if port || ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str()) {
        Err(format!("Windows keeps the name {stem}. Pick another one."))
    } else if name.encode_utf16().count() > 255 {
        Err("The name is too long. Shorten it.".into())
    } else if scan::skipped(name) {
        Err(format!("Yoink leaves out {name}. Pick another name."))
    } else {
        Ok(())
    }
}

fn why(e: &io::Error) -> String {
    match e.raw_os_error().map(|code| code as u32) {
        Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION) => {
            "A program has it open. Close it and try again.".into()
        }
        Some(ERROR_ACCESS_DENIED) => {
            "Windows denied access. Close any program using it and try again.".into()
        }
        _ => e.to_string(),
    }
}

fn room(folder: &str, needed: u64) -> Result<(), String> {
    match free_space(Path::new(folder)) {
        Some(free) if needed > free => Err(format!(
            "Not enough free space: it needs {} and the drive has {}.",
            size_label(needed),
            size_label(free)
        )),
        _ => Ok(()),
    }
}

/// takes the first free of "name", "name (2)" and so on. `take` must fail where
/// something is there already
fn claim<T>(
    folder: &str,
    name: &str,
    file: bool,
    mut take: impl FnMut(&Path) -> io::Result<T>,
) -> io::Result<(PathBuf, T)> {
    let folder = Path::new(folder);
    for n in 1..10_000 {
        let path = if file {
            numbered(folder, OsStr::new(name), n)
        } else if n == 1 {
            folder.join(name)
        } else {
            folder.join(format!("{name} ({n})"))
        };
        if path.symlink_metadata().is_ok() {
            continue;
        }
        match take(&path) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            taken => return taken.map(|taken| (path, taken)),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// the files of what was moved, as a scan will find them
fn files_of(path: &Path) -> Vec<String> {
    if !path.is_dir() {
        return vec![text(path)];
    }
    let found = scan::scan(path, "", &AtomicBool::new(false));
    found.files.into_iter().map(|f| f.path).collect()
}

fn carry(
    order: &Order,
    roots: &[String],
    done: &AtomicU64,
    stop: &AtomicBool,
) -> Result<Moved, String> {
    let Order {
        download,
        folder,
        name,
        recycle,
    } = order;
    let from = download.path.as_str();
    check_name(name)?;
    let folder = spelled_inside(roots, folder)?;
    let meta = fs::symlink_metadata(from).map_err(|_| format!("{from} is not there any more."))?;
    if meta.is_symlink() || meta.is_dir() != (download.what == What::Folder) {
        return Err(format!("{from} changed since it was listed. Try again."));
    }
    if roots
        .iter()
        .any(|root| root.eq_ignore_ascii_case(from) || below(root, from).is_some())
    {
        return Err(format!(
            "{from} holds a library folder, so it stays where it is."
        ));
    }
    let mut made = Made::default();
    made.folders_to(Path::new(&folder))
        .map_err(|e| format!("Cannot make {folder}. {}", why(&e)))?;
    if meta.is_dir() {
        let real = |path: &str| fs::canonicalize(path).map(|p| text(&p).to_lowercase());
        if let (Ok(to), Ok(from)) = (real(&folder), real(from))
            && (to == from || below(&to, &from).is_some())
        {
            return Err("Pick a folder outside the download.".into());
        }
    }
    if stop.load(Ordering::Relaxed) {
        return Err("Stopped. Nothing was moved.".into());
    }
    if download.what == What::Archive {
        return unpack(from, &folder, name, *recycle, made, done, stop);
    }
    let moved = claim(&folder, name, meta.is_file(), |to| {
        rename_raw(from, &text(to))
    });
    match moved {
        Ok((to, ())) => {
            made.keep();
            done.fetch_add(download.size, Ordering::Relaxed);
            Ok(Moved {
                files: files_of(&to),
                path: text(&to),
                note: None,
            })
        }
        Err(e) if e.raw_os_error() == Some(ERROR_NOT_SAME_DEVICE as i32) => {
            copy_over(from, &folder, name, made, done, stop)
        }
        Err(e) => Err(format!("Cannot move it. {}", why(&e))),
    }
}

fn unpack(
    zip: &str,
    folder: &str,
    name: &str,
    recycle: bool,
    mut made: Made,
    done: &AtomicU64,
    stop: &AtomicBool,
) -> Result<Moved, String> {
    let failed = |e: io::Error| format!("Cannot unpack it. {}", why(&e));
    let format = packed::format(zip);
    let inside = packed::list(&File::new(zip.to_owned(), 0, 0)).map_err(failed)?;
    room(
        folder,
        inside.iter().fold(0, |sum, f| sum.saturating_add(f.size)),
    )?;
    let (to, ()) = claim(folder, name, false, |to| made.folder(to)).map_err(failed)?;
    let left_out = packed::unpack_all(zip, &to, &mut made, done, stop).map_err(failed)?;
    let mut note = (!left_out.is_empty()).then(|| {
        let mut list: Vec<String> = left_out
            .iter()
            .take(3)
            .map(|(name, why)| format!("{name} ({why})"))
            .collect();
        if left_out.len() > list.len() {
            list.push(format!("{} more", left_out.len() - list.len()));
        }
        format!("Not unpacked: {}.", list.join(", "))
    });
    if made.files.is_empty() {
        let note = note.unwrap_or_else(|| format!("The {format} holds no files."));
        return Err(format!("Nothing was unpacked. {note}"));
    }
    let files = made.files.iter().map(|f| text(f)).collect();
    made.keep();
    match &mut note {
        Some(note) => *note += &format!(" The {format} is still in Downloads."),
        None if recycle => {
            if let Err(e) = recycle::delete_to_recycle_bin(zip) {
                note = Some(format!("The {format} is still in Downloads: {e}."));
            }
        }
        None => {}
    }
    Ok(Moved {
        path: text(&to),
        files,
        note,
    })
}

/// a folder or file below what is copied
#[derive(PartialEq)]
struct Part {
    /// empty for the item itself
    path: PathBuf,
    /// none for a folder
    file: Option<(u64, Option<SystemTime>)>,
}

/// everything in it, hidden files too, each folder before what it holds
fn tree(top: &Path) -> Result<Vec<Part>, String> {
    let mut parts = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(path) = pending.pop() {
        let full = if path.as_os_str().is_empty() {
            top.to_path_buf()
        } else {
            top.join(&path)
        };
        let failed = |e: io::Error| format!("Cannot read {}. {}", full.display(), why(&e));
        let meta = fs::symlink_metadata(&full).map_err(failed)?;
        if meta.is_symlink() {
            return Err(format!(
                "{} is a link, which cannot go to another drive. Remove it and try again.",
                full.display()
            ));
        }
        let file = (!meta.is_dir()).then(|| (meta.len(), meta.modified().ok()));
        if file.is_none() {
            let mut names = Vec::new();
            for entry in fs::read_dir(&full).map_err(failed)? {
                names.push(entry.map_err(failed)?.file_name());
            }
            names.sort();
            pending.extend(names.into_iter().rev().map(|name| path.join(name)));
        }
        parts.push(Part { path, file });
    }
    Ok(parts)
}

/// fills the new file `out` with `from`, note and time of change included
fn copy(
    from: &Path,
    to: &Path,
    out: &mut fs::File,
    done: &AtomicU64,
    stop: &AtomicBool,
) -> io::Result<()> {
    // nobody may write to it meanwhile
    let mut source = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(from)?;
    let meta = source.metadata()?;
    if packed::pour(&mut source, out, done, stop)? != meta.len() {
        return Err(io::Error::other("the copy came out another size"));
    }
    packed::set_zone(to, from.to_str().and_then(packed::zone).as_deref());
    out.set_modified(meta.modified()?)?;
    // on the disk before the original goes
    out.sync_all()
}

/// to another drive: copied first, and only then is the original recycled
fn copy_over(
    from: &str,
    folder: &str,
    name: &str,
    mut made: Made,
    done: &AtomicU64,
    stop: &AtomicBool,
) -> Result<Moved, String> {
    let failed = |e: io::Error| format!("Cannot copy it. {}", why(&e));
    let source = Path::new(from);
    let parts = tree(source)?;
    let size = parts.iter().filter_map(|p| p.file).map(|f| f.0).sum();
    room(folder, size)?;
    let to = if source.is_dir() {
        let (to, ()) = claim(folder, name, false, |to| made.folder(to)).map_err(failed)?;
        for part in parts.iter().skip(1) {
            let target = to.join(&part.path);
            if part.file.is_none() {
                made.folder(&target).map_err(failed)?;
            } else {
                let mut out = made.file(&target).map_err(failed)?;
                copy(&source.join(&part.path), &target, &mut out, done, stop).map_err(failed)?;
            }
        }
        to
    } else {
        let (to, mut out) = claim(folder, name, true, |to| made.file(to)).map_err(failed)?;
        copy(source, &to, &mut out, done, stop).map_err(failed)?;
        to
    };
    made.keep();
    let left = if tree(source).is_ok_and(|now| now == parts) {
        recycle::delete_to_recycle_bin(from).err()
    } else {
        Some("it changed while it was copied".to_owned())
    };
    Ok(Moved {
        files: files_of(&to),
        path: text(&to),
        note: left.map(|e| format!("Copied, but the original is still in Downloads: {e}.")),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;
    use crate::inbox::Download;
    use crate::inbox::testing::Temp;
    use crate::packed::testing;

    fn order(temp: &Temp, path: &str, what: What, name: &str) -> (Order, Vec<String>) {
        let library = temp.path("Lib");
        fs::create_dir_all(&library).unwrap();
        let download = Download {
            path: path.to_owned(),
            what,
            files: Vec::new(),
            size: 1,
            name: name.to_owned(),
            from: None,
            note: None,
        };
        let order = Order {
            download: Arc::new(download),
            folder: library.clone(),
            name: name.to_owned(),
            recycle: false,
        };
        (order, vec![library])
    }

    fn run(order: &(Order, Vec<String>)) -> Result<Moved, String> {
        let (done, stop) = (AtomicU64::new(0), AtomicBool::new(false));
        carry_out(&order.0, &order.1, &done, &stop)
    }

    fn there(folder: &str) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(folder)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_zip_unpacks_without_its_one_folder_and_writes_over_nothing() {
        let temp = Temp::new();
        let zip = temp.zip(
            "a.zip",
            &[
                ("Pack/Textures/wood.png", "wood"),
                ("Pack/textures/stone.png", "stone"),
                ("Pack/Textures/WOOD.png", "other"),
                ("Pack/nul.png", "device"),
                ("__MACOSX/Pack/._wood.png", "junk"),
            ],
        );
        fs::write(format!("{zip}:Zone.Identifier"), "[ZoneTransfer]\r\n").ok();
        temp.file("Lib\\Barrels\\mine.txt", "mine");
        let order = order(&temp, &zip, What::Archive, "Barrels");
        let moved = run(&order).unwrap();
        assert_eq!(moved.path, temp.path("Lib\\Barrels (2)"));
        let wood = format!("{}\\Textures\\wood.png", moved.path);
        let stone = format!("{}\\Textures\\stone.png", moved.path);
        assert_eq!(moved.files, [wood.clone(), stone]);
        assert_eq!(fs::read_to_string(&wood).unwrap(), "wood");
        let note = moved.note.unwrap();
        assert!(note.contains("WOOD.png (the same name twice)"), "{note}");
        assert!(
            note.contains("nul.png (a name that cannot be used)"),
            "{note}"
        );
        assert!(Path::new(&zip).exists());
        assert_eq!(there(&temp.path("Lib\\Barrels")), ["mine.txt"]);
        // a file system without streams just leaves the note behind
        if let Some(zone) = packed::zone(&zip) {
            assert_eq!(packed::zone(&wood), Some(zone));
        }
    }

    #[test]
    fn a_rar_and_a_7z_are_unpacked_like_a_zip() {
        let temp = Temp::new();
        let files = [("Pack/a.png", "first"), ("Pack/sub/b.png", "second")];
        let rar = temp.path("a.rar");
        fs::write(&rar, testing::rar(&files, false, None)).unwrap();
        let seven = temp.path("a.7z");
        testing::seven(Path::new(&seven), &files);
        for (archive, name) in [(rar, "Rar"), (seven, "Seven")] {
            let order = order(&temp, &archive, What::Archive, name);
            let moved = run(&order).unwrap();
            assert_eq!(moved.note, None);
            let b = format!("{}\\sub\\b.png", moved.path);
            assert_eq!(fs::read_to_string(b).unwrap(), "second");
            assert_eq!(moved.files.len(), 2);
        }
    }

    #[test]
    fn a_damaged_zip_or_a_stop_leaves_nothing_behind() {
        let temp = Temp::new();
        let zip = temp.zip(
            "a.zip",
            &[("sub/a.png", "first"), ("sub/deeper/b.png", "second")],
        );
        let order = order(&temp, &zip, What::Archive, "Pack");
        let stopped = {
            let (done, stop) = (AtomicU64::new(0), AtomicBool::new(true));
            carry_out(&order.0, &order.1, &done, &stop)
        };
        assert!(stopped.unwrap_err().starts_with("Stopped."));
        assert_eq!(there(&order.1[0]), Vec::<String>::new());

        let mut bytes = fs::read(&zip).unwrap();
        let at = bytes.windows(6).position(|w| w == b"second").unwrap();
        bytes[at] = b'S';
        fs::write(&zip, &bytes).unwrap();
        let error = run(&order).unwrap_err();
        assert!(error.starts_with("Cannot unpack it."), "{error}");
        assert_eq!(there(&order.1[0]), Vec::<String>::new());
        assert_eq!(fs::read(&zip).unwrap(), bytes);
    }

    #[test]
    fn files_and_folders_move_and_take_the_next_free_name() {
        let temp = Temp::new();
        let file = temp.file("Downloads\\rock.fbx", "new");
        temp.file("Lib\\rock.fbx", "old");
        let moved = run(&order(&temp, &file, What::File, "rock.fbx")).unwrap();
        assert_eq!(moved.path, temp.path("Lib\\rock (2).fbx"));
        assert_eq!(moved.files, std::slice::from_ref(&moved.path));
        assert_eq!(
            fs::read_to_string(temp.path("Lib\\rock.fbx")).unwrap(),
            "old"
        );
        assert!(!Path::new(&file).exists());

        temp.file("Downloads\\Kit v1.5\\a.png", "a");
        temp.file("Lib\\Kit v1.5\\b.png", "b");
        let folder = temp.path("Downloads\\Kit v1.5");
        let mut order = order(&temp, &folder, What::Folder, "Kit v1.5");
        let moved = run(&order).unwrap();
        assert_eq!(moved.path, temp.path("Lib\\Kit v1.5 (2)"));
        assert_eq!(moved.files, [format!("{}\\a.png", moved.path)]);

        // gone, outside the library, or into itself
        assert!(run(&order).unwrap_err().contains("not there any more"));
        order.0.folder = temp.path("Downloads");
        assert!(run(&order).unwrap_err().contains("not inside a library"));
        temp.file("Downloads\\Kit\\a.png", "a");
        order.1.push(temp.path("Downloads\\Kit\\in"));
        fs::create_dir_all(&order.1[1]).unwrap();
        order.0.download = Arc::new(Download {
            path: temp.path("Downloads\\Kit"),
            what: What::Folder,
            files: Vec::new(),
            size: 1,
            name: "Kit".into(),
            from: None,
            note: None,
        });
        order.0.folder = order.1[1].clone();
        assert!(run(&order).unwrap_err().contains("holds a library folder"));
    }

    #[test]
    fn a_copy_to_another_drive_keeps_everything_and_never_loses_the_original() {
        let temp = Temp::new();
        let file = temp.file("Downloads\\Kit\\sub\\a.png", "a");
        temp.file("Downloads\\Kit\\.hidden", "h");
        fs::create_dir(temp.path("Downloads\\Kit\\empty")).unwrap();
        let old = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        let handle = fs::OpenOptions::new().write(true).open(&file).unwrap();
        handle.set_modified(old).unwrap();
        drop(handle);
        let library = temp.path("Lib");
        fs::create_dir(&library).unwrap();
        let from = temp.path("Downloads\\Kit");
        let done = AtomicU64::new(0);

        let stop = AtomicBool::new(true);
        let copied = copy_over(&from, &library, "Kit", Made::default(), &done, &stop);
        assert!(copied.is_err());
        assert_eq!(there(&library), Vec::<String>::new());

        stop.store(false, Ordering::Relaxed);
        let moved = copy_over(&from, &library, "Kit", Made::default(), &done, &stop).unwrap();
        assert_eq!(there(&moved.path), [".hidden", "empty", "sub"]);
        let copy = format!("{}\\sub\\a.png", moved.path);
        assert_eq!(fs::metadata(&copy).unwrap().modified().unwrap(), old);
        assert_eq!(done.load(Ordering::Relaxed), 2);
        // recycled, or still there with a note where there is no recycle bin
        assert_eq!(Path::new(&file).exists(), moved.note.is_some());
    }

    #[test]
    fn bad_names_are_refused() {
        for name in [
            "", " ", "a\\b", "a/b", "a:b", "..", "a.", "a ", "con", "Nul.txt", "COM1", ".git",
        ] {
            assert!(check_name(name).is_err(), "{name:?}");
        }
        for name in ["rock (2).fbx", "console", "COM10", "Town (2019)", ".hidden"] {
            assert!(check_name(name).is_ok(), "{name:?}");
        }
    }
}
