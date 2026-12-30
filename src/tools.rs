//! the actions the command line and the MCP server share

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::export::{self, Sending, Staged};
use crate::format::{date_label, size_label};
use crate::indexer::Lists;
use crate::library::{File, Kind, Library, Query, Sort, SortBy, Synonyms};
use crate::origins::Sell;
use crate::store::Store;
use crate::tagging::Tagging;
use crate::thumbs::cache::{Cache, Row};
use crate::{duplicates, links, materials, packed, thumbs};

/// the index and the lists as they were when read
pub struct Snapshot {
    pub library: Library,
    pub lists: Lists,
    pub synonyms: Arc<Synonyms>,
}

impl Snapshot {
    pub fn load() -> Result<Snapshot, String> {
        Snapshot::load_from(&crate::indexer::data_dir())
    }

    pub fn load_from(dir: &Path) -> Result<Snapshot, String> {
        Snapshot::load_only(dir, &[])
    }

    /// leaves out files with other extensions, which makes one search of a big library faster
    pub fn load_only(dir: &Path, extensions: &[String]) -> Result<Snapshot, String> {
        if !dir.join("index.db").is_file() {
            return Err(format!(
                "Yoink has no index yet in {}. Open Yoink and add a folder first.",
                dir.display()
            ));
        }
        let store = Store::open_read_only(dir)
            .map_err(|e| format!("cannot open {}: {e}", dir.join("index.db").display()))?;
        let (roots, files) = store
            .load_only(extensions)
            .map_err(|e| format!("cannot read the index: {e}"))?;
        let lists = store
            .load_lists()
            .map_err(|e| format!("cannot read tags, collections and links: {e}"))?;
        let files = files.into_iter().map(Arc::new).collect();
        let synonyms = Arc::new(Synonyms::new(&Tagging::load(dir).vocab_entries()));
        Ok(Snapshot {
            library: Library::new(roots, files),
            lists,
            synonyms,
        })
    }
}

pub fn parse_kind(name: &str) -> Option<Kind> {
    Some(match name.to_ascii_lowercase().trim_end_matches('s') {
        "model" => Kind::Model,
        "texture" => Kind::Texture,
        "audio" => Kind::Audio,
        "video" => Kind::Video,
        "work" | "work file" => Kind::Work,
        "engine" | "engine file" | "unreal" | "unreal package" => Kind::Engine,
        "material" => Kind::Material,
        "document" => Kind::Document,
        "archive" => Kind::Archive,
        "code" => Kind::Code,
        "other" => Kind::Other,
        _ => return None,
    })
}

pub fn parse_sort(name: &str) -> Option<SortBy> {
    Some(match name.to_ascii_lowercase().as_str() {
        "relevance" => SortBy::Relevance,
        "name" => SortBy::Name,
        "type" | "kind" => SortBy::Type,
        "extension" | "ext" => SortBy::Extension,
        "size" => SortBy::Size,
        "modified" | "date" => SortBy::Modified,
        "rating" => SortBy::Rating,
        _ => return None,
    })
}

pub fn resolve<'a>(library: &'a Library, wanted: &str) -> Option<&'a Arc<File>> {
    let exact = library
        .files
        .binary_search_by(|f| f.path.as_str().cmp(wanted));
    if let Ok(at) = exact {
        return Some(&library.files[at]);
    }
    let swapped = wanted.replace('/', "\\");
    library
        .files
        .iter()
        .find(|f| f.path.eq_ignore_ascii_case(&swapped))
}

#[derive(Clone, Debug, Default)]
pub struct SearchRequest {
    pub text: String,
    pub kinds: Vec<String>,
    pub extensions: Vec<String>,
    pub folder: Option<String>,
    pub tags: Vec<String>,
    pub collection: Option<String>,
    pub limit: usize,
    pub offset: usize,
    pub sort: Option<String>,
    pub descending: bool,
    pub show_code: bool,
}

