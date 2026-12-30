//! smart stacks: the versions, lods and texture sizes of one asset, shown as one

use std::cmp::Reverse;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::iter::Peekable;
use std::sync::Arc;

use crate::library::{File, Hits, Kind, Library};
use crate::materials::{resolution, words};

#[derive(Clone)]
pub struct Stack {
    /// the front one first
    pub files: Vec<Arc<File>>,
    /// the same from one search to the next
    pub key: u64,
    /// where the front one is while every stack is closed
    pub at: usize,
    // what tells the files apart
    noun: &'static str,
}

impl Stack {
    pub fn label(&self) -> String {
        format!("{} {}", self.files.len(), self.noun)
    }
}

#[derive(Clone, Default)]
pub struct Stacks {
    // in the order of `at`
    list: Vec<Stack>,
    // by where a file is in memory
    of: HashMap<usize, usize>,
}

impl Stacks {
    pub fn get(&self, file: &Arc<File>) -> Option<&Stack> {
        let at = self.of.get(&(Arc::as_ptr(file) as usize))?;
        Some(&self.list[*at])
    }

    pub fn iter(&self) -> std::slice::Iter<'_, Stack> {
        self.list.iter()
    }
}

#[derive(Clone, Copy, Default)]
struct Marks {
    version: (u32, u32),
    lod: u32,
    size: u32,
}

/// leaves only the front file of each stack in the hits, where its first file was
pub fn stack(hits: &mut Hits, lib: &Library) {
    let files = &hits.files;
    let mut groups: HashMap<u64, Vec<(usize, Marks)>> = HashMap::new();
    let mut marked = vec![false; files.len()];
    // only files next to a marked one can join it without a mark
    let mut folders = HashSet::new();
    for (i, file) in files.iter().enumerate() {
        if may_have_marks(file.name())
            && let (key, Some(marks)) = read(file, lib)
        {
            groups.entry(key).or_default().push((i, marks));
            folders.insert(folder(file));
            marked[i] = true;
        }
    }
    if groups.is_empty() {
        return;
    }
    let mut last = ("", false);
    for (i, file) in files.iter().enumerate() {
        let folder = folder(file);
        if folder != last.0 {
            last = (folder, folders.contains(folder));
        }
        if last.1
            && !marked[i]
            && let Some(group) = groups.get_mut(&read(file, lib).0)
        {
            group.push((i, Marks::default()));
        }
    }

    let mut owner = vec![None; files.len()];
    let mut found = Vec::new();
    for (key, mut group) in groups {
        if group.len() < 2 {
            continue;
        }
        group.sort_by_key(|&(i, m)| {
            let file = &files[i];
            let order = (Reverse(m.version), m.lod, Reverse(m.size));
            (file.missing, order, &file.path)
        });
        for &(i, _) in &group {
            owner[i] = Some(found.len());
        }
        found.push(Some((key, group)));
    }
    if found.is_empty() {
        return;
    }

    let mut closed = Vec::new();
    let mut stacks = Stacks::default();
    for (file, owner) in files.iter().zip(owner) {
        let Some(owner) = owner else {
            closed.push(file.clone());
            continue;
        };
        // taken by the first of its files
        let Some((key, group)) = found[owner].take() else {
            continue;
        };
        let first = group[0].1;
        let differ = [
            (
                group.iter().any(|g| g.1.version != first.version),
                "versions",
            ),
            (group.iter().any(|g| g.1.lod != first.lod), "LODs"),
            (group.iter().any(|g| g.1.size != first.size), "sizes"),
        ];
        let mut differ = differ.iter().filter(|d| d.0);
        let noun = match (differ.next(), differ.next()) {
            (Some(&(_, noun)), None) => noun,
            _ => "files",
        };
        let members: Vec<Arc<File>> = group.iter().map(|&(i, _)| files[i].clone()).collect();
        for member in &members {
            let member = Arc::as_ptr(member) as usize;
            stacks.of.insert(member, stacks.list.len());
        }
        let at = closed.len();
        closed.push(members[0].clone());
        stacks.list.push(Stack {
            files: members,
            key,
            at,
            noun,
        });
    }
    hits.files = closed;
    hits.stacks = stacks;
}

// a quick look that spares most numbered files the full one
fn may_have_marks(name: &str) -> bool {
    let bytes = name.as_bytes();
    let mut at = 0;
    while let Some(skip) = bytes[at..].iter().position(u8::is_ascii_digit) {
        let start = at + skip;
        let len = bytes[start..].iter().position(|b| !b.is_ascii_digit());
        at = len.map_or(bytes.len(), |len| start + len);
        // the last letter of v, ver, version or lod
        let before = name[..start].trim_end_matches(['_', '-', ' ', '.']);
        if before.ends_with(['v', 'V', 'r', 'R', 'n', 'N', 'd', 'D'])
            || matches!(bytes.get(at), Some(b'k' | b'K' | b'x' | b'X'))
            || resolution(&name[start..at]).is_some()
        {
            return true;
        }
    }
    false
}

