//! where in the library a download fits, and which tags suit it

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::Arc;

use super::{Advice, Download, Place, What, asset};
use crate::library::{File, Kind, Library, canonical_spelling, parent, tokens_of};
use crate::moves::below;
use crate::tagging::VocabEntry;
use crate::{packed, repo};

const PLACES: usize = 3;
const TAGS: usize = 6;
/// words that say nothing about what a download or a folder is
const EMPTY_WORDS: &str = "free pack kit set vol volume asset model texture the and of by for with \
    final source download version lod low high poly fbx obj blend zip k mesh material map file \
    png jpg tga gltf glb unreal unity blender engine content preview render";

pub fn advise(download: &Download, lib: &Library, vocab: &[VocabEntry], own: &[String]) -> Advice {
    let assets: Vec<&Arc<File>> = download.files.iter().filter(|f| asset(f.kind)).collect();
    let tags = tags(download, &assets, vocab, own);
    let places = places(download, Group::of(&assets), lib, &tags);
    Advice { places, tags }
}

/// without its plural ending, and in one spelling
fn stem(word: &str) -> String {
    let mut word = canonical_spelling(word).to_owned();
    if word.len() > 3 && word.ends_with('s') && !word.ends_with("ss") {
        word.pop();
    }
    if word.len() > 3 && word.ends_with("ie") {
        word.truncate(word.len() - 2);
        word.push('y');
    } else if word.len() > 3 && word.ends_with('e') {
        word.pop();
    }
    word
}

/// the words of a name that say something, each as it is compared and as it was
fn words(text: &str, empty: &HashSet<String>) -> Vec<(String, String)> {
    tokens_of(text)
        .split_whitespace()
        .filter(|w| w.chars().count() > 1 && !w.chars().all(char::is_numeric))
        .map(|w| (stem(w), w.to_owned()))
        .filter(|(stem, _)| !empty.contains(stem))
        .collect()
}

/// which files of the library are like the download
#[derive(Clone, Copy)]
enum Group {
    Engine,
    Models,
    Textures,
    Sounds,
    Videos,
    Any,
}

impl Group {
    fn of(assets: &[&Arc<File>]) -> Group {
        let count = |kind| assets.iter().filter(|f| f.kind == kind).count();
        let engine = count(Kind::Engine);
        if engine > 0 && engine * 2 >= assets.len() {
            return Group::Engine;
        }
        if count(Kind::Model) + count(Kind::Work) > 0 {
            return Group::Models;
        }
        let most = [
            (
                count(Kind::Texture) + count(Kind::Material),
                Group::Textures,
            ),
            (count(Kind::Audio), Group::Sounds),
            (count(Kind::Video), Group::Videos),
        ];
        let most = most.into_iter().filter(|m| m.0 > 0).max_by_key(|m| m.0);
        most.map_or(Group::Any, |m| m.1)
    }

    fn holds(self, file: &File) -> bool {
        match self {
            // unreal packages that were read have the kind of what they hold
            Group::Engine => file.kind == Kind::Engine || file.class.is_some(),
            Group::Models => matches!(file.kind, Kind::Model | Kind::Work),
            Group::Textures => matches!(file.kind, Kind::Texture | Kind::Material),
            Group::Sounds => file.kind == Kind::Audio,
            Group::Videos => file.kind == Kind::Video,
            Group::Any => true,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Group::Engine => "engine files",
            Group::Models => "models",
            Group::Textures => "textures",
            Group::Sounds => "sounds",
            Group::Videos => "videos",
            Group::Any => "files",
        }
    }
}

fn has_project(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|entries| {
        entries.flatten().any(|e| {
            let path = e.path();
            path.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("uproject"))
        })
    })
}