impl SearchRequest {
    pub fn wanted_extensions(&self) -> Vec<String> {
        let mut extensions: Vec<String> = self
            .extensions
            .iter()
            .map(|e| e.trim_start_matches('.').to_ascii_lowercase())
            .collect();
        extensions.retain(|e| !e.is_empty());
        extensions.dedup();
        extensions
    }
}

#[derive(Serialize)]
pub struct FileInfo {
    pub path: String,
    pub name: String,
    pub kind: String,
    pub extension: String,
    pub size: u64,
    pub modified: i64,
    pub exists: bool,
    /// where `save_thumbs` put the picture
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumb: Option<String>,
}

impl FileInfo {
    fn from_file(file: &File, exists: bool) -> FileInfo {
        FileInfo {
            path: file.path.clone(),
            name: file.name().to_owned(),
            kind: file.kind.label().to_owned(),
            extension: file.extension().to_owned(),
            size: file.size,
            modified: file.modified,
            exists,
            thumb: None,
        }
    }
}

#[derive(Serialize)]
pub struct SearchResult {
    pub query: String,
    pub total: usize,
    pub offset: usize,
    pub limit: usize,
    pub counts: BTreeMap<String, usize>,
    pub files: Vec<FileInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collection: Option<String>,
}

/// writes the ready thumbnails of the files found into `folder`, for plugins to show.
/// makes none: a file without one keeps an empty `thumb`
pub fn save_thumbs(found: &mut SearchResult, data_dir: &Path, folder: &Path) -> Result<(), String> {
    let failed = |e| format!("cannot write to {}: {e}", folder.display());
    fs::create_dir_all(folder).map_err(failed)?;
    let folder = std::path::absolute(folder).map_err(failed)?;
    let Ok(cache) = Cache::open_read_only(data_dir) else {
        return Ok(());
    };
    for info in &mut found.files {
        let file = File::new(info.path.clone(), info.size, info.modified);
        let Some(Row::Picture(bytes)) = cache.get(&file) else {
            continue;
        };
        let kind = if bytes.starts_with(b"\x89PNG") {
            "png"
        } else {
            "jpg"
        };
        let key = format!(
            "{}|{}|{}|{}",
            file.path,
            file.size,
            file.modified,
            thumbs::VERSION
        );
        let name: String = Sha256::digest(key)[..16]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let path = folder.join(format!("{name}.{kind}"));
        if !path.is_file() {
            // a plugin may stop us halfway, and half a picture would stay for good
            let half = folder.join(format!("{name}.{}", std::process::id()));
            fs::write(&half, bytes)
                .and_then(|_| fs::rename(&half, &path))
                .map_err(failed)?;
        }
        info.thumb = Some(path.to_string_lossy().into_owned());
    }
    Ok(())
}