fn folder(file: &File) -> &str {
    &file.path[..file.path.len() - file.name().len()]
}

// the key of a file's name without its marks, and the marks if it has any
fn read(file: &File, lib: &Library) -> (u64, Option<Marks>) {
    let name = file.name();
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    let mut key = DefaultHasher::new();
    folder(file).hash(&mut key);
    file.extension().hash(&mut key);
    let mut marks: Option<Marks> = None;
    let mut words = words(stem).into_iter().peekable();
    while let Some((at, word)) = words.next() {
        let version = tagged(word, &mut words, 4, &["version", "ver"])
            .or_else(|| number(after(word, "v")?, 4));
        if let Some(major) = version {
            // the 2 of v1.2; longer numbers after a dot are frames
            let minor = words
                .next_if(|w| stem[..w.0].ends_with('.') && number(w.1, 2).is_some())
                .and_then(|w| number(w.1, 2));
            marks.get_or_insert_default().version = (major, minor.unwrap_or(0));
        } else if let Some(lod) = tagged(word, &mut words, 2, &["lod"]) {
            marks.get_or_insert_default().lod = lod;
        } else if file.kind == Kind::Texture
            && let Some(size) = size(word, file, folder(file).len() + at, lib)
        {
            let marks = marks.get_or_insert_default();
            marks.size = marks.size.max(size);
        } else {
            for c in word.chars().flat_map(char::to_lowercase) {
                c.hash(&mut key);
            }
            // no char is this, so it ends a word
            u32::MAX.hash(&mut key);
        }
    }
    (key.finish(), marks)
}

// what follows `tag` at the start of a word
fn after<'a>(word: &'a str, tag: &str) -> Option<&'a str> {
    let start = word.get(..tag.len())?;
    start.eq_ignore_ascii_case(tag).then(|| &word[tag.len()..])
}

fn number(digits: &str, most: usize) -> Option<u32> {
    let fits = digits.len() <= most && digits.bytes().all(|b| b.is_ascii_digit());
    digits.parse().ok().filter(|_| fits)
}

// "lod1", or "lod" and then a word of digits, which is taken from the rest
fn tagged<'a>(
    word: &str,
    rest: &mut Peekable<impl Iterator<Item = (usize, &'a str)>>,
    most: usize,
    tags: &[&str],
) -> Option<u32> {
    tags.iter().find_map(|tag| match after(word, tag)? {
        "" => {
            let next = rest.next_if(|w| number(w.1, most).is_some())?;
            number(next.1, most)
        }
        digits => number(digits, most),
    })
}

// the pixels a word of a texture's name stands for, `start` being where it is in the path
fn size(word: &str, file: &File, start: usize, lib: &Library) -> Option<u32> {
    if let Some((w, h)) = word.split_once(['x', 'X']) {
        // smaller ones are lumber and the like, such as 2x4
        let side = |s| number(s, 5).filter(|n| *n >= 64);
        return Some(side(w)?.max(side(h)?));
    }
    let size = resolution(word)?;
    if word.ends_with(['k', 'K']) {
        return Some(size);
    }
    // a bare number with a neighbour is a frame of a sequence
    let frame = [size - 1, size + 1].iter().any(|n| {
        let (before, rest) = file.path.split_at(start);
        let other = format!("{before}{n}{}", &rest[word.len()..]);
        lib.files.binary_search_by(|f| f.path.cmp(&other)).is_ok()
    });
    (!word.starts_with('0') && !frame).then_some(size)
}

#[cfg(test)]
mod tests {
    use super::*;

    // the front name and label of each stack, and how many tiles are left
    fn stacked(names: &[&str]) -> (Vec<(String, String)>, usize) {
        let mut files: Vec<Arc<File>> = names
            .iter()
            .map(|n| Arc::new(File::new(format!(r"D:\lib\{n}"), 1, 0)))
            .collect();
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let lib = Library::new(vec![r"D:\lib".into()], files.clone());
        let mut hits = Hits {
            files,
            ..Hits::default()
        };
        stack(&mut hits, &lib);
        let mut found: Vec<_> = hits
            .stacks
            .iter()
            .map(|s| {
                assert!(Arc::ptr_eq(&hits.files[s.at], &s.files[0]));
                (s.files[0].name().to_owned(), s.label())
            })
            .collect();
        found.sort();
        (found, hits.files.len())
    }

