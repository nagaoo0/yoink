use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use rune::{Key, Runtime};

use crate::state::{Place, State};
use crate::tags::suggestions;
use crate::tests::{click, names, pick, press, runtime, selected, settle, type_text, wait};

// a window on a folder of its own, with the indexer behind it
pub(crate) struct Window {
    pub(crate) rt: Runtime<State>,
    base: PathBuf,
    pub(crate) root: String,
}

impl Window {
    pub(crate) fn open(test: &str, files: &[(&str, &str)]) -> Window {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/ui-test-related")
            .join(format!("{test}-{}", std::process::id()));
        // wine leaves out the drive
        let base = std::path::absolute(base).unwrap();
        let assets = base.join("assets");
        for (name, content) in files {
            let path = assets.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        let root = assets.to_string_lossy().replace('/', "\\");
        let mut state = State::default();
        state.open(base.join("data"), Arc::new(|| {}));
        let mut rt = runtime(state);
        wait(&mut rt, "load", |s| s.loaded);
        rt.update(|s, _| s.add_folders(vec![PathBuf::from(&root)]));
        let count = files.len();
        wait(&mut rt, "scan", |s| s.hits.len() == count);
        Window { rt, base, root }
    }

    pub(crate) fn close(self) {
        drop(self.rt);
        std::fs::remove_dir_all(self.base).ok();
    }
}

// the chip in the details, not the row of the same name in the sidebar
fn chip(rt: &mut Runtime<State>, name: &str) {
    rt.click_by_role_in("details", "button", name);
    settle(rt);
}

fn tagged(s: &State, name: &str) -> usize {
    let tag = s.lists.tags.iter().find(|t| t.name == name);
    tag.map_or(0, |t| t.files.len())
}

#[test]
fn tags_are_given_filtered_by_and_taken_off() {
    let mut w = Window::open("tags", &[("a.fbx", "x"), ("b.fbx", "x"), ("c.png", "x")]);
    let rt = &mut w.rt;
    click(rt, "a.fbx");
    pick(rt, "b.fbx", true, false);
    rt.click("add-tag");
    type_text(rt, "castle, stone ,");
    press(rt, Key::Enter);
    wait(rt, "tag", |s| {
        tagged(s, "castle") == 2 && tagged(s, "stone") == 2
    });
    assert!(rt.state.related.tag.text.is_empty());

    // on part of the selection: a click on the name gives it to all
    pick(rt, "c.png", true, false);
    chip(rt, "castle");
    wait(rt, "give all", |s| tagged(s, "castle") == 3);

    // suggestions, picked with the arrows; one that all have is not offered
    rt.click("add-tag");
    type_text(rt, "st");
    assert_eq!(suggestions(&rt.state), ["stone"]);
    press(rt, Key::Down);
    press(rt, Key::Enter);
    wait(rt, "suggested", |s| tagged(s, "stone") == 3);
    assert_eq!(rt.state.selection.len(), 3);

    click(rt, "Remove tag stone");
    wait(rt, "untag", |s| tagged(s, "stone") == 0);

    click(rt, "a.fbx");
    pick(rt, "c.png", true, false);
    click(rt, "Remove tag castle");
    wait(rt, "untag two", |s| tagged(s, "castle") == 1);

    click(rt, "b.fbx");
    chip(rt, "castle");
    assert_eq!(names(rt), ["b.fbx"]);
    chip(rt, "castle");
    assert_eq!(rt.state.hits.len(), 3);

    // tab leaves the field, escape empties it first
    rt.click("add-tag");
    type_text(rt, "ab");
    press(rt, Key::Escape);
    assert!(rt.state.related.tag.text.is_empty());
    assert_eq!(rt.state.selection.len(), 1);
    press(rt, Key::Tab);
    let mut now = None;
    rt.update(|_, tx| now = tx.focused().map(str::to_owned));
    assert_eq!(now.as_deref(), Some("set-licence"));
    type_text(rt, "z");
    assert!(rt.state.related.tag.text.is_empty());
    w.close();
}

#[test]
fn ctrl_z_takes_back_tags_and_collection_members() {
    let mut w = Window::open("undo", &[("a.fbx", "x"), ("b.fbx", "x")]);
    let rt = &mut w.rt;
    let a = format!(r"{}\a.fbx", w.root);
    let b = format!(r"{}\b.fbx", w.root);
    let give = |rt: &mut Runtime<State>| {
        rt.click("add-tag");
        type_text(rt, "wood");
        press(rt, Key::Enter);
    };
    click(rt, "a.fbx");
    give(rt);
    wait(rt, "tag one", |s| tagged(s, "wood") == 1);
    pick(rt, "b.fbx", true, false);
    give(rt);
    wait(rt, "tag both", |s| tagged(s, "wood") == 2);
    // what is typed keeps the key to itself
    type_text(rt, "x");
    press(rt, Key::Command('z'));
    assert!(rt.state.undo.said.is_none());
    rt.update(|s, _| s.related.tag.clear());
    settle(rt);

    // only the file that did not have it loses it
    press(rt, Key::Command('z'));
    assert_eq!(
        rt.state.undo.said.as_deref(),
        Some("Took back: tag wood on 1 file")
    );
    wait(rt, "one back", |s| tagged(s, "wood") == 1);
    assert!(rt.state.lists.tags[0].files.contains(&a));
    press(rt, Key::Command('z'));
    wait(rt, "both back", |s| tagged(s, "wood") == 0);

    // a collection made from a file, then filled
    rt.update(|s, _| s.new_collection(vec![a.clone()]));
    wait(rt, "create", |s| s.rename.is_some());
    press(rt, Key::Escape);
    let id = rt.state.lists.collections[0].id;
    let members = move |s: &State| s.collection(id).map_or(0, |c| c.files.len());
    rt.update(|s, _| s.add_to(id, vec![a.clone(), b.clone()]));
    wait(rt, "add", |s| members(s) == 2);
    click(rt, "b.fbx");
    press(rt, Key::Command('z'));
    wait(rt, "add back", |s| members(s) == 1);
    press(rt, Key::Command('z'));
    wait(rt, "create back", |s| members(s) == 0);
    // nothing left
    let said = rt.state.undo.said.clone();
    press(rt, Key::Command('z'));
    assert_eq!(rt.state.undo.said, said);
    w.close();
}

#[test]
fn linked_files_can_be_followed_linked_and_unlinked() {
    let files = [
        ("Chair/chair.obj", "mtllib chair.mtl\n"),
        (
            "Chair/chair.mtl",
            "map_Kd textures/brick.png\nmap_Bump wood.png\n",
        ),
        ("Chair/textures/brick.png", "x"),
        ("Chair/chair.fbx", "x"),
        ("Other/lamp.fbx", "x"),
    ];
    let mut w = Window::open("links", &files);
    let root = w.root.clone();
    let rt = &mut w.rt;
    let obj = format!(r"{root}\Chair\chair.obj");
    let has = |rt: &Runtime<State>, key: String| rt.find(&key).is_some();
    let row = |name: &str| format!(r"linked-{root}\{name}");

    click(rt, "chair.obj");
    let brick = row(r"Chair\textures\brick.png");
    let start = Instant::now();
    wait(rt, "linked", |s| !s.related.search.is_pending());
    settle(rt);
    println!("selection to rows: {:?}", start.elapsed());
    assert!(has(rt, brick.clone()));
    assert!(has(rt, row(r"Chair\chair.fbx")));
    assert!(rt.find("same-name").is_some());
    assert!(rt.find("gone-wood.png").is_some());

    // by keyboard: from a row to its buttons, and return presses the row
    let focused = |rt: &mut Runtime<State>| {
        let mut key = String::new();
        rt.update(|_, tx| key = tx.focused().unwrap_or_default().to_owned());
        key
    };
    rt.focus_by_role_in("details", "button", "chair.fbx");
    press(rt, Key::Tab);
    assert!(focused(rt).starts_with("Link-"), "{}", focused(rt));
    rt.focus_by_role_in("details", "button", "chair.fbx");
    press(rt, Key::Enter);
    settle(rt);
    assert_eq!(selected(rt), ["chair.fbx"]);
    click(rt, "chair.obj");
    wait(rt, "back", |s| !s.related.search.is_pending());
    settle(rt);

    // a suggestion becomes a link, further down than the panel shows at first
    rt.update(|_, tx| tx.scroll_to_y("details-scroll", 10_000.0));
    settle(rt);
    click(rt, "Link");
    wait(rt, "link", |s| s.lists.links.of(&obj).any(|(_, on)| on));
    settle(rt);
    assert!(rt.find("same-name").is_none());

    // and a stored path can be hidden
    rt.click(&format!(r"Unlink-{root}\Chair\textures\brick.png"));
    wait(rt, "hide", |s| s.lists.links.of(&obj).any(|(_, on)| !on));
    settle(rt);
    assert!(!has(rt, brick));

    // the picker's answer
    let outside = PathBuf::from(r"C:\nowhere\x.png");
    rt.update(|s, _| s.link_picked(&obj, &outside));
    assert!(rt.state.error.as_ref().unwrap().contains("x.png"));
    let lamp = PathBuf::from(format!(r"{root}\other\LAMP.fbx"));
    rt.update(|s, _| s.link_picked(&obj, &lamp));
    wait(rt, "picked", |s| {
        s.lists.links.of(&obj).filter(|(_, on)| *on).count() == 2
    });

    // a row selects its file, going to the folder when the grid does not show it
    rt.update(|s, _| s.set_place(Place::Folder(format!(r"{root}\Chair"))));
    settle(rt);
    click(rt, "chair.obj");
    wait(rt, "cached", |s| !s.related.search.is_pending());
    settle(rt);
    rt.update(|_, tx| tx.scroll_to_y("details-scroll", 10_000.0));
    settle(rt);
    rt.click(&row(r"Other\lamp.fbx"));
    settle(rt);
    assert_eq!(selected(rt), ["lamp.fbx"]);
    assert!(rt.state.place == Place::Folder(format!(r"{root}\Other")));
    assert_eq!(names(rt), ["lamp.fbx"]);

    // two files
    rt.update(|s, _| s.set_place(Place::All));
    settle(rt);
    click(rt, "brick.png");
    pick(rt, "lamp.fbx", true, false);
    rt.update(|_, tx| tx.scroll_into_view("link-two"));
    settle(rt);
    click(rt, "Link these two files");
    let brick = format!(r"{root}\Chair\textures\brick.png");
    wait(rt, "two", |s| s.lists.links.of(&brick).any(|(_, on)| on));
    settle(rt);
    assert!(rt.find("link-two").is_none());
    w.close();
}

#[test]
fn tags_on_a_large_selection_stay_quick() {
    use yoink::indexer::{Lists, Tag, Update};
    use yoink::library::{File, Library};

    let paths: Vec<String> = (0..50_000).map(|i| format!(r"D:\x\{i:06}.png")).collect();
    let files = paths.iter().map(|p| Arc::new(File::new(p.clone(), 1, 0)));
    let library = Library::new(vec![r"D:\x".into()], files.collect());
    let tag = |name: &str| Tag {
        name: name.into(),
        files: Arc::new(paths.iter().cloned().collect()),
    };
    let mut state = State::default();
    state.apply(Update::Library(Arc::new(library)));
    state.apply(Update::Lists(Arc::new(Lists {
        tags: if std::env::var_os("NOTAGS").is_some() {
            Vec::new()
        } else {
            vec![tag("one"), tag("two"), tag("three")]
        },
        ..Lists::default()
    })));
    let mut rt = runtime(state);
    rt.state.details_open = Some(true);
    wait(&mut rt, "hits", |s| s.hits.len() == 50_000);
    rt.update(|s, _| s.select_all());
    rt.frame(1.0 / 60.0);
    let start = Instant::now();
    for _ in 0..10 {
        rt.update(|s, _| s.related.pick = None);
        rt.frame(1.0 / 60.0);
    }
    println!("frame with 50k selected: {:?}", start.elapsed() / 10);
}
