//! where files came from, what their licence allows, and the projects they were sent to

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::library::{File, prefix};
use crate::packed;

/// whether work made with a file may be sold
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Sell {
    #[default]
    Unknown,
    Yes,
    /// yes, if the author is named
    Credit,
    No,
}

/// the licences offered, with what each says about selling. any other can be typed
pub const LICENCES: [(&str, Sell); 9] = [
    ("Own work", Sell::Yes),
    ("CC0", Sell::Yes),
    ("CC BY", Sell::Credit),
    ("CC BY-SA", Sell::Credit),
    ("CC BY-ND", Sell::Unknown),
    ("CC BY-NC", Sell::No),
    ("Royalty free", Sell::Yes),
    ("Editorial use only", Sell::No),
    ("Personal use only", Sell::No),
];

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Origin {
    /// a web address, a shop or an author, as typed
    pub source: String,
    pub licence: String,
    pub sell: Sell,
}

impl Origin {
    pub fn is_empty(&self) -> bool {
        *self == Origin::default()
    }
}

/// narrows a search to what is known about the files
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum OriginFilter {
    Sell(Sell),
    SentTo(String),
}

#[derive(Clone, Default)]
pub struct Records {
    /// by file or folder. one on a folder holds for everything below it that has none
    /// of its own, an empty one says that nothing is known in spite of the folder
    pub(crate) origins: BTreeMap<String, Origin>,
    /// per file, where it was sent and when that was last, in unix seconds
    pub(crate) sent: BTreeMap<String, BTreeMap<String, i64>>,
}

/// the path itself, then every folder above it, the nearest first
fn upwards(path: &str) -> impl Iterator<Item = &str> {
    let above = path.rmatch_indices('\\').map(|(i, _)| {
        // a drive keeps its backslash
        let end = if path[..i].ends_with(':') { i + 1 } else { i };
        &path[..end]
    });
    std::iter::once(path).chain(above.filter(move |a| *a != path))
}

impl Records {
    pub fn is_empty(&self) -> bool {
        self.origins.is_empty() && self.sent.is_empty()
    }

    /// what holds for the path, and the file or folder it was set on
    pub fn origin(&self, path: &str) -> Option<(&str, &Origin)> {
        if self.origins.is_empty() {
            return None;
        }
        let (at, origin) = upwards(path).find_map(|p| self.origins.get_key_value(p))?;
        (!origin.is_empty()).then_some((at.as_str(), origin))
    }

    pub fn sell(&self, path: &str) -> Sell {
        self.origin(path).map_or(Sell::Unknown, |(_, o)| o.sell)
    }

    /// what a folder above the path says
    fn inherited(&self, path: &str) -> Option<&Origin> {
        let origin = upwards(path).skip(1).find_map(|p| self.origins.get(p))?;
        (!origin.is_empty()).then_some(origin)
    }

    /// keeps no entry that says the same as the folder above does
    pub fn set_origin(&mut self, path: &str, origin: Origin) {
        if self.inherited(path).cloned().unwrap_or_default() == origin {
            self.origins.remove(path);
        } else {
            self.origins.insert(path.to_owned(), origin);
        }
    }

    /// what `set_origin` has to be given for a file or folder that moved: its own
    /// entry, else what held for it before. None if that would change nothing
    pub(crate) fn to_settle(&self, path: &str, was: Option<Origin>) -> Option<Origin> {
        let own = self.origins.get(path);
        let origin = own.cloned().or(was).filter(|o| !o.is_empty())?;
        let repeats = self.inherited(path) == Some(&origin);
        (repeats == own.is_some()).then_some(origin)
    }

    /// targets with the time, newest first
    pub fn sent_to(&self, path: &str) -> Vec<(&str, i64)> {
        let targets = self.sent.get(path).into_iter().flatten();
        let mut targets: Vec<_> = targets.map(|(to, at)| (to.as_str(), *at)).collect();
        targets.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        targets
    }

    pub fn add_sent(&mut self, path: &str, to: &str, at: i64) {
        let targets = self.sent.entry(path.to_owned()).or_default();
        targets.insert(to.to_owned(), at);
    }

    pub fn forget_sent(&mut self, path: &str, to: &str) {
        if let Some(targets) = self.sent.get_mut(path) {
            targets.remove(to);
            if targets.is_empty() {
                self.sent.remove(path);
            }
        }
    }

    /// every place anything was sent to, sorted
    pub fn targets(&self) -> BTreeSet<&str> {
        let all = self.sent.values().flat_map(BTreeMap::keys);
        all.map(String::as_str).collect()
    }