/// the folders of the library, each named by its place in `lib.dirs`
struct Folders<'a> {
    dirs: &'a [String],
    above: Vec<Option<usize>>,
    /// offline, or where the downloads are
    away: Vec<bool>,
    zipped: Vec<bool>,
    /// holds files of the group at any depth
    holds: Vec<bool>,
    /// those files directly in it
    direct: Vec<usize>,
    /// folders in it that hold some, not counting parts of a pack like "Textures"
    subs: Vec<usize>,
    /// with a .uproject file directly in it
    projects: HashSet<usize>,
    closed: HashMap<usize, bool>,
}

impl<'a> Folders<'a> {
    fn new(
        lib: &'a Library,
        downloads: &str,
        group: Group,
        empty: &HashSet<String>,
    ) -> Folders<'a> {
        let dirs = lib.dirs.as_slice();
        let n = dirs.len();
        let at: HashMap<&str, usize> = dirs.iter().map(String::as_str).zip(0..).collect();
        let above: Vec<Option<usize>> = dirs
            .iter()
            .map(|dir| {
                let root = lib.roots.contains(dir);
                (!root).then(|| at.get(parent(dir)).copied()).flatten()
            })
            .collect();
        let downloads_lower = downloads.to_lowercase();
        let mut away = vec![false; n];
        let mut zipped = vec![false; n];
        // a folder sorts before what is in it
        for (i, dir) in dirs.iter().enumerate() {
            let up = above[i];
            away[i] = up.is_some_and(|up| away[up])
                || lib.offline.contains(dir)
                || below(dir, downloads).is_some()
                || dir.to_lowercase() == downloads_lower;
            zipped[i] = up.is_some_and(|up| zipped[up])
                || (packed::is_archive(dir)
                    && lib
                        .files
                        .binary_search_by(|f| f.path.as_str().cmp(dir))
                        .is_ok());
        }
        let mut holds = vec![false; n];
        let mut direct = vec![0; n];
        let mut projects = HashSet::new();
        for file in &lib.files {
            let project = file.extension() == "uproject";
            if !project && !group.holds(file) {
                continue;
            }
            let Some(&i) = at.get(parent(&file.path)) else {
                continue;
            };
            if project {
                projects.insert(i);
            }
            if group.holds(file) {
                holds[i] = true;
                direct[i] += 1;
            }
        }
        let mut subs = vec![0; n];
        for i in (0..n).rev() {
            let (true, Some(up)) = (holds[i], above[i]) else {
                continue;
            };
            holds[up] = true;
            let name = dirs[i].rsplit('\\').next().unwrap_or_default();
            subs[up] += usize::from(!words(name, empty).is_empty());
        }
        Folders {
            dirs,
            above,
            away,
            zipped,
            holds,
            direct,
            subs,
            projects,
            closed: HashMap::new(),
        }
    }

    /// in a git repo or an unreal project, asked only of folders about to be suggested
    fn closed(&mut self, i: usize) -> bool {
        if let Some(&closed) = self.closed.get(&i) {
            return closed;
        }
        let dir = Path::new(&self.dirs[i]);
        let closed = match self.above[i] {
            Some(up) => self.closed(up) || self.projects.contains(&i) || repo::is_repo(dir),
            // a library folder can lie in one
            None => repo::repo_above(dir).is_some() || dir.ancestors().any(has_project),
        };
        self.closed.insert(i, closed);
        closed
    }

    fn open(&mut self, i: usize) -> bool {
        !self.away[i] && !self.zipped[i] && !self.closed(i)
    }
}

/// a folder whose name fits
struct Match {
    score: f64,
    folder: usize,
    why: String,
}