pub fn search(snapshot: &Snapshot, request: &SearchRequest) -> Result<SearchResult, String> {
    let Snapshot {
        library,
        lists,
        synonyms,
    } = snapshot;
    let mut kinds = Vec::new();
    for name in &request.kinds {
        let kind = parse_kind(name).ok_or_else(|| {
            format!(
                "unknown type '{name}'; use model, texture, audio, video, work, engine, material, document, archive, code or other"
            )
        })?;
        kinds.push(kind);
    }
    let extensions = request.wanted_extensions();

    let mut tagged = Vec::new();
    for name in &request.tags {
        let found = lists
            .tags
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| {
                let known: Vec<&str> = lists.tags.iter().map(|t| t.name.as_str()).collect();
                let hint = if known.is_empty() {
                    "there are no tags yet".to_owned()
                } else {
                    format!("known tags: {}", known.join(", "))
                };
                format!("no tag named '{name}'; {hint}")
            })?;
        tagged.push(found.name.clone());
    }

    let mut only = None;
    let mut collection_name = None;
    if let Some(wanted) = &request.collection {
        let found = lists
            .collections
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(wanted))
            .or_else(|| {
                wanted
                    .parse::<i64>()
                    .ok()
                    .and_then(|id| lists.collections.iter().find(|c| c.id == id))
            })
            .ok_or_else(|| {
                let known: Vec<&str> = lists.collections.iter().map(|c| c.name.as_str()).collect();
                let hint = if known.is_empty() {
                    "there are no collections yet".to_owned()
                } else {
                    format!("known collections: {}", known.join(", "))
                };
                format!("no collection named '{wanted}'; {hint}")
            })?;
        only = Some(found.files.clone());
        collection_name = Some(found.name.clone());
    }

    let sort_by = match &request.sort {
        None => SortBy::Relevance,
        Some(name) => parse_sort(name).ok_or_else(|| format!("unknown sort '{name}'"))?,
    };
    let limit = request.limit.max(1);
    let offset = request.offset;
    let folder = request
        .folder
        .as_ref()
        .map(|f| f.trim_end_matches(['\\', '/']).to_owned());
    let show_code = request.show_code || kinds.contains(&Kind::Code);

    let query = Query {
        text: request.text.clone(),
        folder,
        only,
        kinds,
        extensions,
        show_code,
        tags: lists.tags.clone(),
        tagged,
        origin: None,
        records: Arc::default(),
        sort: Sort {
            by: sort_by,
            descending: request.descending,
        },
        hidden_extensions: Vec::new(),
        hidden: Default::default(),
        synonyms: synonyms.clone(),
        marks: lists.marks.clone(),
        stars: 0,
        labels: Vec::new(),
    };
    let hits = library.search(&query);
    let total = hits.files.len();
    let files: Vec<FileInfo> = hits
        .files
        .iter()
        .skip(offset)
        .take(limit)
        .filter_map(|f| {
            let exists = packed::exists(Path::new(&f.path));
            exists.then(|| FileInfo::from_file(f, true))
        })
        .collect();
    let counts: BTreeMap<String, usize> = hits
        .counts
        .iter()
        .map(|(kind, n)| (kind.label().to_owned(), *n))
        .collect();
    Ok(SearchResult {
        query: request.text.clone(),
        total,
        offset,
        limit,
        counts,
        files,
        collection: collection_name,
    })
}

#[derive(Serialize)]
pub struct LinkedInfo {
    pub path: String,
    pub how: &'static str,
}

#[derive(Serialize)]
pub struct ShowResult {
    pub path: String,
    pub name: String,
    pub kind: String,
    pub extension: String,
    pub size: u64,
    pub size_label: String,
    pub modified: i64,
    pub modified_label: String,
    pub exists: bool,
    pub tags: Vec<String>,
    pub collections: Vec<String>,
    pub linked: Vec<LinkedInfo>,
    pub missing: Vec<String>,
    pub favourite: bool,
    pub licence: String,
    pub source: String,
    /// whether work made with it may be sold: "yes", "with credit", "no" or "unknown"
    pub sell: &'static str,
    /// where it was sent, the latest first
    pub sent_to: Vec<String>,
}

