use std::path::PathBuf;
use std::sync::Arc;
use std::thread::sleep;
use std::time::Duration;

use rune::{DragOperation, Env, Key, KeyEvent, Mods, Runtime, TextEdit};
use yoink::indexer::Update;
use yoink::library::{File, Library};

use crate::state::{Place, State};
use crate::{demo, ui};

pub(crate) fn runtime(state: State) -> Runtime<State> {
    let env = Env::new(true, 1.0);
    let mut rt = Runtime::new(state, ui::view, (1280.0, 800.0), env);
    rt.on_key = Some(ui::on_key);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt
}

pub(crate) fn app() -> Runtime<State> {
    let mut state = State::default();
    demo::demo(&mut state);
    runtime(state)
}

// stands in for the waker: waits for the search thread, then polls
pub(crate) fn settle(rt: &mut Runtime<State>) {
    rt.frame(1.0 / 60.0);
    while rt.state.search.is_pending() {
        sleep(Duration::from_millis(1));
    }
    rt.update(|s, tx| {
        s.poll(tx);
    });
    rt.frame(1.0 / 60.0);
}

pub(crate) fn press(rt: &mut Runtime<State>, key: Key) {
    let mods = match key {
        Key::Command(_) => Mods {
            cmd: true,
            ctrl: true,
            ..Mods::NONE
        },
        _ => Mods::NONE,
    };
    rt.key(KeyEvent { key, mods });
    rt.frame(1.0 / 60.0);
}

pub(crate) fn type_text(rt: &mut Runtime<State>, text: &str) {
    for c in text.chars() {
        press(rt, Key::Text(c.to_string()));
    }
    settle(rt);
}

pub(crate) fn click(rt: &mut Runtime<State>, name: &str) {
    rt.click_by_role("button", name);
    settle(rt);
}

pub(crate) fn names(rt: &Runtime<State>) -> Vec<&str> {
    rt.state.hits.iter().map(|f| f.name()).collect()
}

pub(crate) fn selected(rt: &Runtime<State>) -> Vec<String> {
    let name = |p: String| p.rsplit('\\').next().unwrap_or_default().to_owned();
    rt.state.selection.paths().into_iter().map(name).collect()
}

// clicks a shown file with modifiers held, which a headless pointer cannot do
pub(crate) fn pick(rt: &mut Runtime<State>, name: &str, ctrl: bool, shift: bool) {
    let path = rt.state.hits.iter().find(|f| f.name() == name);
    let path = path.expect("shown").path.clone();
    let mods = Mods {
        cmd: ctrl,
        shift,
        ..Mods::NONE
    };
    rt.update(|s, _| s.click(&path, mods));
    rt.frame(1.0 / 60.0);
}

fn knight(rt: &mut Runtime<State>) {
    let folder = Place::Folder(r"D:\Library\Characters\Knight".into());
    rt.update(|s, _| s.set_place(folder));
    settle(rt);
}

#[test]
fn typing_filters_and_the_clear_button_resets() {
    let mut rt = app();
    let all = rt.state.hits.len();
    type_text(&mut rt, "rock cliff");
    assert_eq!(
        names(&rt),
        ["rock_cliff_large_01.fbx", "rock_cliff_large_02.fbx"]
    );
    click(&mut rt, "Clear");
    assert_eq!(rt.state.hits.len(), all);
}

#[test]
fn search_finds_synonyms_and_typos_as_you_type() {
    let mut rt = app();
    // mossy is an alias of the moss tag in the default vocabulary
    type_text(&mut rt, "mossy");
    assert_eq!(names(&rt), ["moss.mat"]);
    click(&mut rt, "Clear");
    type_text(&mut rt, "knigth");
    assert_eq!(
        names(&rt),
        [
            "knight_albedo_4k.png",
            "knight_armor.obj",
            "knight_body_lowpoly_final_v03.fbx",
            "knight_normal_4k.png",
            "rig_test.blend"
        ]
    );
    click(&mut rt, "Clear");
    // a new vocabulary saved in Settings is used by the current search at once
    type_text(&mut rt, "velvet");
    assert!(names(&rt).is_empty());
    rt.update(|s, _| s.open_tag_settings());
    rt.update(|s, _| {
        s.tag_settings.as_mut().unwrap().vocab = TextEdit::new("moss = velvet\n");
    });
    settle(&mut rt);
    click(&mut rt, "Save");
    assert_eq!(names(&rt), ["moss.mat"]);
}

