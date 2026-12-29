//! list view, scroll bar, extension filter and right click menu

use std::sync::Arc;

use rune::{Env, Key, KeyEvent, Mods, Runtime};
use yoink::indexer::Update;
use yoink::library::{File, Kind, Library, Sort, SortBy};

use crate::format::size_label;
use crate::state::{CHIPS, Place, State};
use crate::tests::{app, click, names, pick, press, runtime, selected, settle, type_text};
use crate::{demo, grid, ui};

// enough files to need scrolling, named in path order
fn many(rt: &mut Runtime<State>, count: usize) {
    let mut lib = Library::clone(&rt.state.lib);
    lib.files = (0..count)
        .map(|i| Arc::new(File::new(format!(r"D:\Library\f{i:05}.png"), 1, 0)))
        .collect();
    rt.update(|s, _| s.apply(Update::Library(Arc::new(lib))));
    settle(rt);
}

fn to_list(rt: &mut Runtime<State>) {
    rt.click_by_role("radio", "List view");
    settle(rt);
    settle(rt);
}

fn built(rt: &Runtime<State>, name: &str) -> bool {
    !rt.find_all_by_role("button", name).is_empty()
}

fn right_click(rt: &mut Runtime<State>, name: &str) {
    let path = rt.state.hits.iter().find(|f| f.name() == name);
    let (x, y) = rt.find(&path.expect("shown").path).expect("built");
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    settle(rt);
}

#[test]
fn the_switch_makes_a_list_and_keeps_the_selection() {
    let mut rt = app();
    click(&mut rt, "theme.mp3");
    to_list(&mut rt);
    assert!(rt.state.settings.list);
    assert_eq!(grid::columns(&rt.state), 1);
    assert_eq!(selected(&rt), ["theme.mp3"]);
    assert!(rt.find("list-header").is_some());
    assert!(rt.find("tile-size").is_none());
    assert!(built(&rt, "theme.mp3"));
    rt.click_by_role("radio", "Grid view");
    settle(&mut rt);
    assert!(rt.find("list-header").is_none());
    assert_eq!(selected(&rt), ["theme.mp3"]);
}