pub fn show(snapshot: &Snapshot, wanted: &str) -> Result<ShowResult, String> {
    let Snapshot { library, lists, .. } = snapshot;
    let file = resolve(library, wanted).ok_or_else(|| {
        format!(
            "'{wanted}' is not in the Yoink index. Run a search to find its path, or add its folder in Yoink."
        )
    })?;
    let exists = packed::exists(Path::new(&file.path));
    let tags: Vec<String> = lists
        .tags
        .iter()
        .filter(|t| t.files.contains(&file.path))
        .map(|t| t.name.clone())
        .collect();
    let collections: Vec<String> = lists
        .collections
        .iter()
        .filter(|c| c.files.contains(&file.path))
        .map(|c| c.name.clone())
        .collect();
    let mut linked: Vec<LinkedInfo> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    if exists {
        let stored = links::stored(Path::new(&file.path));
        for link in links::find(library, file, &stored) {
            let how = match link.how {
                links::How::Stored => "stored",
                links::How::Name => "name",
            };
            linked.push(LinkedInfo {
                path: link.file.path.clone(),
                how,
            });
        }
        missing = links::missing(library, file, &stored);
    }
    for (other, on) in lists.links.of(&file.path) {
        if on && !linked.iter().any(|l| l.path == other) {
            linked.push(LinkedInfo {
                path: other.to_owned(),
                how: "hand",
            });
        }
    }
    let origin = lists.records.origin(&file.path);
    let origin = origin.map_or_else(Default::default, |(_, o)| o.clone());
    let sent_to = lists.records.sent_to(&file.path);
    Ok(ShowResult {
        path: file.path.clone(),
        name: file.name().to_owned(),
        kind: file.kind.label().to_owned(),
        extension: file.extension().to_owned(),
        size: file.size,
        size_label: size_label(file.size),
        modified: file.modified,
        modified_label: date_label(file.modified),
        exists,
        tags,
        collections,
        linked,
        missing,
        favourite: lists.favourites.iter().any(|f| f == &file.path),
        licence: origin.licence,
        source: origin.source,
        sell: match origin.sell {
            Sell::Yes => "yes",
            Sell::Credit => "with credit",
            Sell::No => "no",
            Sell::Unknown => "unknown",
        },
        sent_to: sent_to.into_iter().map(|(to, _)| to.to_owned()).collect(),
    })
}

#[derive(Serialize)]
pub struct ExportEntry {
    pub path: String,
    pub name: String,
    pub folder: String,
    pub root: String,
    pub relative: String,
    pub kind: String,
    pub extension: String,
    pub size: u64,
    pub modified: i64,
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub linked: Option<Vec<LinkedInfo>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing: Option<Vec<String>>,
}

pub struct ExportSummary {
    pub files: usize,
    pub tagged: usize,
}

/// the library root holding the path, and the path without it
fn root_of<'a, 'b>(roots: &'a [String], path: &'b str) -> (&'a str, &'b str) {
    let mut best: Option<&'a str> = None;
    for root in roots {
        let head = root.trim_end_matches('\\');
        let fits = path.len() > head.len()
            && path.is_char_boundary(head.len())
            && path.as_bytes()[head.len()] == b'\\'
            && path[..head.len()].eq_ignore_ascii_case(head);
        if fits && best.is_none_or(|b| b.trim_end_matches('\\').len() < head.len()) {
            best = Some(root.as_str());
        }
    }
    match best {
        Some(root) => (root, &path[root.trim_end_matches('\\').len() + 1..]),
        None => ("", path),
    }
}

