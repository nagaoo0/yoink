use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use rune::{Key, KeyEvent, Mods, Runtime};

use crate::sources::root_name;
use crate::state::{Place, State};
use crate::tests::{names, press, runtime, settle, wait};

/// the real app over a folder of its own, with three sources to add
struct Temp {
    base: PathBuf,
    roots: [String; 3],
}

impl Temp {
    fn new(test: &str) -> Temp {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/ui-test")
            .join(format!("{}-{test}", std::process::id()));
        let base = PathBuf::from(base.to_string_lossy().replace('/', "\\"));
        let roots = [r"first\Textures", r"second\Textures", "Models"].map(|r| {
            let dir = base.join(r);
            fs::create_dir_all(dir.join("sub")).unwrap();
            let file = format!("{}.png", r.replace('\\', "-"));
            fs::write(dir.join("sub").join(file), "x").unwrap();
            dir.to_string_lossy().into_owned()
        });
        Temp { base, roots }
    }

    fn start(&self) -> Runtime<State> {
        let mut state = State::default();
        state.open(self.base.join("data"), Arc::new(|| {}));
        let mut rt = runtime(state);
        wait(&mut rt, "load", |s| s.loaded);
        rt
    }

    fn add(&self, rt: &mut Runtime<State>, which: &[usize], files: usize) {
        let paths = which.iter().map(|&i| PathBuf::from(&self.roots[i]));
        rt.update(|s, _| s.add_folders(paths.collect()));
        wait(rt, "scan", |s| {
            s.lib.files.len() == files && s.hits.len() == files
        });
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

#[test]
fn namesakes_are_told_apart() {
    let roots = [
        r"D:\Work\Textures",
        r"E:\Work\Textures",
        r"D:\Old\textures",
        r"D:\Models",
    ]
    .map(str::to_owned);
    assert_eq!(root_name(&roots[0], &roots), r"Textures (D:\Work)");
    assert_eq!(root_name(&roots[1], &roots), r"Textures (E:\Work)");
    assert_eq!(root_name(&roots[2], &roots), "textures (Old)");
    assert_eq!(root_name(&roots[3], &roots), "Models");
}

#[test]
fn each_source_is_a_visible_row_of_its_own() {
    let temp = Temp::new("rows");
    let mut rt = temp.start();
    temp.add(&mut rt, &[0], 1);
    assert!(rt.state.tree.is_expanded(&temp.roots[0]));
    // the second one must not end up below the opened first
    temp.add(&mut rt, &[1, 2], 3);
    for root in &temp.roots {
        assert!(rt.state.tree.contains(root));
        assert!(!rt.state.tree.is_expanded(root), "{root}");
    }
    // one that was opened by hand stays open through a live update
    rt.update(|s, _| s.tree.set_expanded(&temp.roots[0], true));
    fs::write(PathBuf::from(&temp.roots[2]).join("sub/more.png"), "x").unwrap();
    wait(&mut rt, "new file", |s| s.lib.files.len() == 4);
    assert!(rt.state.tree.is_expanded(&temp.roots[0]));
}

#[test]
fn drops_take_folders_and_not_files() {
    let temp = Temp::new("drop");
    let mut rt = temp.start();
    let file = PathBuf::from(&temp.roots[2]).join("sub").join("Models.png");

    // our own tiles dragged back onto the window
    rt.update(|s, _| {
        s.browse.dragging = Some("x".into());
        s.drop_folders(&[PathBuf::from(&temp.roots[0])]);
        s.browse.dragging = None;
    });
    settle(&mut rt);
    assert!(rt.state.lib.roots.is_empty() && rt.state.error.is_none());

    let dropped = [
        PathBuf::from(&temp.roots[0]),
        PathBuf::from(&temp.roots[1]),
        file,
    ];
    rt.update(|s, _| s.drop_folders(&dropped));
    wait(&mut rt, "scan", |s| s.hits.len() == 2);
    assert_eq!(rt.state.lib.roots.len(), 2);
    let message = rt.state.error.as_deref().unwrap_or_default();
    assert!(message.starts_with("Only folders"), "{message}");
}

#[test]
fn removing_asks_only_when_something_would_go_from_view() {
    let temp = Temp::new("remove");
    let mut rt = temp.start();
    temp.add(&mut rt, &[0, 1, 2], 3);
    let tagged = rt
        .state
        .lib
        .files
        .iter()
        .find(|f| f.path.starts_with(&temp.roots[0]));
    let tagged = tagged.expect("indexed").path.clone();
    rt.update(|s, _| {
        let indexer = s.indexer.as_ref().unwrap();
        indexer.tag("rock", vec![tagged.clone()]);
        indexer.create_collection("Props", vec![tagged]);
    });
    wait(&mut rt, "lists", |s| {
        s.lists.tags.len() == 1 && s.lists.collections.len() == 1
    });
    assert_eq!(rt.state.marked_below(&temp.roots[0]), 1);

    // nothing of the user's below: gone at once
    rt.update(|s, _| s.ask_remove(&temp.roots[2]));
    wait(&mut rt, "removed", |s| s.lib.roots.len() == 2);

    rt.update(|s, _| s.ask_remove(&temp.roots[0]));
    settle(&mut rt);
    assert_eq!(rt.state.sources.remove.as_ref(), Some(&temp.roots[0]));
    press(&mut rt, Key::Escape);
    assert!(rt.state.sources.remove.is_none());
    assert_eq!(rt.state.lib.roots.len(), 2);

    rt.update(|s, _| s.ask_remove(&temp.roots[0]));
    settle(&mut rt);
    rt.click("confirm-remove");
    wait(&mut rt, "removed", |s| {
        s.lib.roots.len() == 1 && s.hits.len() == 1
    });
    assert!(PathBuf::from(&temp.roots[0]).join("sub").is_dir());
    assert_eq!(names(&rt), ["second-Textures.png"]);
}

#[test]
fn a_right_click_on_a_source_opens_its_menu() {
    let temp = Temp::new("menu");
    let mut rt = temp.start();
    temp.add(&mut rt, &[2], 1);
    let root = temp.roots[2].clone();
    rt.update(|s, _| s.set_place(Place::Folder(root.clone())));
    settle(&mut rt);
    // the menu key on the focused row stands for the right click
    rt.update(|_, tx| tx.focus("folders", true));
    settle(&mut rt);
    let mods = Mods {
        shift: true,
        ..Mods::NONE
    };
    rt.key(KeyEvent {
        key: Key::Function(10),
        mods,
    });
    settle(&mut rt);
    let menu = rt.state.sources.menu.as_ref();
    assert_eq!(menu.map(|(r, _)| r), Some(&root));
    press(&mut rt, Key::Escape);
    assert!(rt.state.sources.menu.is_none());
}