#[test]
fn ctrl_f_returns_to_the_search_field() {
    let mut rt = app();
    click(&mut rt, "theme.mp3");
    press(&mut rt, Key::Command('f'));
    type_text(&mut rt, "moss");
    assert_eq!(names(&rt), ["moss.mat"]);
}

#[test]
fn the_switch_shows_code_files() {
    let mut rt = app();
    assert!(!names(&rt).contains(&"export.py"));
    rt.click("show-code");
    settle(&mut rt);
    assert!(names(&rt).contains(&"export.py"));
}

#[test]
fn folders_filter_and_breadcrumbs_lead_back() {
    let mut rt = app();
    rt.click_by_role("treeitem", "Audio");
    settle(&mut rt);
    assert_eq!(names(&rt), ["footstep_gravel_01.wav", "theme.mp3"]);
    knight(&mut rt);
    rt.click("crumb-2");
    settle(&mut rt);
    assert!(rt.state.place == Place::Folder(r"D:\Library\Characters".into()));
    rt.click("all-files");
    settle(&mut rt);
    assert!(rt.state.place == Place::All);
}

#[test]
fn chips_combine_and_keep_their_counts() {
    let mut rt = app();
    knight(&mut rt);
    let all = rt.state.hits.len();
    rt.click("chip-0");
    settle(&mut rt);
    assert_eq!(
        names(&rt),
        ["knight_armor.obj", "knight_body_lowpoly_final_v03.fbx"]
    );
    rt.click("chip-1");
    settle(&mut rt);
    assert_eq!(rt.state.hits.len(), 4);
    assert_eq!(rt.state.counts.values().sum::<usize>(), all);
    press(&mut rt, Key::Command('f'));
    type_text(&mut rt, "albedo");
    assert_eq!(names(&rt), ["knight_albedo_4k.png"]);
    rt.click("clear-chips");
    settle(&mut rt);
    assert!(!rt.state.chips.contains(&true));
}

#[test]
fn selection_follows_click_ctrl_and_shift() {
    let mut rt = app();
    knight(&mut rt);
    click(&mut rt, "knight_armor.obj");
    assert_eq!(selected(&rt), ["knight_armor.obj"]);
    pick(&mut rt, "knight_normal_4k.png", false, true);
    assert_eq!(rt.state.selection.len(), 3);
    // shift again starts from the same anchor, the other way
    pick(&mut rt, "knight_albedo_4k.png", false, true);
    assert_eq!(selected(&rt), ["knight_albedo_4k.png", "knight_armor.obj"]);
    pick(&mut rt, "rig_test.blend", true, false);
    pick(&mut rt, "knight_armor.obj", true, false);
    assert_eq!(selected(&rt), ["knight_albedo_4k.png", "rig_test.blend"]);
    let bytes: u64 = rt
        .state
        .hits
        .iter()
        .filter(|f| rt.state.selection.contains(&f.path))
        .map(|f| f.size)
        .sum();
    assert_eq!(rt.state.selection.bytes(), bytes);
}

#[test]
fn ctrl_a_and_escape() {
    let mut rt = app();
    // in the search field ctrl a selects the text
    type_text(&mut rt, "knight");
    press(&mut rt, Key::Command('a'));
    assert!(rt.state.selection.is_empty());
    click(&mut rt, "knight_armor.obj");
    press(&mut rt, Key::Command('a'));
    assert_eq!(rt.state.selection.len(), rt.state.hits.len());
    press(&mut rt, Key::Escape);
    settle(&mut rt);
    assert!(rt.state.selection.is_empty());
    assert_eq!(rt.state.query.text, "knight");
    press(&mut rt, Key::Escape);
    settle(&mut rt);
    assert_eq!(rt.state.query.text, "");
}