    /// a check for many files in the order of the library, which looks up each folder once
    pub fn matcher<'a>(&'a self, filter: &'a OriginFilter) -> impl FnMut(&File) -> bool + 'a {
        let mut folder: (String, Sell) = Default::default();
        move |file| match filter {
            OriginFilter::SentTo(to) => {
                let targets = self.sent.get(&file.path);
                targets.is_some_and(|t| t.contains_key(to))
            }
            OriginFilter::Sell(wanted) => {
                if let Some(own) = self.origins.get(&file.path) {
                    return own.sell == *wanted;
                }
                let above = &file.path[..file.path.len() - file.name().len()];
                if folder.0 != above {
                    folder = (above.to_owned(), self.sell(&file.path));
                }
                folder.1 == *wanted
            }
        }
    }
}

/// the keys of `map` that have a new path, with it
fn renamed<V>(
    map: &BTreeMap<String, V>,
    moved: &impl Fn(&str) -> Option<String>,
) -> Vec<(String, String)> {
    let found = map
        .keys()
        .filter_map(|old| Some((old.clone(), moved(old)?)));
    found.collect()
}

/// takes what is known along with files and folders that moved, true if any of it did
pub(crate) fn follow(records: &mut Arc<Records>, moved: &impl Fn(&str) -> Option<String>) -> bool {
    let (origins, sent) = (
        renamed(&records.origins, moved),
        renamed(&records.sent, moved),
    );
    if origins.is_empty() && sent.is_empty() {
        return false;
    }
    let records = Arc::make_mut(records);
    // all are taken out before any goes back in, as one may move to where another was
    let origins: Vec<_> = origins
        .into_iter()
        .filter_map(|(old, new)| Some((new, records.origins.remove(&old)?)))
        .collect();
    records.origins.extend(origins);
    let sent: Vec<_> = sent
        .into_iter()
        .filter_map(|(old, new)| Some((new, records.sent.remove(&old)?)))
        .collect();
    for (new, targets) in sent {
        let there = records.sent.entry(new).or_default();
        for (to, at) in targets {
            let newest = there.entry(to).or_insert(at);
            *newest = at.max(*newest);
        }
    }
    true
}

/// what the disk says about a file, only a suggestion for the user to accept
#[derive(Clone, Debug, PartialEq)]
pub struct Hint {
    pub origin: Origin,
    /// the folder or zip it holds for, None for the file alone
    pub folder: Option<String>,
}

/// the names a licence file goes by
const LICENCE_FILES: [&str; 6] = [
    "license.txt",
    "licence.txt",
    "license.md",
    "licence.md",
    "license",
    "licence",
];
/// how much of a file is read for a hint
const READ: u64 = 64 * 1024;
/// how many folders upwards are searched for a licence file
const LEVELS: usize = 5;

fn read_start(path: &str) -> Option<String> {
    let mut bytes = Vec::new();
    let file = fs::File::open(path).ok()?;
    file.take(READ).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// the one licence a text names, None when it names none or two
fn licence_in(text: &str) -> Option<(&'static str, Sell)> {
    let mut text = text.to_lowercase();
    for (spaced, joined) in [
        ("non-commercial", "noncommercial"),
        ("share-alike", "sharealike"),
        ("share alike", "sharealike"),
        ("no-derivatives", "noderivatives"),
        ("no derivatives", "noderivatives"),
    ] {
        text = text.replace(spaced, joined);
    }
    let words: Vec<&str> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let mut found = BTreeSet::new();
    for i in 0..words.len() {
        let after = match &words[i..] {
            ["cc0", ..] | ["publicdomain", "zero", ..] | ["creative", "commons", "zero", ..] => {
                found.insert("CC0");
                continue;
            }
            ["cc" | "licenses", "by", after @ ..]
            | ["creative", "commons", "attribution", after @ ..] => after,
            ["attribution", after @ ..]
                if matches!(
                    after.first(),
                    Some(&("noncommercial" | "sharealike" | "noderivatives"))
                ) =>
            {
                after
            }
            _ => continue,
        };
        let (mut nc, mut sa, mut nd) = (false, false, false);
        for word in after {
            match *word {
                "nc" | "noncommercial" => nc = true,
                "sa" | "sharealike" => sa = true,
                "nd" | "noderivatives" | "noderivs" => nd = true,
                _ => break,
            }
        }
        found.insert(match (nc, sa, nd) {
            (true, ..) => "CC BY-NC",
            (_, true, _) => "CC BY-SA",
            (.., true) => "CC BY-ND",
            _ => "CC BY",
        });
    }
    let name = found.pop_first().filter(|_| found.is_empty())?;
    LICENCES.into_iter().find(|(licence, _)| *licence == name)
}

fn is_web(address: &str) -> bool {
    address.starts_with("http://") || address.starts_with("https://")
}

/// the web address on a "source:" line
fn source_in(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        // the same length, so places in one are places in the other
        let lower = line.to_ascii_lowercase();
        let after = lower.find("source:")? + "source:".len();
        let start = after + lower[after..].find("http")?;
        let address = line[start..].split_whitespace().next()?;
        let address = address.trim_end_matches([')', ']', '>', '.', ',', ';', '"']);
        is_web(&address.to_ascii_lowercase()).then(|| address.to_owned())
    })
}