fn places(download: &Download, group: Group, lib: &Library, tags: &[String]) -> Vec<Place> {
    let empty: HashSet<String> = EMPTY_WORDS.split_whitespace().map(stem).collect();
    let downloads = download.path.rsplit_once('\\').map_or("", |(dir, _)| dir);
    let mut folders = Folders::new(lib, downloads, group, &empty);
    // the name counts double
    let mut wanted: Vec<(String, String, f64)> = Vec::new();
    let tagged = tags.iter().map(|t| (t.as_str(), 1.0));
    for (text, weight) in std::iter::once((download.name.as_str(), 2.0)).chain(tagged) {
        for (stem, word) in words(text, &empty) {
            if !wanted.iter().any(|w| w.0 == stem) {
                wanted.push((stem, word, weight));
            }
        }
    }

    let n = folders.dirs.len();
    // for each folder, which of the wanted words are in its name
    let mut named: Vec<(usize, Vec<usize>)> = Vec::new();
    let mut common = vec![0usize; wanted.len()];
    for i in (0..n).filter(|&i| folders.holds[i]) {
        let name = folders.dirs[i].rsplit('\\').next().unwrap_or_default();
        let words = words(name, &empty);
        let fits: Vec<usize> = (0..wanted.len())
            .filter(|&w| words.iter().any(|word| word.0 == wanted[w].0))
            .collect();
        fits.iter().for_each(|&w| common[w] += 1);
        if !fits.is_empty() {
            named.push((i, fits));
        }
    }

    let total = folders.holds.iter().filter(|&&h| h).count();
    let pack = download.what != What::File;
    let mut found: HashMap<usize, Match> = HashMap::new();
    for (i, fits) in named {
        if folders.away[i] {
            continue;
        }
        let rarity = |w: usize| wanted[w].2 * (1.0 + total as f64 / common[w] as f64).ln();
        let score: f64 = fits.iter().map(|&w| rarity(w)).sum();
        // a pack goes next to a like pack, or into a folder that sorts them
        let mut folder = i;
        if pack && folders.subs[i] == 0 {
            folder = folders.above[i].unwrap_or(i);
        }
        while folders.zipped[folder]
            && let Some(up) = folders.above[folder]
        {
            folder = up;
        }
        let why = if folder == i {
            let best = fits.iter().copied();
            let best = best.max_by(|&a, &b| rarity(a).total_cmp(&rarity(b)));
            format!(
                "Its name fits: {}",
                best.map_or("", |w| wanted[w].1.as_str())
            )
        } else {
            let name = folders.dirs[i].rsplit('\\').next().unwrap_or_default();
            let ending = name.rfind('.').filter(|_| packed::is_archive(name));
            format!("Next to {}", &name[..ending.unwrap_or(name.len())])
        };
        if found.get(&folder).is_none_or(|m| m.score < score) {
            found.insert(folder, Match { score, folder, why });
        }
    }
    let mut found: Vec<Match> = found.into_values().collect();
    found.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.folder.cmp(&b.folder)));
    let mut best: Vec<(usize, String)> = Vec::new();
    for m in found {
        if best.len() < PLACES && folders.open(m.folder) {
            best.push((m.folder, m.why));
        }
    }

    let count = if pack { &folders.subs } else { &folders.direct };
    let mut fullest: Vec<(usize, usize)> = count
        .iter()
        .enumerate()
        .filter(|&(_, &count)| count > 0)
        .map(|(i, &count)| (count, i))
        .collect();
    fullest.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let fallback = fullest.into_iter().map(|f| f.1).find(|&i| folders.open(i));
    if let Some(fallback) = fallback
        && !best.iter().any(|b| b.0 == fallback)
    {
        best.truncate(PLACES - 1);
        best.push((fallback, format!("Most of your {} are here", group.name())));
    }
    if best.is_empty() {
        let mut roots = lib.roots.iter();
        let root = roots.find_map(|root| {
            let i = folders.dirs.binary_search(root).ok()?;
            folders.open(i).then_some(i)
        });
        best.extend(root.map(|root| (root, "Your library folder".to_owned())));
    }
    best.into_iter()
        .map(|(i, why)| Place {
            folder: folders.dirs[i].clone(),
            why,
        })
        .collect()
}

fn stems(text: &str) -> Vec<String> {
    tokens_of(text).split_whitespace().map(stem).collect()
}