/// writes one JSON object per line for every file in the library that is on disk, for scripts
/// and batch tools. With `with_links`, each line also carries the files it is linked to, which
/// reads the headers of models, work files and packages
pub fn export(
    snapshot: &Snapshot,
    with_links: bool,
    folder: Option<&str>,
    out: &mut impl Write,
) -> Result<ExportSummary, String> {
    let Snapshot { library, lists, .. } = snapshot;
    let mut tags_of: HashMap<&str, Vec<&str>> = HashMap::new();
    for tag in &lists.tags {
        for path in tag.files.iter() {
            tags_of.entry(path.as_str()).or_default().push(&tag.name);
        }
    }
    // only files below this folder, when one was given
    let folder = folder
        .map(|f| f.trim().trim_end_matches(['\\', '/']).replace('/', "\\"))
        .filter(|f| !f.is_empty());
    let below = |path: &str| match &folder {
        None => true,
        Some(folder) => {
            path.len() > folder.len()
                && path.is_char_boundary(folder.len())
                && path.as_bytes()[folder.len()] == b'\\'
                && path[..folder.len()].eq_ignore_ascii_case(folder)
        }
    };
    let mut summary = ExportSummary {
        files: 0,
        tagged: 0,
    };
    for file in &library.files {
        if !below(&file.path) || !packed::exists(Path::new(&file.path)) {
            continue;
        }
        let (root, relative) = root_of(&library.roots, &file.path);
        let tags: Vec<String> = tags_of
            .get(file.path.as_str())
            .map(|names| names.iter().map(|name| (*name).to_owned()).collect())
            .unwrap_or_default();
        if !tags.is_empty() {
            summary.tagged += 1;
        }
        let (linked, missing) = if with_links {
            let stored = links::stored(Path::new(&file.path));
            let mut linked: Vec<LinkedInfo> = links::find(library, file, &stored)
                .into_iter()
                .map(|link| LinkedInfo {
                    path: link.file.path.clone(),
                    how: match link.how {
                        links::How::Stored => "stored",
                        links::How::Name => "name",
                    },
                })
                .collect();
            for (other, on) in lists.links.of(&file.path) {
                if on && !linked.iter().any(|l| l.path == other) {
                    linked.push(LinkedInfo {
                        path: other.to_owned(),
                        how: "hand",
                    });
                }
            }
            let missing = links::missing(library, file, &stored);
            (Some(linked), Some(missing))
        } else {
            (None, None)
        };
        let entry = ExportEntry {
            path: file.path.clone(),
            name: file.name().to_owned(),
            folder: file
                .path
                .rfind('\\')
                .map_or(String::new(), |i| file.path[..i].to_owned()),
            root: root.to_owned(),
            relative: relative.to_owned(),
            kind: file.kind.label().to_owned(),
            extension: file.extension().to_owned(),
            size: file.size,
            modified: file.modified,
            tags,
            linked,
            missing,
        };
        let line = serde_json::to_string(&entry)
            .map_err(|e| format!("cannot encode {}: {e}", file.path))?;
        writeln!(out, "{line}").map_err(|e| format!("cannot write the export: {e}"))?;
        summary.files += 1;
    }
    out.flush()
        .map_err(|e| format!("cannot write the export: {e}"))?;
    Ok(summary)
}

pub struct Preview {
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub png: Vec<u8>,
}

pub fn preview(snapshot: &Snapshot, wanted: &str) -> Result<Preview, String> {
    let file = resolve(&snapshot.library, wanted)
        .ok_or_else(|| format!("'{wanted}' is not in the Yoink index"))?;
    if !packed::exists(Path::new(&file.path)) {
        return Err(format!("{} is missing on disk", file.path));
    }
    let picture = thumbs::make(Path::new(&file.path))
        .map_err(|e| format!("cannot make a preview of {}: {e}", file.path))?;
    let mut png = Vec::new();
    picture
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|e| format!("cannot encode the preview: {e}"))?;
    Ok(Preview {
        path: file.path.clone(),
        width: picture.width(),
        height: picture.height(),
        png,
    })
}

#[derive(Serialize)]
pub struct FolderInfo {
    pub path: String,
    pub files: u32,
    pub code: u32,
}

#[derive(Serialize)]
pub struct CollectionInfo {
    pub id: i64,
    pub name: String,
    pub file_count: usize,
}

#[derive(Serialize)]
pub struct TagInfo {
    pub name: String,
    pub file_count: usize,
}

#[derive(Serialize)]
pub struct ListsResult {
    pub roots: Vec<String>,
    pub folders: Vec<FolderInfo>,
    pub favourites: Vec<String>,
    pub collections: Vec<CollectionInfo>,
    pub tags: Vec<TagInfo>,
    pub file_count: usize,
}