/// where a download came from, out of the note windows keeps with it
pub(crate) fn zone_source(text: &str) -> Option<String> {
    // the page before the file, and no query, which carries download tokens
    ["ReferrerUrl=", "HostUrl="].into_iter().find_map(|key| {
        let value = text
            .lines()
            .find_map(|line| line.trim().strip_prefix(key))?;
        let address = value.split(['?', '#']).next()?;
        is_web(address).then(|| address.to_owned())
    })
}

/// looks for a licence file near a file of the library, and at where the file was
/// downloaded from. reads the disk, so not for the window's thread
pub fn hint(path: &str, roots: &[String]) -> Option<Hint> {
    let disk = packed::container(path);
    let folders = upwards(disk)
        .skip(1)
        .take_while(|dir| !roots.iter().any(|root| root == dir))
        .take(LEVELS);
    let licence = folders
        .flat_map(|dir| LICENCE_FILES.map(|name| (dir, name)))
        .find_map(|(dir, name)| {
            let text = read_start(&format!("{}{name}", prefix(dir)))?;
            let (licence, sell) = licence_in(&text)?;
            let origin = Origin {
                source: source_in(&text).unwrap_or_default(),
                licence: licence.to_owned(),
                sell,
            };
            Some((origin, dir.to_owned()))
        });
    let (mut origin, folder) = match licence {
        Some((origin, folder)) => (origin, Some(folder)),
        // what holds for a zip holds for all that is packed in it
        None => {
            let zip = (disk != path).then(|| disk.to_owned());
            (Origin::default(), zip)
        }
    };
    if origin.source.is_empty() {
        let zone = read_start(&format!("{disk}:Zone.Identifier"));
        origin.source = zone.and_then(|z| zone_source(&z)).unwrap_or_default();
    }
    (!origin.is_empty()).then_some(Hint { origin, folder })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin(licence: &str, sell: Sell) -> Origin {
        Origin {
            source: String::new(),
            licence: licence.into(),
            sell,
        }
    }

    #[test]
    fn the_nearest_origin_up_the_path_holds() {
        let mut records = Records::default();
        records.set_origin(r"D:\", origin("CC0", Sell::Yes));
        records.set_origin(r"D:\a\b", origin("CC BY", Sell::Credit));
        let at = |path: &str| records.origin(path).map(|(at, o)| (at, o.sell));
        assert_eq!(at(r"D:\x.png"), Some((r"D:\", Sell::Yes)));
        assert_eq!(at(r"D:\a\x.png"), Some((r"D:\", Sell::Yes)));
        assert_eq!(at(r"D:\a\b\c\x.png"), Some((r"D:\a\b", Sell::Credit)));
        assert_eq!(at(r"D:\a\bc\x.png"), Some((r"D:\", Sell::Yes)));
        assert_eq!(at(r"E:\x.png"), None);
    }

    #[test]
    fn an_empty_origin_says_nothing_is_known() {
        let mut records = Records::default();
        records.set_origin(r"D:\a", origin("CC0", Sell::Yes));
        records.set_origin(r"D:\a\x.png", Origin::default());
        assert_eq!(records.origin(r"D:\a\x.png"), None);
        assert_eq!(records.sell(r"D:\a\y.png"), Sell::Yes);
        // without a folder above there is nothing to speak against
        records.set_origin(r"D:\b.png", Origin::default());
        assert!(!records.origins.contains_key(r"D:\b.png"));
    }

    #[test]
    fn no_entry_repeats_the_folder_above() {
        let mut records = Records::default();
        records.set_origin(r"D:\a", origin("CC0", Sell::Yes));
        records.set_origin(r"D:\a\x.png", origin("CC BY", Sell::Credit));
        assert_eq!(records.origins.len(), 2);
        records.set_origin(r"D:\a\x.png", origin("CC0", Sell::Yes));
        assert_eq!(records.origins.len(), 1);
    }

    #[test]
    fn the_matcher_agrees_over_files_in_order() {
        let mut records = Records::default();
        records.set_origin(r"D:\a", origin("CC0", Sell::Yes));
        records.set_origin(r"D:\a\b\own.png", origin("CC BY", Sell::Credit));
        records.set_origin(r"D:\a\none.png", Origin::default());
        records.add_sent(r"D:\z.png", "Blender", 1);
        let paths = [
            r"D:\a\b\one.png",
            r"D:\a\b\own.png",
            r"D:\a\b\two.png",
            r"D:\a\none.png",
            r"D:\a\three.png",
            r"D:\z.png",
        ];
        let files: Vec<File> = paths.map(|p| File::new(p.into(), 1, 0)).into();
        let found = |filter: OriginFilter| {
            let mut fits = records.matcher(&filter);
            let found = files.iter().filter(|f| fits(f));
            found.map(|f| f.name()).collect::<Vec<_>>()
        };
        assert_eq!(
            found(OriginFilter::Sell(Sell::Yes)),
            ["one.png", "two.png", "three.png"]
        );
        assert_eq!(found(OriginFilter::Sell(Sell::Credit)), ["own.png"]);
        assert_eq!(
            found(OriginFilter::Sell(Sell::Unknown)),
            ["none.png", "z.png"]
        );
        assert_eq!(found(OriginFilter::SentTo("Blender".into())), ["z.png"]);
    }

    #[test]
    fn licences_are_recognised_in_text() {
        let named = |text| licence_in(text).map(|(name, _)| name);
        for (text, name) in [
            ("CC0 1.0 Universal", "CC0"),
            ("http://creativecommons.org/publicdomain/zero/1.0/", "CC0"),
            ("Creative Commons Zero", "CC0"),
            (
                "license type: CC-BY-4.0 (http://creativecommons.org/licenses/by/4.0/)",
                "CC BY",
            ),
            ("Creative Commons Attribution 4.0 International", "CC BY"),
            ("CC-BY-NC-SA-4.0", "CC BY-NC"),
            (
                "http://creativecommons.org/licenses/by-nc-nd/4.0/",
                "CC BY-NC",
            ),
            ("Attribution-NonCommercial 4.0", "CC BY-NC"),
            ("Creative Commons Attribution Non-Commercial", "CC BY-NC"),
            ("Attribution-ShareAlike 3.0", "CC BY-SA"),
            ("cc by-nd", "CC BY-ND"),
        ] {
            assert_eq!(named(text), Some(name), "{text}");
        }
        for text in [
            "MIT License",
            "Attribution is welcome",
            "made by cc0de",
            "models are CC0, textures are CC BY",
        ] {
            assert_eq!(named(text), None, "{text}");
        }
        assert_eq!(licence_in("cc by-nc"), Some(("CC BY-NC", Sell::No)));
    }

    #[test]
    fn sources_are_read_from_text_and_downloads() {
        let text = "title: Barrel\r\nSource: https://sketchfab.com/3d-models/barrel-1\r\n";
        assert_eq!(
            source_in(text).as_deref(),
            Some("https://sketchfab.com/3d-models/barrel-1")
        );
        assert_eq!(source_in("source: my own scan"), None);
        assert_eq!(source_in("see https://example.com"), None);

        let zone = "[ZoneTransfer]\r\nZoneId=3\r\n\
                    ReferrerUrl=https://example.com/pack?user=1#top\r\n\
                    HostUrl=https://cdn.example.com/pack.zip?token=abc\r\n";
        assert_eq!(
            zone_source(zone).as_deref(),
            Some("https://example.com/pack")
        );
        let zone = "ReferrerUrl=C:\\pack.zip\nHostUrl=https://cdn.example.com/p.zip?t=1";
        assert_eq!(
            zone_source(zone).as_deref(),
            Some("https://cdn.example.com/p.zip")
        );
        assert_eq!(zone_source("HostUrl=about:internet"), None);
    }

    #[test]
    fn a_hint_comes_from_the_nearest_licence_file_inside_the_library() {
        let root = std::env::temp_dir().join(format!("yoink-hint-{}", std::process::id()));
        let pack = root.join("pack");
        fs::create_dir_all(pack.join("textures")).unwrap();
        fs::write(root.join("license.txt"), "CC0").unwrap();
        fs::write(pack.join("textures").join("licence.txt"), "ask me").unwrap();
        let text = "CC-BY-4.0\nsource: https://example.com/pack";
        fs::write(pack.join("license.txt"), text).unwrap();
        let text = |path: &std::path::Path| path.to_str().unwrap().to_owned();
        let file = text(&pack.join("textures").join("a.png"));
        let found = hint(&file, &[text(&root)]).unwrap();
        assert_eq!(found.folder, Some(text(&pack)));
        assert_eq!(found.origin.licence, "CC BY");
        assert_eq!(found.origin.sell, Sell::Credit);
        assert_eq!(found.origin.source, "https://example.com/pack");
        // the library folder's own licence file is not looked at
        assert_eq!(hint(&text(&root.join("b.png")), &[text(&root)]), None);
        fs::remove_dir_all(root).unwrap();
    }
}