/// the tags whose words are in the download's name, then those in the paths of many
/// of its files
fn tags(
    download: &Download,
    assets: &[&Arc<File>],
    vocab: &[VocabEntry],
    own: &[String],
) -> Vec<String> {
    let mut names: Vec<&str> = Vec::new();
    // each tag or alias as stemmed words, with the tags it stands for
    let mut terms: HashMap<String, Vec<usize>> = HashMap::new();
    let mut longest = 0;
    let vocab = vocab.iter().map(|e| {
        let aliases = e.aliases.iter().map(String::as_str);
        (e.tag.as_str(), aliases.collect::<Vec<_>>())
    });
    for (tag, aliases) in vocab.chain(own.iter().map(|t| (t.as_str(), Vec::new()))) {
        for term in std::iter::once(tag).chain(aliases) {
            let words = stems(term);
            if !words.is_empty() {
                longest = longest.max(words.len());
                terms.entry(words.join(" ")).or_default().push(names.len());
            }
        }
        names.push(tag);
    }
    let found = |text: &str| {
        let words = stems(text);
        let mut found = BTreeSet::new();
        for length in 1..=longest {
            for phrase in words.windows(length) {
                found.extend(terms.get(&phrase.join(" ")).into_iter().flatten().copied());
            }
        }
        found
    };

    let mut count = vec![0; names.len()];
    for file in assets {
        let inside = match download.what {
            What::File => None,
            _ => file.path.get(download.path.len()..),
        };
        for tag in found(inside.unwrap_or(file.name())) {
            count[tag] += 1;
        }
    }
    let mut many: Vec<usize> = (0..names.len())
        .filter(|&i| count[i] > 0 && count[i] * 3 >= assets.len())
        .collect();
    many.sort_by_key(|&i| std::cmp::Reverse(count[i]));

    let mut seen = HashSet::new();
    found(&download.name)
        .into_iter()
        .chain(many)
        .map(|i| names[i].to_owned())
        .filter(|tag| seen.insert(tag.to_lowercase()))
        .take(TAGS)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::inbox::testing::Temp;

    fn file(path: String) -> Arc<File> {
        Arc::new(File::new(path, 1, 1))
    }

    fn library(root: &str, paths: &[&str]) -> Library {
        let mut files: Vec<Arc<File>> =
            paths.iter().map(|p| file(format!("{root}\\{p}"))).collect();
        files.sort_by(|a, b| a.path.cmp(&b.path));
        Library::new(vec![root.to_owned()], files)
    }

    fn download(what: What, name: &str, inside: &[&str]) -> Download {
        let path = format!(r"C:\Downloads\{name}");
        let files = match what {
            What::File => vec![file(path.clone())],
            _ => inside
                .iter()
                .map(|f| file(format!("{path}\\{f}")))
                .collect(),
        };
        Download {
            path,
            what,
            files,
            size: 1,
            name: name.to_owned(),
            from: None,
            note: None,
        }
    }

    fn folders(advice: &Advice) -> Vec<(&str, &str)> {
        let places = advice.places.iter();
        places
            .map(|p| (p.folder.as_str(), p.why.as_str()))
            .collect()
    }

    #[test]
    fn a_pack_goes_next_to_a_like_one_or_into_its_category() {
        let lib = library(
            r"D:\Lib",
            &[
                r"Props\Medieval Barrels Vol 1\FBX\barrel.fbx",
                r"Props\Crates\FBX\crate.fbx",
                r"Vehicles\Cars\Sedan\sedan.fbx",
                r"Vehicles\Cars\Coupe\coupe.fbx",
                r"Vehicles\Cars\Truck\truck.fbx",
                r"Sounds\Barrel Hits\hit.wav",
            ],
        );
        let pack = download(What::Archive, "Old Barrels 2", &["barrel_01.fbx"]);
        let advice = advise(&pack, &lib, &[], &[]);
        let fallback = (r"D:\Lib\Vehicles\Cars", "Most of your models are here");
        assert_eq!(
            folders(&advice),
            [
                (r"D:\Lib\Props", "Next to Medieval Barrels Vol 1"),
                fallback
            ]
        );

        let pack = download(What::Folder, "Sports Car", &["car.fbx"]);
        let advice = advise(&pack, &lib, &[], &[]);
        assert_eq!(
            folders(&advice),
            [(r"D:\Lib\Vehicles\Cars", "Its name fits: car")]
        );

        let single = download(What::File, "crate.fbx", &[]);
        let advice = advise(&single, &lib, &[], &[]);
        assert_eq!(
            folders(&advice)[0],
            (r"D:\Lib\Props\Crates", "Its name fits: crate")
        );
    }

    #[test]
    fn zips_repos_projects_offline_roots_and_downloads_are_never_suggested() {
        let temp = Temp::new();
        let root = temp.path("Lib");
        temp.file("Lib\\Repo\\.git\\HEAD", "ref");
        temp.file("Lib\\Game\\Game.uproject", "{}");
        let mut lib = library(
            &root,
            &[
                r"Repo\Barrel\barrel.fbx",
                r"Game\Game.uproject",
                r"Game\Content\Barrel\barrel.fbx",
                r"Downloads\Barrel\barrel.fbx",
                r"Zips\Barrels.zip",
                r"Zips\Barrels.zip\Barrel\barrel.fbx",
            ],
        );
        let mut pack = download(What::File, "barrel.fbx", &[]);
        pack.path = format!(r"{root}\Downloads\barrel.fbx");
        let advice = advise(&pack, &lib, &[], &[]);
        assert_eq!(
            folders(&advice),
            [(format!(r"{root}\Zips").as_str(), "Next to Barrels")]
        );

        lib.offline = vec![root.clone()];
        assert!(advise(&pack, &lib, &[], &[]).places.is_empty());
        let empty = library(&root, &[]);
        let advice = advise(&pack, &empty, &[], &[]);
        assert_eq!(folders(&advice), [(root.as_str(), "Your library folder")]);
    }

    #[test]
    fn tags_come_from_the_name_first_and_then_from_many_files() {
        let tag = |tag: &str, aliases: &[&str]| VocabEntry {
            tag: tag.to_owned(),
            aliases: aliases.iter().map(|a| (*a).to_owned()).collect(),
        };
        let vocab = [
            tag("wood", &["wooden"]),
            tag("metal", &[]),
            tag("sci-fi", &["science fiction"]),
            tag("barrel", &["cask"]),
            tag("rock", &[]),
        ];
        let own = ["Wooden".to_owned(), "Science Fiction".to_owned()];
        let pack = download(
            What::Archive,
            "SciFi Casks",
            &[
                r"metal\a.png",
                r"b_wooden.png",
                r"c_metals.png",
                r"d_rock.png",
            ],
        );
        let advice = advise(&pack, &Library::default(), &vocab, &own);
        assert_eq!(advice.tags, ["sci-fi", "barrel", "metal"]);
        let pack = download(What::Archive, "Science Fiction Woods", &[r"rocket.png"]);
        let advice = advise(&pack, &Library::default(), &vocab, &own);
        assert_eq!(advice.tags, ["wood", "sci-fi", "Science Fiction"]);
    }

    /// cargo test --release --lib advising_a_big_library -- --ignored --nocapture
    #[test]
    #[ignore]
    fn advising_a_big_library_is_quick() {
        let paths: Vec<String> = (0..700_000)
            .map(|i| {
                format!(
                    r"Category {}\Old Barrel Pack {}\FBX\barrel_{i}.fbx",
                    i % 80,
                    i % 40_000
                )
            })
            .collect();
        let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
        let lib = library(r"D:\Lib", &paths);
        let pack = download(What::Archive, "Barrels", &[r"barrel.fbx"]);
        let start = Instant::now();
        let advice = advise(&pack, &lib, &[], &[]);
        println!("{} folders, {:?}", lib.dirs.len(), start.elapsed());
        assert_eq!(advice.places.len(), 3);
    }
}
