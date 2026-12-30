//! the command menu: what it lists, how it matches and what its keys do

use std::collections::HashSet;

use rune::{Key, KeyEvent, Mods, Runtime};

use crate::commands::{all, matching};
use crate::state::{Place, State};
use crate::tests::{app, click, press, selected, settle, type_text};

// where the keys go, as a path of element keys
pub(crate) fn focus(rt: &mut Runtime<State>) -> String {
    let mut path = String::new();
    rt.update(|_, tx| path = tx.focused_path().unwrap_or_default().to_owned());
    path
}

fn open(rt: &mut Runtime<State>) {
    press(rt, Key::Command('k'));
    settle(rt);
}

fn run(rt: &mut Runtime<State>, typed: &str) {
    open(rt);
    type_text(rt, typed);
    press(rt, Key::Enter);
    settle(rt);
}

fn listed(rt: &Runtime<State>) -> Vec<String> {
    all(&rt.state).into_iter().map(|c| c.name).collect()
}

fn has(rt: &Runtime<State>, name: &str) -> bool {
    listed(rt).iter().any(|n| n == name)
}

#[test]
fn every_command_has_its_own_name() {
    let mut rt = app();
    click(&mut rt, "knight_armor.obj");
    rt.update(|s, _| {
        s.set_place(Place::Collection(1));
        s.open_in_tab(Place::All);
    });
    settle(&mut rt);
    let names = listed(&rt);
    let unique: HashSet<&String> = names.iter().collect();
    assert_eq!(unique.len(), names.len(), "{names:?}");
}

#[test]
fn only_what_can_be_done_is_listed() {
    let mut rt = app();
    for name in [
        "Close tab",
        "Reopen closed tab",
        "Clear search",
        "Back",
        "Up",
        "Clear selection",
        "Export",
        "Queued for deletion",
        "Undo",
    ] {
        assert!(!has(&rt, name), "{name}");
    }
    click(&mut rt, "knight_armor.obj");
    rt.update(|s, _| {
        s.open_in_tab(Place::All);
        s.set_place(Place::Collection(1));
    });
    click(&mut rt, "knight_armor.obj");
    for name in [
        "Close tab",
        "Back",
        "Up",
        "Clear selection",
        "Export",
        "Remove from this collection",
        "Delete this collection",
    ] {
        assert!(has(&rt, name), "{name}");
    }
    assert!(!has(&rt, "Collection: Castle scene"));
}

#[test]
fn names_that_start_with_the_text_come_first() {
    let rt = app();
    let list = all(&rt.state);
    let names = |typed| -> Vec<&str> {
        let found = matching(&list, typed).into_iter();
        found.map(|i| list[i].name.as_str()).collect()
    };
    assert_eq!(names("")[0], "New tab");
    assert_eq!(names("SEARCH")[0], "Search files");
    assert_eq!(names("ta new")[0], "New tab");
    let found = names("se");
    assert_eq!(found[0], "Search files");
    let at = |name| found.iter().position(|n| *n == name).expect(name);
    // "preset" only has it in the middle
    assert!(at("Save search") < at("New export preset"));
    assert!(names("zzz").is_empty());
}

#[test]
fn typing_and_enter_run_a_command() {
    let mut rt = app();
    run(&mut rt, "list view");
    assert!(!rt.state.commands.open);
    assert!(rt.state.settings.list);
    run(&mut rt, "collection: castle");
    assert!(rt.state.place == Place::Collection(1));
    run(&mut rt, "new tab");
    assert_eq!(rt.state.tabs.len(), 2);
    assert!(focus(&mut rt).contains("search"));
}

#[test]
fn what_a_command_opens_takes_the_keys() {
    let mut rt = app();
    run(&mut rt, "filter by extension");
    settle(&mut rt);
    assert!(focus(&mut rt).contains("extension-find"));
    press(&mut rt, Key::Escape);
    settle(&mut rt);
    run(&mut rt, "search files");
    settle(&mut rt);
    assert!(focus(&mut rt).contains("search"));
    run(&mut rt, "collection: castle");
    run(&mut rt, "rename this");
    settle(&mut rt);
    assert!(focus(&mut rt).contains("rename"));
    press(&mut rt, Key::Escape);
    click(&mut rt, "knight_armor.obj");
    run(&mut rt, "set licence");
    settle(&mut rt);
    assert!(focus(&mut rt).contains("licence-text"));
    run(&mut rt, "about");
    assert!(rt.state.about.is_some());
}

#[test]
fn the_keys_move_the_mark_and_a_click_runs() {
    let mut rt = app();
    open(&mut rt);
    press(&mut rt, Key::Down);
    press(&mut rt, Key::Enter);
    settle(&mut rt);
    // the second row is "Duplicate tab"
    assert_eq!(rt.state.tabs.len(), 2);
    open(&mut rt);
    press(&mut rt, Key::End);
    press(&mut rt, Key::Down);
    press(&mut rt, Key::PageDown);
    press(&mut rt, Key::PageUp);
    press(&mut rt, Key::Up);
    press(&mut rt, Key::Down);
    press(&mut rt, Key::Enter);
    settle(&mut rt);
    assert_eq!(rt.state.tabs.len(), 3);
    open(&mut rt);
    rt.click_by_role("option", "Duplicate tab");
    settle(&mut rt);
    assert_eq!(rt.state.tabs.len(), 4);
    assert!(!rt.state.commands.open);
}

#[test]
fn the_menu_blocks_the_keys_behind_it() {
    let mut rt = app();
    click(&mut rt, "knight_armor.obj");
    open(&mut rt);
    press(&mut rt, Key::Command('t'));
    press(&mut rt, Key::Command('a'));
    press(&mut rt, Key::Down);
    press(&mut rt, Key::Command('i'));
    settle(&mut rt);
    assert_eq!(rt.state.tabs.len(), 1);
    assert_eq!(selected(&rt), ["knight_armor.obj"]);
    assert!(rt.state.commands.open);
}

#[test]
fn escape_closes_and_the_focus_goes_back() {
    let mut rt = app();
    type_text(&mut rt, "knight");
    click(&mut rt, "knight_armor.obj");
    let before = focus(&mut rt);
    open(&mut rt);
    assert!(focus(&mut rt).contains("command-field"));
    type_text(&mut rt, "zzz");
    assert!(rt.find("command-rows").is_none());
    press(&mut rt, Key::Escape);
    settle(&mut rt);
    assert!(!rt.state.commands.open);
    assert_eq!(focus(&mut rt), before);
    // the escape went to the menu only
    assert_eq!(selected(&rt), ["knight_armor.obj"]);
    assert_eq!(rt.state.query.text, "knight");
}

#[test]
fn its_keys_and_button_open_and_close_it() {
    let mut rt = app();
    open(&mut rt);
    open(&mut rt);
    assert!(!rt.state.commands.open);
    rt.key(KeyEvent {
        key: Key::Command('p'),
        mods: Mods {
            cmd: true,
            ctrl: true,
            shift: true,
            ..Mods::NONE
        },
    });
    settle(&mut rt);
    assert!(rt.state.commands.open);
    press(&mut rt, Key::Escape);
    settle(&mut rt);
    click(&mut rt, "Commands");
    assert!(rt.state.commands.open);
}

#[test]
fn it_does_not_open_over_a_dialog() {
    let mut rt = app();
    rt.update(|s, _| s.confirm_delete = Some(1));
    settle(&mut rt);
    open(&mut rt);
    assert!(!rt.state.commands.open);
}
