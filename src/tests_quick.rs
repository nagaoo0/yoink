use std::sync::Arc;
use std::thread::sleep;
use std::time::Duration;

use rune::{DragOutcome, Env, Key, Runtime};
use yoink::library::File;

use crate::state::{Place, State};
use crate::tests::press;
use crate::{demo, quick, theme};

fn popup() -> Runtime<State> {
    let mut state = State::default();
    demo::demo(&mut state);
    state.open_quick();
    let size = (theme::QUICK_W, theme::QUICK_H);
    let mut rt = Runtime::new(state, quick::view, size, Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt
}

fn settle(rt: &mut Runtime<State>) {
    rt.frame(1.0 / 60.0);
    while rt.state.quick.search.is_pending() {
        sleep(Duration::from_millis(1));
    }
    rt.update(|s, _| {
        s.quick_poll();
    });
    rt.frame(1.0 / 60.0);
}

fn type_text(rt: &mut Runtime<State>, text: &str) {
    for c in text.chars() {
        press(rt, Key::Text(c.to_string()));
    }
    settle(rt);
}

fn names(rt: &Runtime<State>) -> Vec<&str> {
    rt.state.quick.hits.iter().map(|f| f.name()).collect()
}

#[test]
fn typing_searches_the_whole_library_and_leaves_the_main_window_alone() {
    let mut rt = popup();
    rt.update(|s, _| {
        s.set_place(Place::Folder(r"D:\Library\Characters\Knight".into()));
        s.toggle_chip(1);
        demo::refresh(s);
    });
    let before: Vec<String> = rt.state.hits.iter().map(|f| f.path.clone()).collect();
    type_text(&mut rt, "rock");
    assert!(names(&rt).contains(&"rock_cliff_large_01.fbx"));
    assert_eq!(rt.state.quick.total, rt.state.quick.hits.len());
    let after: Vec<String> = rt.state.hits.iter().map(|f| f.path.clone()).collect();
    assert_eq!(before, after);
    assert!(rt.state.query.text.is_empty());
}

#[test]
fn empty_text_finds_nothing() {
    let mut rt = popup();
    settle(&mut rt);
    assert!(rt.state.quick.hits.is_empty());
    type_text(&mut rt, "k");
    assert!(!rt.state.quick.hits.is_empty());
    press(&mut rt, Key::Backspace);
    settle(&mut rt);
    assert!(rt.state.quick.hits.is_empty());
    assert_eq!(rt.state.quick.total, 0);
}

#[test]
fn arrows_stop_at_both_ends() {
    let mut rt = popup();
    type_text(&mut rt, "knight");
    let last = rt.state.quick.hits.len() - 1;
    press(&mut rt, Key::Up);
    assert_eq!(rt.state.quick.picked, 0);
    for _ in 0..last + 3 {
        press(&mut rt, Key::Down);
    }
    assert_eq!(rt.state.quick.picked, last);
    type_text(&mut rt, "_");
    assert_eq!(rt.state.quick.picked, 0);
}

#[test]
fn a_clicked_row_is_picked_and_the_keys_still_work() {
    let mut rt = popup();
    type_text(&mut rt, "knight");
    let second = rt.state.quick.hits[1].name().to_owned();
    rt.click_by_role("button", &second);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.quick.picked, 1);
    press(&mut rt, Key::Down);
    assert_eq!(rt.state.quick.picked, 2);
    press(&mut rt, Key::Escape);
    assert!(!rt.state.quick.open);
}

#[test]
fn opening_again_keeps_the_query_selected() {
    let mut rt = popup();
    type_text(&mut rt, "knight");
    press(&mut rt, Key::Escape);
    rt.update(|s, tx| {
        s.open_quick();
        s.quick_focus(true, tx);
    });
    settle(&mut rt);
    assert!(!rt.state.quick.hits.is_empty());
    type_text(&mut rt, "moss");
    assert_eq!(rt.state.quick.query.text, "moss");
    assert_eq!(names(&rt), ["moss.mat"]);
}

#[test]
fn a_drag_carries_only_that_file() {
    let mut rt = popup();
    type_text(&mut rt, "knight");
    let path = rt.state.quick.hits[1].path.clone();
    let item = rt.state.quick_drag(&path, 1.0).unwrap();
    assert_eq!(item.paths(), [std::path::PathBuf::from(&path)]);
    let mut gone = File::new(r"D:\Library\gone.fbx".into(), 1, 0);
    gone.missing = true;
    rt.state.quick.hits = vec![Arc::new(gone)];
    assert!(rt.state.quick_drag(r"D:\Library\gone.fbx", 1.0).is_none());
}

#[test]
fn losing_focus_closes_it_but_not_during_a_drag() {
    let mut rt = popup();
    rt.update(|s, tx| {
        s.quick_focus(true, tx);
        s.quick_focus(false, tx);
        assert!(!s.quick.open);

        // taken by the other program
        s.open_quick();
        s.quick_focus(true, tx);
        s.quick_drag_start();
        s.quick_focus(false, tx);
        assert!(s.quick.open);
        s.quick_drag_end(DragOutcome::Copied, tx);
        assert!(!s.quick.open);

        // given up, with the popup still in front
        s.open_quick();
        s.quick_focus(true, tx);
        s.quick_drag_start();
        s.quick_drag_end(DragOutcome::Escaped, tx);
        assert!(s.quick.open && !s.quick.dragging);

        // given up after something else took the focus
        s.quick_drag_start();
        s.quick_focus(false, tx);
        s.quick_drag_end(DragOutcome::NotAccepted, tx);
        assert!(!s.quick.open);

        // a drag that never ended
        s.open_quick();
        s.quick_drag_start();
        s.toggle_quick();
        assert!(s.quick.open && !s.quick.dragging);
        s.toggle_quick();
        assert!(!s.quick.open);
    });
}

#[test]
fn the_keys_work_after_a_drag_is_given_up() {
    let mut rt = popup();
    type_text(&mut rt, "knight");
    let path = rt.state.quick.hits[0].path.clone();
    let (x, y) = rt.find(&path).unwrap();
    rt.pointer_down(x, y);
    rt.update(|s, _| {
        s.quick.focused = true;
        s.quick_drag_start();
    });
    rt.frame(1.0 / 60.0);
    rt.update(|s, tx| s.quick_drag_end(DragOutcome::Escaped, tx));
    type_text(&mut rt, "_");
    assert_eq!(rt.state.quick.query.text, "knight_");
}

#[test]
fn the_saved_shortcut_is_the_default_off_or_its_own() {
    let keys = |saved: Option<&str>| quick::shortcut(&saved.map(str::to_owned));
    assert_eq!(keys(None), Some("super+shift+y".parse().unwrap()));
    assert_eq!(keys(Some("")), None);
    assert_eq!(
        keys(Some("ctrl+alt+k")),
        Some("ctrl+alt+k".parse().unwrap())
    );
}