#[test]
fn a_large_selection_stays_quick() {
    let files: Vec<_> = (0..100_000)
        .map(|i| Arc::new(File::new(format!(r"D:\Library\f{i:06}.png"), 1, 0)))
        .collect();
    let mut selection = crate::selection::Selection::default();
    let start = std::time::Instant::now();
    selection.all(&files);
    selection.refresh(&files, None);
    selection.click(&files, &files[99_999].path, false, false);
    selection.click(&files, &files[0].path, false, true);
    selection.paths();
    assert_eq!(selection.bytes(), 100_000);
    // generous, the point is that nothing here is quadratic
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
}

#[test]
fn dragging_offers_copy_only() {
    let mut rt = app();
    knight(&mut rt);
    click(&mut rt, "knight_armor.obj");
    pick(&mut rt, "rig_test.blend", true, false);
    let path = |name: &str| format!(r"D:\Library\Characters\Knight\{name}");
    let both = rt.state.drag_item(&path("rig_test.blend"));
    assert_eq!(both.paths().len(), 2);
    let other = rt.state.drag_item(&path("knight_albedo_4k.png"));
    assert_eq!(other.paths(), [PathBuf::from(path("knight_albedo_4k.png"))]);
    for item in [both, other] {
        assert!(item.offers(DragOperation::Copy));
        assert!(!item.offers(DragOperation::Move) && !item.offers(DragOperation::Link));
    }
}

#[test]
fn selection_and_open_folders_survive_an_update() {
    let mut rt = app();
    rt.click_by_role("treeitem", "Environment");
    settle(&mut rt);
    click(&mut rt, "moss.mat");
    pick(&mut rt, "rocks.uasset", true, false);

    let mut lib = Library::clone(&rt.state.lib);
    let added = r"D:\Library\Audio\new.wav";
    lib.files.insert(0, Arc::new(File::new(added.into(), 1, 0)));
    lib.files.retain(|f| f.name() != "rocks.uasset");
    rt.update(|s, _| s.apply(Update::Library(Arc::new(lib))));
    settle(&mut rt);
    assert_eq!(selected(&rt), ["moss.mat"]);
    assert!(rt.state.tree.is_expanded(r"D:\Library\Environment"));
    assert!(rt.state.tree.is_selected(r"D:\Library\Environment"));

    // the folder being shown disappears
    let mut lib = Library::clone(&rt.state.lib);
    lib.files.retain(|f| !f.path.contains("Environment"));
    lib.dirs.retain(|d| !d.contains("Environment"));
    rt.update(|s, _| s.apply(Update::Library(Arc::new(lib))));
    settle(&mut rt);
    assert!(rt.state.place == Place::All);
    assert!(rt.state.selection.is_empty());
    assert!(names(&rt).contains(&"new.wav"));
}

#[test]
fn a_new_query_scrolls_to_the_top_but_a_live_update_does_not() {
    let mut rt = app();
    let mut lib = Library::clone(&rt.state.lib);
    lib.files = (0..500)
        .map(|i| Arc::new(File::new(format!(r"D:\Library\f{i:03}.png"), 1, 0)))
        .collect();
    let lib = Arc::new(lib);
    let update = |rt: &mut Runtime<State>| {
        let lib = lib.clone();
        rt.update(|s, _| s.apply(Update::Library(lib)));
        settle(rt);
    };
    let top_shown = |rt: &Runtime<State>| !rt.find_all_by_role("button", "f000.png").is_empty();
    update(&mut rt);
    rt.update(|_, tx| tx.scroll_to("grid-scroll", 0.0, 3000.0));
    settle(&mut rt);
    assert!(!top_shown(&rt));
    update(&mut rt);
    assert!(!top_shown(&rt));
    type_text(&mut rt, "png");
    settle(&mut rt);
    assert!(top_shown(&rt));
}

