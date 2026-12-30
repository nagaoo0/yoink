use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use yoink::indexer::{Indexer, Lists, Update};
use yoink::library::{File, FolderCount, Kind, Library, Query, Sort, SortBy};
use yoink::marks::{Give, Label, Mark};
use yoink::origins::{Origin, Sell};

/// a folder of its own for each test, with `lib` to index and `data` for the index
struct Temp(PathBuf);

impl Temp {
    fn new(test: &str, files: &[&str]) -> Temp {
        let name = format!("{}-{test}", std::process::id());
        // with the slashes windows uses, whatever the build folder was given with
        let base: PathBuf = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .components()
            .collect();
        let temp = Temp(base.join(name));
        fs::create_dir_all(temp.path("lib")).unwrap();
        for file in files {
            temp.write(file, "x");
        }
        temp
    }

    fn path(&self, rel: &str) -> PathBuf {
        rel.split('/').fold(self.0.clone(), |p, part| p.join(part))
    }

    fn write(&self, rel: &str, content: &str) {
        let path = self.path("lib").join(rel.replace('/', "\\"));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct App {
    indexer: Indexer,
    updates: Receiver<Update>,
    library: Arc<Library>,
    lists: Arc<Lists>,
    errors: Vec<String>,
}

impl App {
    fn start(temp: &Temp) -> App {
        App::with_data(temp.path("data"))
    }

    fn with_data(data: PathBuf) -> App {
        let (tx, updates) = mpsc::channel();
        let indexer = Indexer::start(data, move |u| {
            let _ = tx.send(u);
        });
        App {
            indexer,
            updates,
            library: Arc::default(),
            lists: Arc::default(),
            errors: Vec::new(),
        }
    }

    fn next(&mut self) -> Update {
        let update = self.updates.recv_timeout(Duration::from_secs(10));
        let update = update.expect("no update from the indexer");
        match &update {
            Update::Library(library) => self.library = library.clone(),
            Update::Error(e) => self.errors.push(e.clone()),
            Update::Lists(lists) => self.lists = lists.clone(),
            Update::Scanning(_) => {}
        }
        update
    }

    /// the lists after the next change to them
    fn changed(&mut self) -> Arc<Lists> {
        while !matches!(self.next(), Update::Lists(_)) {}
        self.lists.clone()
    }

    fn loaded(&mut self) {
        while !matches!(self.next(), Update::Library(_)) {}
    }

    /// takes updates until `done`
    fn until(&mut self, done: impl Fn(&App) -> bool) {
        while !done(self) {
            self.next();
        }
    }

    fn path(&self, name: &str) -> String {
        let file = self.library.files.iter().find(|f| f.name() == name);
        file.expect("not indexed").path.clone()
    }

    fn scanned(&mut self) {
        while !matches!(self.next(), Update::Scanning(None)) {}
    }

    fn add(&mut self, path: &Path) {
        self.indexer.add_folder(path.to_owned());
        self.scanned();
    }

    fn wait_for(&mut self, names: &[&str]) {
        while self.names("") != names {
            self.next();
        }
    }

    fn loaded_count(&mut self, count: usize) {
        self.until(|a| a.library.files.len() == count);
    }

    /// file names in result order
    fn names(&self, text: &str) -> Vec<String> {
        self.search(Query {
            text: text.into(),
            ..Query::default()
        })
    }

    fn search(&self, query: Query) -> Vec<String> {
        let found = self.library.search(&query).files;
        found.iter().map(|f| f.name().to_owned()).collect()
    }

    /// returns once the thread is gone and the index is closed
    fn stop(self) {
        drop(self.indexer);
        while self.updates.recv_timeout(Duration::from_secs(10)).is_ok() {}
    }
}

#[test]
fn scan_reads_nested_folders_and_skips_junk() {
    let temp = Temp::new(
        "scan",
        &[
            "a/b/c/deep.fbx",
            "top.png",
            "__MACOSX/top.png",
            "a/._top.png",
        ],
    );
    fs::create_dir(temp.path("lib").join("empty")).unwrap();
    let mut app = App::start(&temp);
    app.add(&temp.path("lib"));
    assert_eq!(app.names(""), ["deep.fbx", "top.png"]);
    let root = temp.path("lib").to_str().unwrap().to_owned();
    let below: Vec<_> = app.library.dirs.iter().map(|d| &d[root.len()..]).collect();
    assert_eq!(below, ["", "\\a", "\\a\\b", "\\a\\b\\c"]);
    assert!(app.errors.is_empty(), "{:?}", app.errors);
    app.stop();
}

#[test]
fn search_rules() {
    let temp = Temp::new(
        "search",
        &[
            "rock/a.png",
            "z/Big Rock.fbx",
            "rockets/b.png",
            "z/rock.py",
            "Ünï/Épée.obj",
        ],
    );
    let mut app = App::start(&temp);
    app.add(&temp.path("lib"));
    assert_eq!(app.names("ROCK"), ["Big Rock.fbx", "a.png", "b.png"]);
    assert_eq!(app.names("fbx  big"), ["Big Rock.fbx"]);
    assert_eq!(app.names("ünï ÉPÉE"), ["Épée.obj"]);

    let folder = Some(temp.path("lib/rock").to_str().unwrap().to_owned());
    let query = Query {
        folder,
        ..Query::default()
    };
    assert_eq!(app.search(query), ["a.png"]);

    let query = Query {
        text: "rock".into(),
        show_code: true,
        ..Query::default()
    };
    assert!(app.search(query).iter().any(|n| n == "rock.py"));
    app.stop();
}

#[test]
fn rescan_after_restart_finds_changes() {
    let temp = Temp::new("restart", &["keep.png", "change.png", "old/remove.png"]);
    let mut app = App::start(&temp);
    app.add(&temp.path("lib"));
    app.stop();

    temp.write("change.png", "longer");
    temp.write("new/added.png", "x");
    fs::remove_dir_all(temp.path("lib/old")).unwrap();

    let mut app = App::start(&temp);
    app.loaded();
    assert_eq!(app.names(""), ["change.png", "keep.png", "remove.png"]);
    app.scanned();
    assert_eq!(app.names(""), ["change.png", "keep.png", "added.png"]);
    assert_eq!(app.library.files[0].size, 6);
    app.stop();
}

/// writes a zip holding these files into the library
fn zip(temp: &Temp, rel: &str, files: &[&str]) {
    let path = temp.path("lib").join(rel.replace('/', "\\"));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut zip = zip::ZipWriter::new(fs::File::create(path).unwrap());
    for file in files {
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file(*file, options).unwrap();
        zip.write_all(b"x").unwrap();
    }
    zip.finish().unwrap();
}

#[test]
fn files_in_a_zip_are_found_and_follow_it() {
    let temp = Temp::new("zip", &[]);
    zip(&temp, "props.zip", &["Textures/wood.png", "crate.fbx"]);
    let mut app = App::start(&temp);
    app.add(&temp.path("lib"));
    app.loaded_count(3);
    assert_eq!(app.names("wood"), ["wood.png"]);
    let wood = app.path("wood.png");
    assert!(wood.ends_with(r"\lib\props.zip\Textures\wood.png"));
    app.indexer.tag("t", vec![wood]);
    app.changed();
    app.stop();

    let mut app = App::start(&temp);
    app.scanned();
    assert_eq!(app.library.files.len(), 3);
    assert_eq!(app.lists.tags[0].files.len(), 1);

    // a renamed zip takes what is in it along, with its tags
    fs::rename(temp.path("lib/props.zip"), temp.path("lib/kit.zip")).unwrap();
    let wood = format!(r"{}\kit.zip\Textures\wood.png", app.library.roots[0]);
    app.until(|a| {
        a.library.files.iter().any(|f| f.path == wood)
            && a.library.files.len() == 3
            && a.lists.tags[0].files.contains(&wood)
    });

    zip(
        &temp,
        "kit.zip",
        &["Textures/wood.png", "new.png", "more.png"],
    );
    app.until(|a| sorted(a, ".png") == ["more.png", "new.png", "wood.png"]);
    assert!(app.names("crate").is_empty());
    assert!(app.lists.tags[0].files.contains(&wood));

    fs::remove_file(temp.path("lib/kit.zip")).unwrap();
    app.until(|a| a.library.files.is_empty());
    assert!(app.errors.is_empty(), "{:?}", app.errors);
    app.stop();
}

#[test]
fn a_folder_called_like_a_zip_is_a_folder() {
    let temp = Temp::new("zip-folder", &["x.zip/plain.png"]);
    zip(&temp, "x.zip/real.zip", &["packed.png"]);
    let mut app = App::start(&temp);
    app.add(&temp.path("lib"));
    app.loaded_count(3);
    app.indexer.rescan(&app.library.roots[0]);
    app.scanned();
    assert_eq!(sorted(&app, ""), ["packed.png", "plain.png", "real.zip"]);
    app.stop();
}

#[test]
fn watching_sees_create_rename_and_delete() {
    let temp = Temp::new("watch", &["dir/one.png"]);
    let mut app = App::start(&temp);
    app.add(&temp.path("lib"));

    temp.write("two.png", "x");
    app.wait_for(&["one.png", "two.png"]);

    fs::rename(temp.path("lib/dir"), temp.path("lib/Dir")).unwrap();
    fs::rename(temp.path("lib/Dir"), temp.path("lib/zed")).unwrap();
    app.wait_for(&["two.png", "one.png"]);
    assert!(app.library.files[1].path.ends_with("\\zed\\one.png"));

    fs::rename(temp.path("lib/zed"), temp.path("lib/Zed")).unwrap();
    while !app.library.files[0].path.ends_with("\\Zed\\one.png") {
        app.next();
    }
    assert_eq!(app.library.files.len(), 2);

    fs::remove_dir_all(temp.path("lib/Zed")).unwrap();
    app.wait_for(&["two.png"]);
    app.stop();
}

#[test]
fn a_file_moved_to_another_source_keeps_its_lists() {
    let temp = Temp::new("cross-root", &["a/one.png", "b/two.png"]);
    let mut app = App::start(&temp);
    app.add(&temp.path("lib/a"));
    app.add(&temp.path("lib/b"));
    let one = app.path("one.png");
    app.indexer.tag("rock", vec![one.clone()]);
    app.changed();
    app.indexer.create_collection("Props", vec![one.clone()]);
    app.changed();

    fs::rename(temp.path("lib/a/one.png"), temp.path("lib/b/one.png")).unwrap();
    while !app
        .library
        .files
        .iter()
        .any(|f| f.name() == "one.png" && f.path.contains("\\b\\"))
    {
        app.next();
    }
    let moved = app.path("one.png");
    app.until(|app| {
        app.lists.tags[0].files.contains(&moved) && app.lists.collections[0].files.contains(&moved)
    });
    assert!(!app.lists.tags[0].files.contains(&one));
    app.stop();
}

#[test]
fn missing_root_keeps_its_files() {
    let temp = Temp::new("missing", &["a/one.png", "a/two.png"]);
    let mut app = App::start(&temp);
    app.add(&temp.path("lib"));
    let root = app.library.roots[0].clone();

    // while running: what happens in the renamed folder is not about this root
    fs::rename(temp.path("lib"), temp.path("away")).unwrap();
    fs::remove_file(temp.path("away/a/two.png")).unwrap();
    app.until(|app| !app.library.offline.is_empty());
    assert_eq!(app.library.offline, std::slice::from_ref(&root));
    assert_eq!(app.names(""), ["one.png", "two.png"]);

    // back again, it is rescanned and watched
    fs::rename(temp.path("away"), temp.path("lib")).unwrap();
    app.wait_for(&["one.png"]);
    assert!(app.library.offline.is_empty());
    temp.write("a/new.png", "x");
    app.wait_for(&["new.png", "one.png"]);
    app.stop();

    // and missing at startup
    fs::rename(temp.path("lib"), temp.path("away")).unwrap();
    let mut app = App::start(&temp);
    app.until(|app| !app.library.offline.is_empty());
    assert_eq!(app.names(""), ["new.png", "one.png"]);
    fs::remove_file(temp.path("away/a/new.png")).unwrap();
    fs::rename(temp.path("away"), temp.path("lib")).unwrap();
    // adding it again does not wait for the next look
    app.indexer.add_folder(temp.path("lib"));
    app.wait_for(&["one.png"]);
    assert!(app.library.offline.is_empty());
    assert!(app.errors.is_empty(), "{:?}", app.errors);
    app.stop();
}

#[test]
fn parent_and_child_folders() {
    let temp = Temp::new("roots", &["a/one.png", "two.png"]);
    let lib = temp.path("lib").to_str().unwrap().to_owned();
    let mut app = App::start(&temp);
    app.add(&temp.path("lib/a"));

    // a parent replaces the child, whatever case it is typed in
    app.add(Path::new(&format!("{}\\", lib.to_uppercase())));
    assert_eq!(app.library.roots.len(), 1);
    assert_eq!(app.names(""), ["one.png", "two.png"]);

    // a child of an indexed folder does nothing
    app.indexer.add_folder(temp.path("lib/a"));

    let root = app.library.roots[0].clone();
    app.indexer.remove_folder(&root);
    app.wait_for(&[]);
    assert!(app.library.roots.is_empty());
    assert!(temp.path("lib/two.png").exists());
    app.stop();
}

#[test]
fn damaged_index_is_an_error() {
    let temp = Temp::new("damaged", &[]);
    fs::create_dir_all(temp.path("data")).unwrap();
    fs::write(temp.path("data/index.db"), "not a database".repeat(100)).unwrap();
    let mut app = App::start(&temp);
    app.loaded();
    assert_eq!(app.errors.len(), 1);

    // lists still work for this run, and say they are not saved
    app.indexer.create_collection("a", Vec::new());
    assert_eq!(app.changed().collections.len(), 1);
    assert_eq!(app.errors.len(), 2);
    app.stop();
}

#[test]
fn kind_filter_and_counts() {
    let temp = Temp::new(
        "kinds",
        &[
            "a/rock.fbx",
            "a/rock.png",
            "a/rock.py",
            "b/rock.blend",
            "b/rock.uasset",
            "b/tree.fbx",
        ],
    );
    let mut app = App::start(&temp);
    app.add(&temp.path("lib"));
    let counts = |query: &Query| {
        let mut counts: Vec<_> = app.library.search(query).counts.into_iter().collect();
        counts.sort_by_key(|c| c.0 as usize);
        counts
    };

    let mut query = Query {
        text: "rock".into(),
        kinds: vec![Kind::Model, Kind::Work],
        ..Query::default()
    };
    assert_eq!(app.search(query.clone()), ["rock.fbx", "rock.blend"]);
    let all = [
        (Kind::Model, 1),
        (Kind::Texture, 1),
        (Kind::Work, 1),
        (Kind::Engine, 1),
    ];
    assert_eq!(counts(&query), all);

    query.folder = Some(temp.path("lib/b").to_str().unwrap().to_owned());
    assert_eq!(app.search(query.clone()), ["rock.blend"]);
    assert_eq!(counts(&query), [(Kind::Work, 1), (Kind::Engine, 1)]);

    let only: BTreeSet<String> = ["rock.fbx", "tree.fbx", "rock.png"]
        .map(|name| app.path(name))
        .into();
    query.folder = None;
    query.only = Some(Arc::new(only));
    assert_eq!(app.search(query.clone()), ["rock.fbx"]);
    assert_eq!(counts(&query), [(Kind::Model, 1), (Kind::Texture, 1)]);
    app.stop();
}

#[test]
fn lists_survive_restart_rescan_and_removed_folders() {
    let temp = Temp::new("lists", &["a/one.png", "two.png"]);
    let lib = temp.path("lib");
    let folder = temp.path("lib/a").to_str().unwrap().to_owned();
    let mut app = App::start(&temp);
    app.add(&lib);
    let (one, two) = (app.path("one.png"), app.path("two.png"));

    app.indexer.set_favourite(&folder, true);
    app.indexer
        .create_collection("  Props ", vec![one.clone(), two.clone()]);
    app.indexer.create_collection("empty", Vec::new());
    app.changed();
    app.changed();
    let id = app.changed().collections[1].id;
    app.indexer.remove_from_collection(id, vec![two.clone()]);
    app.changed();
    app.indexer.add_to_collection(id, vec![two.clone()]);
    app.changed();

    let check = |lists: &Lists| {
        assert_eq!(lists.favourites, std::slice::from_ref(&folder));
        let names: Vec<_> = lists.collections.iter().map(|c| &c.name).collect();
        assert_eq!(names, ["empty", "Props"]);
        let files: Vec<_> = lists.collections[1].files.iter().collect();
        assert_eq!(files, [&one, &two]);
    };

    // a member that is gone from disk stays in the list
    app.stop();
    fs::remove_file(&two).unwrap();
    let mut app = App::start(&temp);
    app.scanned();
    check(&app.lists);
    assert_eq!(app.library.files.len(), 1);

    let root = app.library.roots[0].clone();
    app.indexer.remove_folder(&root);
    app.wait_for(&[]);
    temp.write("two.png", "x");
    app.add(&lib);
    app.stop();

    let mut app = App::start(&temp);
    app.loaded();
    check(&app.lists);

    app.indexer.rename_collection(id, "Kit");
    app.indexer.delete_collection(id + 1);
    app.indexer.set_favourite(&folder, false);
    app.changed();
    app.changed();
    app.changed();
    app.stop();

    let mut app = App::start(&temp);
    app.loaded();
    assert!(app.lists.favourites.is_empty());
    assert_eq!(app.lists.collections.len(), 1);
    assert_eq!(app.lists.collections[0].name, "Kit");
    app.stop();
}

#[test]
fn marks_survive_a_restart_and_follow_a_rename() {
    let temp = Temp::new("marks", &["a/one.png", "two.png"]);
    let mut app = App::start(&temp);
    app.add(&temp.path("lib"));
    let (one, two) = (app.path("one.png"), app.path("two.png"));
    // one right after the other, neither takes the other's half away
    app.indexer.mark(Give::Stars(4), vec![one.clone()]);
    app.indexer
        .mark(Give::Label(Some(Label::Red)), vec![one.clone()]);
    app.indexer.mark(Give::Stars(2), vec![two]);
    app.changed();
    app.changed();
    app.changed();
    app.stop();

    let mut app = App::start(&temp);
    app.loaded();
    let kept = Mark {
        stars: 4,
        label: Some(Label::Red),
    };
    assert_eq!(app.lists.marks.get(&one), Some(&kept));
    assert_eq!(app.lists.marks.len(), 2);
    let query = |stars, labels: &[Label]| Query {
        marks: app.lists.marks.clone(),
        stars,
        labels: labels.to_vec(),
        sort: Sort {
            by: SortBy::Rating,
            descending: true,
        },
        ..Query::default()
    };
    assert_eq!(app.search(query(0, &[])), ["one.png", "two.png"]);
    assert_eq!(app.search(query(3, &[])), ["one.png"]);
    assert_eq!(
        app.search(query(0, &[Label::Blue, Label::Red])),
        ["one.png"]
    );
    assert!(app.search(query(5, &[])).is_empty());
    assert!(app.search(query(0, &[Label::Blue])).is_empty());

    app.scanned();
    fs::rename(temp.path("lib/a/one.png"), temp.path("lib/a/uno.png")).unwrap();
    app.until(|a| a.lists.marks.keys().any(|p| p.ends_with("uno.png")));
    assert!(!app.lists.marks.contains_key(&one));
    let uno = one.replace("one.png", "uno.png");
    app.indexer.mark(Give::Stars(0), vec![uno.clone()]);
    app.indexer.mark(Give::Label(None), vec![uno.clone()]);
    app.changed();
    app.changed();
    app.stop();

    let mut app = App::start(&temp);
    app.loaded();
    assert_eq!(app.lists.marks.len(), 1, "{:?}", app.lists.marks);
    assert!(!app.lists.marks.contains_key(&uno));
    app.stop();
}

/// searches saved before there were ratings have neither field
#[test]
fn an_old_saved_search_still_reads() {
    let old = r#"{"text":"rock","folder":null,"kinds":[],"extensions":[],"show_code":false,
        "tagged":[],"sort":{"by":"Relevance","descending":false}}"#;
    let query: Query = serde_json::from_str(old).unwrap();
    assert_eq!((query.text.as_str(), query.stars), ("rock", 0));
    assert!(query.labels.is_empty());
}

#[test]
fn empty_and_duplicate_names_are_refused() {
    let temp = Temp::new("names", &[]);
    let mut app = App::start(&temp);
    app.indexer.create_collection("Trees", Vec::new());
    app.indexer.create_collection("Rocks", Vec::new());
    app.indexer.create_collection("  ", Vec::new());
    app.indexer.create_collection(" trees", Vec::new());
    app.loaded();
    app.changed();
    let id = app.changed().collections[0].id;
    app.indexer.rename_collection(id, "TREES");
    app.indexer.rename_collection(id, "");
    // changing only the case of its own name is fine
    app.indexer.rename_collection(id, "ROCKS");
    let lists = app.changed();
    let names: Vec<_> = lists.collections.iter().map(|c| &c.name).collect();
    assert_eq!(names, ["ROCKS", "Trees"]);
    assert_eq!(app.errors.len(), 4, "{:?}", app.errors);
    app.stop();
}

#[test]
fn a_new_parent_folder_keeps_the_lists() {
    let temp = Temp::new("recase", &["a/one.png"]);
    let mut app = App::start(&temp);
    app.add(&temp.path("lib/a"));
    let one = app.path("one.png");
    let folder = app.library.roots[0].clone();
    app.indexer.set_favourite(&folder, true);
    app.indexer.create_collection("c", vec![one]);

    let lib = temp.path("lib").to_str().unwrap().to_uppercase();
    app.add(Path::new(&lib));
    let file = app.path("one.png");
    let files = &app.lists.collections[0].files;
    assert!(files.contains(&file), "{files:?} {file}");
    assert!(file.starts_with(&app.lists.favourites[0]));
    app.stop();

    let mut app = App::start(&temp);
    app.loaded();
    assert!(app.lists.collections[0].files.contains(&file));
    app.stop();
}

/// the tables part 1 made, with no favourites or collections
#[test]
fn opens_a_part_1_database() {
    let temp = Temp::new("old", &["one.png"]);
    fs::create_dir_all(temp.path("data")).unwrap();
    let db = rusqlite::Connection::open(temp.path("data/index.db")).unwrap();
    db.execute_batch(
        "create table roots (path text primary key);
         create table files (
             path text primary key, size integer not null, modified integer not null
         ) without rowid;",
    )
    .unwrap();
    let root = temp.path("lib").to_str().unwrap().to_owned();
    db.execute("insert into roots values (?1)", [&root])
        .unwrap();
    drop(db);

    let mut app = App::start(&temp);
    app.scanned();
    assert_eq!(app.names(""), ["one.png"]);
    app.indexer
        .create_collection("c", vec![app.path("one.png")]);
    assert_eq!(app.changed().collections.len(), 1);
    assert!(app.errors.is_empty(), "{:?}", app.errors);
    app.stop();
}

/// one favourite folder, and collection, tag and link entries for two files
fn listed(app: &mut App, folder: &str, one: &str, two: &str) {
    app.indexer.set_favourite(folder, true);
    let both = vec![one.to_owned(), two.to_owned()];
    app.indexer.create_collection("c", both);
    app.indexer.tag("t", vec![one.to_owned()]);
    app.indexer.link(one, two);
    // and one to a file that never moves
    app.indexer.link(two, "other");
    for _ in 0..5 {
        app.changed();
    }
}

fn assert_listed(lists: &Lists, folder: &str, one: &str, two: &str) {
    assert_eq!(lists.favourites, [folder]);
    let members: BTreeSet<&str> = lists.collections[0]
        .files
        .iter()
        .map(String::as_str)
        .collect();
    assert_eq!(members, BTreeSet::from([one, two]));
    assert_eq!(lists.tags[0].files.iter().collect::<Vec<_>>(), [one]);
    assert_eq!(lists.links.of(one).collect::<Vec<_>>(), [(two, true)]);
    let of_two: BTreeSet<_> = lists.links.of(two).collect();
    assert_eq!(of_two, BTreeSet::from([(one, true), ("other", true)]));
    assert_eq!(lists.links.of("other").collect::<Vec<_>>(), [(two, true)]);
}

#[test]
fn renames_take_the_lists_along() {
    let temp = Temp::new("follow", &["a/one.png", "two.png"]);
    let path = |rel: &str| {
        temp.path(&format!("lib/{rel}"))
            .to_str()
            .unwrap()
            .to_owned()
    };
    let mut app = App::start(&temp);
    app.add(&temp.path("lib"));
    listed(&mut app, &path("a"), &path("a/one.png"), &path("two.png"));

    // a folder and a file, then both again changing only letter case
    for (from, to, folder, one, two) in [
        ("a", "b", "b", "b/one.png", "two.png"),
        ("two.png", "three.png", "b", "b/one.png", "three.png"),
        ("b", "B", "B", "B/one.png", "three.png"),
        ("B/one.png", "B/One.png", "B", "B/One.png", "three.png"),
    ] {
        fs::rename(path(from), path(to)).unwrap();
        let (folder, one, two) = (path(folder), path(one), path(two));
        app.until(|app| {
            let files: Vec<&str> = app.library.files.iter().map(|f| f.path.as_str()).collect();
            let mut wanted = [one.as_str(), two.as_str()];
            wanted.sort_unstable();
            files == wanted
                && app.lists.links.of(&one).next() == Some((&two, true))
                && app.lists.favourites == [folder.clone()]
        });
        assert_listed(&app.lists, &folder, &one, &two);
    }
    app.stop();

    let mut app = App::start(&temp);
    app.loaded();
    assert_listed(
        &app.lists,
        &path("B"),
        &path("B/One.png"),
        &path("three.png"),
    );
    app.stop();
}

#[test]
fn a_saved_search_follows_its_folder() {
    let temp = Temp::new("smart", &["a/one.png"]);
    let path = |rel: &str| temp.path(rel).to_str().unwrap().to_owned();
    let mut app = App::start(&temp);
    app.add(&temp.path("lib"));
    let query = Query {
        folder: Some(path("lib/a")),
        ..Query::default()
    };
    app.indexer.create_smart_collection("one", query);
    app.changed();
    fs::rename(path("lib/a"), path("lib/b")).unwrap();
    let folder = |lists: &Lists| lists.collections[0].query.as_ref()?.folder.clone();
    app.until(|app| folder(&app.lists) == Some(path("lib/b")));
    app.stop();

    let mut app = App::start(&temp);
    app.loaded();
    assert_eq!(folder(&app.lists), Some(path("lib/b")));
    app.stop();
}

/// blender and others save by renaming the old file away and writing a new one
#[test]
fn saving_by_rename_keeps_the_name_in_the_lists() {
    let temp = Temp::new("saving", &["a.blend"]);
    let mut app = App::start(&temp);
    app.add(&temp.path("lib"));
    let a = app.path("a.blend");
    app.indexer.create_collection("c", vec![a.clone()]);
    app.changed();
    temp.write("a.blend@", "new");
    fs::rename(temp.path("lib/a.blend"), temp.path("lib/a.blend1")).unwrap();
    fs::rename(temp.path("lib/a.blend@"), temp.path("lib/a.blend")).unwrap();
    app.wait_for(&["a.blend", "a.blend1"]);
    assert_eq!(
        app.lists.collections[0].files.iter().collect::<Vec<_>>(),
        [&a]
    );
    app.stop();
}

#[test]
fn a_case_rename_with_a_change_does_not_double_the_file() {
    let temp = Temp::new("twice", &["a/one.png"]);
    let mut app = App::start(&temp);
    app.add(&temp.path("lib"));
    temp.write("a/one.png", "longer");
    fs::rename(temp.path("lib/a"), temp.path("lib/A")).unwrap();
    app.until(|app| {
        app.library
            .files
            .iter()
            .any(|f| f.path.ends_with("\\A\\one.png"))
    });
    // anything left over would show up with the next change
    temp.write("two.png", "x");
    app.until(|app| app.names("two") == ["two.png"]);
    assert_eq!(app.names(""), ["one.png", "two.png"]);
    app.stop();
}

#[test]
fn system_folders_and_the_apps_own_are_skipped() {
    let temp = Temp::new(
        "skip",
        &[
            "$RECYCLE.BIN/gone.png",
            "System Volume Information/x.png",
            "Yoink/thumbs.db",
            "keep.png",
        ],
    );
    let mut app = App::with_data(temp.path("lib/yoink"));
    app.add(&temp.path("lib"));
    assert_eq!(app.names(""), ["keep.png"]);
    temp.write("$recycle.bin/later.png", "x");
    temp.write("Yoink/later.db", "x");
    temp.write("new.png", "x");
    app.wait_for(&["keep.png", "new.png"]);
    app.stop();
}

#[test]
fn names_that_are_not_unicode_are_reported_not_indexed() {
    use std::os::windows::ffi::OsStringExt;

    let temp = Temp::new("utf16", &["ok.png"]);
    // half of a surrogate pair, which ntfs takes
    let bad = std::ffi::OsString::from_wide(&[0x61, 0xd800, 0x2e, 0x70, 0x6e, 0x67]);
    fs::write(temp.path("lib").join(bad), "x").unwrap();
    let mut app = App::start(&temp);
    app.add(&temp.path("lib"));
    assert_eq!(app.names(""), ["ok.png"]);
    assert!(app.errors[0].starts_with("Can't read"), "{:?}", app.errors);
    app.stop();
}

#[test]
fn edits_and_the_new_folder_survive_an_immediate_stop() {
    let temp = Temp::new("drop", &["one.png"]);
    let app = App::start(&temp);
    app.indexer.add_folder(temp.path("lib"));
    app.indexer.create_collection("c", vec!["x".into()]);
    app.indexer.tag("t", vec!["x".into()]);
    app.stop();

    let mut app = App::start(&temp);
    app.loaded();
    assert_eq!(app.library.roots.len(), 1);
    assert_eq!(app.lists.collections.len(), 1);
    assert_eq!(app.lists.tags.len(), 1);
    app.stop();
}

#[test]
fn tags() {
    let temp = Temp::new("tags", &[]);
    let mut app = App::start(&temp);
    app.loaded();
    app.indexer.tag(" Wood ", vec!["b".into()]);
    app.indexer.tag("wood", vec!["a".into()]);
    app.indexer.tag("Metal", vec!["a".into()]);
    app.indexer.tag("  ", vec!["a".into()]);
    app.indexer.tag("unused", Vec::new());
    for _ in 0..3 {
        app.changed();
    }
    let show = |lists: &Lists| {
        let tag = |t: &yoink::indexer::Tag| {
            format!("{}:{}", t.name, t.files.iter().cloned().collect::<String>())
        };
        lists.tags.iter().map(tag).collect::<Vec<_>>()
    };
    assert_eq!(show(&app.lists), ["Metal:a", "Wood:ab"]);
    app.stop();
    let mut app = App::start(&temp);
    app.loaded();
    assert_eq!(show(&app.lists), ["Metal:a", "Wood:ab"]);
    app.indexer.untag("WOOD", vec!["a".into()]);
    app.indexer.untag("metal", vec!["a".into()]);
    app.changed();
    app.changed();
    assert_eq!(show(&app.lists), ["Wood:b"]);
    assert!(app.errors.is_empty(), "{:?}", app.errors);
    app.stop();
    let mut app = App::start(&temp);
    app.loaded();
    assert_eq!(show(&app.lists), ["Wood:b"]);
    app.stop();
}

#[test]
fn links_and_hidden_suggestions() {
    let temp = Temp::new("links", &[]);
    let mut app = App::start(&temp);
    app.loaded();
    app.indexer.link("a", "b");
    app.indexer.link("c", "a");
    app.indexer.unlink("b", "a");
    app.indexer.unlink("a", "d");
    app.indexer.link("a", "a");
    for _ in 0..4 {
        app.changed();
    }
    app.stop();
    let mut app = App::start(&temp);
    app.loaded();
    let of = |path| app.lists.links.of(path).collect::<Vec<_>>();
    assert_eq!(of("a"), [("b", false), ("c", true), ("d", false)]);
    assert_eq!(of("b"), [("a", false)]);
    assert_eq!(of("c"), [("a", true)]);
    assert!(of("x").is_empty());
    app.stop();
}

fn library(files: &[(&str, u64, i64)]) -> Library {
    let mut files: Vec<_> = files
        .iter()
        .map(|&(path, size, modified)| Arc::new(File::new(format!(r"D:\{path}"), size, modified)))
        .collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Library::new(vec![r"D:\".into()], files)
}

fn found(library: &Library, query: &Query) -> Vec<String> {
    let hits = library.search(query).files;
    hits.iter().map(|f| f.name().to_owned()).collect()
}

#[test]
fn folder_counts_and_kinds_present() {
    let library = library(&[(r"a\b\x.png", 1, 0), (r"a\y.py", 1, 0), ("z.fbx", 1, 0)]);
    assert_eq!(library.dirs, [r"D:\", r"D:\a", r"D:\a\b"]);
    let count = |dir: &str| library.counts[dir];
    assert_eq!(count(r"D:\"), FolderCount { all: 3, code: 1 });
    assert_eq!(count(r"D:\a"), FolderCount { all: 2, code: 1 });
    assert_eq!(count(r"D:\a\b").shown(false), 1);
    assert!(library.present[Kind::Code as usize] && library.present[Kind::Model as usize]);
    assert!(!library.present[Kind::Audio as usize]);
}

#[test]
fn sorting() {
    let library = library(&[
        (r"b\part 10.png", 1, 5),
        (r"b\Part 2.png", 3, 4),
        (r"a\part 2.fbx", 2, 3),
        (r"a\part 02b.wav", 4, 2),
        (r"a\apple.png", 5, 1),
    ]);
    let sorted = |by, descending| {
        let query = Query {
            sort: Sort { by, descending },
            ..Query::default()
        };
        found(&library, &query)
    };
    let names = [
        "apple.png",
        "part 2.fbx",
        "Part 2.png",
        "part 02b.wav",
        "part 10.png",
    ];
    assert_eq!(sorted(SortBy::Name, false), names);
    let mut reversed = names;
    reversed.reverse();
    assert_eq!(sorted(SortBy::Name, true), reversed);
    assert_eq!(
        sorted(SortBy::Type, false),
        [
            "part 2.fbx",
            "apple.png",
            "Part 2.png",
            "part 10.png",
            "part 02b.wav"
        ]
    );
    assert_eq!(sorted(SortBy::Size, true)[0], "apple.png");
    assert_eq!(sorted(SortBy::Modified, false)[0], "apple.png");
    assert_eq!(sorted(SortBy::Relevance, false)[0], "apple.png");
    assert_eq!(sorted(SortBy::Relevance, true)[4], "apple.png");
}

#[test]
fn search_by_tag() {
    let library = library(&[("oak.png", 1, 0), (r"wood\a.png", 1, 0), ("b.fbx", 1, 0)]);
    let tag = |name: &str, files: &[&str]| yoink::indexer::Tag {
        name: name.into(),
        files: Arc::new(files.iter().map(|f| format!(r"D:\{f}")).collect()),
    };
    let tags = vec![
        tag("Hardwood", &["oak.png", "b.fbx"]),
        tag("Wip", &["b.fbx"]),
    ];
    let query = |text: &str, tagged: &[&str]| {
        let query = Query {
            text: text.into(),
            tags: tags.clone(),
            tagged: tagged.iter().map(|t| (*t).to_owned()).collect(),
            ..Query::default()
        };
        found(&library, &query)
    };
    // a tag counts like the path, after the names
    assert_eq!(query("wood", &[]), ["b.fbx", "oak.png", "a.png"]);
    assert_eq!(query("wood oak", &[]), ["oak.png"]);
    // only the start of a tag, and never the path
    assert_eq!(query("#hard", &[]), ["b.fbx", "oak.png"]);
    assert!(query("#wood", &[]).is_empty());
    assert_eq!(query("#hard #wi", &[]), ["b.fbx"]);
    assert_eq!(query("", &["hardwood"]), ["b.fbx", "oak.png"]);
    assert_eq!(query("", &["hardwood", "WIP"]), ["b.fbx"]);
    assert!(query("", &["wood"]).is_empty());
}

#[test]
fn missing_members_of_a_collection() {
    let library = library(&[("a.png", 7, 0), ("c.png", 7, 0)]);
    let only = [r"D:\a.png", r"D:\b.fbx", r"D:\x\d.png"].map(str::to_owned);
    let mut query = Query {
        only: Some(Arc::new(only.into())),
        ..Query::default()
    };
    let hits = library.search(&query);
    let missing: Vec<_> = hits
        .files
        .iter()
        .map(|f| (f.name(), f.missing, f.size))
        .collect();
    assert_eq!(
        missing,
        [("a.png", false, 7), ("b.fbx", true, 0), ("d.png", true, 0)]
    );
    query.text = "png".into();
    query.kinds = vec![Kind::Texture];
    assert_eq!(found(&library, &query), ["a.png", "d.png"]);
}

#[test]
fn files_are_filtered_by_extension() {
    let library = library(&[
        (r"D:\a\chair.FBX", 1, 1),
        (r"D:\a\chair.obj", 1, 1),
        (r"D:\a\chair.png", 1, 1),
        (r"D:\a\old.fbx.txt", 1, 1),
        (r"D:\a\readme", 1, 1),
        (r"D:\a\wood.fbx", 1, 1),
    ]);
    let names = |query: &Query| -> Vec<String> {
        let files = library.search(query).files;
        files.iter().map(|f| f.name().to_owned()).collect()
    };
    let typed = |text: &str| {
        names(&Query {
            text: text.into(),
            ..Query::default()
        })
    };
    for text in [".fbx", "ext:fbx", "ext:.FBX", ".fb"] {
        assert_eq!(typed(text), ["chair.FBX", "wood.fbx"], "{text}");
    }
    assert_eq!(typed(".fbx chair"), ["chair.FBX"]);
    assert_eq!(typed(".fbx ext:obj").len(), 3);
    assert_eq!(typed("ext:zzz").len(), 0);
    // not finished, and no extension at all
    assert_eq!(typed("ext:").len(), 6);
    assert_eq!(typed(".fbx.").len(), 1);

    let query = Query {
        kinds: vec![Kind::Model],
        extensions: vec!["obj".into()],
        ..Query::default()
    };
    assert_eq!(names(&query), ["chair.obj"]);
    // the counts tell what another choice would give
    let hits = library.search(&query);
    assert_eq!(hits.extensions, [("fbx".to_owned(), 2), ("obj".into(), 1)]);
    assert_eq!(hits.counts.len(), 1);
}

fn text(path: PathBuf) -> String {
    path.to_str().unwrap().to_owned()
}

// relevance order is the order the files were scanned in, which is not what these tests are about
fn sorted(app: &App, text: &str) -> Vec<String> {
    let mut names = app.names(text);
    names.sort_unstable();
    names
}

#[test]
fn several_sources_are_scanned_searched_and_watched() {
    let temp = Temp::new("sources", &["a/one.png", "b/two.png", "c/deep/three.png"]);
    let roots = ["lib/a", "lib/b", "lib/c"].map(|r| temp.path(r));
    let mut app = App::start(&temp);
    for root in &roots {
        app.add(root);
    }
    let expected = roots.clone().map(text);
    assert_eq!(app.library.roots, expected);
    app.stop();

    let mut app = App::start(&temp);
    app.scanned();
    assert_eq!(app.library.roots, expected);
    assert_eq!(sorted(&app, ""), ["one.png", "three.png", "two.png"]);
    assert_eq!(app.names("three"), ["three.png"]);
    for (i, root) in roots.iter().enumerate() {
        fs::write(root.join(format!("new{i}.png")), "x").unwrap();
    }
    app.loaded_count(6);

    // a rescan of one of them finds nothing to complain about
    app.indexer.rescan(&expected[1]);
    app.scanned();
    assert_eq!(app.library.files.len(), 6);
    assert!(app.errors.is_empty(), "{:?}", app.errors);
    app.stop();
}

#[test]
fn a_folder_already_covered_is_not_added_twice() {
    let temp = Temp::new("nested", &["a/b/one.png"]);
    let mut app = App::start(&temp);
    app.add(&temp.path("lib/a"));
    for again in ["lib/a", "lib/a/b"] {
        app.indexer.add_folder(temp.path(again));
        app.until(|app| !app.errors.is_empty());
        let message = app.errors.pop().unwrap();
        assert!(message.contains("already added"), "{message}");
    }
    assert_eq!(app.library.roots, [text(temp.path("lib/a"))]);
    app.stop();
}

#[test]
fn a_parent_keeps_tags_favourites_and_collections() {
    let temp = Temp::new("parent-lists", &["a/one.png", "b/two.png"]);
    let mut app = App::start(&temp);
    app.add(&temp.path("lib/a"));
    let one = app.path("one.png");
    let folder = text(temp.path("lib/a"));
    app.indexer.tag("rock", vec![one.clone()]);
    app.indexer.set_favourite(&folder, true);
    app.indexer.create_collection("Props", vec![one.clone()]);
    app.add(&temp.path("lib"));
    assert_eq!(app.library.roots, [text(temp.path("lib"))]);
    assert_eq!(app.names(""), ["one.png", "two.png"]);
    assert!(app.lists.tags[0].files.contains(&one));
    assert!(app.lists.collections[0].files.contains(&one));
    assert_eq!(app.lists.favourites, [folder]);
    app.stop();
}

/// moves by way of a place outside the library, so that it is reported as removed and
/// added, never as renamed (wine reports a plain rename where windows does not)
fn carry(temp: &Temp, from: &str, to: &str) {
    fs::rename(temp.path("lib").join(from), temp.path("spare")).unwrap();
    fs::rename(temp.path("spare"), temp.path("lib").join(to)).unwrap();
}

/// gives a file a tag, stars, a collection and a link to `other`
fn keep_lists(app: &mut App, path: &str, other: &str) {
    let handle = app.indexer.agent_handle();
    handle.tag("kept", vec![path.to_owned()]).unwrap();
    handle
        .collect("Props", vec![path.to_owned()], Vec::new())
        .unwrap();
    handle.link(path, other, true).unwrap();
    app.indexer.mark(Give::Stars(4), vec![path.to_owned()]);
    app.until(|a| a.lists.marks.contains_key(path));
}

fn lists_followed(lists: &Lists, old: &str, new: &str, other: &str) -> bool {
    let only_new = |files: &BTreeSet<String>| files.iter().eq([new]);
    lists.tags.iter().all(|t| only_new(&t.files))
        && lists.collections.iter().all(|c| only_new(&c.files))
        && lists.marks.keys().eq([new])
        && lists.marks[new].stars == 4
        && lists.links.of(new).eq([(other, true)])
        && lists.links.of(old).next().is_none()
}

#[test]
fn a_file_moved_and_renamed_at_once_keeps_its_lists() {
    let (temp, mut app, lib) = sorting_app(
        "renamed-move",
        &[("pack/a.png", "a"), ("b.png", "bb"), ("out/c.png", "ccc")],
    );
    let at = |rel: &str| format!(r"{lib}\{rel}");
    let (old, new, other) = (at(r"pack\a.png"), at(r"out\z.png"), at("b.png"));
    app.indexer.set_origin(vec![at("pack")], cc0());
    keep_lists(&mut app, &old, &other);
    carry(&temp, r"pack\a.png", r"out\z.png");
    app.until(|a| lists_followed(&a.lists, &old, &new, &other));
    app.until(|a| set_on(&a.lists, &new) == Some(new.as_str()));
    app.stop();
}

#[test]
fn a_file_moved_and_renamed_into_another_source_keeps_its_lists() {
    let temp = Temp::new("renamed-across", &[]);
    temp.write("a/one.png", "a");
    temp.write("b/two.png", "bb");
    let mut app = App::start(&temp);
    app.add(&temp.path("lib/a"));
    app.add(&temp.path("lib/b"));
    let (old, other) = (app.path("one.png"), app.path("two.png"));
    let new = text(temp.path("lib/b/uno.png"));
    keep_lists(&mut app, &old, &other);
    fs::rename(temp.path("lib/a/one.png"), temp.path("lib/b/uno.png")).unwrap();
    app.until(|a| lists_followed(&a.lists, &old, &new, &other));
    app.stop();
}

#[test]
fn a_copy_takes_the_lists_when_the_original_is_deleted_later() {
    let (temp, mut app, lib) = sorting_app(
        "copied-away",
        &[("a.png", "a"), ("b.png", "bb"), ("out/c.png", "ccc")],
    );
    let at = |rel: &str| format!(r"{lib}\{rel}");
    let (old, new, other) = (at("a.png"), at(r"out\z.png"), at("b.png"));
    keep_lists(&mut app, &old, &other);
    fs::copy(temp.path("lib/a.png"), temp.path("lib/out/z.png")).unwrap();
    app.until(|a| indexed(a, &new));
    fs::remove_file(temp.path("lib/a.png")).unwrap();
    app.until(|a| lists_followed(&a.lists, &old, &new, &other));
    app.stop();
}

#[test]
fn a_folder_moved_and_renamed_at_once_keeps_its_lists() {
    let (temp, mut app, lib) = sorting_app(
        "renamed-folder",
        &[
            ("A/Kit/sub/a.png", "a"),
            ("A/Kit/b.png", "bb"),
            ("B/c.png", "ccc"),
        ],
    );
    let at = |rel: &str| format!(r"{lib}\{rel}");
    let (old, other) = (at(r"A\Kit\sub\a.png"), at(r"A\Kit\b.png"));
    let (new, moved) = (at(r"B\Set\sub\a.png"), at(r"B\Set\b.png"));
    keep_lists(&mut app, &old, &other);
    carry(&temp, r"A\Kit", r"B\Set");
    app.until(|a| lists_followed(&a.lists, &old, &new, &moved));
    app.stop();
}

#[test]
fn a_file_moved_and_renamed_while_closed_keeps_its_lists() {
    let (temp, mut app, lib) = sorting_app(
        "closed-move",
        &[("pack/a.png", "a"), ("b.png", "bb"), ("out/c.png", "ccc")],
    );
    let at = |rel: &str| format!(r"{lib}\{rel}");
    let (old, new, other) = (at(r"pack\a.png"), at(r"out\z.png"), at("b.png"));
    app.indexer.set_origin(vec![at("pack")], cc0());
    keep_lists(&mut app, &old, &other);
    app.stop();
    fs::rename(temp.path("lib/pack/a.png"), temp.path("lib/out/z.png")).unwrap();
    let mut app = App::start(&temp);
    app.until(|a| lists_followed(&a.lists, &old, &new, &other));
    app.until(|a| set_on(&a.lists, &new) == Some(new.as_str()));
    app.stop();
}

/// two drives have a watcher each, so the end of a copy can be seen after the delete
#[test]
fn a_copy_that_is_finished_after_the_original_went_takes_the_lists() {
    let (temp, mut app, lib) = sorting_app("late-copy", &[("a.png", "aaaa"), ("b.png", "bb")]);
    let at = |rel: &str| format!(r"{lib}\{rel}");
    let (old, new, other) = (at("a.png"), at("z.png"), at("b.png"));
    date(&temp.path("lib/a.png"), 1_000_000);
    app.until(|a| a.library.files.iter().any(|f| f.modified == 1_000_000));
    keep_lists(&mut app, &old, &other);
    temp.write("z.png", "a");
    app.until(|a| indexed(a, &new));
    fs::remove_file(temp.path("lib/a.png")).unwrap();
    app.until(|a| !indexed(a, &old));
    temp.write("z.png", "aaaa");
    date(&temp.path("lib/z.png"), 1_000_000);
    app.until(|a| lists_followed(&a.lists, &old, &new, &other));
    app.stop();
}

fn date(path: &Path, seconds: u64) {
    let file = fs::OpenOptions::new().write(true).open(path).unwrap();
    let time = std::time::UNIX_EPOCH + Duration::from_secs(seconds);
    file.set_modified(time).unwrap();
}

#[test]
fn moved_files_that_could_be_others_are_left_alone() {
    let temp = Temp::new("unsure", &[]);
    // the contents, and the name each gets as it leaves for `out`
    let files = [
        ("two1.png", "22", Some("x1.png")),
        ("two2.png", "22", Some("x2.png")),
        ("live.png", "333", Some("y.png")),
        ("stays.png", "333", None),
        ("empty.png", "", Some("e.png")),
        ("kind.png", "4444", Some("f.jpg")),
        ("time.png", "55555", Some("g.png")),
    ];
    for (name, content, _) in files {
        temp.write(name, content);
        date(&temp.path("lib").join(name), 1_000_000);
    }
    temp.write("out/keep.png", "666666");
    let mut app = App::start(&temp);
    app.add(&temp.path("lib"));
    app.loaded_count(files.len() + 1);
    let lib = text(temp.path("lib"));
    let old: BTreeSet<String> = files
        .iter()
        .filter(|(.., to)| to.is_some())
        .map(|(name, ..)| format!(r"{lib}\{name}"))
        .collect();
    let handle = app.indexer.agent_handle();
    handle.tag("kept", old.iter().cloned().collect()).unwrap();

    for (name, _, to) in files {
        if let Some(to) = to {
            fs::rename(temp.path("lib").join(name), temp.path(to)).unwrap();
        }
    }
    date(&temp.path("g.png"), 2_000_000);
    for to in files.iter().filter_map(|(.., to)| *to) {
        fs::rename(temp.path(to), temp.path("lib/out").join(to)).unwrap();
    }
    let new: Vec<String> = files
        .iter()
        .filter_map(|(.., to)| Some(format!(r"{lib}\out\{}", (*to)?)))
        .collect();
    app.until(|a| {
        new.iter().all(|path| indexed(a, path)) && old.iter().all(|path| !indexed(a, path))
    });
    // answered after everything before it, so the lists are settled
    handle
        .tag("done", vec![format!(r"{lib}\stays.png")])
        .unwrap();
    app.until(|a| a.lists.tags.len() == 2);
    let kept = app.lists.tags.iter().find(|t| t.name == "kept").unwrap();
    assert_eq!(*kept.files, old);
    app.stop();
}

#[test]
fn removing_and_losing_one_source_leaves_the_others() {
    let temp = Temp::new("one-of-three", &["a/one.png", "b/two.png", "c/three.png"]);
    let mut app = App::start(&temp);
    for root in ["lib/a", "lib/b", "lib/c"] {
        app.add(&temp.path(root));
    }
    let two = app.path("two.png");
    app.indexer.tag("rock", vec![two.clone()]);
    app.changed();

    fs::rename(temp.path("lib/c"), temp.path("away")).unwrap();
    app.until(|app| !app.library.offline.is_empty());
    assert_eq!(app.library.offline, [text(temp.path("lib/c"))]);
    assert_eq!(sorted(&app, ""), ["one.png", "three.png", "two.png"]);

    app.indexer.remove_folder(&text(temp.path("lib/b")));
    app.until(|app| app.library.roots.len() == 2);
    assert_eq!(sorted(&app, ""), ["one.png", "three.png"]);
    assert!(temp.path("lib/b/two.png").exists());

    app.add(&temp.path("lib/b"));
    assert_eq!(sorted(&app, ""), ["one.png", "three.png", "two.png"]);
    assert!(app.lists.tags[0].files.contains(&two));
    app.stop();
}

/// an app over `files` with a data folder of its own, and the lib path as text
fn sorting_app(test: &str, files: &[(&str, &str)]) -> (Temp, App, String) {
    let temp = Temp::new(test, &[]);
    for (file, content) in files {
        temp.write(file, content);
    }
    let mut app = App::start(&temp);
    app.add(&temp.path("lib"));
    app.loaded_count(files.len());
    let lib = text(temp.path("lib"));
    (temp, app, lib)
}

fn log(temp: &Temp, moves: &[(&str, &str)]) {
    let moves: Vec<_> = moves
        .iter()
        .map(|(from, to)| serde_json::json!({"from": from, "to": to}))
        .collect();
    let batch = serde_json::json!([{"id": 1, "time": 0, "moves": moves, "undone": false}]);
    fs::create_dir_all(temp.path("data")).unwrap();
    fs::write(temp.path("data").join("moves.json"), batch.to_string()).unwrap();
}

#[test]
fn undo_finishes_a_batch_that_stopped_halfway() {
    let (temp, app, lib) = sorting_app("halfway", &[("new/a.png", "a"), ("b.png", "b")]);
    let at = |rel: &str| format!(r"{lib}\{rel}");
    log(
        &temp,
        &[
            (&at("a.png"), &at(r"new\a.png")),
            (&at("b.png"), &at(r"new\b.png")),
        ],
    );
    let answer = app.indexer.agent_handle().undo(Some(1)).unwrap();
    assert_eq!(answer["restored"], 1);
    assert!(temp.path("lib/a.png").is_file() && temp.path("lib/b.png").is_file());
    app.stop();
}

#[test]
fn undo_takes_back_a_change_of_capitals() {
    let (_temp, app, lib) = sorting_app("capitals", &[("rock.png", "x")]);
    let at = |name: &str| format!(r"{lib}\{name}");
    let handle = app.indexer.agent_handle();
    let moves = vec![(at("rock.png"), at("Rock.png"))];
    let plan = handle.move_files(moves.clone(), None).unwrap();
    let code = plan["code"].as_str().unwrap().to_owned();
    handle.move_files(moves, Some(code)).unwrap();
    handle.undo(Some(1)).unwrap();
    let names: Vec<_> = fs::read_dir(&lib)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, ["rock.png"]);
    app.stop();
}

#[test]
fn a_move_log_that_cannot_be_read_stops_moving() {
    let (temp, app, lib) = sorting_app("badlog", &[("a.png", "x")]);
    fs::write(temp.path("data").join("moves.json"), "not json").unwrap();
    let handle = app.indexer.agent_handle();
    let moves = vec![(format!(r"{lib}\a.png"), format!(r"{lib}\b.png"))];
    let plan = handle.move_files(moves.clone(), None).unwrap();
    let code = plan["code"].as_str().unwrap().to_owned();
    let error = handle.move_files(moves, Some(code)).unwrap_err();
    assert!(error.contains("move log"), "{error}");
    assert!(temp.path("lib/a.png").is_file());
    assert_eq!(
        fs::read_to_string(temp.path("data").join("moves.json")).unwrap(),
        "not json"
    );
    app.stop();
}

#[test]
fn moving_a_texture_away_from_a_model_that_stays_warns() {
    let gltf = r#"{"asset":{"version":"2.0"},"images":[{"uri":"wood.png"}]}"#;
    let (_temp, app, lib) = sorting_app("stays", &[("chair.gltf", gltf), ("wood.png", "x")]);
    let moves = vec![(
        format!(r"{lib}\wood.png"),
        format!(r"{lib}\far\away\wood2.png"),
    )];
    let plan = app.indexer.agent_handle().move_files(moves, None).unwrap();
    let lost = plan["lost_textures"].to_string();
    assert!(lost.contains("chair.gltf would lose"), "{lost}");
    app.stop();
}

#[test]
fn a_move_out_of_a_git_repo_warns() {
    let (temp, app, lib) = sorting_app("git-out", &[("proj/a.png", "x")]);
    let made = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(temp.path("lib").join("proj"))
        .status()
        .unwrap();
    assert!(made.success());
    let moves = vec![(format!(r"{lib}\proj\a.png"), format!(r"{lib}\a.png"))];
    let plan = app.indexer.agent_handle().move_files(moves, None).unwrap();
    let warnings = plan["warnings"].to_string();
    assert!(warnings.contains("out of the git repo proj"), "{warnings}");
    assert_eq!(plan["ready"], true);
    app.stop();
}

#[test]
fn a_folder_is_queued_as_one_row() {
    let gltf = r#"{"asset":{"version":"2.0"},"images":[{"uri":"Kit/tex/wood.png"}]}"#;
    let (temp, mut app, lib) = sorting_app(
        "folder-queue",
        &[
            ("Kit/a.obj", "mtllib a.mtl\n"),
            ("Kit/a.mtl", "map_Kd tex/wood.png\n"),
            ("Kit/tex/wood.png", "12345"),
            ("user.gltf", gltf),
        ],
    );
    let at = |rel: &str| format!(r"{lib}\{rel}");
    let handle = app.indexer.agent_handle();
    let queue = |path: &str| handle.queue_delete(vec![path.to_owned()], "old".into(), false);

    for refused in [lib.clone(), text(temp.0.clone())] {
        let error = queue(&refused).unwrap_err();
        assert!(error.contains("library folder"), "{error}");
    }
    let error = queue(&at(r"Kit\.git\config")).unwrap_err();
    assert!(error.contains(".git"), "{error}");

    queue(&at(r"Kit\tex\wood.png")).unwrap();
    let answer = queue(&at("kit")).unwrap();
    assert_eq!(answer["queued"], 1);
    assert_eq!(answer["folders"][0]["files"], 3);
    app.until(|a| a.lists.queued.len() == 1 && a.lists.queued[0].path.ends_with("Kit"));
    let row = app.lists.queued[0].clone();
    assert_eq!(row.path, at("Kit"));
    assert_eq!(row.size, 13 + 20 + 5);
    assert_eq!(row.used_by, [at("user.gltf")]);
    let error = queue(&at(r"Kit\a.obj")).unwrap_err();
    assert!(error.contains("already queued"), "{error}");

    let moves = vec![(at("Kit"), at(r"Old\Kit"))];
    let plan = handle.move_files(moves.clone(), None).unwrap();
    let code = plan["code"].as_str().unwrap().to_owned();
    handle.move_files(moves, Some(code)).unwrap();
    app.until(|a| a.lists.queued[0].path == at(r"Old\Kit"));
    handle.undo(Some(1)).unwrap();
    app.until(|a| a.lists.queued[0].path == at("Kit"));
    app.stop();

    // the row outlives a restart and the folder leaving the disk
    fs::remove_dir_all(temp.path("lib/Kit")).unwrap();
    let mut app = App::start(&temp);
    app.until(|a| a.lists.queued.len() == 1);
    app.wait_for(&["user.gltf"]);
    let handle = app.indexer.agent_handle();
    handle
        .queue_delete(vec![at("Kit")], String::new(), true)
        .unwrap();
    app.until(|a| a.lists.queued.is_empty());
    app.stop();
}

fn run_move(app: &App, from: &str, to: &str) {
    let handle = app.indexer.agent_handle();
    let moves = vec![(from.to_owned(), to.to_owned())];
    let plan = handle.move_files(moves.clone(), None).unwrap();
    let code = plan["code"].as_str().unwrap().to_owned();
    handle.move_files(moves, Some(code)).unwrap();
}

#[test]
fn a_move_keeps_names_whose_lowercase_is_longer() {
    let (_temp, mut app, lib) = sorting_app("dotted", &[("Dir/İİ.png", "x")]);
    let old = format!(r"{lib}\Dir\İİ.png");
    let handle = app.indexer.agent_handle();
    handle.tag("kept", vec![old]).unwrap();
    run_move(&app, &format!(r"{lib}\Dir"), &format!(r"{lib}\Other"));
    let want = format!(r"{lib}\Other\İİ.png");
    app.until(|a| a.lists.tags.iter().any(|t| t.files.contains(&want)));
    app.stop();
}

#[test]
fn a_move_onto_a_queued_path_keeps_one_row() {
    let (temp, mut app, lib) = sorting_app(
        "one-row",
        &[("a.png", "a"), ("b.png", "bb"), ("c.png", "c")],
    );
    let at = |name: &str| format!(r"{lib}\{name}");
    let handle = app.indexer.agent_handle();
    let queue = |name: &str| handle.queue_delete(vec![at(name)], "old".into(), false);
    queue("a.png").unwrap();
    queue("b.png").unwrap();
    fs::remove_file(temp.path("lib/b.png")).unwrap();
    app.wait_for(&["a.png", "c.png"]);
    run_move(&app, &at("a.png"), &at("b.png"));
    // saving the lists fails while two rows share a path
    queue("c.png").unwrap();
    app.until(|a| a.lists.queued.len() == 2);
    assert_eq!(app.lists.queued[0].size, 1);
    assert!(app.errors.is_empty(), "{:?}", app.errors);
    app.stop();
}

#[test]
fn copying_in_uses_the_folder_as_spelled_on_disk() {
    let (temp, mut app, lib) = sorting_app("spelling", &[("Props/old.png", "x")]);
    fs::write(temp.0.join("new.png"), "y").unwrap();
    let source = text(temp.0.join("new.png"));
    let handle = app.indexer.agent_handle();
    let outside = format!(r"{lib}\..\elsewhere");
    let error = handle.copy_into(vec![source.clone()], outside).unwrap_err();
    assert!(error.contains("not inside"), "{error}");
    assert!(!temp.path("elsewhere").exists());

    handle
        .copy_into(vec![source], format!(r"{lib}\x\..\props"))
        .unwrap();
    app.until(|a| a.library.files.iter().any(|f| f.name() == "new.png"));
    // the watcher and the scan of the folder both report it
    while app
        .updates
        .recv_timeout(Duration::from_secs(2))
        .is_ok_and(|u| {
            if let Update::Library(library) = u {
                app.library = library;
            }
            true
        })
    {}
    let mut paths: Vec<_> = app.library.files.iter().map(|f| f.path.clone()).collect();
    paths.sort();
    assert_eq!(
        paths,
        [
            format!(r"{lib}\Props\new.png"),
            format!(r"{lib}\Props\old.png")
        ]
    );
    app.stop();
}

#[test]
fn a_move_takes_the_disk_spelling_of_folders() {
    let (temp, mut app, lib) =
        sorting_app("capital-folders", &[("Props/a.png", "x"), ("b.png", "y")]);
    app.indexer
        .agent_handle()
        .tag("kept", vec![format!(r"{lib}\b.png")])
        .unwrap();
    run_move(
        &app,
        &format!(r"{lib}\B.PNG"),
        &format!(r"{lib}\props\b.png"),
    );
    // the tag only follows if the index took the spelling the disk has
    let want = format!(r"{lib}\Props\b.png");
    app.until(|a| a.lists.tags.iter().any(|t| t.files.contains(&want)));
    // a change of capitals alone still works, asked for through the wrong spelling
    run_move(
        &app,
        &format!(r"{lib}\props\a.png"),
        &format!(r"{lib}\PROPS\A.png"),
    );
    let want = format!(r"{lib}\Props\A.png");
    app.until(|a| a.library.files.iter().any(|f| f.path == want));
    drop(temp);
}

#[test]
fn a_stop_between_a_move_and_its_save_is_made_up_at_the_next_start() {
    let (temp, app, lib) = sorting_app("stopped", &[("a.png", "x")]);
    let (old, new) = (format!(r"{lib}\a.png"), format!(r"{lib}\sorted\a.png"));
    app.indexer
        .agent_handle()
        .tag("kept", vec![old.clone()])
        .unwrap();
    { app }.stop();
    log(&temp, &[(&old, &new)]);
    fs::create_dir_all(temp.path("lib/sorted")).unwrap();
    fs::rename(&old, &new).unwrap();
    let mut app = App::start(&temp);
    app.until(|a| a.lists.tags.iter().any(|t| t.files.contains(&new)));
    app.stop();
}

#[test]
fn an_older_move_is_not_undone_under_a_newer_one() {
    let (temp, mut app, lib) = sorting_app("order", &[("A/x.png", "x"), ("A/y.png", "y")]);
    let at = |rel: &str| format!(r"{lib}\{rel}");
    run_move(&app, &at("A"), &at("B"));
    let moved = at(r"B\x.png");
    app.until(|a| a.library.files.iter().any(|f| f.path == moved));
    run_move(&app, &moved, &at(r"C\x.png"));
    let handle = app.indexer.agent_handle();
    let error = handle.undo(Some(1)).unwrap_err();
    assert!(error.contains("Undo number 2 first"), "{error}");
    assert!(temp.path("lib/B/y.png").is_file());
    handle.undo(Some(2)).unwrap();
    handle.undo(Some(1)).unwrap();
    assert!(temp.path("lib/A/x.png").is_file());
    app.stop();
}

fn junction(link: &Path, to: &Path) {
    let made = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .args([link, to])
        .output()
        .unwrap();
    assert!(made.status.success());
}

#[test]
fn links_that_leave_the_library_and_git_folders_are_not_written_to() {
    let (temp, app, lib) = sorting_app("junction", &[("a.png", "x")]);
    fs::create_dir_all(temp.path("lib/repo/.git")).unwrap();
    let outside = temp.0.join("outside");
    fs::create_dir_all(&outside).unwrap();
    junction(&temp.path("lib/away"), &outside);
    junction(&temp.path("lib/hidden"), &temp.path("lib/repo/.git"));
    let at = |rel: &str| format!(r"{lib}\{rel}");
    let handle = app.indexer.agent_handle();
    let plan = handle
        .move_files(vec![(at("a.png"), at(r"away\a.png"))], None)
        .unwrap();
    assert!(plan["problems"].to_string().contains("leaves the library"));
    let copy = |to: String| handle.copy_into(vec![at("a.png")], to);
    assert!(copy(at("away")).unwrap_err().contains("leaves the library"));
    assert!(copy(at(r"repo\.git")).unwrap_err().contains(".git"));
    assert!(copy(at("hidden")).unwrap_err().contains(".git"));
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    // the links go first, so that cleaning up cannot follow them
    fs::remove_dir(temp.path("lib/away")).unwrap();
    fs::remove_dir(temp.path("lib/hidden")).unwrap();
    app.stop();
}

#[test]
fn an_unreal_project_is_not_taken_apart() {
    let (_temp, app, lib) = sorting_app(
        "project",
        &[("Game/Game.uproject", "{}"), ("Game/Config/a.ini", "a")],
    );
    let at = |rel: &str| format!(r"{lib}\{rel}");
    let handle = app.indexer.agent_handle();
    for part in [r"Game\Game.uproject", r"Game\Config"] {
        let moves = vec![(at(part), at("elsewhere"))];
        let plan = handle.move_files(moves, None).unwrap();
        assert!(
            plan["problems"].to_string().contains("Unreal project"),
            "{plan}"
        );
    }
    let whole = handle
        .move_files(vec![(at("Game"), at(r"Projects\Game"))], None)
        .unwrap();
    assert_eq!(whole["ready"], true, "{whole}");
    app.stop();
}

#[test]
fn a_move_sent_again_says_it_was_already_made() {
    let (temp, app, lib) = sorting_app("again", &[("a.png", "x"), ("b.png", "y")]);
    let at = |rel: &str| format!(r"{lib}\{rel}");
    let handle = app.indexer.agent_handle();
    // a move to a new place, and one that only changes capitals
    for (from, to) in [("a.png", r"sorted\a.png"), ("b.png", "B.png")] {
        let moves = vec![(at(from), at(to))];
        let plan = handle.move_files(moves.clone(), None).unwrap();
        let code = Some(plan["code"].as_str().unwrap().to_owned());
        let done = handle.move_files(moves.clone(), code.clone()).unwrap();
        let error = handle.move_files(moves, code).unwrap_err();
        let undo = format!("number {}", done["undo_id"]);
        assert!(
            error.contains("already made") && error.contains(&undo),
            "{error}"
        );
        assert!(temp.path("lib").join(to).is_file());
    }
    handle.undo(Some(2)).unwrap();
    handle.undo(Some(1)).unwrap();
    assert!(temp.path("lib/a.png").is_file());
    app.stop();
}

#[test]
fn a_stuck_older_undo_does_not_hide_a_newer_stop() {
    let (temp, app, lib) = sorting_app("stuck", &[("a.png", "a"), ("b.png", "b")]);
    let at = |rel: &str| format!(r"{lib}\{rel}");
    app.indexer
        .agent_handle()
        .tag("kept", vec![at("b.png")])
        .unwrap();
    { app }.stop();
    let batch = |id: i64, from: String, to: String, undoing: bool| {
        serde_json::json!({"id": id, "time": 0, "moves": [{"from": from, "to": to}],
            "undone": false, "undoing": undoing})
    };
    let batches = [
        batch(1, at("gone.png"), at("a.png"), true),
        batch(2, at("b.png"), at(r"sorted\b.png"), false),
    ];
    fs::create_dir_all(temp.path("data")).unwrap();
    fs::write(
        temp.path("data").join("moves.json"),
        serde_json::json!(batches).to_string(),
    )
    .unwrap();
    fs::create_dir_all(temp.path("lib/sorted")).unwrap();
    fs::rename(at("b.png"), at(r"sorted\b.png")).unwrap();
    let mut app = App::start(&temp);
    app.until(|a| {
        a.lists
            .tags
            .iter()
            .any(|t| t.files.contains(&at(r"sorted\b.png")))
    });
    app.stop();
}

#[test]
fn an_undo_that_fails_is_not_left_marked_as_started() {
    use std::os::windows::fs::OpenOptionsExt;
    let (temp, app, lib) = sorting_app("locked", &[("a.png", "a"), ("b.png", "b")]);
    let at = |rel: &str| format!(r"{lib}\{rel}");
    let moves = ["a.png", "b.png"].map(|f| (at(f), at(&format!(r"sorted\{f}"))));
    run_move_all(&app, moves.to_vec());
    // nothing else may touch it, so it cannot be renamed
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(at(r"sorted\b.png"))
        .unwrap();
    assert!(app.indexer.agent_handle().undo(Some(1)).is_err());
    drop(held);
    let log = fs::read_to_string(temp.path("data").join("moves.json")).unwrap();
    let log: serde_json::Value = serde_json::from_str(&log).unwrap();
    assert_eq!(log[0]["undoing"], false, "{log}");
    assert!(temp.path("lib/sorted/a.png").is_file());
    app.indexer.agent_handle().undo(Some(1)).unwrap();
    assert!(temp.path("lib/a.png").is_file() && temp.path("lib/b.png").is_file());
    { app }.stop();
}

fn run_move_all(app: &App, moves: Vec<(String, String)>) {
    let handle = app.indexer.agent_handle();
    let plan = handle.move_files(moves.clone(), None).unwrap();
    let code = plan["code"].as_str().unwrap().to_owned();
    handle.move_files(moves, Some(code)).unwrap();
}

fn refused(app: &App, from: &str, to: &str, why: &str) {
    let moves = vec![(from.to_owned(), to.to_owned())];
    let plan = app.indexer.agent_handle().move_files(moves, None).unwrap();
    assert!(
        plan["problems"].to_string().contains(why),
        "{from} -> {to}: {plan}"
    );
}

#[test]
fn a_git_folder_is_protected_under_any_name() {
    let (temp, app, lib) = sorting_app("gitnames", &[("a.png", "x"), ("A/b.png", "x")]);
    temp.write("repo/.git/config", "x");
    junction(&temp.path("lib/hidden"), &temp.path("lib/repo/.git"));
    junction(&temp.path("lib/shortcut"), &temp.path("lib/A"));
    let at = |rel: &str| format!(r"{lib}\{rel}");
    let short = at(r"repo\GIT~1\config");
    assert!(
        PathBuf::from(&short).is_file(),
        "no short names on this drive"
    );
    let stream = at(r"repo\.git::$INDEX_ALLOCATION");
    for from in [short.clone(), at(r"hidden\config")] {
        refused(&app, &from, &at("elsewhere"), ".git");
    }
    refused(&app, &stream, &at("elsewhere"), "not a usable path");
    for to in [
        at(r"repo\GIT~1\a.png"),
        at(r"hidden\a.png"),
        at(r"hidden\new\a.png"),
    ] {
        refused(&app, &at("a.png"), &to, ".git");
    }
    refused(
        &app,
        &at("a.png"),
        &format!(r"{stream}\a.png"),
        "not a usable path",
    );
    refused(&app, &at("shortcut"), &at("elsewhere"), "link or junction");
    let handle = app.indexer.agent_handle();
    for path in [short, at("hidden"), at(r"hidden\config"), at(r"repo\GIT~1")] {
        let error = handle
            .queue_delete(vec![path.clone()], "old".into(), false)
            .unwrap_err();
        assert!(error.contains(".git"), "{path}: {error}");
    }
    assert!(
        handle
            .queue_delete(vec![stream], "old".into(), false)
            .is_err()
    );
    fs::remove_dir(temp.path("lib/hidden")).unwrap();
    fs::remove_dir(temp.path("lib/shortcut")).unwrap();
    app.stop();
}

#[test]
fn the_inside_of_a_project_is_left_where_it_is() {
    let (temp, app, lib) = sorting_app(
        "inside",
        &[
            ("Game/Game.uproject", "{}"),
            ("Game/Config/a.ini", "a"),
            ("Game/Source/Game/x.cpp", "a"),
            ("Game/Plugins/P/p.txt", "a"),
            ("Game/Notes/n.txt", "a"),
        ],
    );
    let at = |rel: &str| format!(r"{lib}\{rel}");
    let short = at(r"Game\GAME~1.UPR");
    assert!(
        temp.path("lib/Game/GAME~1.UPR").is_file(),
        "no short names on this drive"
    );
    for part in [
        r"Game\Config\a.ini",
        r"Game\Source\Game",
        r"Game\Source\Game\x.cpp",
        r"Game\Plugins\P",
    ] {
        refused(&app, &at(part), &at("elsewhere"), "Unreal project");
    }
    refused(&app, &short, &at("elsewhere.uproject"), "Unreal project");
    let moves = vec![(at(r"Game\Notes\n.txt"), at("n.txt"))];
    let plan = app.indexer.agent_handle().move_files(moves, None).unwrap();
    assert_eq!(plan["problems"].as_array().unwrap().len(), 0, "{plan}");
    app.stop();
}

#[test]
fn undo_without_a_number_only_says_which_move_is_last() {
    let (temp, app, lib) = sorting_app("ask", &[("a.png", "a"), ("b.png", "b")]);
    let at = |rel: &str| format!(r"{lib}\{rel}");
    let handle = app.indexer.agent_handle();
    run_move(&app, &at("a.png"), &at(r"new\a.png"));
    run_move(&app, &at("b.png"), &at(r"new\b.png"));
    for _ in 0..2 {
        let error = handle.undo(None).unwrap_err();
        for part in [
            "nothing was changed",
            "number 2",
            "1 entry",
            "b.png",
            "--id 2",
        ] {
            assert!(error.contains(part), "{part}: {error}");
        }
    }
    assert!(temp.path("lib/new/a.png").is_file() && temp.path("lib/new/b.png").is_file());
    handle.undo(Some(2)).unwrap();
    assert!(temp.path("lib/b.png").is_file());
    app.stop();
}

#[test]
fn a_failed_second_try_keeps_the_mark_of_the_first() {
    use std::os::windows::fs::OpenOptionsExt;
    let (temp, app, lib) = sorting_app("marked", &[("sorted/b.png", "b")]);
    let at = |rel: &str| format!(r"{lib}\{rel}");
    let batch = serde_json::json!([{"id": 1, "time": 0, "undone": false, "undoing": true,
        "moves": [{"from": at("b.png"), "to": at(r"sorted\b.png")}]}]);
    fs::create_dir_all(temp.path("data")).unwrap();
    fs::write(temp.path("data").join("moves.json"), batch.to_string()).unwrap();
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(at(r"sorted\b.png"))
        .unwrap();
    assert!(app.indexer.agent_handle().undo(Some(1)).is_err());
    drop(held);
    let log = fs::read_to_string(temp.path("data").join("moves.json")).unwrap();
    let log: serde_json::Value = serde_json::from_str(&log).unwrap();
    assert_eq!(log[0]["undoing"], true, "{log}");
    app.stop();
}

#[test]
fn a_file_is_only_named_by_its_real_path() {
    let (temp, app, lib) = sorting_app(
        "realpath",
        &[
            ("A/longname-file.png", "x"),
            ("G/G.uproject", "{}"),
            ("G/Content/T/z.uasset", "x"),
            ("B/b.png", "x"),
        ],
    );
    junction(&temp.path("lib/ln"), &temp.path("lib/G/Content"));
    let at = |rel: &str| format!(r"{lib}\{rel}");
    let short = at(r"A\LONGNA~1.PNG");
    assert!(
        PathBuf::from(&short).is_file(),
        "no short names on this drive"
    );
    let handle = app.indexer.agent_handle();
    for (given, real) in [
        (short, at(r"A\longname-file.png")),
        (at(r"ln\T"), at(r"G\Content\T")),
        (at(r"ln\T\z.uasset"), at(r"G\Content\T\z.uasset")),
    ] {
        refused(&app, &given, &at("elsewhere"), "another name for");
        let queued = handle
            .queue_delete(vec![given.clone()], "old".into(), false)
            .unwrap_err();
        let copied = handle.copy_into(vec![given.clone()], at("B")).unwrap_err();
        for error in [queued, copied] {
            assert!(
                error.contains("another name for") && error.contains(&real),
                "{given}: {error}"
            );
        }
    }
    refused(&app, &at(r"B\b.png"), &at(r"ln\b.png"), "another name for");
    // only the capitals differ
    let moves = vec![(at(r"b\B.PNG"), at(r"a\c.png"))];
    let plan = handle.move_files(moves, None).unwrap();
    assert_eq!(plan["problems"].as_array().unwrap().len(), 0, "{plan}");
    fs::remove_dir(temp.path("lib/ln")).unwrap();
    app.stop();
}

#[test]
fn a_library_behind_a_junction_keeps_working() {
    let temp = Temp::new("behind", &[]);
    fs::create_dir_all(temp.path("real/lib/A")).unwrap();
    fs::create_dir_all(temp.path("real/lib/B")).unwrap();
    fs::write(temp.path("real/lib/A/a.png"), "x").unwrap();
    fs::write(temp.path("real/lib/A/b.png"), "x").unwrap();
    junction(&temp.path("via"), &temp.path("real"));
    let mut app = App::start(&temp);
    app.add(&temp.path("via/lib"));
    app.loaded_count(2);
    let at = |rel: &str| format!(r"{}\{rel}", text(temp.path("via/lib")));
    let handle = app.indexer.agent_handle();
    handle.copy_into(vec![at(r"A\a.png")], at("B")).unwrap();
    handle
        .queue_delete(vec![at(r"A\b.png")], "old".into(), false)
        .unwrap();
    run_move(&app, &at(r"A\a.png"), &at(r"A\c.png"));
    assert!(temp.path("real/lib/A/c.png").is_file() && temp.path("real/lib/B/a.png").is_file());
    app.stop();
    fs::remove_dir(temp.path("via")).unwrap();
}

fn tagged(app: &App, path: &str) -> bool {
    app.lists.tags.iter().any(|t| t.files.contains(path))
}

fn indexed(app: &App, path: &str) -> bool {
    app.library.files.iter().any(|f| f.path == path)
}

#[test]
fn a_folder_moved_outside_yoink_takes_its_lists_along() {
    let (temp, mut app, lib) = sorting_app(
        "explorer",
        &[
            ("A/Kit/sub/a.png", "a"),
            ("A/Kit/b.png", "bb"),
            ("B/c.png", "c"),
        ],
    );
    let at = |rel: &str| format!(r"{lib}\{rel}");
    let handle = app.indexer.agent_handle();
    handle.tag("kept", vec![at(r"A\Kit\sub\a.png")]).unwrap();
    app.indexer.set_favourite(&at(r"A\Kit"), true);
    fs::rename(temp.path("lib/A/Kit"), temp.path("lib/B/Kit")).unwrap();
    let new = at(r"B\Kit\sub\a.png");
    app.until(|a| indexed(a, &new) && tagged(a, &new));
    app.until(|a| a.lists.favourites == [at(r"B\Kit")]);
    app.stop();
}

#[test]
fn a_folder_that_could_be_either_of_two_is_left_alone() {
    let (temp, mut app, lib) = sorting_app("twins", &[("A/Kit/a.png", "a"), ("B/b.png", "b")]);
    let at = |rel: &str| format!(r"{lib}\{rel}");
    let old = at(r"A\Kit\a.png");
    app.indexer
        .agent_handle()
        .tag("kept", vec![old.clone()])
        .unwrap();
    for copy in ["one/Kit", "two/Kit", "other/Kit"] {
        fs::create_dir_all(temp.path(copy)).unwrap();
    }
    // copying keeps size and date
    for copy in ["one/Kit/a.png", "two/Kit/a.png"] {
        fs::copy(temp.path("lib/A/Kit/a.png"), temp.path(copy)).unwrap();
    }
    fs::rename(temp.path("lib/A/Kit"), temp.path("gone")).unwrap();
    fs::rename(temp.path("one/Kit"), temp.path("lib/B/Kit")).unwrap();
    fs::create_dir_all(temp.path("lib/C")).unwrap();
    fs::rename(temp.path("two/Kit"), temp.path("lib/C/Kit")).unwrap();
    let (b, c) = (at(r"B\Kit\a.png"), at(r"C\Kit\a.png"));
    app.until(|a| indexed(a, &b) && indexed(a, &c) && !indexed(a, &old));
    assert!(
        tagged(&app, &old),
        "{:?}",
        app.lists.tags.iter().map(|t| &t.files).collect::<Vec<_>>()
    );
    // a folder of the same name with other content is not it
    fs::write(temp.path("other/Kit/a.png"), "something else").unwrap();
    fs::remove_dir_all(temp.path("lib/C/Kit")).unwrap();
    app.until(|a| !indexed(a, &c));
    app.indexer
        .agent_handle()
        .tag("more", vec![b.clone()])
        .unwrap();
    fs::rename(temp.path("lib/B/Kit"), temp.path("gone2")).unwrap();
    fs::rename(temp.path("other/Kit"), temp.path("lib/C/Kit")).unwrap();
    app.until(|a| indexed(a, &c) && !indexed(a, &b));
    assert!(tagged(&app, &b));
    app.stop();
}

#[test]
fn capitals_changed_while_closed_keep_their_lists() {
    let (temp, app, lib) = sorting_app("closedcase", &[("dir/one.png", "a"), ("two.png", "b")]);
    let at = |rel: &str| format!(r"{lib}\{rel}");
    let handle = app.indexer.agent_handle();
    handle
        .tag("kept", vec![at(r"dir\one.png"), at("two.png")])
        .unwrap();
    app.indexer.set_favourite(&at("dir"), true);
    let mut app = app;
    app.until(|a| !a.lists.favourites.is_empty());
    app.stop();
    fs::rename(temp.path("lib/dir"), temp.path("lib/Dir")).unwrap();
    fs::rename(temp.path("lib/two.png"), temp.path("lib/Two.png")).unwrap();
    let mut app = App::start(&temp);
    app.until(|a| tagged(a, &at(r"Dir\one.png")) && tagged(a, &at("Two.png")));
    app.until(|a| a.lists.favourites == [at("Dir")]);
    app.stop();
}

/// writes a file that is another one than any that had this name before. windows hands a
/// new file the creation time of one of the same name that left a moment ago
fn another_file(path: &str, text: &str) {
    use std::os::windows::fs::FileTimesExt;
    fs::write(path, text).unwrap();
    let before = std::time::SystemTime::now() - Duration::from_secs(3600);
    let file = fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_times(fs::FileTimes::new().set_created(before))
        .unwrap();
}

#[test]
fn another_file_at_the_old_place_is_skipped_and_named() {
    let (temp, mut app, lib) = sorting_app("other", &[("a.png", "a"), ("b.png", "bb")]);
    let at = |rel: &str| format!(r"{lib}\{rel}");
    let (a, b) = (at("a.png"), at("b.png"));
    let (moved_a, moved_b) = (at(r"sorted\a.png"), at(r"sorted\b.png"));
    app.indexer
        .agent_handle()
        .tag("kept", vec![a.clone(), b.clone()])
        .unwrap();
    run_move_all(
        &app,
        vec![(a.clone(), moved_a.clone()), (b.clone(), moved_b.clone())],
    );
    app.until(|app| tagged(app, &moved_a) && tagged(app, &moved_b));
    app.stop();
    fs::remove_file(&moved_a).unwrap();
    another_file(&a, "a different file");
    let mut app = App::start(&temp);
    app.until(|app| indexed(app, &a) && !indexed(app, &moved_a));
    assert!(tagged(&app, &moved_a), "the tags went to another file");
    let answer = app.indexer.agent_handle().undo(Some(1)).unwrap();
    assert_eq!(answer["skipped"], serde_json::json!([a]));
    assert_eq!(answer["restored"], 1);
    app.until(|app| tagged(app, &b));
    assert!(tagged(&app, &moved_a) && !tagged(&app, &a));
    assert_eq!(fs::read_to_string(&a).unwrap(), "a different file");
    app.stop();
}

#[test]
fn one_edited_file_does_not_block_the_rest_of_an_undo() {
    let (temp, app, lib) = sorting_app("three", &[("a.png", "a"), ("b.png", "bb"), ("c.png", "c")]);
    let at = |rel: &str| format!(r"{lib}\{rel}");
    let names = ["a.png", "b.png", "c.png"];
    let moves = names.map(|n| (at(n), at(&format!(r"sorted\{n}"))));
    run_move_all(&app, moves.to_vec());
    fs::rename(at(r"sorted\a.png"), at("a.png")).unwrap();
    fs::write(at("a.png"), "edited by hand").unwrap();
    let answer = app.indexer.agent_handle().undo(Some(1)).unwrap();
    assert_eq!(answer["restored"], 2);
    assert_eq!(answer["skipped"], serde_json::json!([]));
    assert!(answer["entries"][0].get("created").is_none(), "{answer}");
    assert!(names.iter().all(|n| temp.path("lib").join(n).is_file()));
    app.stop();
}

#[test]
fn undo_takes_away_the_empty_folders_the_move_made() {
    let (temp, app, lib) = sorting_app(
        "made",
        &[("a.png", "a"), ("b.png", "b"), ("old/c.png", "c")],
    );
    let at = |rel: &str| format!(r"{lib}\{rel}");
    let handle = app.indexer.agent_handle();
    let moves = vec![
        (at("a.png"), at(r"new\deep\a.png")),
        (at("b.png"), at(r"kept\inner\b.png")),
    ];
    run_move_all(&app, moves);
    temp.write("kept/mine.txt", "x");
    handle.undo(Some(1)).unwrap();
    assert!(!temp.path("lib/new").exists(), "empty folders stayed");
    assert!(!temp.path("lib/kept/inner").exists());
    assert!(temp.path("lib/kept/mine.txt").is_file() && temp.path("lib/old").is_dir());
    { app }.stop();
}

#[test]
fn a_move_that_is_put_back_leaves_no_folders() {
    use std::os::windows::fs::OpenOptionsExt;
    let (temp, app, lib) = sorting_app("putback", &[("a.png", "a"), ("b.png", "b")]);
    let at = |rel: &str| format!(r"{lib}\{rel}");
    let handle = app.indexer.agent_handle();
    let moves = vec![
        (at("a.png"), at(r"x\y\a.png")),
        (at("b.png"), at(r"z\b.png")),
    ];
    let plan = handle.move_files(moves.clone(), None).unwrap();
    let code = Some(plan["code"].as_str().unwrap().to_owned());
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(at("b.png"))
        .unwrap();
    assert!(handle.move_files(moves, code).is_err());
    drop(held);
    assert!(temp.path("lib/a.png").is_file());
    assert!(!temp.path("lib/x").exists() && !temp.path("lib/z").exists());
    { app }.stop();
}

#[test]
fn an_undo_that_stopped_halfway_finishes_with_an_edited_file() {
    use std::os::windows::fs::OpenOptionsExt;
    let (temp, mut app, lib) = sorting_app("edithalf", &[("a.png", "a"), ("b.png", "bb")]);
    let at = |rel: &str| format!(r"{lib}\{rel}");
    let (a, b) = (at("a.png"), at("b.png"));
    let (moved_a, moved_b) = (at(r"sorted\a.png"), at(r"sorted\b.png"));
    let handle = app.indexer.agent_handle();
    handle.tag("kept", vec![a.clone(), b.clone()]).unwrap();
    run_move_all(
        &app,
        vec![(a.clone(), moved_a.clone()), (b.clone(), moved_b.clone())],
    );
    app.until(|app| tagged(app, &moved_a) && tagged(app, &moved_b));
    fs::write(&moved_a, "edited after the move").unwrap();
    // an undo that gets as far as noting itself in the log
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&moved_b)
        .unwrap();
    assert!(handle.undo(Some(1)).is_err());
    drop(held);
    app.stop();
    // and one that stopped after the edited file went back
    let file = temp.path("data/moves.json");
    let mut log: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    log[0]["undoing"] = true.into();
    fs::write(&file, log.to_string()).unwrap();
    fs::rename(&moved_a, &a).unwrap();
    fs::write(&a, "edited again before the restart").unwrap();
    let mut app = App::start(&temp);
    app.until(|app| tagged(app, &a));
    app.indexer.agent_handle().undo(Some(1)).unwrap();
    app.until(|app| tagged(app, &a) && tagged(app, &b));
    assert_eq!(
        fs::read_to_string(&a).unwrap(),
        "edited again before the restart"
    );
    assert!(Path::new(&b).is_file() && !temp.path("lib/sorted").exists());
    app.stop();
}

#[test]
fn a_junction_where_the_move_made_a_folder_stays() {
    let (temp, app, lib) = sorting_app("linked", &[("a.png", "a")]);
    let at = |rel: &str| format!(r"{lib}\{rel}");
    run_move(&app, &at("a.png"), &at(r"new\deep\a.png"));
    let (link, real) = (temp.path("lib/new/deep"), temp.path("real"));
    fs::rename(&link, &real).unwrap();
    junction(&link, &real);
    app.indexer.agent_handle().undo(Some(1)).unwrap();
    assert!(temp.path("lib/a.png").is_file());
    assert!(link.is_symlink(), "the junction was removed");
    app.stop();
}

#[test]
fn undo_keeps_a_folder_that_became_a_library_folder() {
    let (temp, mut app, lib) = sorting_app("becameroot", &[("a.png", "a")]);
    let at = |rel: &str| format!(r"{lib}\{rel}");
    run_move(&app, &at("a.png"), &at(r"new\a.png"));
    app.indexer.remove_folder(&lib);
    app.wait_for(&[]);
    app.add(&temp.path("lib/new"));
    app.indexer.agent_handle().undo(Some(1)).unwrap();
    assert!(temp.path("lib/a.png").is_file());
    assert!(
        temp.path("lib/new").is_dir(),
        "a library folder was removed"
    );
    app.stop();
}

#[test]
fn undo_removes_nothing_through_a_junction() {
    let (temp, app, lib) = sorting_app("throughlink", &[("a.png", "a")]);
    let at = |rel: &str| format!(r"{lib}\{rel}");
    run_move(&app, &at("a.png"), &at(r"new\deep\a.png"));
    let (link, outside) = (temp.path("lib/new"), temp.path("outside"));
    fs::rename(&link, &outside).unwrap();
    junction(&link, &outside);
    app.indexer.agent_handle().undo(Some(1)).unwrap();
    assert!(temp.path("lib/a.png").is_file());
    assert!(
        temp.path("outside/deep").is_dir(),
        "removed outside the library"
    );
    app.stop();
}

fn cc0() -> Origin {
    Origin {
        source: "https://example.com/pack".into(),
        licence: "CC0".into(),
        sell: Sell::Yes,
    }
}

/// the file or folder the licence of `path` is set on
fn set_on<'a>(lists: &'a Lists, path: &str) -> Option<&'a str> {
    lists.records.origin(path).map(|(at, _)| at)
}

#[test]
fn origins_and_sent_files_are_saved_and_kept_when_a_source_is_removed() {
    let temp = Temp::new("records", &["pack/a.png", "b.png"]);
    let lib = temp.path("lib");
    let mut app = App::start(&temp);
    app.add(&lib);
    let (a, b) = (app.path("a.png"), app.path("b.png"));
    let pack = text(temp.path("lib/pack"));
    app.indexer.set_origin(vec![pack.clone()], cc0());
    app.indexer.set_origin(vec![a.clone()], Origin::default());
    app.indexer.set_origin(vec![b.clone()], cc0());
    app.indexer
        .add_sent(vec![a.clone(), b.clone()], "Blender", 5);
    app.indexer.add_sent(vec![b.clone()], "Houdini", 7);
    app.indexer.forget_sent(vec![a.clone()], "Blender");
    for _ in 0..6 {
        app.changed();
    }
    let check = |lists: &Lists| {
        assert!(lists.records.origin(&a).is_none());
        let other = format!(r"{pack}\other.png");
        assert_eq!(lists.records.origin(&other), Some((pack.as_str(), &cc0())));
        assert_eq!(lists.records.origin(&b), Some((b.as_str(), &cc0())));
        assert!(lists.records.sent_to(&a).is_empty());
        assert_eq!(lists.records.sent_to(&b), [("Houdini", 7), ("Blender", 5)]);
    };
    check(&app.lists);
    app.stop();

    let mut app = App::start(&temp);
    app.loaded();
    check(&app.lists);
    let root = app.library.roots[0].clone();
    app.indexer.remove_folder(&root);
    app.wait_for(&[]);
    app.stop();

    let mut app = App::start(&temp);
    app.loaded();
    check(&app.lists);
    app.stop();
}

#[test]
fn a_file_moved_out_of_a_licensed_folder_keeps_the_licence() {
    let (temp, mut app, lib) = sorting_app("licensed", &[("pack/a.png", "a"), ("b.png", "b")]);
    let at = |rel: &str| format!(r"{lib}\{rel}");
    let pack = at("pack");
    app.indexer.set_origin(vec![pack.clone()], cc0());
    app.indexer.add_sent(vec![at("b.png")], "Blender", 5);
    app.changed();
    app.changed();

    let (from, to) = (at(r"pack\a.png"), at(r"out\a.png"));
    run_move(&app, &from, &to);
    app.until(|app| set_on(&app.lists, &to) == Some(to.as_str()));
    app.indexer.agent_handle().undo(Some(1)).unwrap();
    app.until(|app| set_on(&app.lists, &to).is_none());
    assert_eq!(set_on(&app.lists, &from), Some(pack.as_str()));

    // a file nothing is known about gets nothing by moving in and being undone,
    // also once the watcher has reported both moves
    let (from, to) = (at("b.png"), at(r"pack\b.png"));
    run_move(&app, &from, &to);
    app.indexer.agent_handle().undo(Some(2)).unwrap();
    std::thread::sleep(Duration::from_secs(1));
    app.indexer.add_sent(vec![from.clone()], "Houdini", 6);
    app.until(|app| app.lists.records.sent_to(&from).len() == 2);
    assert_eq!(set_on(&app.lists, &from), None);
    app.stop();

    let mut app = App::start(&temp);
    app.loaded();
    assert_eq!(set_on(&app.lists, &at(r"out\a.png")), None);
    assert_eq!(set_on(&app.lists, &at(r"pack\a.png")), Some(pack.as_str()));
    assert_eq!(set_on(&app.lists, &at("b.png")), None);
    app.stop();
}

#[test]
fn renames_outside_take_licences_and_sent_places_along() {
    let temp = Temp::new("sent", &["pack/a.png", "pack/sub/c.png", "b.png"]);
    let path = |rel: &str| text(temp.path(&format!("lib/{rel}")));
    let mut app = App::start(&temp);
    app.add(&temp.path("lib"));
    app.indexer.set_origin(vec![path("pack")], cc0());
    app.indexer.add_sent(vec![path("b.png")], "Blender", 5);
    app.changed();
    app.changed();

    fs::rename(path("b.png"), path("d.png")).unwrap();
    app.until(|app| app.lists.records.sent_to(&path("d.png")) == [("Blender", 5)]);
    assert!(app.lists.records.sent_to(&path("b.png")).is_empty());

    // a file and a folder leave the licensed folder
    for (from, to) in [("pack/a.png", "a.png"), ("pack/sub", "sub")] {
        fs::rename(path(from), path(to)).unwrap();
        app.until(|app| set_on(&app.lists, &path(to)) == Some(path(to).as_str()));
    }
    assert_eq!(
        set_on(&app.lists, &path("sub/c.png")),
        Some(path("sub").as_str())
    );
    // and the file goes back
    fs::rename(path("a.png"), path("pack/a.png")).unwrap();
    // its entry goes, as it would only repeat the folder's
    app.until(|app| set_on(&app.lists, &path("a.png")).is_none());
    assert_eq!(
        set_on(&app.lists, &path("pack/a.png")),
        Some(path("pack").as_str())
    );
    app.stop();
}

#[test]
fn a_saved_search_from_before_origins_still_loads() {
    let mut saved = serde_json::to_value(Query::default()).unwrap();
    assert!(saved.as_object_mut().unwrap().remove("origin").is_some());
    let query: Query = serde_json::from_value(saved).unwrap();
    assert!(query.origin.is_none());
}
