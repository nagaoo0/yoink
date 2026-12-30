use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::sleep;
use std::time::Duration;

use rune::{Key, Runtime, TextEdit};
use yoink::indexer::{Indexer, Lists, Update};

use crate::state::{Place, State};
use crate::team_view;
use crate::tests::{click, press, runtime, settle, wait};

/// the real app, and a teammate with a data folder of their own, over one library
struct Temp {
    base: PathBuf,
    root: String,
}

impl Temp {
    fn new(test: &str) -> Temp {
        yoink::team::set_poll(Duration::from_millis(50));
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/ui-test")
            .join(format!("{}-team-{test}", std::process::id()));
        // as the indexer will spell it
        let base = std::path::absolute(base).unwrap();
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("lib")).unwrap();
        fs::write(base.join(r"lib\crate.png"), "x").unwrap();
        let root = base.join("lib").to_string_lossy().into_owned();
        Temp { base, root }
    }

    fn file(&self) -> String {
        format!(r"{}\crate.png", self.root)
    }

    fn start(&self) -> Runtime<State> {
        let mut state = State::default();
        state.open(self.base.join("data"), Arc::new(|| {}));
        let mut rt = runtime(state);
        wait(&mut rt, "load", |s| s.loaded);
        rt
    }

    fn add(&self, rt: &mut Runtime<State>) {
        let root = PathBuf::from(&self.root);
        rt.update(|s, _| s.add_folders(vec![root]));
        wait(rt, "scan", |s| s.hits.len() == 1);
    }

    /// Ana, who has shared the folder already
    fn ana(&self) -> Mate {
        let lists: Arc<std::sync::Mutex<Arc<Lists>>> = Arc::default();
        let seen = lists.clone();
        let indexer = Indexer::start(self.base.join("ana"), move |update| {
            if let Update::Lists(new) = update {
                *seen.lock().unwrap() = new;
            }
        });
        indexer.add_folder(PathBuf::from(&self.root));
        indexer.share_folder(&self.root, "Ana");
        let ana = Mate { indexer, lists };
        let dir = PathBuf::from(&self.root).join(".yoink");
        ana.until(|_| {
            let logs = fs::read_dir(&dir).into_iter().flatten().flatten();
            logs.into_iter()
                .any(|e| fs::metadata(e.path()).is_ok_and(|m| m.len() > 0))
        });
        ana
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

struct Mate {
    indexer: Indexer,
    lists: Arc<std::sync::Mutex<Arc<Lists>>>,
}

impl Mate {
    fn until(&self, done: impl Fn(&Lists) -> bool) {
        for _ in 0..2000 {
            if done(&self.lists.lock().unwrap()) {
                return;
            }
            sleep(Duration::from_millis(10));
        }
        panic!("the teammate never got there");
    }
}

fn label(s: &State, root: &str) -> &'static str {
    team_view::action(s, root).0
}

fn status(s: &State, root: &str) -> String {
    team_view::status(&s.lists, &s.team.name, root).unwrap_or_default()
}

fn has(rt: &Runtime<State>, key: &str) -> bool {
    rt.elements().iter().any(|e| e.key.as_deref() == Some(key))
}

fn says(rt: &Runtime<State>, words: &str) -> bool {
    rt.elements()
        .iter()
        .any(|e| e.text.as_deref() == Some(words))
}

#[test]
fn sharing_and_stopping_from_the_menu() {
    let temp = Temp::new("share");
    let root = temp.root.clone();
    let mut rt = temp.start();
    temp.add(&mut rt);
    assert_eq!(label(&rt.state, &root), "Share with team");

    rt.update(|s, _| s.ask_team(&root, false));
    settle(&mut rt);
    assert!(says(&rt, "Share \"lib\" with your team?"));
    press(&mut rt, Key::Escape);
    assert!(rt.state.team.dialog.is_none());

    // a name is needed
    rt.update(|s, _| {
        s.ask_team(&root, false);
        s.team.dialog.as_mut().unwrap().name = TextEdit::new("  ");
        s.confirm_team();
    });
    assert!(rt.state.team.dialog.is_some());

    rt.update(|s, _| s.team.dialog.as_mut().unwrap().name = TextEdit::new("Mia"));
    settle(&mut rt);
    rt.click("confirm-team");
    wait(&mut rt, "shared", |s| team_view::joined(&s.lists, &root));
    wait(&mut rt, "name", |s| {
        status(s, &root) == "Shared, nobody has joined yet"
    });
    assert_eq!(label(&rt.state, &root), "Stop sharing");

    // own changes say so
    rt.update(|s, _| {
        let indexer = s.indexer.as_ref().unwrap();
        indexer.tag("wood", vec![temp.file()]);
        s.set_place(Place::All);
    });
    wait(&mut rt, "tag", |s| {
        s.lists.changed_by(&temp.file()).is_some()
    });
    let path = temp.file();
    rt.update(|s, _| {
        s.details_open = Some(true);
        s.click(&path, rune::Mods::NONE);
    });
    settle(&mut rt);
    assert!(says(&rt, "Last changed by you, today"));

    let (_, stop) = team_view::action(&rt.state, &root);
    rt.update(|s, _| stop(s, &root));
    wait(&mut rt, "left", |s| !team_view::joined(&s.lists, &root));
    // the folder is still shared by its log, which is not offered straight back
    for _ in 0..30 {
        sleep(Duration::from_millis(10));
        settle(&mut rt);
    }
    assert!(rt.state.team.dialog.is_none());
    assert_eq!(label(&rt.state, &root), "Join team");
}

