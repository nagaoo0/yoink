//! smart stacks in the grid and the list

use std::sync::Arc;

use rune::{Key, Mods, Runtime};
use yoink::indexer::Update;
use yoink::library::{File, Library};

use crate::demo_grid;
use crate::settings::Settings;
use crate::state::{Place, State};
use crate::tests::{click, names, pick, press, runtime, selected, settle};
use crate::ui::count;

const BARREL: &str = r"D:\Library\Props\barrel.fbx";
const LOD2: &str = r"D:\Library\Props\barrel_LOD2.fbx";
const OPEN: &str = "Open stack, 4 LODs";
const CLOSE: &str = "Close stack, 4 LODs";

fn app() -> Runtime<State> {
    let mut state = State::default();
    demo_grid::stacks(&mut state);
    let mut rt = runtime(state);
    rt.double_click_interval = 0.5;
    settle(&mut rt);
    rt
}

fn twice(rt: &mut Runtime<State>, x: f32, y: f32) {
    for _ in 0..2 {
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    }
    settle(rt);
}

fn file(rt: &Runtime<State>, path: &str) -> Arc<File> {
    let found = rt.state.lib.files.iter().find(|f| f.path == path);
    found.expect("in the library").clone()
}

#[test]
fn a_closed_stack_is_one_tile() {
    let rt = app();
    assert_eq!(
        names(&rt),
        [
            "barrel.fbx",
            "crate_v003.blend",
            "lamp.glb",
            "notes.txt",
            "rock_01.fbx",
            "rock_02.fbx",
            "wood_4k.png",
        ]
    );
    assert_eq!(count(&rt.state), "14 files, 7 inside stacks");
    assert_eq!(rt.state.shown_files().count(), 14);
}

#[test]
fn the_badge_opens_and_closes() {
    let mut rt = app();
    click(&mut rt, OPEN);
    assert_eq!(rt.state.hits.len(), 10);
    assert_eq!(names(&rt)[1], "barrel_LOD1.fbx");
    assert_eq!(count(&rt.state), "14 files, 4 inside stacks");
    assert!(
        rt.state.selection.is_empty(),
        "the tile was not pressed too"
    );
    click(&mut rt, CLOSE);
    assert_eq!(rt.state.hits.len(), 7);
    // two quick presses on the badge are no double press on the tile
    let (x, y) = rt.find(&format!("stack-{BARREL}")).expect("built");
    twice(&mut rt, x, y);
    assert!(rt.state.selection.is_empty());
    assert!(rt.state.error.is_none());
}

#[test]
fn a_double_press_or_enter_opens_a_closed_stack() {
    let mut rt = app();
    let (x, y) = rt.find(BARREL).expect("built");
    twice(&mut rt, x, y);
    assert_eq!(rt.state.hits.len(), 10);
    click(&mut rt, CLOSE);

    click(&mut rt, "barrel.fbx");
    press(&mut rt, Key::Enter);
    settle(&mut rt);
    assert_eq!(rt.state.hits.len(), 10);
}

#[test]
fn enter_on_the_badge_presses_it() {
    let mut rt = app();
    rt.focus_by_role("button", OPEN);
    press(&mut rt, Key::Enter);
    settle(&mut rt);
    assert_eq!(rt.state.hits.len(), 10);
}

#[test]
fn closing_takes_the_hidden_files_out_of_the_selection() {
    let mut rt = app();
    click(&mut rt, OPEN);
    pick(&mut rt, "lamp.glb", false, false);
    pick(&mut rt, "barrel_LOD1.fbx", true, false);
    pick(&mut rt, "barrel_LOD2.fbx", true, false);
    click(&mut rt, CLOSE);
    assert_eq!(selected(&rt), ["barrel.fbx", "lamp.glb"]);
    assert_eq!(rt.state.cursor.as_deref(), Some(BARREL));
    assert_eq!(rt.state.selection.bytes(), {
        let size = |name| file(&rt, name).size;
        size(BARREL) + size(r"D:\Library\Props\lamp.glb")
    });
    // a shift click afterwards runs from the front
    pick(&mut rt, "crate_v003.blend", false, true);
    assert_eq!(selected(&rt), ["barrel.fbx", "crate_v003.blend"]);
    // a closed stack stands for its front file only
    rt.update(|s, _| s.select_all());
    assert_eq!(rt.state.selection.len(), 7);
}