#[test]
fn the_sidebar_resizes_within_limits() {
    let mut rt = app();
    let (x, y) = rt.find("handle").expect("handle");
    for (to, width) in [(x + 40.0, 288.0), (1000.0, 400.0), (0.0, 200.0)] {
        let (x, _) = rt.find("handle").expect("handle");
        rt.pointer_down(x, y);
        rt.pointer_move(to, y);
        rt.pointer_up(to, y);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.sidebar_w, width);
    }
}

#[test]
fn arrows_move_and_shift_arrows_extend() {
    let mut rt = app();
    knight(&mut rt);
    let columns = crate::grid::columns(&rt.state);
    assert_eq!(columns, 4);
    // down from the search field goes to the first tile
    press(&mut rt, Key::Down);
    assert_eq!(selected(&rt), ["knight_albedo_4k.png"]);
    press(&mut rt, Key::Right);
    assert_eq!(selected(&rt), ["knight_armor.obj"]);
    let shift = |rt: &mut Runtime<State>, key: Key| {
        let mods = Mods {
            shift: true,
            ..Mods::NONE
        };
        rt.key(KeyEvent { key, mods });
        rt.frame(1.0 / 60.0);
    };
    shift(&mut rt, Key::Right);
    assert_eq!(rt.state.selection.len(), 2);
    press(&mut rt, Key::Left);
    assert_eq!(selected(&rt), ["knight_armor.obj"]);
    // the second row holds one tile
    press(&mut rt, Key::Down);
    assert_eq!(selected(&rt), ["rig_test.blend"]);
    press(&mut rt, Key::Up);
    assert_eq!(selected(&rt), ["knight_albedo_4k.png"]);
}

#[test]
fn arrows_keep_the_tile_in_view() {
    let mut rt = app();
    let mut lib = Library::clone(&rt.state.lib);
    lib.files = (0..500)
        .map(|i| Arc::new(File::new(format!(r"D:\Library\f{i:03}.png"), 1, 0)))
        .collect();
    rt.update(|s, _| s.apply(Update::Library(Arc::new(lib))));
    settle(&mut rt);
    press(&mut rt, Key::Down);
    for _ in 0..20 {
        press(&mut rt, Key::Down);
        settle(&mut rt);
    }
    let name = selected(&rt).remove(0);
    let (_, y) = rt
        .find_all_by_role("button", &name)
        .first()
        .map(|_| rt.find(&format!(r"D:\Library\{name}")).expect("built"))
        .expect("tile");
    assert!(y > 0.0 && y < 800.0, "{name} at {y}");
}

#[test]
fn slash_and_ctrl_i() {
    let mut rt = app();
    click(&mut rt, "theme.mp3");
    assert!(rt.state.details_shown());
    press(&mut rt, Key::Command('i'));
    assert!(!rt.state.details_shown());
    assert!(rt.find("details").is_none());
    press(&mut rt, Key::Text("/".into()));
    type_text(&mut rt, "moss");
    assert_eq!(names(&rt), ["moss.mat"]);
}

#[test]
fn details_start_closed_in_a_narrow_window() {
    let mut state = State::default();
    demo::demo(&mut state);
    let env = Env::new(true, 1.0);
    let mut rt = Runtime::new(state, ui::view, (1000.0, 700.0), env);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.details_shown());
}

#[test]
fn back_forward_and_up() {
    let mut rt = app();
    let folder = |p: &str| Place::Folder(format!(r"D:\Library{p}"));
    knight(&mut rt);
    click(&mut rt, "Up");
    assert!(rt.state.place == folder(r"\Characters"));
    click(&mut rt, "Back");
    assert!(rt.state.place == folder(r"\Characters\Knight"));
    click(&mut rt, "Back");
    assert!(rt.state.place == Place::All);
    click(&mut rt, "Forward");
    assert!(rt.state.place == folder(r"\Characters\Knight"));
}