    fn one(names: &[&str]) -> (String, String) {
        let (mut found, left) = stacked(names);
        assert_eq!((found.len(), left), (1, 1), "{names:?} {found:?}");
        found.remove(0)
    }

    fn none(names: &[&str]) {
        assert_eq!(stacked(names), (Vec::new(), names.len()), "{names:?}");
    }

    fn check(names: &[&str], front: &str, label: &str) {
        assert_eq!(
            one(names),
            (front.to_owned(), label.to_owned()),
            "{names:?}"
        );
    }

    #[test]
    fn versions() {
        check(
            &["rock_v1.fbx", "rock_V003.fbx", "rock_ver2.fbx"],
            "rock_V003.fbx",
            "3 versions",
        );
        check(
            &["rock version 2.fbx", "rock_ver_10.fbx"],
            "rock_ver_10.fbx",
            "2 versions",
        );
        check(
            &["rock_v1.2.fbx", "rock_v1.10.fbx", "rock_v1.fbx"],
            "rock_v1.10.fbx",
            "3 versions",
        );
        check(&["Rock.fbx", "rock_v2.fbx"], "rock_v2.fbx", "2 versions");
        check(&["v2_rock.fbx", "v1_rock.fbx"], "v2_rock.fbx", "2 versions");
    }

    #[test]
    fn lods() {
        check(
            &["rock_LOD2.fbx", "rock_LOD0.fbx", "rock_lod_1.fbx"],
            "rock_LOD0.fbx",
            "3 LODs",
        );
        check(&["rockLOD1.fbx", "rock.fbx"], "rock.fbx", "2 LODs");
        // nothing but marks
        check(&["LOD0.fbx", "LOD1.fbx"], "LOD0.fbx", "2 LODs");
    }

    #[test]
    fn texture_sizes() {
        check(
            &["rock_1k_diff.png", "rock_4K_diff.png", "rock_2048_diff.png"],
            "rock_4K_diff.png",
            "3 sizes",
        );
        check(
            &["rock_1024x1024.png", "rock_2048x1024.png", "rock.png"],
            "rock_2048x1024.png",
            "3 sizes",
        );
        check(&["1024.png", "2048.png"], "2048.png", "2 sizes");
        // only textures have sizes
        none(&["rock_1k.fbx", "rock_2k.fbx"]);
        none(&["board_2x4.png", "board_2x8.png"]);
        none(&["rock_0512.png", "rock.png"]);
    }

    #[test]
    fn more_than_one_thing_differs() {
        check(
            &[
                "rock_v1_LOD0.fbx",
                "rock_v2_LOD1.fbx",
                "rock_v2_LOD0.fbx",
                "rock.fbx",
            ],
            "rock_v2_LOD0.fbx",
            "4 files",
        );
    }

    #[test]
    fn numbers_and_frames_are_not_stacks() {
        none(&["rock_01.fbx", "rock_02.fbx"]);
        none(&["seq_1023.png", "seq_1024.png", "seq_1025.png"]);
        none(&["shot_0256.exr", "shot_0257.exr"]);
        none(&["shot_v1.0001.exr", "shot_v1.0002.exr"]);
        none(&["vase2.fbx", "vase3.fbx"]);
        none(&["ver_a.fbx", "ver_b.fbx"]);
    }

    #[test]
    fn other_folders_and_extensions_stay_apart() {
        none(&[r"a\rock_v1.fbx", r"b\rock_v2.fbx"]);
        none(&["rock_v1.fbx", "rock_v2.obj"]);
        none(&[r"a\rock_v1.fbx", r"b\rock.fbx"]);
        none(&["rock_v1.fbx", "stone_v2.fbx"]);
        none(&["rock_v1.fbx"]);
    }

    #[test]
    fn a_stack_takes_the_place_of_its_first_file() {
        let names = ["a.fbx", "b_v1.fbx", "c.fbx", "b_v2.fbx", "d.fbx"];
        let files: Vec<Arc<File>> = names
            .iter()
            .map(|n| Arc::new(File::new(format!(r"D:\lib\{n}"), 1, 0)))
            .collect();
        let mut hits = Hits {
            files,
            ..Hits::default()
        };
        // no sizes to look up
        stack(&mut hits, &Library::default());
        let left: Vec<&str> = hits.files.iter().map(|f| f.name()).collect();
        assert_eq!(left, ["a.fbx", "b_v2.fbx", "c.fbx", "d.fbx"]);
    }
}