#[test]
fn the_whole_stack_can_be_selected() {
    let mut rt = app();
    pick(&mut rt, "barrel.fbx", false, false);
    pick(&mut rt, "wood_4k.png", true, false);
    pick(&mut rt, "lamp.glb", true, false);
    assert_eq!(rt.state.selected_stacks().count(), 2);
    let (x, y) = rt.find(BARREL).expect("built");
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    settle(&mut rt);
    rt.click_by_role("menuitem", "Select whole stacks");
    settle(&mut rt);
    assert_eq!(rt.state.selection.len(), 8);
    let (x, y) = rt.find(BARREL).expect("built");
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    settle(&mut rt);
    rt.click_by_role("menuitem", "Open stack");
    settle(&mut rt);
    assert_eq!(rt.state.hits.len(), 10);
}

#[test]
fn a_linked_file_inside_a_stack_is_revealed() {
    let mut rt = app();
    let target = file(&rt, LOD2);
    rt.update(|s, tx| s.show_linked(&target, tx));
    settle(&mut rt);
    assert_eq!(selected(&rt), ["barrel_LOD2.fbx"]);
    assert!(names(&rt).contains(&"barrel_LOD2.fbx"));
    assert!(rt.state.place == Place::All);
}

#[test]
fn show_in_its_folder_reaches_a_file_inside_a_stack() {
    let mut rt = app();
    let target = file(&rt, LOD2);
    rt.update(|s, _| s.show_in_folder(&target));
    settle(&mut rt);
    assert!(rt.state.place == Place::Folder(r"D:\Library\Props".into()));
    assert_eq!(selected(&rt), ["barrel_LOD2.fbx"]);
    assert!(names(&rt).contains(&"barrel_LOD2.fbx"));
    assert!(rt.find(LOD2).is_some());
}

#[test]
fn the_button_turns_stacking_off_and_that_is_saved() {
    let dir = std::env::temp_dir().join(format!("yoink-stacks-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut rt = app();
    rt.state.data_dir = Some(dir.clone());
    click(&mut rt, "Stack versions, LODs and texture sizes");
    assert_eq!(rt.state.hits.len(), 14);
    assert_eq!(count(&rt.state), "14 files");
    assert!(rt.find(&format!("stack-{BARREL}")).is_none());
    assert!(Settings::load(&dir).stacks_off);
    click(&mut rt, "Stack versions, LODs and texture sizes");
    assert_eq!(rt.state.hits.len(), 7);
    assert!(!Settings::load(&dir).stacks_off);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_live_update_keeps_an_open_stack_open() {
    let mut rt = app();
    click(&mut rt, OPEN);
    let mut lib = Library::clone(&rt.state.lib);
    let added = File::new(r"D:\Library\Props\barrel_LOD4.fbx".to_owned(), 1, 0);
    lib.files.push(Arc::new(added));
    lib.files.sort_by(|a, b| a.path.cmp(&b.path));
    rt.update(|s, _| s.apply(Update::Library(Arc::new(lib))));
    // files stay where they are for a moment after a click
    rt.frame(5.0);
    settle(&mut rt);
    assert_eq!(rt.state.hits.len(), 11);
    assert!(rt.find_by_role("button", "Close stack, 5 LODs").is_ok());
}

#[test]
fn the_list_has_the_badge_too() {
    let mut rt = app();
    rt.update(|s, tx| s.set_list(true, tx));
    settle(&mut rt);
    click(&mut rt, OPEN);
    assert_eq!(rt.state.hits.len(), 10);
    pick(&mut rt, "barrel_LOD3.fbx", false, false);
    assert_eq!(selected(&rt), ["barrel_LOD3.fbx"]);
    rt.update(|s, _| s.click(BARREL, Mods::NONE));
    click(&mut rt, CLOSE);
    assert_eq!(rt.state.hits.len(), 7);
}
