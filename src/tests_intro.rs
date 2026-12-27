//! the intro without a player: when it ends and what gets past it

use std::time::{Duration, Instant};

use rune::{Key, PointerButton, Runtime};

use crate::intro::{Intro, Phase};
use crate::settings::Settings;
use crate::state::State;
use crate::tests::{app, press, settle, type_text};

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

// on screen since `start`
fn playing(start: Instant) -> Intro {
    let mut intro = Intro::default();
    intro.wait();
    intro.begin(start);
    intro
}

// the demo window with the intro over it
fn covered() -> Runtime<State> {
    let mut rt = app();
    rt.update(|s, _| s.intro.wait());
    rt.frame(1.0 / 60.0);
    rt
}

fn in_search(rt: &Runtime<State>) -> bool {
    rt.elements()
        .iter()
        .any(|e| e.focused && e.path.contains("search"))
}

#[test]
fn no_picture_in_a_second_goes_to_the_app() {
    let start = Instant::now();
    let mut intro = playing(start);
    intro.step(start + ms(900), None, false, false);
    assert!(intro.playing());
    intro.step(start + ms(1001), None, false, false);
    assert!(!intro.on());
}

#[test]
fn a_failure_goes_to_the_app() {
    let start = Instant::now();
    let mut intro = playing(start);
    intro.step(start + ms(16), None, false, true);
    assert!(!intro.on());
}

#[test]
fn the_still_picture_fades_out() {
    let start = Instant::now();
    let mut intro = playing(start);
    intro.step(start + ms(300), Some(0.1), false, false);
    intro.step(start + ms(2000), Some(1.9), false, false);
    assert!(intro.playing());
    intro.step(start + ms(2600), Some(2.4), false, false);
    assert!(intro.phase == Phase::Fading(start + ms(2600)));
    intro.step(start + ms(2700), Some(2.5), false, false);
    assert!(intro.on());
    intro.step(start + ms(2800), Some(2.6), false, false);
    assert!(!intro.on());
}

#[test]
fn a_stuck_player_is_gone_after_five_seconds() {
    let start = Instant::now();
    let mut intro = playing(start);
    for at in [100, 2000, 4700] {
        intro.step(start + ms(at), Some(0.1), false, false);
        assert!(intro.playing());
    }
    intro.step(start + ms(4800), Some(0.1), false, false);
    intro.step(start + ms(5000), Some(0.1), false, false);
    assert!(!intro.on());
}

#[test]
fn escape_and_space_only_skip() {
    for key in [Key::Escape, Key::Enter, Key::Down, Key::Text(" ".into())] {
        let mut rt = covered();
        press(&mut rt, key);
        settle(&mut rt);
        assert!(!rt.state.intro.on());
        assert!(rt.state.query.text.is_empty());
        assert!(rt.state.selection.is_empty());
        assert!(in_search(&rt));
    }
}

#[test]
fn a_typed_character_skips_and_starts_the_search() {
    let mut rt = covered();
    type_text(&mut rt, "rock cliff");
    assert!(!rt.state.intro.on());
    assert_eq!(rt.state.query.text, "rock cliff");
    assert_eq!(rt.state.hits.len(), 2);
}

#[test]
fn a_click_skips_and_reaches_nothing_below() {
    // a tile of the demo grid
    let (x, y) = (340.0, 200.0);
    let mut bare = app();
    bare.pointer_down(x, y);
    bare.pointer_up(x, y);
    bare.frame(1.0 / 60.0);
    assert!(!bare.state.selection.is_empty());

    for button in [
        PointerButton::Primary,
        PointerButton::Secondary,
        PointerButton::Middle,
    ] {
        let mut rt = covered();
        rt.button_down(x, y, button);
        rt.button_up(x, y, button);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.intro.on());
        assert!(rt.state.selection.is_empty());
    }
}

#[test]
fn tab_does_not_get_under_it() {
    let mut rt = covered();
    assert!(!in_search(&rt));
    press(&mut rt, Key::Tab);
    assert!(!rt.state.intro.on());
    assert!(in_search(&rt));
}

#[test]
fn with_reduced_motion_it_does_not_show() {
    let mut rt = app();
    rt.set_system_reduced_motion(true);
    rt.update(|s, _| s.intro.wait());
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.intro.on());
    type_text(&mut rt, "moss");
    assert_eq!(rt.state.query.text, "moss");
}

#[test]
fn the_setting_turns_it_off() {
    let mut state = State::default();
    state.settings.intro_off = true;
    state.start_intro(std::sync::Arc::new(|| {}));
    assert!(!state.intro.on());
}

#[test]
fn the_switch_in_the_about_panel_turns_it_off_and_on() {
    let mut rt = app();
    rt.click_by_role("button", "About Yoink");
    settle(&mut rt);
    rt.click_by_role("checkbox", "Play intro at start");
    settle(&mut rt);
    assert!(rt.state.settings.intro_off);
    rt.click_by_role("checkbox", "Play intro at start");
    settle(&mut rt);
    assert!(!rt.state.settings.intro_off);
}

#[test]
fn settings_from_before_have_it_on() {
    let old: Settings = serde_json::from_str(r#"{"highlight":"blue"}"#).unwrap();
    assert!(!old.intro_off);
}
