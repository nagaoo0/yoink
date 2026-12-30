use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use flate2::Compression;
use flate2::write::GzEncoder;
use yoink::indexer::{Indexer, Lists, Update};
use yoink::library::Library;
use yoink::marks::{Give, Label};
use yoink::origins::{Origin, Sell};
use yoink::team::State;

/// a folder of its own for each test, with `lib` to share and data folders beside it
struct Temp(PathBuf);

impl Temp {
    fn new(test: &str, files: &[&str]) -> Temp {
        yoink::team::set_poll(Duration::from_millis(50));
        let name = format!("{}-team-{test}", std::process::id());
        // as the indexer will spell it
        let base = std::path::absolute(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let temp = Temp(base.join(name));
        let _ = fs::remove_dir_all(&temp.0);
        fs::create_dir_all(temp.path("lib")).unwrap();
        for file in files {
            let path = temp.path("lib").join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "x").unwrap();
        }
        temp
    }

    fn path(&self, rel: &str) -> PathBuf {
        rel.split('/').fold(self.0.clone(), |p, part| p.join(part))
    }

    fn text(&self, rel: &str) -> String {
        self.path(rel).to_str().unwrap().to_owned()
    }

    /// the logs in the shared folder with their sizes
    fn logs(&self, lib: &str) -> Vec<(String, u64)> {
        let dir = self.path(lib).join(".yoink");
        let mut logs: Vec<(String, u64)> = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                (name, fs::metadata(e.path()).map_or(0, |m| m.len()))
            })
            .collect();
        logs.sort();
        logs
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
    /// the source folder
    root: String,
}

impl App {
    /// an app with `lib` as its source folder and `data` for its index
    fn start(temp: &Temp, data: &str, lib: &str) -> App {
        let (tx, updates) = mpsc::channel();
        let indexer = Indexer::start(temp.path(data), move |u| {
            let _ = tx.send(u);
        });
        let mut app = App {
            indexer,
            updates,
            library: Arc::default(),
            lists: Arc::default(),
            errors: Vec::new(),
            root: temp.text(lib),
        };
        app.indexer.add_folder(temp.path(lib));
        app.until(|a| a.library.roots.contains(&a.root) && !a.library.files.is_empty());
        app
    }

    fn next(&mut self, wait: Duration) -> bool {
        let Ok(update) = self.updates.recv_timeout(wait) else {
            return false;
        };
        match update {
            Update::Library(library) => self.library = library,
            Update::Error(e) => self.errors.push(e),
            Update::Lists(lists) => self.lists = lists,
            Update::Scanning(_) => {}
        }
        true
    }

    fn until(&mut self, done: impl Fn(&App) -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !done(self) {
            assert!(
                Instant::now() < end && self.next(Duration::from_secs(10)),
                "never happened; tags {:?}, team {:?}, errors {:?}",
                self.tags(),
                self.lists.team,
                self.errors
            );
        }
    }

    /// takes what has arrived, for a while
    fn settle(&mut self) {
        let end = Instant::now() + Duration::from_millis(600);
        while Instant::now() < end {
            self.next(Duration::from_millis(50));
        }
    }

    fn file(&self, rel: &str) -> String {
        format!(r"{}\{}", self.root, rel.replace('/', "\\"))
    }

    fn tag(&self, name: &str, files: &[&str]) {
        let files = files.iter().map(|f| self.file(f)).collect();
        self.indexer.tag(name, files);
    }

    fn untag(&self, name: &str, files: &[&str]) {
        let files = files.iter().map(|f| self.file(f)).collect();
        self.indexer.untag(name, files);
    }

    fn mark(&self, give: Give, file: &str) {
        self.indexer.mark(give, vec![self.file(file)]);
    }

    /// for a file or folder, "" for the source folder itself
    fn path(&self, rel: &str) -> String {
        if rel.is_empty() {
            self.root.clone()
        } else {
            self.file(rel)
        }
    }

    fn set_origin(&self, rel: &str, origin: Origin) {
        self.indexer.set_origin(vec![self.path(rel)], origin);
    }

