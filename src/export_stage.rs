//! Outside programs only ever get copies, because importers write beside the file
//! they read (the fbx one unpacks embedded textures into a .fbm folder).

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Read;
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::{links, packed};

const KEEP: Duration = Duration::from_secs(7 * 24 * 3600);

/// the copies of one export
pub struct Stage {
    folder: PathBuf,
    /// per source its copy, under the same file name
    pub files: Vec<PathBuf>,
    /// every copy that is still the same as its original, as (original, copy)
    entries: Vec<(PathBuf, PathBuf)>,
}

impl Stage {
    /// copies every file and the files it names, all or nothing
    pub fn make(sources: &[PathBuf]) -> Result<Stage, String> {
        let root = std::env::temp_dir().join("yoink-export");
        sweep(&root, SystemTime::now());
        let folder = root.join(format!("{:032x}", super::unique()));
        let mut files = Vec::new();
        let mut copies = Vec::new();
        let mut entries = Vec::new();
        // packed ones are unpacked first, and held until everything is copied
        let real = packed::open_all(sources, true)
            .into_iter()
            .zip(sources)
            .map(|(real, source)| {
                real.map_err(|e| {
                    format!("Cannot copy {} for the export: {e}", super::name_of(source))
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        for (i, real) in real.iter().enumerate() {
            let source = real.path();
            let size = fs::metadata(source).map_or(0, |m| m.len());
            if let Some(real) = crate::lfs::stand_in(source, size) {
                return Err(format!(
                    "{} is a Git LFS pointer, not the real file ({}). Download it first.",
                    super::name_of(source),
                    crate::format::size_label(real)
                ));
            }
            let (main, mut more) = plan(source, &folder.join(i.to_string()));
            files.push(main);
            entries.extend(
                more.iter()
                    .map(|(from, to)| (real.original(from), to.clone())),
            );
            copies.append(&mut more);
        }
        let needed: u64 = copies
            .iter()
            .map(|(from, _)| fs::metadata(from).map_or(0, |m| m.len()))
            .sum();
        fs::create_dir_all(&folder).map_err(|e| format!("Cannot make a temp folder: {e}"))?;
        let stage = Stage {
            folder,
            files,
            entries,
        };
        let done = free_space(&stage.folder)
            .filter(|free| *free < needed)
            .map_or(Ok(()), |free| {
                Err(format!(
                    "Not enough disk space to export: {} MB needed, {} MB free",
                    (needed >> 20) + 1,
                    free >> 20
                ))
            })
            .and_then(|()| copies.iter().try_for_each(|(from, to)| copy(from, to)));
        match done {
            Ok(()) => Ok(stage),
            Err(e) => {
                stage.remove();
                Err(e)
            }
        }
    }

    pub fn remove(self) {
        let _ = fs::remove_dir_all(self.folder);
    }

    pub fn root(&self) -> &Path {
        &self.folder
    }

    pub fn entries(&self) -> &[(PathBuf, PathBuf)] {
        &self.entries
    }

    /// a copy was rewritten, maybe under a new name: it no longer stands for its original
    pub fn changed(&mut self, copy: &Path, now: PathBuf) {
        self.entries.retain(|(_, c)| c != copy);
        if let Some(file) = self.files.iter_mut().find(|f| *f == copy) {
            *file = now;
        }
    }
}

/// a real copy, never a link: a write through a link would reach the original
fn copy(from: &Path, to: &Path) -> Result<(), String> {
    let fail = |e| format!("Cannot copy {} for the export: {e}", super::name_of(from));
    fs::create_dir_all(to.parent().unwrap_or(to)).map_err(fail)?;
    fs::copy(from, to).map_err(fail)?;
    let mut permissions = fs::metadata(to).map_err(fail)?.permissions();
    if permissions.readonly() {
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        fs::set_permissions(to, permissions).map_err(fail)?;
    }
    Ok(())
}

/// where `source` goes below `folder`, and what has to be copied where
fn plan(source: &Path, folder: &Path) -> (PathBuf, Vec<(PathBuf, PathBuf)>) {
    let name = PathBuf::from(source.file_name().unwrap_or_default());
    // each file with its place as seen from the folder of `source`
    let mut found = vec![(source.to_path_buf(), name)];
    let mut taken = HashSet::from([found[0].1.to_string_lossy().to_lowercase()]);
    let mut next = 0;
    while next < found.len() {
        let (file, place) = found[next].clone();
        next += 1;
        let from = file.parent().unwrap_or(Path::new(""));
        let at = place.parent().unwrap_or(Path::new(""));
        for (to_copy, to) in named_by(&file, from, at) {
            if taken.insert(to.to_string_lossy().to_lowercase()) {
                found.push((to_copy, to));
            }
        }
    }
    // a place like ..\textures\a.png needs as many folders above the file as it climbs,
    // named as the real ones so that a way back down still fits
    let climbs = found.iter().map(|(_, place)| ups(place)).max().unwrap_or(0);
    let mut above: Vec<_> = source
        .parent()
        .into_iter()
        .flat_map(Path::components)
        .filter_map(|c| match c {
            Component::Normal(part) => Some(part),
            _ => None,
        })
        .rev()
        .take(climbs)
        .collect();
    above.resize(climbs, "up".as_ref());
    let base = above
        .iter()
        .rev()
        .fold(folder.to_path_buf(), |p, n| p.join(n));
    let copies = found
        .into_iter()
        .map(|(from, place)| (from, tidy(&base.join(place))))
        .collect::<Vec<_>>();
    (copies[0].1.clone(), copies)
}

/// the existing files that `file` names, each with its place
fn named_by(file: &Path, from: &Path, at: &Path) -> Vec<(PathBuf, PathBuf)> {
    let extension = super::extension(file);
    let mut names = match extension.as_str() {
        "usd" | "usda" | "usdc" => usd_paths(file),
        _ => links::stored(file),
    };
    let stem = file.file_stem().unwrap_or_default().to_string_lossy();
    match extension.as_str() {
        // some exporters leave the mtllib line out
        "obj" => names.push(format!("{stem}.mtl")),
        "fbx" => names.extend(
            fs::read_dir(from.join(format!("{stem}.fbm")))
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|e| Some(format!("{stem}.fbm\\{}", e.file_name().to_str()?))),
        ),
        _ => {}
    }
    let mut found = Vec::new();
    let mut beside = Vec::new();
    for name in names.iter().flat_map(|name| tiles(name)) {
        let path = Path::new(&name);
        let relative = !path.has_root() && !name.contains(':');
        let kept = tidy(&at.join(path));
        if relative && ups(&kept) <= 3 && from.join(path).is_file() {
            found.push((tidy(&from.join(path)), kept));
            continue;
        }
        // importers also look beside the file
        let Some(last) = path.file_name() else {
            continue;
        };
        let there = [from.join(path), from.join(last)]
            .into_iter()
            .find(|p| p.is_file());
        if let Some(there) = there {
            beside.push((tidy(&there), at.join(last)));
        }
    }
    // those with a place of their own go first
    found.append(&mut beside);
    found
}

/// a texture split over tiles is written as one name
fn tiles(name: &str) -> Vec<String> {
    let lower = name.to_ascii_lowercase();
    match lower
        .find("<udim>")
        .map(|i| (i, 6))
        .or_else(|| lower.rfind("1001").map(|i| (i, 4)))
    {
        Some((at, length)) => (1001..1101)
            .map(|tile| format!("{}{tile}{}", &name[..at], &name[at + length..]))
            .collect(),
        None => vec![name.into()],
    }
}

fn ups(path: &Path) -> usize {
    path.components()
        .take_while(|c| *c == Component::ParentDir)
        .count()
}

/// `.` and `..` worked out, a `..` with nothing to take back stays
fn tidy(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir
                if matches!(out.components().next_back(), Some(Component::Normal(_))) =>
            {
                out.pop();
            }
            part => out.push(part),
        }
    }
    out
}

pub(crate) fn free_space(folder: &Path) -> Option<u64> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            folder: *const u16,
            free: *mut u64,
            total: *mut u64,
            all: *mut u64,
        ) -> i32;
    }
    let wide: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0;
    let null = std::ptr::null_mut();
    // SAFETY: a terminated string and a valid place for the one value asked for
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, null, null) };
    (ok != 0).then_some(free)
}

