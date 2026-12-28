use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use memchr::memmem::Finder;

use crate::indexer::Tag;
use crate::unreal;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Kind {
    Model,
    Texture,
    Audio,
    Video,
    Work,
    Engine,
    Material,
    Document,
    Archive,
    Code,
    Other,
}

pub const KINDS: usize = Kind::Other as usize + 1;

impl Kind {
    pub fn of(name: &str) -> Kind {
        let Some((_, ext)) = name.rsplit_once('.') else {
            return Kind::Other;
        };
        let ext = ext.to_ascii_lowercase();
        if ext == "sc" && name.to_ascii_lowercase().ends_with(".bgeo.sc") {
            return Kind::Model;
        }
        match ext.as_str() {
            "obj" | "fbx" | "gltf" | "glb" | "stl" | "ply" | "usd" | "usda" | "usdc" | "usdz"
            | "abc" | "dae" | "3ds" | "x3d" | "lwo" | "vox" | "stp" | "step" | "iges" | "geo"
            | "bgeo" => Kind::Model,
            "png" | "jpg" | "jpeg" | "tga" | "bmp" | "tif" | "tiff" | "gif" | "webp" | "dds"
            | "ktx" | "ktx2" | "hdr" | "exr" | "psd" | "psb" | "kra" | "xcf" | "svg" | "tx"
            | "tex" => Kind::Texture,
            "wav" | "mp3" | "ogg" | "flac" | "aac" | "m4a" | "aif" | "aiff" | "wma" | "mid" => {
                Kind::Audio
            }
            "mp4" | "mov" | "avi" | "mkv" | "webm" | "wmv" | "m4v" => Kind::Video,
            "blend" | "blend1" | "ma" | "mb" | "max" | "hip" | "hiplc" | "hipnc" | "hda"
            | "hdalc" | "hdanc" | "otl" | "c4d" | "lxo" | "ztl" | "zpr" | "spp" | "sbs" | "aep"
            | "nk" => Kind::Work,
            "uasset" | "umap" | "uexp" | "ubulk" | "upk" | "uproject" | "unitypackage"
            | "unity" | "prefab" | "tscn" | "rbxl" | "rbxm" | "pak" => Kind::Engine,
            "mtl" | "mat" | "mtlx" | "sbsar" | "spsm" | "spmsk" | "sppr" | "mdl" | "vrmat" => {
                Kind::Material
            }
            "txt" | "md" | "pdf" | "doc" | "docx" | "rtf" | "odt" | "xls" | "xlsx" | "csv"
            | "ppt" | "pptx" | "htm" | "html" | "url" => Kind::Document,
            "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" => Kind::Archive,
            "py" | "pyc" | "pyd" | "h" | "hpp" | "c" | "cpp" | "cc" | "cs" | "rs" | "js" | "ts"
            | "lua" | "java" | "class" | "jar" | "hlsl" | "glsl" | "shader" | "usf" | "ush"
            | "dll" | "exe" | "so" | "dylib" | "sys" | "pdb" | "lib" | "a" | "o" | "exp"
            | "ilk" | "pch" | "wasm" => Kind::Code,
            _ => Kind::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::Model => "Model",
            Kind::Texture => "Texture",
            Kind::Audio => "Audio",
            Kind::Video => "Video",
            Kind::Work => "Work file",
            Kind::Engine => "Engine file",
            Kind::Material => "Material",
            Kind::Document => "Document",
            Kind::Archive => "Archive",
            Kind::Code => "Code",
            Kind::Other => "Other",
        }
    }
}

#[derive(Debug)]
pub struct File {
    pub path: String,
    pub size: u64,
    /// seconds since the unix epoch
    pub modified: i64,
    pub kind: Kind,
    /// a collection member that is not in the library
    pub missing: bool,
    /// of an unreal package, as unreal names it; none until it has been read
    pub class: Option<String>,
    /// the class in plain words, as it is searched
    words: String,
    lower: String,
    // lowercasing can change byte lengths, so each string has its own offset
    name: usize,
    lower_name: usize,
}