pub fn lists(snapshot: &Snapshot) -> ListsResult {
    let Snapshot { library, lists, .. } = snapshot;
    let folders = library
        .dirs
        .iter()
        .map(|dir| {
            let count = library.counts.get(dir).copied().unwrap_or_default();
            FolderInfo {
                path: dir.clone(),
                files: count.all,
                code: count.code,
            }
        })
        .collect();
    let collections = lists
        .collections
        .iter()
        .map(|c| CollectionInfo {
            id: c.id,
            name: c.name.clone(),
            file_count: c.files.len(),
        })
        .collect();
    let tags = lists
        .tags
        .iter()
        .map(|t| TagInfo {
            name: t.name.clone(),
            file_count: t.files.len(),
        })
        .collect();
    ListsResult {
        roots: library.roots.clone(),
        folders,
        favourites: lists.favourites.clone(),
        collections,
        tags,
        file_count: library.files.len(),
    }
}

/// used by scripts that read the JSON form
pub fn as_value<T: Serialize>(value: &T) -> serde_json::Value {
    serde_json::to_value(value).unwrap_or(serde_json::Value::Null)
}

pub fn copy_assets(snapshot: &Snapshot, files: &[String], to: &str) -> Result<String, String> {
    let roots: Vec<std::path::PathBuf> = snapshot
        .library
        .roots
        .iter()
        .map(std::path::PathBuf::from)
        .collect();
    let sources: Vec<std::path::PathBuf> = files.iter().map(std::path::PathBuf::from).collect();
    match crate::export::copy_with_textures(Path::new(to), &sources, &roots) {
        Ok(message) => Ok(message),
        // a folder inside the library is copied by the running app, so the index follows
        Err(e) if e.contains("in your library") => {
            let answer = app_call(
                &crate::indexer::data_dir(),
                serde_json::json!({"action": "copy", "files": files, "to": to}),
            )
            .map_err(|e| {
                if e == APP_NEEDED {
                    format!(
                        "Copying into a folder inside the library needs Yoink running. {APP_NEEDED}"
                    )
                } else {
                    e
                }
            })?;
            Ok(answer
                .get("message")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("copied")
                .to_owned())
        }
        Err(e) => Err(e),
    }
}

const APP_NEEDED: &str = "Yoink isn't running, or changes by coding agents are turned off. Start Yoink, turn on 'Let coding agents make changes' in the About panel and try again.";

/// sends one change to the running app and waits for it to be saved
pub fn app_request(data_dir: &Path, request: serde_json::Value) -> Result<(), String> {
    app_call(data_dir, request).map(|_| ())
}

/// sends one request to the running app and returns its full answer
pub fn app_call(data_dir: &Path, request: serde_json::Value) -> Result<serde_json::Value, String> {
    let text =
        std::fs::read_to_string(data_dir.join("agent.json")).map_err(|_| APP_NEEDED.to_owned())?;
    let info: serde_json::Value = serde_json::from_str(&text)
        .map_err(|_| "Yoink's listener file cannot be read. Restart Yoink.".to_owned())?;
    let port = info
        .get("port")
        .and_then(serde_json::Value::as_u64)
        .and_then(|p| u16::try_from(p).ok())
        .ok_or_else(|| "Yoink's listener file has no port. Restart Yoink.".to_owned())?;
    let key = info
        .get("key")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "Yoink's listener file has no key. Restart Yoink.".to_owned())?;
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(3))
        .map_err(|_| APP_NEEDED.to_owned())?;
    stream
        // longer than the app itself waits, or a job that goes through looks failed
        .set_read_timeout(Some(crate::indexer::LONG_JOB + Duration::from_secs(30)))
        .map_err(|e| format!("cannot talk to Yoink: {e}"))?;
    stream
        .set_write_timeout(Some(Duration::from_secs(3)))
        .map_err(|e| format!("cannot talk to Yoink: {e}"))?;
    let mut body = request;
    body["key"] = serde_json::Value::String(key.to_owned());
    let line =
        serde_json::to_string(&body).map_err(|e| format!("cannot encode the request: {e}"))?;
    stream
        .write_all(line.as_bytes())
        .and_then(|()| stream.write_all(b"\n"))
        .and_then(|()| stream.flush())
        .map_err(|e| format!("cannot send to Yoink: {e}"))?;
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply).map_err(|e| {
        format!("Yoink did not answer: {e}. The job may still finish: check before trying again")
    })?;
    let answer: serde_json::Value = serde_json::from_str(&reply)
        .map_err(|_| "Yoink sent an answer that cannot be read".to_owned())?;
    if answer.get("ok").and_then(serde_json::Value::as_bool) == Some(true) {
        Ok(answer)
    } else {
        Err(answer
            .get("error")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("Yoink refused the change")
            .to_owned())
    }
}

