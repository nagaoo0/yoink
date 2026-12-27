//! `bench <folder>`, `bench --thumbs <folder>` or `bench --synthetic <rows>`,
//! with YOINK_DATA set

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use yoink::indexer::{Indexer, Tag, Update};
use yoink::library::{File, Kind, Library, Query, Sort, SortBy};
use yoink::store::{Changes, Store};
use yoink::thumbs::{self, Made, Thumbs, worker};

use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const TYPED: [&str; 4] = ["tree", "rock normal", "character.fbx", "wood floor png"];

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // the thumbnail makers are this program again
    if args.first().is_some_and(|a| a == "--thumb-worker") {
        return worker::serve();
    }
    // never measure in the real data folder
    let Some(base) = std::env::var_os("YOINK_DATA") else {
        return eprintln!("set YOINK_DATA to a scratch folder");
    };
    let data = PathBuf::from(base).join(format!("bench-{}", std::process::id()));
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["--synthetic", rows] => match rows.parse() {
            Ok(rows) => synthetic(&data, rows),
            Err(_) => eprintln!("not a number: {rows}"),
        },
        ["--thumbs", folder] if Path::new(folder).is_dir() => thumbnails(&data, Path::new(folder)),
        [folder] if Path::new(folder).is_dir() => scan(&data, Path::new(folder)),
        _ => eprintln!("usage: bench [--thumbs] <folder> | bench --synthetic <rows>"),
    }
    let _ = std::fs::remove_dir_all(data);
}

fn start(data: &Path) -> (Indexer, Receiver<Update>) {
    let (tx, rx) = mpsc::channel();
    let indexer = Indexer::start(data.to_owned(), move |u| {
        let _ = tx.send(u);
    });
    (indexer, rx)
}

/// waits for the scan to end, keeping the last library; returns how many were published
fn scanned(updates: &Receiver<Update>, library: &mut Arc<Library>) -> usize {
    let mut published = 0;
    for update in updates {
        match update {
            Update::Library(new) => {
                *library = new;
                published += 1;
            }
            Update::Error(e) => println!("error: {e}"),
            Update::Scanning(None) => break,
            Update::Scanning(Some(_)) | Update::Lists(_) => {}
        }
    }
    published
}

fn first_library(updates: &Receiver<Update>) -> Arc<Library> {
    for update in updates {
        match update {
            Update::Library(library) => return library,
            Update::Error(e) => println!("error: {e}"),
            Update::Scanning(_) | Update::Lists(_) => {}
        }
    }
    Arc::default()
}

fn ms(time: Duration) -> String {
    format!("{:.1} ms", time.as_secs_f64() * 1000.0)
}

fn scan(data: &Path, folder: &Path) {
    let mut library = Arc::default();
    let time = Instant::now();
    let (indexer, updates) = start(data);
    indexer.add_folder(folder.to_owned());
    scanned(&updates, &mut library);
    println!(
        "first scan: {} ({} files)",
        ms(time.elapsed()),
        library.files.len()
    );
    stop(indexer, &updates);

    let time = Instant::now();
    let (indexer, updates) = start(data);
    let mut library = first_library(&updates);
    println!("startup to first library: {}", ms(time.elapsed()));
    let time = Instant::now();
    let published = scanned(&updates, &mut library);
    println!(
        "rescan: {} (published again {published} times)",
        ms(time.elapsed())
    );
    stop(indexer, &updates);
    search(&library);
}

/// waits for the thread, so the database can be removed afterwards
fn stop(indexer: Indexer, updates: &Receiver<Update>) {
    drop(indexer);
    updates.iter().for_each(drop);
}