/// removes what earlier exports left behind, only folders named the way `make` names them.
/// a script leaves a file named `keep` where a scene or project still needs the copies
fn sweep(root: &Path, now: SystemTime) {
    for entry in fs::read_dir(root).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let ours = name.to_str().is_some_and(|n| {
            n.len() == 32 && n.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        });
        // the type of a link is not a folder, so a link is never followed
        let old = entry.metadata().is_ok_and(|m| {
            m.is_dir()
                && m.modified()
                    .is_ok_and(|t| now.duration_since(t).is_ok_and(|age| age > KEEP))
        });
        if ours && old && !entry.path().join("keep").exists() {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

// --- usd ---

/// the asset paths in a layer, text or crate. links::stored does not read usd
fn usd_paths(path: &Path) -> Vec<String> {
    let mut bytes = Vec::new();
    let read = File::open(path).and_then(|f| f.take(1 << 30).read_to_end(&mut bytes));
    if read.is_err() {
        return Vec::new();
    }
    let all = if bytes.starts_with(b"PXR-USDC") {
        crate_tokens(&bytes).unwrap_or_default()
    } else {
        // in text every asset path stands between two @
        bytes
            .split(|&b| b == b'@')
            .skip(1)
            .step_by(2)
            .map(|p| String::from_utf8_lossy(p).into_owned())
            .collect()
    };
    let wanted = [
        "usd", "usda", "usdc", "usdz", "png", "jpg", "jpeg", "tga", "bmp", "tif", "tiff", "exr",
        "hdr", "webp", "dds", "tx", "mtlx",
    ];
    all.into_iter()
        .filter(|name| wanted.contains(&super::extension(Path::new(name)).as_str()))
        .map(|name| name.replace('/', "\\"))
        .collect()
}

/// the string table of a binary layer, where its paths are
fn crate_tokens(bytes: &[u8]) -> Option<Vec<String>> {
    let number = |at: usize| {
        let eight = bytes.get(at..at.checked_add(8)?)?;
        usize::try_from(u64::from_le_bytes(eight.try_into().ok()?)).ok()
    };
    // the table of contents: a count, then name, start and size of each section
    let contents = number(16)?;
    let section = (0..number(contents)?.min(64))
        .map(|i| contents + 8 + i * 32)
        .find(|at| bytes.get(*at..*at + 7) == Some(b"TOKENS\0"))?;
    let start = number(section + 16)?;
    let length = number(start + 8)?;
    let text = if bytes.get(9)? < &4 {
        bytes.get(start + 16..)?.get(..length)?.to_vec()
    } else {
        // compressed: a byte that counts chunks (0 is one block), then lz4
        let packed = bytes.get(start + 24..)?.get(..number(start + 16)?)?;
        let (&chunks, mut rest) = packed.split_first()?;
        let mut out = Vec::new();
        if chunks == 0 {
            lz4(rest, &mut out, length)?;
        }
        for _ in 0..chunks {
            let size = u32::from_le_bytes(rest.get(..4)?.try_into().ok()?) as usize;
            lz4(rest.get(4..)?.get(..size)?, &mut out, length)?;
            rest = &rest[4 + size..];
        }
        out
    };
    Some(
        text.split(|&b| b == 0)
            .map(|t| String::from_utf8_lossy(t).into_owned())
            .collect(),
    )
}

/// one lz4 block appended to `out`, which never grows beyond `most`
fn lz4(mut data: &[u8], out: &mut Vec<u8>, most: usize) -> Option<()> {
    fn length(data: &mut &[u8], start: u8) -> Option<usize> {
        let mut length = usize::from(start);
        if start == 15 {
            loop {
                let (&more, rest) = data.split_first()?;
                *data = rest;
                length += usize::from(more);
                if more != 255 {
                    break;
                }
            }
        }
        Some(length)
    }
    while let Some((&token, rest)) = data.split_first() {
        data = rest;
        let literals = length(&mut data, token >> 4)?;
        out.extend_from_slice(data.get(..literals)?);
        data = &data[literals..];
        // the last sequence has literals only
        if data.is_empty() {
            break;
        }
        let back = usize::from(u16::from_le_bytes(data.get(..2)?.try_into().ok()?));
        data = &data[2..];
        let copy = length(&mut data, token & 15)? + 4;
        let from = out.len().checked_sub(back).filter(|_| back > 0)?;
        if out.len() + copy > most {
            return None;
        }
        for i in from..from + copy {
            out.push(out[i]);
        }
    }
    (out.len() <= most).then_some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layers_name_their_files() {
        let folder =
            std::env::temp_dir().join(format!("yoink-test-usd-{:x}", super::super::unique()));
        fs::create_dir_all(&folder).unwrap();
        let text = folder.join("a.usda");
        fs::write(
            &text,
            "#usda 1.0\nasset x = @./tex/a.png@\nrel = @b.usdc@ </c>\n",
        )
        .unwrap();
        assert_eq!(usd_paths(&text), [r".\tex\a.png", "b.usdc"]);
        // 4 literals, then 8 bytes from 4 back, then 1 literal
        let mut out = Vec::new();
        lz4(b"\x44abcd\x04\x00\x10e", &mut out, 100).unwrap();
        assert_eq!(out, b"abcdabcdabcde");
        assert!(lz4(b"\x44abcd\x09\x00", &mut Vec::new(), 100).is_none());
    }

    #[test]
    fn only_old_folders_of_ours_are_swept() {
        let root =
            std::env::temp_dir().join(format!("yoink-test-sweep-{:x}", super::super::unique()));
        let ours = root.join(format!("{:032x}", 1));
        let other = root.join("keep me");
        fs::create_dir_all(&ours).unwrap();
        fs::create_dir_all(&other).unwrap();
        sweep(&root, SystemTime::now());
        assert!(ours.is_dir());
        sweep(&root, SystemTime::now() + KEEP * 2);
        assert!(!ours.exists() && other.is_dir());
    }

    #[test]
    fn a_kept_folder_is_never_swept() {
        let root =
            std::env::temp_dir().join(format!("yoink-test-keep-{:x}", super::super::unique()));
        let ours = root.join(format!("{:032x}", 1));
        fs::create_dir_all(&ours).unwrap();
        fs::write(ours.join("keep"), "").unwrap();
        sweep(&root, SystemTime::now() + KEEP * 2);
        assert!(ours.is_dir());
        fs::remove_dir_all(root).unwrap();
    }
}