#[test]
fn an_offered_folder_asks_once_and_can_still_be_joined() {
    let temp = Temp::new("offer");
    let root = temp.root.clone();
    let ana = temp.ana();
    let mut rt = temp.start();
    temp.add(&mut rt);
    wait(&mut rt, "offer", |s| s.team.dialog.is_some());
    assert!(says(&rt, "Join the team in \"lib\"?"));
    rt.click("cancel-team");
    settle(&mut rt);
    for _ in 0..20 {
        sleep(Duration::from_millis(10));
        settle(&mut rt);
    }
    assert!(rt.state.team.dialog.is_none());
    assert_eq!(label(&rt.state, &root), "Join team");

    // said no to in an earlier run, as team.json remembers
    drop(rt);
    let mut rt = temp.start();
    wait(&mut rt, "scan", |s| s.hits.len() == 1);
    assert!(rt.state.team.dialog.is_none());
    assert_eq!(label(&rt.state, &root), "Join team");

    let (_, join) = team_view::action(&rt.state, &root);
    rt.update(|s, _| {
        join(s, &root);
        s.team.dialog.as_mut().unwrap().name = TextEdit::new("Mia");
        s.confirm_team();
    });
    wait(&mut rt, "joined", |s| status(s, &root) == "Shared with Ana");

    // what Ana did is told in the details
    ana.indexer.tag("wood", vec![temp.file()]);
    wait(&mut rt, "tag", |s| !s.lists.tags.is_empty());
    let path = temp.file();
    rt.update(|s, _| {
        s.details_open = Some(true);
        s.click(&path, rune::Mods::NONE);
    });
    settle(&mut rt);
    assert!(says(&rt, "Last changed by Ana, today"));
}

#[test]
fn a_collection_a_teammate_deletes_leaves_nothing_behind() {
    let temp = Temp::new("gone");
    let root = temp.root.clone();
    let ana = temp.ana();
    ana.indexer.create_collection("Props", vec![temp.file()]);
    ana.until(|l| l.collections.len() == 1);
    let theirs = ana.lists.lock().unwrap().collections[0].id;
    ana.indexer.share_collection(theirs);
    ana.until(|l| l.collections[0].shared);

    let mut rt = temp.start();
    temp.add(&mut rt);
    wait(&mut rt, "offer", |s| s.team.dialog.is_some());
    rt.update(|s, _| {
        s.team.dialog.as_mut().unwrap().name = TextEdit::new("Mia");
        s.confirm_team();
    });
    wait(&mut rt, "collection", |s| {
        s.lists.collections.iter().any(|c| c.shared)
    });
    let id = rt.state.lists.collections[0].id;
    // open, about to be deleted here too, and with something to take back
    rt.update(|s, _| {
        s.set_place(Place::Collection(id));
        s.remove_selection_from(id);
        s.record(
            crate::undo::Target::Collection(id),
            false,
            vec![temp.file()],
        );
        s.confirm_delete = Some(id);
    });
    settle(&mut rt);
    assert!(says(
        &rt,
        "It is deleted for everyone. Your files stay on disk."
    ));
    assert!(!has(&rt, "share-collection"));

    ana.indexer.delete_collection(theirs);
    wait(&mut rt, "gone", |s| s.lists.collections.is_empty());
    assert!(rt.state.place == Place::All);
    assert!(rt.state.confirm_delete.is_none() && !rt.state.undo.any());
    // a menu that still names it does nothing
    rt.update(|s, _| s.add_to(id, vec![temp.file()]));
    assert!(!rt.state.undo.any());
    click(&mut rt, "All folders");
    assert!(team_view::joined(&rt.state.lists, &root));
}

#[test]
fn own_collections_are_shared_from_the_sidebar() {
    let temp = Temp::new("collection");
    let root = temp.root.clone();
    let mut rt = temp.start();
    temp.add(&mut rt);
    let file = temp.file();
    rt.update(|s, _| {
        let indexer = s.indexer.as_ref().unwrap();
        indexer.create_collection("Props", vec![file]);
    });
    wait(&mut rt, "collection", |s| s.lists.collections.len() == 1);
    let id = rt.state.lists.collections[0].id;
    rt.update(|s, _| s.set_place(Place::Collection(id)));
    settle(&mut rt);
    // nothing is shared yet
    assert!(!has(&rt, "share-collection"));
    rt.update(|s, _| s.indexer.as_ref().unwrap().share_folder(&root, "Mia"));
    wait(&mut rt, "shared", |s| team_view::joined(&s.lists, &root));
    rt.click("share-collection");
    wait(&mut rt, "collection", |s| s.lists.collections[0].shared);
    // the button takes a few frames to fade out
    for _ in 0..30 {
        settle(&mut rt);
    }
    assert!(!has(&rt, "share-collection"));
}