pub fn move_files(
    data_dir: &Path,
    moves: Vec<(String, String)>,
    code: Option<String>,
) -> Result<serde_json::Value, String> {
    let moves: Vec<serde_json::Value> = moves
        .into_iter()
        .map(|(from, to)| serde_json::json!({"from": from, "to": to}))
        .collect();
    let mut request = serde_json::json!({"action": "move", "moves": moves});
    if let Some(code) = code {
        request["code"] = serde_json::Value::String(code);
    }
    app_call(data_dir, request)
}

#[derive(Serialize)]
pub struct DuplicateGroup {
    pub size: u64,
    pub wasted: u64,
    pub files: Vec<String>,
}

#[derive(Serialize)]
pub struct DuplicatesResult {
    pub groups: usize,
    pub wasted: u64,
    pub items: Vec<DuplicateGroup>,
}

/// files of the same size, largest wasted space first; size zero is ignored
pub fn duplicates(snapshot: &Snapshot, min_size: u64, limit: usize) -> DuplicatesResult {
    let mut groups: Vec<DuplicateGroup> = duplicates::same_size(&snapshot.library, min_size)
        .into_iter()
        .filter_map(|set| {
            let size = set[0].size;
            let files: Vec<String> = set
                .iter()
                .filter(|f| Path::new(&f.path).is_file())
                .map(|f| f.path.clone())
                .collect();
            (files.len() > 1).then(|| DuplicateGroup {
                size,
                wasted: size.saturating_mul(files.len() as u64 - 1),
                files,
            })
        })
        .collect();
    groups.sort_by(|a, b| b.wasted.cmp(&a.wasted).then_with(|| a.size.cmp(&b.size)));
    let total_wasted: u64 = groups.iter().map(|g| g.wasted).sum();
    let total_groups = groups.len();
    groups.truncate(limit.max(1));
    DuplicatesResult {
        groups: total_groups,
        wasted: total_wasted,
        items: groups,
    }
}

pub fn queue_delete(
    data_dir: &Path,
    files: Vec<String>,
    reason: Option<String>,
    remove: bool,
) -> Result<serde_json::Value, String> {
    app_call(
        data_dir,
        serde_json::json!({
            "action": "queue-delete",
            "files": files,
            "reason": reason.unwrap_or_default(),
            "remove": remove,
        }),
    )
}

/// fetches Git LFS files from their server, for coding agents
pub fn download_lfs(data_dir: &Path, files: &[String]) -> Result<Vec<String>, String> {
    if files.is_empty() {
        return Err("download needs at least one file path".into());
    }
    // it changes files, and only answers while agents may do that
    app_call(data_dir, serde_json::json!({"action": "ping"}))?;
    let paths: Vec<PathBuf> = files.iter().map(PathBuf::from).collect();
    for path in &paths {
        let size = path.metadata().map_or(0, |m| m.len());
        if crate::lfs::stand_in(path, size).is_none() {
            return Err(format!("{} is not a Git LFS pointer", path.display()));
        }
    }
    crate::repo::download_all(&paths, false)?;
    Ok(files.to_vec())
}

pub fn undo(data_dir: &Path, id: Option<i64>) -> Result<serde_json::Value, String> {
    let mut request = serde_json::json!({"action": "undo"});
    if let Some(id) = id {
        request["id"] = serde_json::json!(id);
    }
    app_call(data_dir, request)
}

