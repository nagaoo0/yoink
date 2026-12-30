//! the tour: when it starts, how it moves on and that the window works behind it

use std::sync::Arc;

use rune::{Key, Runtime};
use yoink::indexer::Update;
use yoink::library::Library;

use crate::settings::Settings;
use crate::state::State;
use crate::tests::{app, click, names, press, runtime, settle, type_text};
use crate::tests_commands::focus;
use crate::{demo, tour};

fn shown(rt: &Runtime<State>, title: &str) -> bool {
    rt.find_by_role("dialog", title).is_ok()
}

fn card(rt: &Runtime<State>) -> [f32; 4] {
    let title = tour::title(&rt.state).expect("the tour is on");
    rt.find_by_role("dialog", title).expect("a card").rect
}

// a launch, as far as the tour is concerned
fn launch(roots: &[&str]) -> Runtime<State> {
    let mut state = State::default();
    state.tour.due = true;
    let mut rt = runtime(state);
    settle(&mut rt);
    assert!(rt.state.tour.step.is_none(), "nothing is loaded yet");
    load(&mut rt, roots);
    rt
}

fn load(rt: &mut Runtime<State>, roots: &[&str]) {
    let roots = roots.iter().map(|r| r.to_string()).collect();
    let lib = Arc::new(Library::new(roots, Vec::new()));
    rt.update(|s, _| s.apply(Update::Library(lib)));
    settle(rt);
}

#[test]
fn it_starts_with_an_empty_library_and_goes_on_with_a_folder() {
    let mut rt = launch(&[]);
    assert!(shown(&rt, "Welcome to Yoink"));
    assert!(rt.find("tour-ring").is_some());
    assert!(rt.find("tour-next").is_none());
    load(&mut rt, &[r"D:\Library"]);
    assert!(shown(&rt, "Find any file"));
}

#[test]
fn a_library_from_before_starts_no_tour() {
    let mut rt = launch(&[r"D:\Library"]);
    assert!(rt.state.tour.step.is_none());
    // nor does taking the last folder away later
    load(&mut rt, &[]);
    assert!(rt.state.tour.step.is_none());
}

#[test]
fn it_waits_for_the_intro_and_keeps_away_from_an_index_that_did_not_open() {
    let mut state = State::default();
    state.tour.due = true;
    state.intro.wait();
    state.error = Some("no tray icon".into());
    demo::empty(&mut state);
    let mut rt = runtime(state);
    settle(&mut rt);
    assert!(rt.state.tour.step.is_none());
    rt.update(|s, _| s.intro.end());
    settle(&mut rt);
    assert!(shown(&rt, "Welcome to Yoink"));

    let mut state = State::default();
    state.tour.due = true;
    state.apply(Update::Error("no index".into()));
    let mut rt = runtime(state);
    settle(&mut rt);
    assert!(rt.state.tour.step.is_none());
}

#[test]
fn every_step_points_at_something_and_the_card_stays_in_the_window() {
    for size in [(1280.0, 800.0), (860.0, 560.0)] {
        let mut rt = app();
        rt.set_viewport(size, 1.0);
        rt.update(|s, _| s.start_tour());
        settle(&mut rt);
        let mut steps = 0;
        while rt.state.tour.step.is_some() {
            steps += 1;
            assert!(steps < 10, "enter does not go on");
            assert!(rt.find("tour-ring").is_some(), "step {steps}");
            let [x, y, w, h] = card(&rt);
            assert!(x >= 0.0 && y >= 0.0, "step {steps}");
            assert!(x + w <= size.0 && y + h <= size.1, "step {steps}");
            press(&mut rt, Key::Enter);
            settle(&mut rt);
        }
        assert_eq!(steps, 6);
        assert!(rt.state.settings.toured);
    }
}

#[test]
fn back_skip_and_escape() {
    let mut rt = app();
    rt.update(|s, _| s.start_tour());
    settle(&mut rt);
    assert!(rt.find("tour-back").is_none());
    click(&mut rt, "Next");
    assert!(shown(&rt, "Narrow it down"));
    rt.click("tour-back");
    settle(&mut rt);
    assert!(shown(&rt, "Find any file"));
    click(&mut rt, "Skip tour");
    assert!(rt.state.tour.step.is_none() && rt.state.settings.toured);

    rt.update(|s, _| s.start_tour());
    settle(&mut rt);
    press(&mut rt, Key::Escape);
    assert!(rt.state.tour.step.is_none());
}

#[test]
fn the_window_works_behind_it() {
    let mut rt = app();
    rt.update(|s, _| s.start_tour());
    settle(&mut rt);
    press(&mut rt, Key::Command('f'));
    type_text(&mut rt, "rock cliff");
    assert_eq!(names(&rt).len(), 2);
    click(&mut rt, "rock_cliff_large_01.fbx");
    assert_eq!(rt.state.selection.len(), 1);
    assert!(shown(&rt, "Find any file"));
}

#[test]
fn the_command_menu_and_the_about_panel_start_it_again() {
    let mut rt = app();
    press(&mut rt, Key::Command('k'));
    settle(&mut rt);
    type_text(&mut rt, "take the tour");
    press(&mut rt, Key::Enter);
    settle(&mut rt);
    assert!(shown(&rt, "Find any file"));
    assert!(focus(&mut rt).contains("tour-next"));
    press(&mut rt, Key::Escape);
    settle(&mut rt);
    click(&mut rt, "About Yoink");
    click(&mut rt, "Take the tour");
    assert!(rt.state.about.is_none());
    assert!(shown(&rt, "Find any file"));
    assert!(focus(&mut rt).contains("tour-next"));
}

#[test]
fn settings_from_before_have_not_seen_it() {
    let old: Settings = serde_json::from_str(r#"{"highlight":"blue"}"#).unwrap();
    assert!(!old.toured);
    let mut state = State::default();
    tour::first_scene(&mut state);
    assert_eq!(state.tour.step, Some(0));
}