#[test]
fn folders_count_everything_below_them() {
    let mut rt = app();
    let count = |rt: &Runtime<State>, p: &str| {
        let path = format!(r"D:\Library{p}");
        let count = rt.state.lib.counts.get(&path);
        count.map_or(0, |c| c.shown(rt.state.show_code))
    };
    // the code file is hidden until asked for
    assert_eq!(count(&rt, ""), 17);
    assert_eq!(count(&rt, r"\Characters"), 6);
    assert_eq!(count(&rt, r"\Tools"), 0);
    rt.click("show-code");
    settle(&mut rt);
    assert_eq!(count(&rt, ""), 18);
    assert_eq!(count(&rt, r"\Tools"), 1);
}

#[test]
fn long_folder_names_keep_both_ends() {
    let cut = crate::sidebar::cut("Volume 12 Hard Surface Hooks", 14);
    assert_eq!(cut, "Volume…e Hooks");
    assert_eq!(crate::sidebar::cut("Audio", 14), "Audio");
}

#[test]
fn sections_fold_away() {
    let mut rt = app();
    rt.click("section-2");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("collection-1").is_none());
}

// runs the real indexer until `done`
pub(crate) fn wait(rt: &mut Runtime<State>, what: &str, done: impl Fn(&State) -> bool) {
    for _ in 0..2000 {
        settle(rt);
        if done(&rt.state) {
            return;
        }
        sleep(Duration::from_millis(10));
    }
    panic!("timed out: {what}, error {:?}", rt.state.error);
}

#[test]
fn favourites_and_collections_are_saved() {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/ui-test")
        .join(std::process::id().to_string());
    let assets = base.join("assets");
    std::fs::create_dir_all(assets.join("Props")).unwrap();
    for name in ["a.fbx", "b.fbx", "c.png"] {
        std::fs::write(assets.join("Props").join(name), "x").unwrap();
    }
    let data = base.join("data");
    let root = assets.to_string_lossy().replace('/', "\\");
    let props = format!(r"{root}\Props");

    let mut state = State::default();
    state.open(data.clone(), Arc::new(|| {}));
    let mut rt = runtime(state);
    wait(&mut rt, "load", |s| s.loaded);
    rt.update(|s, _| s.add_folders(vec![PathBuf::from(&root)]));
    wait(&mut rt, "scan", |s| s.hits.len() == 3);

    rt.update(|s, _| s.set_place(Place::Folder(props.clone())));
    settle(&mut rt);
    click(&mut rt, "Add to Favourites");
    wait(&mut rt, "favourite", |s| s.is_favourite(&props));
    // the star on the tree row works too, without opening the folder
    rt.update(|s, _| s.set_place(Place::All));
    settle(&mut rt);
    click(&mut rt, "Favourite Props");
    wait(&mut rt, "unfavourite", |s| !s.is_favourite(&props));
    assert!(rt.state.place == Place::All);
    click(&mut rt, "Favourite Props");
    wait(&mut rt, "favourite again", |s| s.is_favourite(&props));
    rt.update(|s, _| s.set_place(Place::All));
    settle(&mut rt);
    click(&mut rt, "Props");
    assert!(rt.state.place == Place::Folder(props.clone()));

    // from the selection, then renamed in place
    click(&mut rt, "a.fbx");
    pick(&mut rt, "c.png", true, false);
    click(&mut rt, "Add to collection");
    click(&mut rt, "New collection");
    wait(&mut rt, "create", |s| s.rename.is_some());
    type_text(&mut rt, "Props set");
    press(&mut rt, Key::Enter);
    wait(&mut rt, "rename", |s| {
        s.lists.collections.iter().any(|c| c.name == "Props set")
    });
    let id = rt.state.lists.collections[0].id;

    rt.update(|s, _| s.set_place(Place::Collection(id)));
    settle(&mut rt);
    assert_eq!(names(&rt), ["a.fbx", "c.png"]);
    click(&mut rt, "c.png");
    click(&mut rt, "Remove from collection");
    wait(&mut rt, "remove", |s| s.hits.len() == 1);

    rt.update(|s, _| s.set_place(Place::All));
    settle(&mut rt);
    click(&mut rt, "b.fbx");
    click(&mut rt, "Add to collection");
    // by key: the sidebar row has the same name
    rt.click(&format!("add-to-{id}"));
    wait(&mut rt, "add", |s| {
        s.collection(id).is_some_and(|c| c.files.len() == 2)
    });

    click(&mut rt, "New empty collection");
    wait(&mut rt, "second", |s| s.rename.is_some());
    press(&mut rt, Key::Escape);
    assert!(rt.state.rename.is_none());

    // a second start reads it all back
    let mut again = State::default();
    again.open(data.clone(), Arc::new(|| {}));
    let mut again = runtime(again);
    wait(&mut again, "reload", |s| {
        s.lists.collections.len() == 2 && s.is_favourite(&props)
    });
    drop(again);

    rt.update(|s, _| s.set_place(Place::Collection(id)));
    settle(&mut rt);
    click(&mut rt, "Delete");
    rt.click("confirm-delete");
    wait(&mut rt, "delete", |s| s.collection(id).is_none());
    assert!(rt.state.place == Place::All);
    assert!(assets.join("Props").join("a.fbx").exists());
    drop(rt);
    std::fs::remove_dir_all(base).ok();
}