impl File {
    pub fn new(path: String, size: u64, modified: i64) -> File {
        let lower = path.to_lowercase();
        let name = path.rfind('\\').map_or(0, |i| i + 1);
        let lower_name = lower.rfind('\\').map_or(0, |i| i + 1);
        let kind = Kind::of(&path[name..]);
        File {
            path,
            size,
            modified,
            kind,
            missing: false,
            class: None,
            words: String::new(),
            lower,
            name,
            lower_name,
        }
    }

    /// what an unreal package holds decides its kind
    pub fn set_class(&mut self, class: String) {
        self.kind = unreal::kind(&class);
        self.words = unreal::class_name(&class).to_lowercase();
        self.class = Some(class);
    }

    pub fn name(&self) -> &str {
        &self.path[self.name..]
    }

    /// lowercase, empty without one
    pub fn extension(&self) -> &str {
        let name = &self.lower[self.lower_name..];
        name.rsplit_once('.').map_or("", |(_, ext)| ext)
    }
}

#[derive(Clone, Default)]
pub struct Library {
    pub roots: Vec<String>,
    /// sorted by path
    pub files: Vec<Arc<File>>,
    /// sorted: the roots and every folder below them that holds files at any depth
    pub dirs: Vec<String>,
    /// sorted: roots that cannot be read now, their files are kept
    pub offline: Vec<String>,
    /// files below each folder of `dirs`
    pub counts: HashMap<String, FolderCount>,
    /// whether any file is of each kind, indexed by `Kind as usize`
    pub present: [bool; KINDS],
}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct FolderCount {
    pub all: u32,
    /// how many of them are code files
    pub code: u32,
}