fn synthetic(data: &Path, rows: usize) {
    const WORDS: [&str; 8] = [
        "tree",
        "Rock",
        "character",
        "wood",
        "floor",
        "metal",
        "normal",
        "Props",
    ];
    const EXTENSIONS: [&str; 6] = ["png", "fbx", "blend", "wav", "jpg", "py"];
    // a root that does not exist, so the indexer keeps the rows as they are
    let root = data.join("missing").to_string_lossy().into_owned();
    let word = |i: usize| WORDS[i % WORDS.len()];
    let files = (0..rows)
        .map(|i| {
            let path = format!(
                "{root}\\{} pack {}\\{}\\{}_{}_{i}.{}",
                word(i / 5000),
                i / 1000,
                word(i / 100),
                word(i),
                word(i / 8),
                EXTENSIONS[i / 3 % EXTENSIONS.len()],
            );
            Arc::new(File::new(path, i as u64, 0))
        })
        .collect();
    let changes = Changes {
        roots: Some(vec![root]),
        put: files,
        ..Changes::default()
    };
    let time = Instant::now();
    if let Err(e) = Store::open(data).and_then(|mut store| store.apply(&changes)) {
        return println!("error: {e}");
    }
    println!("store write: {} ({rows} rows)", ms(time.elapsed()));
    drop(changes);

    let time = Instant::now();
    let (indexer, updates) = start(data);
    let library = first_library(&updates);
    println!("startup to first library: {}", ms(time.elapsed()));
    stop(indexer, &updates);
    search(&library);
}

/// the slowest filtered view: a kind filter inside a collection of every other file
fn filtered(library: &Library) {
    let only: BTreeSet<String> = library
        .files
        .iter()
        .step_by(2)
        .map(|f| f.path.clone())
        .collect();
    let query = Query {
        only: Some(Arc::new(only)),
        kinds: vec![Kind::Model, Kind::Texture],
        ..Query::default()
    };
    let time = Instant::now();
    let found = library.search(&query).files.len();
    println!(
        "kinds in a collection: {} ({found} found)",
        ms(time.elapsed())
    );
    for (text, chosen) in [(".fbx", ""), ("ext:fbx wood", ""), ("", "wav")] {
        let query = Query {
            text: text.into(),
            extensions: (!chosen.is_empty())
                .then(|| chosen.into())
                .into_iter()
                .collect(),
            ..Query::default()
        };
        let (time, found) = worst(|| library.search(&query).files.len());
        println!("extension {text}{chosen}: {} ({found} found)", ms(time));
    }
}

/// the slowest of a few runs
fn worst(mut run: impl FnMut() -> usize) -> (Duration, usize) {
    let mut found = 0;
    let times = (0..7).map(|_| {
        let time = Instant::now();
        found = run();
        time.elapsed()
    });
    (times.max().unwrap_or_default(), found)
}

fn index_and_sort(library: &Library) {
    let (time, _) = worst(|| {
        Library::new(library.roots.clone(), library.files.clone())
            .dirs
            .len()
    });
    println!("Library::new: {}", ms(time));
    for by in [
        SortBy::Relevance,
        SortBy::Name,
        SortBy::Type,
        SortBy::Extension,
        SortBy::Size,
        SortBy::Modified,
    ] {
        let query = Query {
            sort: Sort {
                by,
                descending: false,
            },
            show_code: true,
            ..Query::default()
        };
        let (time, found) = worst(|| library.search(&query).files.len());
        println!("sort by {by:?}: {} ({found} rows)", ms(time));
    }
}

/// 20 tags, each on every `every`th file
fn tags(library: &Library, every: usize) -> Vec<Tag> {
    (0..20)
        .map(|i| Tag {
            name: format!("tag{i} wooden"),
            files: Arc::new(
                library
                    .files
                    .iter()
                    .skip(i)
                    .step_by(every)
                    .map(|f| f.path.clone())
                    .collect(),
            ),
        })
        .collect()
}

fn search(library: &Library) {
    filtered(library);
    index_and_sort(library);
    typing(library, "", &[], &[]);
    // one file in twenty tagged, then every file
    typing(library, " with few tags", &tags(library, 400), &[]);
    let tags = tags(library, 20);
    let chosen = ["tag3 wooden".to_owned()];
    typing(library, " with tags", &tags, &[]);
    typing(library, " with a chosen tag", &tags, &chosen);
    let query = Query {
        text: "#tag".into(),
        tags: tags.clone(),
        ..Query::default()
    };
    let (time, found) = worst(|| library.search(&query).files.len());
    println!(
        "search #tag, every file tagged: {} ({found} found)",
        ms(time)
    );
}