    /// the stars and label of a file
    fn marked(&self, file: &str) -> (u8, Option<Label>) {
        let mark = self.lists.marks.get(&self.file(file));
        mark.map_or((0, None), |m| (m.stars, m.label))
    }

    /// the licence that holds for a file or folder
    fn licence(&self, rel: &str) -> &str {
        let found = self.lists.records.origin(&self.path(rel));
        found.map_or("", |(_, o)| &o.licence)
    }

    /// "tag file file" for each tag, files as seen from the source folder
    fn tags(&self) -> Vec<String> {
        let cut = self.root.len() + 1;
        let tags = self.lists.tags.iter().map(|t| {
            let files: Vec<&str> = t.files.iter().map(|f| &f[cut..]).collect();
            format!("{} {}", t.name, files.join(" "))
        });
        tags.collect()
    }

    fn wait_tags(&mut self, tags: &[&str]) {
        self.until(|a| a.tags() == tags);
    }

    fn members(&self, name: &str) -> Vec<String> {
        let found = self.lists.collections.iter().find(|c| c.name == name);
        let cut = self.root.len() + 1;
        let files = found.into_iter().flat_map(|c| c.files.iter());
        files.map(|f| f[cut..].to_owned()).collect()
    }

    fn id(&self, name: &str) -> i64 {
        let found = self.lists.collections.iter().find(|c| c.name == name);
        found.expect("no such collection").id
    }

    fn state(&self) -> Option<State> {
        let folder = self.lists.team.iter().find(|f| f.path == self.root);
        folder.map(|f| f.state)
    }

