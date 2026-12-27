use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use yoink::indexer::{Indexer, Lists, Update};
use yoink::library::{File, FolderCount, Kind, Library, Query, Sort, SortBy};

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
    app.until(|app| app.names("new").len() == 3);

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