fn typing(library: &Library, what: &str, tags: &[Tag], tagged: &[String]) {
    for text in TYPED {
        let mut times = Vec::new();
        let mut found = 0;
        for (i, c) in text.char_indices() {
            let query = Query {
                text: text[..i + c.len_utf8()].to_owned(),
                tags: tags.to_vec(),
                tagged: tagged.to_vec(),
                ..Query::default()
            };
            let time = Instant::now();
            found = library.search(&query).files.len();
            times.push(time.elapsed());
        }
        times.sort_unstable();
        println!(
            "search {text:?}{what}: median {}, worst {} ({found} found)",
            ms(times[times.len() / 2]),
            ms(times[times.len() - 1])
        );
    }
}

/// the worst of a few searches typed one letter at a time
fn keystroke(library: &Library) -> Duration {
    let mut worst = Duration::ZERO;
    for text in TYPED {
        for (i, c) in text.char_indices() {
            let query = Query {
                text: text[..i + c.len_utf8()].to_owned(),
                ..Query::default()
            };
            let time = Instant::now();
            library.search(&query);
            worst = worst.max(time.elapsed());
        }
    }
    worst
}

fn peak_of_this_process() -> usize {
    let mut counters = PROCESS_MEMORY_COUNTERS::default();
    // SAFETY: windows writes at most the size passed into a live value
    unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut counters,
            size_of_val(&counters) as u32,
        );
    }
    counters.PeakWorkingSetSize
}

fn thumbnails(data: &Path, folder: &Path) {
    let mut library: Arc<Library> = Arc::default();
    let (indexer, updates) = start(data);
    indexer.add_folder(folder.to_owned());
    scanned(&updates, &mut library);
    stop(indexer, &updates);
    let wanted = library
        .files
        .iter()
        .filter(|f| thumbs::has_maker(&f.path))
        .count();
    println!("{} files, {wanted} with a thumbnail", library.files.len());
    let idle = (0..5)
        .map(|_| keystroke(&library))
        .max()
        .unwrap_or_default();

    let exe = std::env::current_exe().expect("own path");
    let thumbs = Thumbs::start(data, exe, || {});
    let made = thumbs.watch();
    let time = Instant::now();
    thumbs.set_library(library.clone());
    let mut all: Vec<Made> = Vec::new();
    let mut busy = Duration::ZERO;
    while all.len() < wanted {
        match made.recv_timeout(Duration::from_millis(100)) {
            Ok(one) => all.push(one),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Some(e) = thumbs.take_error() {
                    return println!("error: {e}");
                }
                busy = busy.max(keystroke(&library));
            }
            Err(e) => return println!("error: {e}"),
        }
    }
    println!("total: {:.1} s", time.elapsed().as_secs_f64());
    report(&all);
    drop(thumbs);

    let size: u64 = ["thumbs.db", "thumbs.db-wal"]
        .iter()
        .filter_map(|name| std::fs::metadata(data.join(name)).ok())
        .map(|m| m.len())
        .sum();
    println!("cache: {} MB", size >> 20);
    let (child, children) = worker::peak_memory();
    println!(
        "peak memory: app {} MB, one child {} MB, all children {} MB",
        peak_of_this_process() >> 20,
        child >> 20,
        children >> 20
    );
    println!("worst keystroke: idle {}, working {}", ms(idle), ms(busy));
}

fn report(all: &[Made]) {
    let mut extensions: BTreeMap<String, Vec<&Made>> = BTreeMap::new();
    let mut reasons: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for made in all {
        let extension = Path::new(&made.path).extension().unwrap_or_default();
        let extension = extension.to_string_lossy().to_lowercase();
        extensions.entry(extension).or_default().push(made);
        if let Some(reason) = &made.failed {
            reasons.entry(reason).or_default().push(&made.path);
        }
    }
    println!("extension  count  failed    median     worst");
    for (extension, mut list) in extensions {
        list.sort_unstable_by_key(|m| m.time);
        println!(
            "{extension:9} {:6} {:7} {:>9} {:>9}",
            list.len(),
            list.iter().filter(|m| m.failed.is_some()).count(),
            ms(list[list.len() / 2].time),
            ms(list[list.len() - 1].time)
        );
    }
    for (reason, paths) in reasons {
        println!("failed: {reason} ({})", paths.len());
        for path in paths.iter().take(3) {
            println!("    {path}");
        }
    }
    let mut slowest: Vec<&Made> = all.iter().collect();
    slowest.sort_unstable_by_key(|m| std::cmp::Reverse(m.time));
    for made in slowest.iter().take(3) {
        println!("slow: {} {}", ms(made.time), made.path);
    }
}
