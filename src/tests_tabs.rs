//! tabs: what each keeps, closing and reopening, their keys and the strip

use std::sync::Arc;

use rune::{Env, Key, KeyEvent, Mods, PointerButton, Runtime};
use yoink::indexer::{Lists, Update};
use yoink::library::{File, Library};
use yoink::origins::{OriginFilter, Sell};

use crate::state::{Place, State};
use crate::tests::{app, click, names, selected, settle, type_text};
use crate::tests_commands::focus;
use crate::{demo, ui};

const KNIGHT: &str = r"D:\Library\Characters\Knight";

fn ctrl(rt: &mut Runtime<State>, key: Key, shift: bool) {
    let mods = Mods {
        cmd: true,
        ctrl: true,
        shift,
        ..Mods::NONE
    };
    rt.key(KeyEvent { key, mods });
    settle(rt);
}

fn titles(rt: &Runtime<State>) -> Vec<String> {
    let tabs = 0..rt.state.tabs.len();
    tabs.map(|i| rt.state.tab_title(i)).collect()
}

fn go(rt: &mut Runtime<State>, place: Place) {
    rt.update(|s, _| s.set_place(place));
    settle(rt);
}

fn middle_click(rt: &mut Runtime<State>, role: &str, name: &str) {
    let [x, y, w, h] = rt.find_by_role(role, name).expect("shown").rect;
    let (x, y) = (x + w / 2.0, y + h / 2.0);
    rt.button_down(x, y, PointerButton::Middle);
    rt.button_up(x, y, PointerButton::Middle);
    settle(rt);
}

#[test]
fn two_tabs_keep_their_own_search_filters_and_selection() {
    let mut rt = app();
    type_text(&mut rt, "knight");
    rt.update(|s, _| s.toggle_chip(1));
    settle(&mut rt);
    click(&mut rt, "knight_albedo_4k.png");
    ctrl(&mut rt, Key::Command('t'), false);
    assert_eq!(rt.state.query.text, "");
    assert!(!rt.state.chips.contains(&true));
    assert!(rt.state.selection.is_empty());
    assert_eq!(rt.state.hits.len(), rt.state.lib.files.len() - 1);

    go(&mut rt, Place::Folder(KNIGHT.into()));
    click(&mut rt, "rig_test.blend");
    ctrl(&mut rt, Key::Tab, false);
    assert!(rt.state.place == Place::All);
    assert_eq!(rt.state.query.text, "knight");
    assert!(rt.state.chips[1]);
    assert_eq!(selected(&rt), ["knight_albedo_4k.png"]);
    assert_eq!(names(&rt), ["knight_albedo_4k.png", "knight_normal_4k.png"]);
    assert_eq!(titles(&rt), ["knight", "Knight"]);

    ctrl(&mut rt, Key::Tab, false);
    assert!(rt.state.place == Place::Folder(KNIGHT.into()));
    assert_eq!(selected(&rt), ["rig_test.blend"]);
    assert_eq!(rt.state.tree.selected().next(), Some(KNIGHT));
    // each has its own history
    rt.update(|s, _| s.travel(-1));
    assert!(rt.state.place == Place::All);
    assert_eq!(rt.state.query.text, "");
}

#[test]
fn each_tab_keeps_its_scroll() {
    let mut rt = app();
    let mut lib = Library::clone(&rt.state.lib);
    lib.files = (0..500)
        .map(|i| Arc::new(File::new(format!(r"D:\Library\f{i:05}.png"), 1, 0)))
        .collect();
    rt.update(|s, _| s.apply(Update::Library(Arc::new(lib))));
    settle(&mut rt);
    let scroll = |rt: &mut Runtime<State>, to: f32| {
        rt.update(|_, tx| tx.scroll_to_instant("grid-scroll", 0.0, to));
        settle(rt);
    };
    scroll(&mut rt, 3000.0);
    ctrl(&mut rt, Key::Command('t'), false);
    settle(&mut rt);
    assert_eq!(rt.state.views.bar.offset(), 0.0);
    scroll(&mut rt, 1000.0);
    ctrl(&mut rt, Key::Tab, false);
    settle(&mut rt);
    assert_eq!(rt.state.views.bar.offset(), 3000.0);
    // and again, before the hits of the first have landed
    rt.update(|s, _| {
        s.step_tab(1);
        s.step_tab(1);
        s.step_tab(1);
    });
    settle(&mut rt);
    settle(&mut rt);
    assert_eq!(rt.state.views.bar.offset(), 1000.0);
}