/// checks that each path is in the index and returns its stored spelling
pub fn known_files(snapshot: &Snapshot, files: &[String]) -> Result<Vec<String>, String> {
    if files.is_empty() {
        return Err("no files given".into());
    }
    files
        .iter()
        .map(|wanted| {
            resolve(&snapshot.library, wanted)
                .map(|f| f.path.clone())
                .ok_or_else(|| format!("'{wanted}' is not in the Yoink index"))
        })
        .collect()
}

pub fn tag(
    data_dir: &Path,
    snapshot: &Snapshot,
    name: &str,
    files: &[String],
    on: bool,
) -> Result<(), String> {
    let files = known_files(snapshot, files)?;
    app_request(
        data_dir,
        serde_json::json!({
            "action": if on { "tag" } else { "untag" },
            "name": name,
            "files": files,
        }),
    )
}

pub fn collect(
    data_dir: &Path,
    snapshot: &Snapshot,
    name: &str,
    add: &[String],
    remove: &[String],
) -> Result<(), String> {
    let add = if add.is_empty() {
        Vec::new()
    } else {
        known_files(snapshot, add)?
    };
    let remove = if remove.is_empty() {
        Vec::new()
    } else {
        known_files(snapshot, remove)?
    };
    if add.is_empty() && remove.is_empty() {
        return Err("collect needs files to add or remove".into());
    }
    app_request(
        data_dir,
        serde_json::json!({
            "action": "collect",
            "name": name,
            "add": add,
            "remove": remove,
        }),
    )
}

pub fn link(
    data_dir: &Path,
    snapshot: &Snapshot,
    a: &str,
    b: &str,
    on: bool,
) -> Result<(), String> {
    let pair = known_files(snapshot, &[a.to_owned(), b.to_owned()])?;
    app_request(
        data_dir,
        serde_json::json!({
            "action": if on { "link" } else { "unlink" },
            "a": pair[0],
            "b": pair[1],
        }),
    )
}

pub fn send_assets(files: &[String], to: &str) -> Result<String, String> {
    let sources: Vec<std::path::PathBuf> = files.iter().map(std::path::PathBuf::from).collect();
    if sources.is_empty() {
        return Err("Select a file first".into());
    }
    let sources = crate::export::Sending::from(sources);
    match to.to_ascii_lowercase().as_str() {
        "blender" => crate::export::send_to_blender(&sources),
        "unreal" => {
            let editors = crate::export::unreal_editors()?;
            crate::export::send_to_unreal(&editors[0], &sources)
        }
        "houdini" => crate::export::App::Houdini.send(&sources.files, None),
        "maya" => crate::export::App::Maya.send(&sources.files, None),
        "painter" => crate::export::App::Painter.send(&sources.files, None),
        other => Err(format!(
            "unknown send target '{other}'; use blender, unreal, houdini, maya or painter"
        )),
    }
}

/// what `send` would import, for a plugin to run. `materials_from` sends the materials
/// found in the files instead of the files
pub fn stage(
    files: &[String],
    to: &str,
    materials_from: Option<&Snapshot>,
) -> Result<Staged, String> {
    let unreal = match to.to_ascii_lowercase().as_str() {
        "blender" => false,
        "unreal" => true,
        other => {
            return Err(format!(
                "unknown stage target '{other}'; use blender or unreal"
            ));
        }
    };
    let sending = match materials_from {
        None => Sending::from(files.iter().map(PathBuf::from).collect::<Vec<_>>()),
        Some(snapshot) => {
            let picked = known_files(snapshot, files)?;
            let picked: Vec<_> = picked
                .iter()
                .filter_map(|path| resolve(&snapshot.library, path).cloned())
                .collect();
            let materials = materials::for_files(&snapshot.library, &picked);
            if materials.is_empty() {
                return Err("no texture set found for the picked files".into());
            }
            Sending {
                materials,
                ..Sending::default()
            }
        }
    };
    export::stage(&sending, unreal)
}