#[test]
fn a_tile_shows_the_format_and_then_the_picture() {
    use yoink::thumbs::Thumbs;
    use yoink::thumbs::cache::{Cache, Row};

    let data = std::env::temp_dir().join(format!("yoink-ui-thumbs-{}", std::process::id()));
    let mut state = State::default();
    demo::demo(&mut state);
    let file = state
        .hits
        .iter()
        .find(|f| f.name() == "knight_albedo_4k.png");
    let file = file.expect("shown").clone();
    let mut png = std::io::Cursor::new(Vec::new());
    let picture = image::RgbaImage::new(8, 8);
    picture.write_to(&mut png, image::ImageFormat::Png).unwrap();
    let row = Row::Picture(png.into_inner());
    Cache::open(&data).unwrap().put(&file, &row).unwrap();
    let mut rt = runtime(state);
    // nothing to make: the row is there already. set once the window has settled, so the
    // first frame with thumbnails cannot have read it yet
    let thumbs = Thumbs::start(&data, "no-such.exe".into(), || {});
    rt.update(|s, _| s.thumbs = Some(thumbs));
    rt.frame(1.0 / 60.0);
    let key = format!("picture-{}", file.path);
    assert!(
        rt.find(&key).is_none(),
        "the format stands in until it is read"
    );
    wait(&mut rt, "picture", |s| {
        s.thumbs
            .as_ref()
            .is_some_and(|t| t.get(&file, 512).picture.is_some())
    });
    settle(&mut rt);
    assert!(rt.find(&key).is_some());
    drop(rt);
    let _ = std::fs::remove_dir_all(data);
}

#[test]
fn the_highlight_is_picked_with_mouse_and_arrows() {
    let mut rt = app();
    let now = |rt: &Runtime<State>| rt.state.settings.highlight.label();
    assert_eq!(now(&rt), "Green highlight");
    rt.click_by_role("radio", "Blue highlight");
    assert_eq!(now(&rt), "Blue highlight");
    rt.focus_by_role("radio", "Blue highlight");
    press(&mut rt, Key::Right);
    assert_eq!(now(&rt), "Red highlight");
    press(&mut rt, Key::Right);
    assert_eq!(now(&rt), "Green highlight");
}