    /// shares or joins, and waits until the logs have been read
    fn share(&mut self, name: &str) {
        let others = name.to_owned();
        self.indexer.share_folder(&self.root, name);
        self.until(|a| {
            let folder = a.lists.team.iter().find(|f| f.path == a.root);
            folder.is_some_and(|f| f.state == State::On && f.people.contains(&others))
        });
        // the thread makes the folder and copies the log a moment later
        let dir = Path::new(&self.root).join(".yoink");
        let end = Instant::now() + Duration::from_secs(20);
        while !fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| fs::metadata(e.path()).is_ok_and(|m| m.len() > 0))
        {
            assert!(Instant::now() < end, "nothing in {}", dir.display());
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn stop(self) {
        drop(self.indexer);
        while self.updates.recv_timeout(Duration::from_secs(10)).is_ok() {}
    }
}

fn licence(licence: &str) -> Origin {
    Origin {
        licence: licence.into(),
        source: "shop".into(),
        sell: Sell::Credit,
    }
}

/// two apps on one folder, both joined
fn pair(temp: &Temp) -> (App, App) {
    let mut ana = App::start(temp, "ana", "lib");
    ana.share("Ana");
    let mut ben = App::start(temp, "ben", "lib");
    ben.share("Ben");
    ana.until(|a| a.lists.team[0].people == ["Ana", "Ben"]);
    (ana, ben)
}

#[test]
fn tags_and_links_go_both_ways_and_are_not_echoed() {
    let temp = Temp::new("both", &["a.png", "b.png"]);
    let (mut ana, mut ben) = pair(&temp);
    ana.tag("wood", &["a.png"]);
    ben.wait_tags(&["wood a.png"]);
    ben.tag("old", &["b.png"]);
    ana.wait_tags(&["old b.png", "wood a.png"]);
    let (a, b) = (ben.file("a.png"), ben.file("b.png"));
    ben.indexer.link(&a, &b);
    ana.until(|x| x.lists.links.of(&a).any(|l| l == (b.as_str(), true)));
    ben.indexer.unlink(&a, &b);
    ana.until(|x| x.lists.links.of(&a).any(|l| l == (b.as_str(), false)));

    ana.until(|x| {
        x.lists
            .changed_by(&b)
            .is_some_and(|(at, who)| at > 1 && who == "Ben")
    });
    assert_eq!(ana.lists.changed_by(&temp.text("elsewhere.png")), None);

    ana.settle();
    let logs = temp.logs("lib");
    assert_eq!(logs.len(), 2);
    ana.settle();
    ben.settle();
    assert_eq!(temp.logs("lib"), logs, "something was written back");
    assert!(ana.errors.is_empty() && ben.errors.is_empty());
    ana.stop();
    ben.stop();
}

#[test]
fn both_tagging_at_once_ends_the_same() {
    let temp = Temp::new("atonce", &["a.png", "b.png"]);
    let (mut ana, mut ben) = pair(&temp);
    for _ in 0..5 {
        ana.tag("wood", &["a.png", "b.png"]);
        ben.untag("wood", &["b.png"]);
        ben.tag("wood", &["a.png"]);
        ben.tag("Metal", &["a.png"]);
        ana.tag("metal", &["b.png"]);
    }
    ana.settle();
    ben.settle();
    ana.settle();
    let lower =
        |app: &App| -> Vec<String> { app.tags().iter().map(|t| t.to_lowercase()).collect() };
    assert_eq!(lower(&ana), lower(&ben));
    assert_eq!(ana.tags().len(), 2);
    ana.stop();
    ben.stop();
}

#[test]
fn untag_wins_over_an_older_tag_also_after_a_restart() {
    let temp = Temp::new("untag", &["a.png", "b.png"]);
    let (mut ana, mut ben) = pair(&temp);
    ana.tag("wood", &["a.png", "b.png"]);
    ben.wait_tags(&["wood a.png b.png"]);
    ben.untag("wood", &["a.png"]);
    ana.wait_tags(&["wood b.png"]);
    ana.stop();
    ben.stop();

    let mut ana = App::start(&temp, "ana", "lib");
    let mut ben = App::start(&temp, "ben", "lib");
    ana.until(|a| a.lists.team.first().is_some_and(|f| f.people.len() == 2));
    ana.settle();
    ben.settle();
    assert_eq!(ana.tags(), ["wood b.png"]);
    assert_eq!(ben.tags(), ["wood b.png"]);
    ana.stop();
    ben.stop();
}

#[test]
fn edits_while_the_shared_folder_is_away_arrive_later() {
    let temp = Temp::new("away", &["a.png", "b.png"]);
    let (mut ana, mut ben) = pair(&temp);
    let (there, away) = (temp.path("lib/.yoink"), temp.path("away"));
    // a log may be open for a moment
    while fs::rename(&there, &away).is_err() {
        thread::sleep(Duration::from_millis(10));
    }
    ana.until(|a| a.state() == Some(State::Offline));
    ben.until(|a| a.state() == Some(State::Offline));
    ana.tag("wood", &["a.png"]);
    ben.tag("old", &["b.png"]);
    ana.wait_tags(&["wood a.png"]);
    // kept on this PC over a restart
    ana.stop();
    let mut ana = App::start(&temp, "ana", "lib");
    ana.until(|a| a.state() == Some(State::Offline));
    assert!(!there.exists(), ".yoink was made again");
    fs::rename(&away, &there).unwrap();
    ana.wait_tags(&["old b.png", "wood a.png"]);
    ben.wait_tags(&["old b.png", "wood a.png"]);
    ana.stop();
    ben.stop();
}

#[test]
fn joining_adds_tags_but_brings_nothing_back() {
    let temp = Temp::new("join", &["a.png", "b.png", "c.png"]);
    let mut ana = App::start(&temp, "ana", "lib");
    let mut ben = App::start(&temp, "ben", "lib");
    // both had tags of their own before there was a team
    ana.tag("wood", &["a.png"]);
    ana.tag("old", &["a.png"]);
    ana.wait_tags(&["old a.png", "wood a.png"]);
    ben.tag("wood", &["a.png", "b.png"]);
    ben.tag("metal", &["c.png"]);
    ben.wait_tags(&["metal c.png", "wood a.png b.png"]);

    ana.share("Ana");
    ana.tag("wood", &["b.png"]);
    ana.untag("wood", &["b.png"]);
    ana.untag("old", &["a.png"]);
    ana.wait_tags(&["wood a.png"]);
    ana.settle();
    assert_eq!(ben.lists.tags.len(), 2);

    ben.share("Ben");
    let both = ["metal c.png", "wood a.png"];
    ben.wait_tags(&both);
    ana.wait_tags(&both);
    let a = ana.file("c.png");
    ana.until(|x| x.lists.changed_by(&a) == Some((1, "Ben")));
    ana.settle();
    ben.settle();
    assert_eq!(
        (ana.tags(), ben.tags()),
        (
            both.map(String::from).to_vec(),
            both.map(String::from).to_vec()
        )
    );
    ana.stop();
    ben.stop();
}

#[test]
fn shared_collections_keep_their_own_names_apart() {
    let temp = Temp::new("collections", &["a.png", "b.png"]);
    let (mut ana, mut ben) = pair(&temp);
    let ben_b = ben.file("b.png");
    ben.indexer.create_collection("Rocks", vec![ben_b.clone()]);
    ben.until(|x| x.lists.collections.len() == 1);

    let outside = temp.text("outside.png");
    let files = vec![ana.file("a.png"), outside.clone()];
    ana.indexer.create_collection("Rocks", files);
    ana.until(|x| x.lists.collections.len() == 1);
    assert!(!ana.lists.collections[0].shared);
    ana.indexer.share_collection(ana.id("Rocks"));
    ana.until(|x| x.lists.collections[0].shared);
    ben.until(|x| x.members("Rocks (team)") == ["a.png"]);
    assert_eq!(ben.members("Rocks"), ["b.png"]);

    let theirs = ben.id("Rocks (team)");
    ben.indexer.add_to_collection(theirs, vec![ben_b]);
    ana.until(|x| {
        x.lists.collections[0]
            .files
            .iter()
            .any(|f| f.ends_with("b.png"))
    });
    // what is outside the folder stays private
    assert!(ana.lists.collections[0].files.contains(&outside));
    ben.until(|x| x.members("Rocks (team)") == ["a.png", "b.png"]);

    ben.indexer.rename_collection(theirs, "Stones");
    ana.until(|x| x.lists.collections[0].name == "Stones");

    // kept over a restart, under the same name
    ben.stop();
    let mut ben = App::start(&temp, "ben", "lib");
    ben.until(|x| x.lists.team.first().is_some_and(|f| f.people.len() == 2));
    ben.settle();
    let names: Vec<&str> = ben.lists.collections.iter().map(|c| &*c.name).collect();
    assert_eq!(names, ["Rocks", "Stones"]);

    ana.indexer.delete_collection(ana.id("Stones"));
    ben.until(|x| x.lists.collections.len() == 1);
    assert_eq!(ben.members("Rocks"), ["b.png"]);

    let query = yoink::library::Query::default();
    ana.indexer.create_smart_collection("saved", query);
    ana.until(|x| x.lists.collections.iter().any(|c| c.name == "saved"));
    ana.indexer.share_collection(ana.id("saved"));
    ana.until(|x| !x.errors.is_empty());
    assert!(
        ana.errors[0].contains("smart collection"),
        "{:?}",
        ana.errors
    );
    ana.stop();
    ben.stop();
}

/// copies the logs of each side into the other, as a sync service does
fn sync(temp: &Temp) {
    for (from, to) in [("lib", "copy"), ("copy", "lib")] {
        let target = temp.path(to).join(".yoink");
        for (name, size) in temp.logs(from) {
            let log = target.join(&name);
            if fs::metadata(&log).map_or(0, |m| m.len()) < size {
                fs::copy(temp.path(from).join(".yoink").join(&name), log).unwrap();
            }
        }
    }
}

fn sync_until(temp: &Temp, app: &mut App, done: impl Fn(&App) -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !done(app) {
        assert!(Instant::now() < end, "never synced: {:?}", app.tags());
        sync(temp);
        app.next(Duration::from_millis(100));
    }
}

#[test]
fn different_folder_paths_and_moves_over_synced_copies() {
    let temp = Temp::new("copies", &["Props/a.fbx", "Props/b.fbx"]);
    fs::create_dir_all(temp.path("copy/Props")).unwrap();
    for file in ["a.fbx", "b.fbx"] {
        let from = temp.path("lib/Props").join(file);
        fs::copy(from, temp.path("copy/Props").join(file)).unwrap();
    }
    let mut ana = App::start(&temp, "ana", "lib");
    ana.share("Ana");
    ana.tag("wood", &["Props/a.fbx"]);
    let (a, b) = (ana.file("Props/a.fbx"), ana.file("Props/b.fbx"));
    ana.indexer.link(&a, &b);
    ana.indexer.create_collection("Kit", vec![a.clone()]);
    ana.until(|x| x.lists.collections.len() == 1);
    ana.indexer.share_collection(ana.id("Kit"));
    ana.until(|x| x.lists.collections[0].shared);

    ana.mark(Give::Stars(4), "Props/a.fbx");
    ana.set_origin("Props/a.fbx", licence("CC0"));
    ana.set_origin("Props", licence("CC BY"));

    fs::create_dir(temp.path("copy/.yoink")).unwrap();
    sync(&temp);
    let mut ben = App::start(&temp, "ben", "copy");
    sync_until(&temp, &mut ben, |x| x.state() == Some(State::Offered));
    ben.share("Ben");
    sync_until(&temp, &mut ben, |x| x.members("Kit") == [r"Props\a.fbx"]);
    assert_eq!(ben.tags(), [r"wood Props\a.fbx"]);
    sync_until(&temp, &mut ben, |x| {
        x.marked("Props/a.fbx") == (4, None) && x.licence("Props/a.fbx") == "CC0"
    });

    // only Ana's files move; Ben's lists follow through the log
    fs::rename(temp.path("lib/Props/a.fbx"), temp.path("lib/a.fbx")).unwrap();
    ana.wait_tags(&["wood a.fbx"]);
    sync_until(&temp, &mut ben, |x| x.tags() == ["wood a.fbx"]);
    sync_until(&temp, &mut ben, |x| x.members("Kit") == ["a.fbx"]);
    let (old_a, c, b) = (
        ben.file("Props/a.fbx"),
        ben.file("a.fbx"),
        ben.file("Props/b.fbx"),
    );
    sync_until(&temp, &mut ben, |x| {
        x.lists.links.of(&c).any(|l| l == (b.as_str(), true))
            && x.lists.links.of(&old_a).next().is_none()
    });

    sync_until(&temp, &mut ben, |x| {
        x.marked("a.fbx") == (4, None) && x.marked("Props/a.fbx") == (0, None)
    });
    sync_until(&temp, &mut ben, |x| {
        x.licence("a.fbx") == "CC0" && x.licence("Props/a.fbx") == "CC BY"
    });

    // a folder takes its origin along
    fs::rename(temp.path("lib/Props"), temp.path("lib/Kit")).unwrap();
    sync_until(&temp, &mut ben, |x| {
        x.licence("Kit/b.fbx") == "CC BY" && x.licence("Props/b.fbx").is_empty()
    });

    // the folder itself renamed: nothing to say about what is in it
    ana.settle();
    let logs = temp.logs("lib");
    ana.stop();
    ben.stop();
    let mut ana = App::start(&temp, "ana", "lib");
    ana.settle();
    assert_eq!(temp.logs("lib"), logs);
    ana.stop();
}

#[test]
fn moves_in_one_folder_follow_in_both() {
    let temp = Temp::new("moves", &["a.png", "b.png"]);
    fs::create_dir(temp.path("other")).unwrap();
    let (mut ana, mut ben) = pair(&temp);
    ana.tag("wood", &["a.png"]);
    ben.wait_tags(&["wood a.png"]);
    fs::create_dir(temp.path("lib/sub")).unwrap();
    fs::rename(temp.path("lib/a.png"), temp.path("lib/sub/a.png")).unwrap();
    ana.wait_tags(&[r"wood sub\a.png"]);
    ben.wait_tags(&[r"wood sub\a.png"]);
    ana.settle();
    ben.settle();
    assert_eq!(ana.tags(), [r"wood sub\a.png"]);
    assert_eq!(ben.tags(), [r"wood sub\a.png"]);
    ana.stop();
    ben.stop();
}

#[test]
fn a_file_that_leaves_the_folder_is_the_teams_no_more() {
    let temp = Temp::new("leaving", &["a.png", "b.png"]);
    fs::create_dir(temp.path("own")).unwrap();
    fs::write(temp.path("own/z.png"), "xx").unwrap();
    let (mut ana, mut ben) = pair(&temp);
    ana.indexer.add_folder(temp.path("own"));
    ana.until(|x| x.library.files.len() == 3);
    ana.tag("wood", &["a.png"]);
    let z = temp.text("own/z.png");
    ana.indexer.tag("wood", vec![z.clone()]);
    ben.wait_tags(&["wood a.png"]);

    fs::rename(temp.path("lib/a.png"), temp.path("own/a.png")).unwrap();
    ben.wait_tags(&[]);
    let moved = temp.text("own/a.png");
    ana.until(|x| x.lists.tags.iter().any(|t| t.files.contains(&moved)));

    fs::rename(temp.path("own/z.png"), temp.path("lib/z.png")).unwrap();
    ben.wait_tags(&["wood z.png"]);
    ana.stop();
    ben.stop();
}

#[test]
fn stars_labels_and_origins_go_both_ways_and_can_be_cleared() {
    let temp = Temp::new("values", &["a.png", "Props/b.png"]);
    let (mut ana, mut ben) = pair(&temp);

    // one file, each half given by another PC at the same time
    ana.mark(Give::Stars(4), "a.png");
    ben.mark(Give::Label(Some(Label::Red)), "a.png");
    let both = (4, Some(Label::Red));
    ana.until(|x| x.marked("a.png") == both);
    ben.until(|x| x.marked("a.png") == both);

    // on the shared folder itself, and on a folder in it
    ana.set_origin("", licence("CC0"));
    ben.until(|x| x.licence("a.png") == "CC0" && x.licence("Props/b.png") == "CC0");
    ben.set_origin("Props", licence("CC BY"));
    ana.until(|x| x.licence("Props/b.png") == "CC BY");
    assert_eq!(ana.licence("a.png"), "CC0");
    let root = ben.lists.records.origin(&ben.root).unwrap().1;
    assert_eq!(root, &licence("CC0"));
    // nothing known about a file, in spite of its folder
    ben.set_origin("Props/b.png", Origin::default());
    ana.until(|x| x.licence("Props/b.png").is_empty());

    // where files were sent stays private
    let sent = vec![ana.file("a.png")];
    ana.indexer.add_sent(sent, "Blender", 100);
    ana.mark(Give::Stars(0), "a.png");
    ben.until(|x| x.marked("a.png") == (0, Some(Label::Red)));
    ben.mark(Give::Label(None), "a.png");
    ana.until(|x| x.marked("a.png") == (0, None));
    assert!(ana.lists.marks.is_empty());
    ben.set_origin("", Origin::default());
    ana.until(|x| x.licence("a.png").is_empty());
    assert!(ben.lists.records.sent_to(&ben.file("a.png")).is_empty());

    ana.settle();
    ben.settle();
    let logs = temp.logs("lib");
    ana.settle();
    ben.settle();
    assert_eq!(temp.logs("lib"), logs, "something was written back");
    ana.stop();
    ben.stop();

    // kept on this PC
    let mut ben = App::start(&temp, "ben", "lib");
    ben.settle();
    assert!(ben.lists.marks.is_empty());
    assert_eq!(ben.licence("Props"), "CC BY");
    assert!(ben.errors.is_empty(), "{:?}", ben.errors);
    ben.stop();
}

#[test]
fn joining_adds_stars_and_origins_but_brings_nothing_back() {
    let temp = Temp::new("joinvalues", &["a.png", "b.png"]);
    let mut ana = App::start(&temp, "ana", "lib");
    let mut ben = App::start(&temp, "ben", "lib");
    ben.mark(Give::Stars(2), "a.png");
    ben.mark(Give::Stars(3), "b.png");
    ben.mark(Give::Label(Some(Label::Blue)), "a.png");
    ben.set_origin("", licence("CC BY"));
    ben.set_origin("a.png", licence("CC0"));
    ben.until(|x| x.licence("a.png") == "CC0");

    ana.share("Ana");
    ana.mark(Give::Stars(5), "a.png");
    ana.mark(Give::Stars(0), "a.png");
    ana.set_origin("", licence("Own work"));
    ana.until(|x| x.licence("b.png") == "Own work");
    ana.settle();

    ben.share("Ben");
    for app in [&mut ana, &mut ben] {
        app.until(|x| {
            x.marked("a.png") == (0, Some(Label::Blue))
                && x.marked("b.png") == (3, None)
                && x.licence("a.png") == "CC0"
                && x.licence("b.png") == "Own work"
        });
    }
    ana.stop();
    ben.stop();
}

fn member(lines: &[&str]) -> Vec<u8> {
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    for line in lines {
        writeln!(gz, "{line}").unwrap();
    }
    gz.finish().unwrap()
}

#[test]
fn a_torn_tail_is_retried_and_bad_paths_are_refused() {
    let temp = Temp::new("torn", &["a.png", "b.png"]);
    let mut ana = App::start(&temp, "ana", "lib");
    ana.share("Ana");
    let other = temp.path("lib/.yoink/OTHER-1.log");
    let lines = [
        r#"{"at":5,"name":"Cem","unknown":true}"#,
        r#"{"at":5,"rating":3,"files":["a.png"]}"#,
        r#"{"at":5,"tags":["bad"],"on":true,"files":["..\\x.png","C:\\x.png","\\x.png","","a\\.\\b"]}"#,
        r#"{"at":5,"link":["a.png","..\\b.png"],"on":true}"#,
        r#"{"at":5,"tags":["first"],"on":true,"files":["a.png"]}"#,
    ];
    let mut bytes = member(&lines);
    let second = member(&[r#"{"at":6,"tags":["second"],"on":true,"files":["b.png"]}"#]);
    bytes.extend(&second[..second.len() / 2]);
    fs::write(&other, &bytes).unwrap();
    ana.wait_tags(&["first a.png"]);
    ana.settle();
    assert_eq!(ana.tags(), ["first a.png"]);
    assert!(ana.lists.links.of(&ana.file("a.png")).next().is_none());
    assert!(ana.errors.is_empty(), "{:?}", ana.errors);

    let mut out = fs::OpenOptions::new().append(true).open(&other).unwrap();
    out.write_all(&second[second.len() / 2..]).unwrap();
    drop(out);
    ana.wait_tags(&["first a.png", "second b.png"]);

    // damage is said once and the file is left as it is
    fs::write(temp.path("lib/.yoink/OTHER-2.log"), "not a log at all").unwrap();
    ana.until(|a| !a.errors.is_empty());
    ana.settle();
    assert_eq!(ana.errors.len(), 1, "{:?}", ana.errors);
    assert!(ana.errors[0].contains("OTHER-2.log"));
    let kept = fs::read(temp.path("lib/.yoink/OTHER-2.log")).unwrap();
    assert_eq!(kept, b"not a log at all");
    ana.stop();
}

#[test]
fn a_view_only_folder_refuses_changes() {
    let temp = Temp::new("viewonly", &["a.png", "b.png"]);
    let mut ana = App::start(&temp, "ana", "lib");
    ana.share("Ana");
    ana.tag("wood", &["a.png"]);
    ana.indexer
        .create_collection("Kit", vec![ana.file("a.png")]);
    ana.until(|x| x.lists.collections.len() == 1);
    ana.indexer.share_collection(ana.id("Kit"));
    ana.until(|x| x.lists.collections[0].shared);

    // a folder where Ben's log would be is refused like a missing right
    let computer = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC".into());
    let id = format!("{computer}-0badf00d");
    fs::create_dir_all(temp.path("ben")).unwrap();
    fs::write(temp.path("ben/team.json"), format!(r#"{{"id":"{id}"}}"#)).unwrap();
    fs::create_dir(temp.path("lib/.yoink").join(format!("{id}.log"))).unwrap();

    let mut ben = App::start(&temp, "ben", "lib");
    ben.indexer.share_folder(&ben.root, "Ben");
    ben.until(|x| x.state() == Some(State::ViewOnly));
    ben.wait_tags(&["wood a.png"]);
    ben.until(|x| x.members("Kit") == ["a.png"]);

    let (a, b, kit) = (ben.file("a.png"), ben.file("b.png"), ben.id("Kit"));
    ben.tag("new", &["b.png"]);
    ben.untag("wood", &["a.png"]);
    ben.indexer.link(&a, &b);
    ben.indexer.add_to_collection(kit, vec![b.clone()]);
    ben.indexer.remove_from_collection(kit, vec![a.clone()]);
    ben.indexer.rename_collection(kit, "Mine");
    ben.indexer.delete_collection(kit);
    ben.mark(Give::Stars(1), "a.png");
    ben.set_origin("", licence("CC0"));
    ben.set_origin("a.png", licence("CC0"));
    ben.until(|x| x.errors.len() == 10);
    // a private collection may hold its files
    ben.indexer.create_collection("own", vec![b.clone()]);
    ben.until(|x| x.members("own") == ["b.png"]);
    let own = ben.id("own");
    ben.indexer.add_to_collection(own, vec![a.clone()]);
    ben.until(|x| x.members("own") == ["a.png", "b.png"]);
    ben.indexer.remove_from_collection(own, vec![b]);
    ben.until(|x| x.members("own") == ["a.png"]);
    ben.settle();
    assert_eq!(ben.errors.len(), 10, "{:?}", ben.errors);
    assert!(ben.lists.marks.is_empty() && ben.lists.records.is_empty());
    assert!(
        ben.errors.iter().all(|e| e.contains("view only")),
        "{:?}",
        ben.errors
    );
    assert_eq!(ben.tags(), ["wood a.png"]);
    assert_eq!(ben.members("Kit"), ["a.png"]);
    assert_eq!(ben.lists.collections.len(), 2);
    assert!(ben.lists.links.of(&a).next().is_none());

    // and it still sees what comes later
    ana.tag("old", &["b.png"]);
    ben.wait_tags(&["old b.png", "wood a.png"]);
    ana.stop();
    ben.stop();
}

#[test]
fn leaving_keeps_everything_and_declining_stops_the_offer() {
    let temp = Temp::new("leave", &["a.png", "b.png"]);
    let (mut ana, mut ben) = pair(&temp);
    ana.tag("wood", &["a.png"]);
    ana.indexer
        .create_collection("Kit", vec![ana.file("a.png")]);
    ana.until(|x| x.lists.collections.len() == 1);
    ana.indexer.share_collection(ana.id("Kit"));
    ben.until(|x| x.members("Kit") == ["a.png"]);
    ben.wait_tags(&["wood a.png"]);

    ben.indexer.leave_team(&ben.root);
    ben.until(|x| x.state() == Some(State::Offered));
    assert_eq!(ben.tags(), ["wood a.png"]);
    assert!(!ben.lists.collections[0].shared);
    ben.indexer.decline_team(&ben.root);
    ben.until(|x| x.state().is_none());

    ben.tag("mine", &["b.png"]);
    ana.tag("theirs", &["b.png"]);
    ben.indexer.delete_collection(ben.id("Kit"));
    ana.settle();
    ben.settle();
    assert_eq!(ana.tags(), ["theirs b.png", "wood a.png"]);
    assert_eq!(ana.members("Kit"), ["a.png"]);
    assert_eq!(ben.tags(), ["mine b.png", "wood a.png"]);

    // taking the source folder out leaves too
    ana.indexer.remove_folder(&ana.root);
    ana.until(|x| x.lists.team.is_empty());
    assert_eq!(ana.lists.tags.len(), 2);
    assert!(!ana.lists.collections[0].shared);
    ana.indexer.add_folder(temp.path("lib"));
    ana.until(|x| x.state() == Some(State::Offered));

    // a folder can't be shared inside a shared one
    fs::create_dir(temp.path("lib/sub")).unwrap();
    ana.share("Ana");
    ana.indexer.share_folder(&ana.file("sub"), "Ana");
    ana.until(|x| !x.errors.is_empty());
    assert!(ana.errors[0].contains("shared already"), "{:?}", ana.errors);
    assert_eq!(ana.lists.team.len(), 1);
    ana.stop();
    ben.stop();
}