impl FolderCount {
    pub fn shown(self, show_code: bool) -> u32 {
        if show_code {
            self.all
        } else {
            self.all - self.code
        }
    }
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Query {
    pub text: String,
    pub folder: Option<String>,
    /// paths of a collection
    #[serde(skip)]
    pub only: Option<Arc<BTreeSet<String>>>,
    /// empty means all
    pub kinds: Vec<Kind>,
    /// lowercase without the dot, empty means all
    pub extensions: Vec<String>,
    pub show_code: bool,
    /// all tags there are, so the text can find them
    #[serde(skip)]
    pub tags: Vec<Tag>,
    /// names of chosen tags, a file needs all of them
    pub tagged: Vec<String>,
    pub sort: Sort,
    /// lowercase extensions without the dot that are left out of results and counts
    #[serde(skip)]
    pub hidden_extensions: Vec<String>,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Sort {
    pub by: SortBy,
    pub descending: bool,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum SortBy {
    /// files with all words in the name first, then by path
    #[default]
    Relevance,
    Name,
    /// kind, then extension, then name
    Type,
    Extension,
    Size,
    Modified,
}

#[derive(Clone, Default)]
pub struct Hits {
    pub files: Vec<Arc<File>>,
    /// matches per kind, ignoring the kinds filter
    pub counts: HashMap<Kind, usize>,
    /// matches per extension, ignoring the extensions filter, sorted by name
    pub extensions: Vec<(String, usize)>,
}

/// one condition of a search: the text in the path, or a tag on the file
struct Word<'a> {
    text: Option<Finder<'a>>,
    /// which of the searched files have such a tag, empty if no tag does
    tagged: Vec<bool>,
}

enum Extension<'a> {
    Is(&'a str),
    /// no file has exactly this one, probably still being typed
    Starts(&'a str),
}

impl Library {
    pub fn new(roots: Vec<String>, files: Vec<Arc<File>>) -> Library {
        let mut counts: HashMap<&str, FolderCount> = roots
            .iter()
            .map(|r| (r.as_str(), FolderCount::default()))
            .collect();
        let mut present = [false; KINDS];
        for file in &files {
            present[file.kind as usize] = true;
            // "Engine files" lists every unreal package, whatever it holds
            present[Kind::Engine as usize] |= file.class.is_some();
            let folder = parent(&file.path);
            if !counts.contains_key(folder) {
                let mut new = folder;
                // a known folder means its parents are known too
                while !counts.contains_key(new) && roots.iter().any(|r| is_below(new, r)) {
                    counts.insert(new, FolderCount::default());
                    new = parent(new);
                }
            }
            if let Some(count) = counts.get_mut(folder) {
                count.all += 1;
                count.code += u32::from(file.kind == Kind::Code);
            }
        }
        let mut dirs: Vec<&str> = counts.keys().copied().collect();
        dirs.sort_unstable();
        // sorted by path, so backwards every folder is done before its parent takes it
        for dir in dirs.iter().rev() {
            if !roots.iter().any(|r| r == dir) {
                let below = counts[dir];
                if let Some(count) = counts.get_mut(parent(dir)) {
                    count.all += below.all;
                    count.code += below.code;
                }
            }
        }
        let dirs = dirs.into_iter().map(str::to_owned).collect();
        let counts = counts.into_iter().map(|(k, n)| (k.to_owned(), n)).collect();
        Library {
            roots,
            files,
            dirs,
            offline: Vec::new(),
            counts,
            present,
        }
    }

    /// every word must be in the path or in a tag of the file, or for a #word
    /// start one of its tags. of the words that name an extension, like .fbx or
    /// ext:fbx, one is enough
    pub fn search(&self, q: &Query) -> Hits {
        let members;
        let mut files = self.files.as_slice();
        if let Some(only) = &q.only {
            members = self.members(only);
            files = &members;
        }
        if let Some(folder) = &q.folder {
            let prefix = prefix(folder);
            let start = files.partition_point(|f| f.path < prefix);
            files = &files[start..];
            files = &files[..files.partition_point(|f| f.path.starts_with(&prefix))];
        }

        let tags: Vec<(String, &Tag)> = q.tags.iter().map(|t| (t.name.to_lowercase(), t)).collect();
        let tagged = |wanted: &dyn Fn(&str) -> bool| {
            let mut marks = Vec::new();
            for (_, tag) in tags.iter().filter(|(name, _)| wanted(name)) {
                marks.resize(files.len(), false);
                let mut at = 0;
                for path in tag.files.iter() {
                    at = seek(files, at, path);
                    if files.get(at).is_some_and(|f| f.path == *path) {
                        marks[at] = true;
                    }
                }
            }
            marks
        };
        let text = q.text.to_lowercase();
        let (extensions, plain) = self.typed_extensions(&text);
        let typed = plain.into_iter().map(|w| match w.strip_prefix('#') {
            Some(start) => Word {
                text: None,
                tagged: tagged(&|name| name.starts_with(start)),
            },
            None => Word {
                // prepared once, str::contains would set up its search again for every file
                text: Some(Finder::new(w)),
                tagged: tagged(&|name| name.contains(w)),
            },
        });
        let chosen = q.tagged.iter().map(|chosen| {
            let chosen = chosen.to_lowercase();
            Word {
                text: None,
                tagged: tagged(&|name| name == chosen),
            }
        });
        let words: Vec<Word> = typed.chain(chosen).collect();

        let found =
            |finder: &Option<Finder>, s: &str| Some(finder.as_ref()?.find(s.as_bytes()).is_some());
        let relevance = q.sort.by == SortBy::Relevance;
        let mut first = Vec::new();
        let mut rest = Vec::new();
        // indexed by kind, much cheaper than a map lookup per file
        let mut counts = [(Kind::Other, 0); KINDS];
        let mut per_extension: HashMap<&str, usize> = HashMap::new();
        for (i, file) in files.iter().enumerate() {
            let matches = |w: &Word| {
                found(&w.text, &file.lower) == Some(true)
                    || (!file.words.is_empty() && found(&w.text, &file.words) == Some(true))
                    || w.tagged.get(i) == Some(&true)
            };
            if !q.show_code && file.kind == Kind::Code {
                continue;
            }
            let extension = file.extension();
            if q.hidden_extensions.iter().any(|h| h == extension) {
                continue;
            }
            let typed = |e: &Extension| match e {
                Extension::Is(e) => extension == *e,
                Extension::Starts(start) => extension.starts_with(start),
            };
            if !(extensions.is_empty() || extensions.iter().any(typed))
                || !words.iter().all(matches)
            {
                continue;
            }
            // an unreal package is also an engine file
            let engine = file.kind != Kind::Engine && file.class.is_some();
            let kind = q.kinds.is_empty()
                || q.kinds.contains(&file.kind)
                || (engine && q.kinds.contains(&Kind::Engine));
            if kind && !extension.is_empty() {
                *per_extension.entry(extension).or_default() += 1;
            }
            if !q.extensions.is_empty() && !q.extensions.iter().any(|e| e == extension) {
                continue;
            }
            let count = &mut counts[file.kind as usize];
            *count = (file.kind, count.1 + 1);
            if engine {
                let count = &mut counts[Kind::Engine as usize];
                *count = (Kind::Engine, count.1 + 1);
            }
            if !kind {
                continue;
            }
            let name = &file.lower[file.lower_name..];
            if !relevance || words.iter().all(|w| found(&w.text, name) != Some(false)) {
                first.push(file.clone());
            } else {
                rest.push(file.clone());
            }
        }
        first.append(&mut rest);
        match q.sort.by {
            SortBy::Relevance => {}
            SortBy::Name => first = sorted(&first, |_| ()),
            SortBy::Type => first = sorted(&first, |f| (f.kind as u8, f.extension())),
            SortBy::Extension => first = sorted(&first, |f| f.extension()),
            SortBy::Size => first = sorted(&first, |f| f.size),
            SortBy::Modified => first = sorted(&first, |f| f.modified),
        }
        if q.sort.descending {
            first.reverse();
        }
        let mut extensions: Vec<_> = per_extension
            .into_iter()
            .map(|(e, n)| (e.to_owned(), n))
            .collect();
        extensions.sort_unstable();
        Hits {
            files: first,
            counts: counts.into_iter().filter(|c| c.1 > 0).collect(),
            extensions,
        }
    }

    /// splits the typed words into those that name an extension and the others
    fn typed_extensions<'a>(&self, text: &'a str) -> (Vec<Extension<'a>>, Vec<&'a str>) {
        let mut extensions = Vec::new();
        let mut others = Vec::new();
        for word in text.split_whitespace() {
            let named = word.strip_prefix("ext:");
            let name = match named {
                Some(name) => name.trim_start_matches('.'),
                None => word.strip_prefix('.').unwrap_or(""),
            };
            let any =
                |wanted: &dyn Fn(&str) -> bool| self.files.iter().any(|f| wanted(f.extension()));
            if name.is_empty() {
                // "ext:" is still being typed, a lone dot is text
                if named.is_none() {
                    others.push(word);
                }
            } else if any(&|e| e == name) {
                extensions.push(Extension::Is(name));
            } else if named.is_some() || any(&|e| e.starts_with(name)) {
                extensions.push(Extension::Starts(name));
            } else {
                others.push(word);
            }
        }
        (extensions, others)
    }

    /// the files of a collection, sorted by path, with a stand-in for each missing one
    fn members(&self, only: &BTreeSet<String>) -> Vec<Arc<File>> {
        let mut at = 0;
        only.iter()
            .map(|path| {
                at = seek(&self.files, at, path);
                match self.files.get(at) {
                    Some(file) if file.path == *path => file.clone(),
                    _ => {
                        let mut file = File::new(path.clone(), 0, 0);
                        file.missing = true;
                        Arc::new(file)
                    }
                }
            })
            .collect()
    }
}

/// the first index from `at` whose path is not before `path`; both lists are sorted
/// by path, so walking one along the other this way looks at few files
fn seek(files: &[Arc<File>], at: usize, path: &str) -> usize {
    let mut step = 1;
    while files.get(at + step).is_some_and(|f| *f.path < *path) {
        step *= 2;
    }
    let end = files.len().min(at + step + 1);
    at + files[at..end].partition_point(|f| *f.path < *path)
}

/// by `key`, then names in natural order ignoring case, then paths
fn sorted<'a, K: Ord>(files: &'a [Arc<File>], key: impl Fn(&'a File) -> K) -> Vec<Arc<File>> {
    // the start of the name sits next to the key, so most comparisons read no further
    let mut keyed: Vec<_> = files
        .iter()
        .map(|f| ((key(f), name_start(&f.lower[f.lower_name..])), f))
        .collect();
    keyed.sort_unstable_by(|(a, x), (b, y)| {
        a.cmp(b)
            .then_with(|| {
                let name = |f: &'a File| &f.lower.as_bytes()[f.lower_name..];
                natural(name(x), name(y))
            })
            .then_with(|| x.path.cmp(&y.path))
    });
    keyed.into_iter().map(|(_, f)| f.clone()).collect()
}

/// 32 bytes whose order agrees with `natural`: a number is written as a digit, its
/// length and then itself
fn name_start(name: &str) -> [u128; 2] {
    let mut out = [0u8; 32];
    let mut to = out.iter_mut();
    let mut rest = name.as_bytes();
    while let Some(&c) = rest.first() {
        if to.len() == 0 {
            break;
        }
        if c.is_ascii_digit() {
            let end = rest.iter().position(|c| !c.is_ascii_digit());
            let (mut number, after) = rest.split_at(end.unwrap_or(rest.len()));
            while let [b'0', tail @ ..] = number {
                number = tail;
            }
            let head = [b'0', number.len().min(255) as u8];
            for (to, c) in to.by_ref().zip(head.iter().chain(number)) {
                *to = *c;
            }
            rest = after;
        } else {
            if let Some(to) = to.next() {
                *to = c;
            }
            rest = &rest[1..];
        }
    }
    let half = |i: usize| u128::from_be_bytes(std::array::from_fn(|j| out[i * 16 + j]));
    [half(0), half(1)]
}

/// like byte order, but a run of digits counts as the number it spells
fn natural(a: &[u8], b: &[u8]) -> Ordering {
    let digits = |s: &[u8]| {
        s.iter()
            .position(|c| !c.is_ascii_digit())
            .unwrap_or(s.len())
    };
    let zeros = |s: &[u8]| s.iter().position(|c| *c != b'0').unwrap_or(s.len());
    let (mut a, mut b) = (a, b);
    loop {
        let same = a
            .iter()
            .zip(b)
            .take_while(|(x, y)| x == y && !x.is_ascii_digit());
        let same = same.count();
        (a, b) = (&a[same..], &b[same..]);
        match (a.first(), b.first()) {
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                (a, b) = (&a[zeros(a)..], &b[zeros(b)..]);
                let (n, m) = (digits(a), digits(b));
                let order = n.cmp(&m).then_with(|| a[..n].cmp(&b[..m]));
                if order != Ordering::Equal {
                    return order;
                }
                (a, b) = (&a[n..], &b[m..]);
            }
            (x, y) => return x.cmp(&y),
        }
    }
}

// a drive root keeps its backslash
fn parent(path: &str) -> &str {
    let Some(i) = path.rfind('\\') else {
        return path;
    };
    let end = if path[..i].ends_with(':') { i + 1 } else { i };
    &path[..end]
}

/// the folder with one trailing backslash, so `D:\a` does not match `D:\ab`
pub(crate) fn prefix(folder: &str) -> String {
    format!("{}\\", folder.trim_end_matches('\\'))
}

fn is_below(path: &str, root: &str) -> bool {
    path.strip_prefix(root.trim_end_matches('\\'))
        .is_some_and(|rest| rest.starts_with('\\'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_starts_agree_with_the_natural_order() {
        let names = [
            "",
            "0",
            "00",
            "1",
            "a",
            "a0",
            "a00b",
            "a1",
            "a1b",
            "a01c",
            "a2",
            "a10",
            "a_",
            "aa",
            "a 2",
            "part 2 of the long name 10",
            "part 2 of the long name 9",
            "é1",
            "a beginning that two names share, then 2",
            "a beginning that two names share, then 10",
            "~",
            "123456789012345678",
            "123456789012345679",
            "12345678901234567",
        ];
        for a in names {
            for b in names {
                let natural = natural(a.as_bytes(), b.as_bytes());
                let start = name_start(a).cmp(&name_start(b));
                assert!(start == Ordering::Equal || start == natural, "{a:?} {b:?}");
            }
        }
    }
}