#[test]
fn a_tab_whose_collection_was_deleted_shows_all_files() {
    let mut rt = app();
    go(&mut rt, Place::Collection(1));
    ctrl(&mut rt, Key::Command('t'), false);
    let mut lists = Lists::clone(&rt.state.lists);
    lists.collections.retain(|c| c.id != 1);
    rt.update(|s, _| s.apply(Update::Lists(Arc::new(lists))));
    settle(&mut rt);
    assert_eq!(titles(&rt), ["All files", "All files"]);
    ctrl(&mut rt, Key::Tab, false);
    assert!(rt.state.place == Place::All);
    assert_eq!(rt.state.hits.len(), rt.state.lib.files.len() - 1);
}

#[test]
fn a_library_update_reaches_a_tab_in_the_background() {
    let mut rt = app();
    go(&mut rt, Place::Folder(KNIGHT.into()));
    click(&mut rt, "rig_test.blend");
    ctrl(&mut rt, Key::Command('t'), false);
    let mut lib = Library::clone(&rt.state.lib);
    lib.files.retain(|f| f.name() != "rig_test.blend");
    let lib = Library::new(lib.roots, lib.files);
    rt.update(|s, _| s.apply(Update::Library(Arc::new(lib))));
    settle(&mut rt);
    ctrl(&mut rt, Key::Tab, false);
    assert!(rt.state.selection.is_empty());
    assert_eq!(names(&rt).len(), 4);
    // and a folder that is gone
    ctrl(&mut rt, Key::Tab, false);
    let mut lib = Library::clone(&rt.state.lib);
    lib.files.retain(|f| !f.path.starts_with(KNIGHT));
    let lib = Library::new(lib.roots, lib.files);
    rt.update(|s, _| s.apply(Update::Library(Arc::new(lib))));
    settle(&mut rt);
    ctrl(&mut rt, Key::Tab, false);
    assert!(rt.state.place == Place::All);
}

#[test]
fn closing_shows_the_neighbour_and_reopening_brings_it_back() {
    let mut rt = app();
    rt.update(|s, _| {
        s.open_in_tab(Place::Collection(2));
        s.open_in_tab(Place::Collection(1));
    });
    settle(&mut rt);
    assert_eq!(titles(&rt), ["All files", "Castle scene", "To review"]);
    // the current one stays
    assert!(rt.state.place == Place::All);
    ctrl(&mut rt, Key::Tab, false);
    ctrl(&mut rt, Key::Command('w'), false);
    assert_eq!(titles(&rt), ["All files", "To review"]);
    assert!(rt.state.place == Place::Collection(2));
    ctrl(&mut rt, Key::Command('w'), false);
    // the last one stays
    ctrl(&mut rt, Key::Command('w'), false);
    assert_eq!(titles(&rt), ["All files"]);
    ctrl(&mut rt, Key::Command('t'), true);
    ctrl(&mut rt, Key::Command('t'), true);
    assert_eq!(titles(&rt), ["All files", "To review", "Castle scene"]);
    assert!(rt.state.place == Place::Collection(1));
    rt.update(|s, _| s.close_other_tabs());
    settle(&mut rt);
    assert_eq!(titles(&rt), ["Castle scene"]);
}

#[test]
fn duplicating_and_moving() {
    let mut rt = app();
    type_text(&mut rt, "knight");
    click(&mut rt, "rig_test.blend");
    rt.update(|s, _| s.duplicate_tab());
    settle(&mut rt);
    assert_eq!(rt.state.tabs.active(), 1);
    assert_eq!(rt.state.query.text, "knight");
    assert_eq!(selected(&rt), ["rig_test.blend"]);
    go(&mut rt, Place::Collection(1));
    assert_eq!(titles(&rt), ["knight", "knight in Castle scene"]);
    rt.update(|s, _| s.move_tab(1, 0));
    assert_eq!(rt.state.tabs.active(), 0);
    assert_eq!(titles(&rt), ["knight in Castle scene", "knight"]);
}

#[test]
fn ctrl_tab_goes_round_and_back() {
    let mut rt = app();
    rt.update(|s, _| {
        s.open_in_tab(Place::Collection(2));
        s.open_in_tab(Place::Collection(1));
    });
    settle(&mut rt);
    let mut seen = Vec::new();
    for _ in 0..3 {
        ctrl(&mut rt, Key::Tab, false);
        seen.push(rt.state.tabs.active());
    }
    ctrl(&mut rt, Key::Tab, true);
    seen.push(rt.state.tabs.active());
    assert_eq!(seen, [1, 2, 0, 2]);
}