#[test]
fn the_view_is_saved() {
    let dir = std::env::temp_dir().join(format!("yoink-view-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let settings = crate::settings::Settings {
        list: true,
        ..Default::default()
    };
    settings.save(&dir).unwrap();
    assert!(crate::settings::Settings::load(&dir).list);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn keys_work_in_the_list() {
    let mut rt = app();
    to_list(&mut rt);
    let all: Vec<String> = names(&rt).iter().map(|n| n.to_string()).collect();
    press(&mut rt, Key::Command('f'));
    press(&mut rt, Key::Down);
    press(&mut rt, Key::Down);
    press(&mut rt, Key::Down);
    press(&mut rt, Key::Up);
    assert_eq!(selected(&rt), [all[1].clone()]);
    let shift = Mods {
        shift: true,
        ..Mods::NONE
    };
    rt.key(KeyEvent {
        key: Key::Down,
        mods: shift,
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.selection.len(), 2);
    press(&mut rt, Key::Escape);
    assert!(rt.state.selection.is_empty());
}

#[test]
fn arrows_keep_the_row_in_view() {
    let mut rt = app();
    many(&mut rt, 500);
    to_list(&mut rt);
    press(&mut rt, Key::Command('f'));
    press(&mut rt, Key::Down);
    for _ in 0..40 {
        press(&mut rt, Key::Down);
        settle(&mut rt);
    }
    let name = selected(&rt).remove(0);
    assert_eq!(name, "f00040.png");
    let (_, y) = rt.find(&format!(r"D:\Library\{name}")).expect("built");
    assert!(y > 0.0 && y < 800.0, "{name} at {y}");
}

#[test]
fn switching_keeps_the_place_in_view() {
    let mut rt = app();
    many(&mut rt, 500);
    rt.update(|_, tx| tx.scroll_to_instant("grid-scroll", 0.0, 3000.0));
    settle(&mut rt);
    let (columns, pitch) = grid::rows(&rt.state);
    let first = (rt.state.views.bar.offset() / pitch) as usize * columns;
    assert!(first > 20);
    let name = rt.state.hits[first].name().to_owned();
    to_list(&mut rt);
    assert!(built(&rt, &name), "{name} after going to the list");
    let (_, y) = rt.find(&format!(r"D:\Library\{name}")).expect("built");
    assert!(y > 0.0 && y < 800.0, "{name} at {y}");
    // and a selected file that shows is what stays
    let chosen = rt.state.hits[first + 5].name().to_owned();
    click(&mut rt, &chosen);
    rt.click_by_role("radio", "Grid view");
    settle(&mut rt);
    settle(&mut rt);
    let (_, y) = rt.find(&format!(r"D:\Library\{chosen}")).expect("built");
    assert!(y > 0.0 && y < 800.0, "{chosen} at {y}");
    assert_eq!(selected(&rt), [chosen]);
}

#[test]
fn a_header_sorts_and_turns_round() {
    let mut rt = app();
    to_list(&mut rt);
    let sizes = |rt: &Runtime<State>| rt.state.hits.iter().map(|f| f.size).collect::<Vec<_>>();
    click(&mut rt, "Sort by size");
    assert!(sizes(&rt).is_sorted_by(|a, b| a >= b));
    click(&mut rt, "Sort by size, descending");
    assert!(sizes(&rt).is_sorted());
    click(&mut rt, "Sort by extension");
    let sort = Sort {
        by: SortBy::Extension,
        descending: false,
    };
    assert_eq!(rt.state.browse.sort, sort);
    assert_eq!(rt.state.settings.sort, "Extension");
    assert!(
        rt.state
            .hits
            .iter()
            .map(|f| f.extension())
            .is_sorted_by(|a, b| a <= b)
    );
    assert!(rt.find("column-Folder").is_none());
}

#[test]
fn the_sort_menu_has_extension() {
    let mut rt = app();
    rt.click("sort");
    rt.frame(1.0 / 60.0);
    rt.click_by_role("menuitemradio", "Extension");
    settle(&mut rt);
    assert_eq!(rt.state.browse.sort.by, SortBy::Extension);
}

#[test]
fn a_narrow_list_drops_columns() {
    let mut state = State::default();
    demo::demo(&mut state);
    state.settings.list = true;
    let mut rt = Runtime::new(state, ui::view, (860.0, 560.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    settle(&mut rt);
    assert!(rt.find("column-Name").is_some());
    assert!(rt.find("column-Type").is_some());
    assert!(rt.find("column-Size").is_some());
    assert!(rt.find("column-Modified").is_none());
}

fn extension_menu(rt: &mut Runtime<State>) {
    rt.click("extensions");
    settle(rt);
}

#[test]
fn extensions_filter_and_combine() {
    let mut rt = app();
    let all = rt.state.hits.len();
    extension_menu(&mut rt);
    rt.click_by_role("checkbox", ".fbx");
    settle(&mut rt);
    rt.click_by_role("checkbox", ".obj");
    settle(&mut rt);
    assert_eq!(names(&rt).len(), 4);
    assert!(built(&rt, "Extension filter: .fbx, .obj"));
    // within the chosen types
    press(&mut rt, Key::Escape);
    assert!(!rt.state.views.extensions.open);
    rt.click("chip-1");
    settle(&mut rt);
    assert!(rt.state.hits.is_empty());
    // checked ones stay listed with nothing to show
    let listed = rt.state.views.extensions.listed();
    assert!(listed.contains(&("fbx".into(), 0)), "{listed:?}");
    assert!(listed.contains(&("png".into(), 2)), "{listed:?}");
    click(&mut rt, "All");
    assert!(rt.state.views.extensions.on.is_empty());
    assert_eq!(rt.state.hits.len(), all);
}

#[test]
fn the_extension_search_box_narrows_and_enter_checks() {
    let mut rt = app();
    extension_menu(&mut rt);
    type_text(&mut rt, ".fb");
    assert!(rt.find("extension-obj").is_none());
    press(&mut rt, Key::Enter);
    settle(&mut rt);
    assert_eq!(rt.state.views.extensions.on, ["fbx"]);
    // the arrows do not reach the files behind the menu
    press(&mut rt, Key::Down);
    assert!(rt.state.selection.is_empty());
    press(&mut rt, Key::Escape);
    assert!(!rt.state.views.extensions.open);
    click(&mut rt, "Clear filters");
    assert!(rt.state.views.extensions.on.is_empty());
}

#[test]
fn extensions_combine_with_folder_and_search() {
    let mut rt = app();
    rt.update(|s, _| s.toggle_extension("fbx"));
    settle(&mut rt);
    rt.update(|s, _| s.set_place(Place::Folder(r"D:\Library\Environment".into())));
    settle(&mut rt);
    assert_eq!(
        names(&rt),
        ["rock_cliff_large_01.fbx", "rock_cliff_large_02.fbx"]
    );
    type_text(&mut rt, "02");
    assert_eq!(names(&rt), ["rock_cliff_large_02.fbx"]);
}

#[test]
fn following_a_linked_file_clears_filters_that_would_hide_it() {
    let mut rt = app();
    rt.update(|s, _| s.toggle_extension("fbx"));
    settle(&mut rt);
    let target = rt
        .state
        .lib
        .files
        .iter()
        .find(|f| f.name() == "knight_albedo_4k.png")
        .expect("demo file")
        .clone();
    rt.update(|s, tx| s.show_linked(&target, tx));
    settle(&mut rt);
    assert!(rt.state.views.extensions.on.is_empty());
    assert!(names(&rt).contains(&"knight_albedo_4k.png"));
}

#[test]
fn extension_menu_lists_the_most_common_first() {
    let mut rt = app();
    rt.update(|s, _| {
        s.views.extensions.on = vec!["rare".into()];
        s.views.extensions.counts = vec![
            ("obj".into(), 1),
            ("png".into(), 4),
            ("fbx".into(), 2),
            ("jpg".into(), 2),
        ];
    });
    assert_eq!(
        rt.state.views.extensions.listed(),
        vec![
            ("png".into(), 4),
            ("fbx".into(), 2),
            ("jpg".into(), 2),
            ("obj".into(), 1),
            ("rare".into(), 0),
        ]
    );
}

#[test]
fn hidden_extensions_stay_out_of_the_grid_and_the_extension_menu() {
    let mut rt = app();
    rt.update(|s, _| {
        s.settings.hidden_extensions = vec!["png".into()];
        s.query_changed();
    });
    settle(&mut rt);
    assert!(rt.state.hits.iter().all(|f| f.extension() != "png"));
    assert!(
        rt.state
            .views
            .extensions
            .counts
            .iter()
            .all(|(e, _)| e != "png")
    );
    assert!(
        rt.state
            .views
            .extensions
            .listed()
            .iter()
            .all(|(e, _)| e != "png")
    );
}

#[test]
fn a_saved_search_is_a_live_collection() {
    let mut rt = app();
    type_text(&mut rt, "rock");
    rt.update(|s, _| s.toggle_extension("fbx"));
    settle(&mut rt);
    let before = names(&rt).len();
    assert_eq!(before, 2);
    rt.click("save-search");
    settle(&mut rt);
    let smart = rt
        .state
        .lists
        .collections
        .iter()
        .find(|c| c.name == "Saved search")
        .expect("saved");
    assert!(smart.query.is_some());
    let id = smart.id;
    rt.update(|s, _| s.set_place(Place::Collection(id)));
    settle(&mut rt);
    assert_eq!(names(&rt).len(), 2);
    rt.update(|s, _| s.clear_query());
    settle(&mut rt);
    assert_eq!(names(&rt).len(), 2, "the saved search still applies");
    assert!(rt.state.hits.iter().all(|f| f.name().contains("rock")));

    // the type chips narrow it like any other list
    let textures = CHIPS.iter().position(|c| c.1.contains(&Kind::Texture));
    rt.update(|s, _| {
        s.clear_query();
        s.toggle_chip(textures.unwrap());
    });
    settle(&mut rt);
    assert_eq!(names(&rt).len(), 0, "the saved search only holds fbx files");
}

#[test]
fn typed_extensions_filter_too() {
    for typed in [".fbx", "ext:fbx"] {
        let mut rt = app();
        type_text(&mut rt, typed);
        assert_eq!(names(&rt).len(), 3, "{typed}");
        assert!(rt.state.hits.iter().all(|f| f.extension() == "fbx"));
    }
}

#[test]
fn right_click_selects_and_offers_actions() {
    for list in [false, true] {
        let mut rt = app();
        if list {
            to_list(&mut rt);
        }
        click(&mut rt, "knight_armor.obj");
        pick(&mut rt, "moss.mat", true, false);
        // a selected file keeps the others
        right_click(&mut rt, "moss.mat");
        assert_eq!(rt.state.selection.len(), 2);
        assert!(rt.find_by_role("menuitem", "Copy paths").is_ok());
        press(&mut rt, Key::Text("k".into()));
        assert_eq!(rt.state.selection.len(), 2, "the menu has the keys");
        press(&mut rt, Key::Escape);
        assert!(rt.state.views.menu.is_none());
        right_click(&mut rt, "theme.mp3");
        assert_eq!(selected(&rt), ["theme.mp3"]);
        for item in ["Open preview", "Show in Explorer", "Copy path", "Export"] {
            assert!(rt.find_by_role("menuitem", item).is_ok(), "{item}");
        }
        rt.click_by_role("menuitem", "Copy path");
        settle(&mut rt);
        assert!(rt.state.views.menu.is_none());
    }
}

#[test]
fn the_folder_in_the_details_opens_it_with_the_file_selected() {
    let mut rt = app();
    type_text(&mut rt, "albedo");
    click(&mut rt, "knight_albedo_4k.png");
    rt.update(|_, tx| tx.scroll_into_view("open-folder"));
    settle(&mut rt);
    rt.click("open-folder");
    settle(&mut rt);
    let knight = Place::Folder(r"D:\Library\Characters\Knight".into());
    assert!(rt.state.place == knight);
    assert!(rt.state.query.text.is_empty());
    assert_eq!(selected(&rt), ["knight_albedo_4k.png"]);
}

#[test]
fn the_menu_goes_to_the_folder_and_scrolls_to_the_file() {
    let mut rt = app();
    many(&mut rt, 500);
    press(&mut rt, Key::Command('f'));
    type_text(&mut rt, "f00400");
    right_click(&mut rt, "f00400.png");
    rt.click_by_role("menuitem", "Show in its folder");
    // a far row is glided to over several frames
    for _ in 0..60 {
        settle(&mut rt);
    }
    assert!(rt.state.place == Place::Folder(r"D:\Library".into()));
    assert_eq!(rt.state.hits.len(), 500);
    assert_eq!(selected(&rt), ["f00400.png"]);
    let (_, y) = rt.find(r"D:\Library\f00400.png").expect("built");
    assert!(y > 0.0 && y < 800.0, "at {y}");
}

#[test]
fn a_click_on_the_track_jumps_and_the_thumb_drags() {
    for list in [false, true] {
        let mut state = State::default();
        demo::demo(&mut state);
        state.settings.list = list;
        let mut rt = runtime(state);
        many(&mut rt, 43_000);
        click(&mut rt, "f00000.png");
        let (x, y) = rt.find("main-bar").expect("bar");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(&mut rt);
        // the middle of the track is about the middle of the files
        let halfway = |rt: &Runtime<State>| {
            let (columns, pitch) = grid::rows(&rt.state);
            let first = (rt.state.views.bar.offset() / pitch) as usize * columns;
            first as f32 / 43_000.0
        };
        assert!((halfway(&rt) - 0.5).abs() < 0.02, "{}", halfway(&rt));
        rt.pointer_down(x, y);
        rt.pointer_move(x, y + 4000.0);
        rt.pointer_up(x, y + 4000.0);
        settle(&mut rt);
        assert!(built(&rt, "f42999.png"));
        assert_eq!(selected(&rt), ["f00000.png"]);
    }
}

#[test]
fn home_end_and_the_page_keys_jump() {
    let mut rt = app();
    many(&mut rt, 500);
    rt.update(|_, tx| tx.blur());
    settle(&mut rt);
    let mut now = 1.0;
    let mut go = |rt: &mut Runtime<State>, key: Key, shift: bool| {
        let mods = Mods {
            shift,
            ..Mods::NONE
        };
        rt.key(KeyEvent { key, mods });
        // long enough for a far scroll to arrive
        for _ in 0..120 {
            now += 1.0 / 60.0;
            rt.frame(now);
        }
    };
    let shows = |rt: &Runtime<State>, name: &str| {
        let (_, y) = rt.find(&format!(r"D:\Library\{name}")).expect("built");
        assert!(y > 0.0 && y < 800.0, "{name} at {y}");
    };
    go(&mut rt, Key::End, false);
    assert_eq!(selected(&rt), ["f00499.png"]);
    shows(&rt, "f00499.png");
    go(&mut rt, Key::Home, false);
    assert_eq!(selected(&rt), ["f00000.png"]);
    shows(&rt, "f00000.png");

    let (columns, pitch) = grid::rows(&rt.state);
    let page = (rt.state.views.bar.height() / pitch) as usize * columns;
    assert!(page > columns, "{page}");
    go(&mut rt, Key::PageDown, false);
    let below = format!("f{page:05}.png");
    assert_eq!(selected(&rt), [&below[..]]);
    shows(&rt, &below);
    go(&mut rt, Key::PageDown, true);
    assert_eq!(rt.state.selection.len(), page + 1);
    go(&mut rt, Key::PageUp, false);
    assert_eq!(selected(&rt), std::slice::from_ref(&below));
    go(&mut rt, Key::End, true);
    assert_eq!(rt.state.selection.len(), 500 - page);
}

#[test]
fn an_update_shows_in_place_but_not_during_a_drag() {
    for list in [false, true] {
        let mut rt = app();
        if list {
            to_list(&mut rt);
        }
        let mut now = 0.0;
        let mut show = |rt: &mut Runtime<State>, names: &[&str], size: u64| {
            let mut lib = Library::clone(&rt.state.lib);
            let files = names.iter().map(|n| format!(r"D:\Library\{n}.png"));
            lib.files = files.map(|f| Arc::new(File::new(f, size, 0))).collect();
            rt.update(|s, _| s.apply(Update::Library(Arc::new(lib))));
            settle(rt);
            // long enough for the layout to come to rest
            for _ in 0..60 {
                now += 1.0 / 60.0;
                rt.frame(now);
            }
        };
        let at = |rt: &Runtime<State>, name: &str| rt.find(&format!(r"D:\Library\{name}.png"));
        show(&mut rt, &["a", "b"], 2048);
        let places = [at(&rt, "a"), at(&rt, "b")];
        assert!(places[0].is_some() && places[0] != places[1]);

        // the same count, another size and another name
        show(&mut rt, &["b", "c"], 5 << 20);
        assert_eq!([at(&rt, "b"), at(&rt, "c")], places);
        assert_eq!(at(&rt, "a"), None);
        let size = size_label(5 << 20);
        let sizes = rt.elements();
        let sizes = sizes.iter().filter(|e| e.text.as_deref() == Some(&*size));
        assert_eq!(sizes.count(), 2);

        rt.update(|s, _| s.browse.dragging = Some(r"D:\Library\c.png".into()));
        let mut lib = Library::clone(&rt.state.lib);
        lib.files.remove(0);
        rt.update(|s, _| s.apply(Update::Library(Arc::new(lib))));
        while rt.state.search.is_pending() {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        rt.update(|s, tx| {
            s.poll(tx);
        });
        assert_eq!(rt.state.hits.len(), 2);
        rt.update(|s, _| s.browse.dragging = None);
        settle(&mut rt);
        assert_eq!(at(&rt, "c"), places[0]);
        assert_eq!(at(&rt, "b"), None);
    }
}

#[test]
fn files_stay_under_the_pointer_until_it_rests() {
    let mut rt = app();
    many(&mut rt, 20);
    let first = r"D:\Library\f00000.png";
    let (x, y) = rt.find(first).unwrap();
    rt.pointer_move(x, y);
    let mut lib = Library::clone(&rt.state.lib);
    lib.files.remove(0);
    rt.update(|s, _| s.apply(Update::Library(Arc::new(lib))));
    settle(&mut rt);
    assert!(rt.find(first).is_some());
    rt.click(first);
    assert_eq!(selected(&rt), ["f00000.png"]);

    rt.frame(5.0);
    settle(&mut rt);
    assert_eq!(rt.find(first), None);

    // a search shows at once
    rt.pointer_move(x, y + 1.0);
    press(&mut rt, Key::Command('f'));
    type_text(&mut rt, "f00007");
    assert_eq!(names(&rt), ["f00007.png"]);
}

#[test]
fn typing_in_the_grid_jumps_to_names() {
    let mut rt = app();
    let mut lib = Library::clone(&rt.state.lib);
    let names = ["apple", "banana", "bark_01", "bark_02", "cliff"];
    lib.files = names
        .map(|n| Arc::new(File::new(format!(r"D:\Library\{n}.png"), 1, 0)))
        .to_vec();
    rt.update(|s, _| s.apply(Update::Library(Arc::new(lib))));
    settle(&mut rt);
    rt.update(|_, tx| tx.blur());
    settle(&mut rt);
    let types = |rt: &mut Runtime<State>, letter: &str, found: &str| {
        press(rt, Key::Text(letter.into()));
        assert_eq!(selected(rt), [format!("{found}.png")], "after {letter}");
    };
    types(&mut rt, "b", "banana");
    types(&mut rt, "a", "banana");
    types(&mut rt, "R", "bark_01");
    // after a pause a new name starts, and one letter steps through its files
    rt.frame(5.0);
    types(&mut rt, "b", "bark_02");
    types(&mut rt, "b", "banana");
    types(&mut rt, "b", "bark_01");
    // not behind a dialog
    rt.update(|s, _| s.about = Some(crate::about::Page::About));
    settle(&mut rt);
    rt.frame(10.0);
    types(&mut rt, "c", "bark_01");
}
