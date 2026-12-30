//! unreal packages for `stage`: they keep their place under /Game, because they refer to each
//! other by it, and bring the packages they need. the script only reads them where they are

use std::collections::{HashSet, VecDeque};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::{packed, unreal};

#[derive(Serialize)]
struct Entry {
    name: String,
    file: PathBuf,
    engine: Option<String>,
}

#[derive(Serialize)]
pub(super) struct Picked {
    #[serde(flatten)]
    package: Entry,
    needs: Vec<Entry>,
    missing: Vec<String>,
}

#[derive(Default)]
pub(super) struct Found {
    pub packages: Vec<Picked>,
    /// file name and why
    pub refused: Vec<[String; 2]>,
}

pub(super) fn find(files: &[PathBuf]) -> Found {
    let mut found = Found::default();
    for file in files.iter().filter(|f| super::extension(f) == "uasset") {
        match pick(file) {
            Ok(picked) => found.packages.push(picked),
            Err(why) => found.refused.push([super::name_of(file), why]),
        }
    }
    found
}

fn pick(file: &Path) -> Result<Picked, String> {
    if !file.is_file() && packed::exists(file) {
        return Err("is in an archive, copy it out in Yoink first".into());
    }
    // the editor has another current folder
    let file = std::path::absolute(file).map_err(|e| e.to_string())?;
    let package = read_whole(&file)?;
    let mut wanted: VecDeque<String> = package.depends.into_iter().chain(package.soft).collect();
    let root = root_of(&file, &wanted);
    let name = match root.and_then(|root| file.strip_prefix(root).ok()) {
        Some(inside) => {
            let inside = inside.with_extension("");
            format!("/Game/{}", inside.to_string_lossy().replace('\\', "/"))
        }
        None => {
            let stem = file.file_stem().unwrap_or_default().to_string_lossy();
            format!("/Game/Yoink/{stem}")
        }
    };
    // unreal names ignore capitals
    let mut seen = HashSet::from([name.to_lowercase()]);
    let (mut needs, mut missing) = (Vec::new(), Vec::new());
    while let Some(need) = wanted.pop_front() {
        if !seen.insert(need.to_lowercase()) {
            continue;
        }
        let read = match root {
            Some(root) => on_disk(root, &need),
            None => beside(&file, &need),
        };
        let read = read.and_then(|file| Some((read_whole(&file).ok()?, file)));
        match read {
            Some((package, file)) => {
                wanted.extend(package.depends.into_iter().chain(package.soft));
                needs.push(Entry {
                    name: need,
                    file,
                    engine: package.engine,
                });
            }
            None => missing.push(need),
        }
    }
    let package = Entry {
        name,
        file,
        engine: package.engine,
    };
    Ok(Picked {
        package,
        needs,
        missing,
    })
}

/// unreal keeps a package without its end mark open until it is closed, so it must not get one
fn read_whole(file: &Path) -> Result<unreal::Package, String> {
    let package = unreal::read(file)?;
    let mut end = [0; 4];
    File::open(file)
        .and_then(|mut f| {
            f.seek(SeekFrom::End(-4))?;
            f.read_exact(&mut end)
        })
        .map_err(|e| e.to_string())?;
    if u32::from_le_bytes(end) != 0x9E2A_83C1 {
        return Err("damaged package, its end is missing".into());
    }
    Ok(package)
}

/// the folder that stands for /Game: the Content one, or else one where a needed package is
fn root_of<'a>(file: &'a Path, needs: &VecDeque<String>) -> Option<&'a Path> {
    let above = || file.ancestors().skip(1);
    above()
        .find(|f| {
            f.file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("content"))
        })
        .or_else(|| above().find(|root| needs.iter().any(|n| on_disk(root, n).is_some())))
}

/// loose files are often kept in one folder, without the folders of their project
fn beside(file: &Path, name: &str) -> Option<PathBuf> {
    let last = name.strip_prefix("/Game/")?.rsplit('/').next()?;
    on_disk(file.parent()?, &format!("/Game/{last}"))
}

/// the file of "/Game/A/B" under `root`
fn on_disk(root: &Path, name: &str) -> Option<PathBuf> {
    let inside = name.strip_prefix("/Game/")?;
    // the name comes from a file anyone may have made, it must not lead elsewhere.
    // windows drops trailing dots and spaces, so no part may end in one
    let odd = |p: &str| p.is_empty() || p.ends_with(['.', ' ']);
    if inside.contains([':', '\\']) || inside.split('/').any(odd) {
        return None;
    }
    let mut file = root.to_path_buf();
    file.extend(inside.split('/'));
    file.as_mut_os_string().push(".uasset");
    file.is_file().then_some(file)
}