#[test]
fn the_tab_keys_work_in_the_search_field() {
    let mut rt = app();
    type_text(&mut rt, "knight");
    assert!(focus(&mut rt).contains("search"));
    ctrl(&mut rt, Key::Command('t'), false);
    assert_eq!(rt.state.tabs.len(), 2);
    assert!(focus(&mut rt).contains("search"));
    ctrl(&mut rt, Key::Tab, false);
    assert_eq!(rt.state.query.text, "knight");
    assert!(focus(&mut rt).contains("search"));
    ctrl(&mut rt, Key::Tab, true);
    ctrl(&mut rt, Key::Command('w'), false);
    assert_eq!(rt.state.tabs.len(), 1);
    ctrl(&mut rt, Key::Command('t'), true);
    assert_eq!(rt.state.tabs.len(), 2);
}

#[test]
fn a_dialog_keeps_the_tab_keys_out() {
    let mut rt = app();
    rt.update(|s, _| s.about = Some(crate::about::Page::About));
    settle(&mut rt);
    ctrl(&mut rt, Key::Command('t'), false);
    assert_eq!(rt.state.tabs.len(), 1);
}

#[test]
fn the_strip_shows_with_more_than_one_tab() {
    let mut rt = app();
    assert!(rt.find("tabs").is_none());
    click(&mut rt, "New tab");
    assert!(rt.find("tabs").is_some());
    assert_eq!(rt.find_all_by_role("button", "New tab").len(), 1);
    assert!(focus(&mut rt).contains("search"));
    // a press picks a tab and a middle click closes it
    go(&mut rt, Place::Collection(1));
    rt.click_by_role("tab", "All files");
    settle(&mut rt);
    assert!(rt.state.place == Place::All);
    middle_click(&mut rt, "tab", "Castle scene");
    assert_eq!(titles(&rt), ["All files"]);
    assert!(rt.find("tabs").is_none());
}

#[test]
fn a_middle_click_opens_a_place_behind_the_current_tab() {
    let mut rt = app();
    middle_click(&mut rt, "button", "Castle scene");
    middle_click(&mut rt, "button", "Rocks");
    middle_click(&mut rt, "treeitem", "Characters");
    assert!(rt.state.place == Place::All);
    assert_eq!(
        titles(&rt),
        ["All files", "Characters", "Rocks", "Castle scene"]
    );
}

#[test]
fn many_tabs_fit_a_narrow_window() {
    let mut state = State::default();
    demo::demo(&mut state);
    let mut rt = Runtime::new(state, ui::view, (860.0, 560.0), Env::new(true, 1.0));
    rt.on_key = Some(ui::on_key);
    for _ in 0..20 {
        ctrl(&mut rt, Key::Command('t'), false);
    }
    assert_eq!(rt.state.tabs.len(), 21);
    // the one showing, which is the last, is scrolled into view
    settle(&mut rt);
    let tabs = rt.find_all_by_role("tab", "All files");
    let [x, _, w, _] = tabs.last().expect("tabs").rect;
    assert!(x >= 0.0 && x + w <= 860.0, "{x} {w}");
}

#[test]
fn a_rating_filter_stays_in_its_tab() {
    let mut rt = app();
    rt.update(|s, _| {
        s.filter_stars(4);
        s.filter_label(yoink::marks::Label::Red);
    });
    settle(&mut rt);
    ctrl(&mut rt, Key::Command('t'), false);
    assert!(rt.state.stars == 0 && rt.state.labels.is_empty());
    ctrl(&mut rt, Key::Tab, false);
    assert!(rt.state.stars == 4 && rt.state.labels.len() == 1);
    assert_eq!(titles(&rt), ["4 stars or more, Red label", "All files"]);
}

#[test]
fn a_licence_filter_stays_in_its_tab() {
    let mut rt = app();
    let filter = Some(OriginFilter::Sell(Sell::No));
    rt.update(|s, _| s.filter_by_origin(OriginFilter::Sell(Sell::No)));
    settle(&mut rt);
    ctrl(&mut rt, Key::Command('t'), false);
    assert!(rt.state.origin_filter.is_none());
    ctrl(&mut rt, Key::Tab, false);
    assert!(rt.state.origin_filter == filter);
    assert_eq!(titles(&rt), ["Cannot sell", "All files"]);
}
