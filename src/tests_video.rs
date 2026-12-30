//! video in the preview, on the runtime's clock and without sound

use std::path::PathBuf;

use rune::{Key, Player, PlayerState};

use crate::tests_preview::{App, app_in};

const CLIP: &str = "assets/yoink-intro.mp4";

// a folder per test, as some of them change their files
pub(crate) fn folder(test: &str, clips: &[&str]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("yoink-video-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for name in clips {
        std::fs::copy(CLIP, dir.join(name)).unwrap();
    }
    dir
}

fn video(app: &App) -> Player {
    let previews = app.rt.state.previews.as_ref().unwrap();
    previews.video().expect("a clip")
}

// the clip is loaded once the selection has rested, and its length read once it is drawn
fn loaded(app: &mut App) -> f64 {
    app.until("the length", |app| {
        let previews = app.rt.state.previews.as_ref().unwrap();
        previews.video().is_some_and(|v| v.duration().is_some())
    });
    video(app).duration().unwrap()
}

fn selected(test: &str) -> (App, f64) {
    let mut app = app_in(&folder(test, &["a.mp4"]), &["a.mp4"]);
    app.click("a.mp4");
    let length = loaded(&mut app);
    (app, length)
}

/// a point on the scrub bar
fn along(app: &App, fraction: f32) -> (f32, f32) {
    let [x, y, w, h] = app.rt.presented("scrub").unwrap().0;
    (x + w * fraction, y + h / 2.0)
}

fn drag(app: &mut App, from: f32, to: f32) {
    let (x, y) = along(app, from);
    app.rt.pointer_down(x, y);
    app.run(0.05);
    let (x, y) = along(app, to);
    app.rt.pointer_move(x, y);
    app.run(0.05);
}

fn let_go(app: &mut App, at: f32) {
    let (x, y) = along(app, at);
    app.rt.pointer_up(x, y);
    app.run(0.02);
}

#[test]
fn it_loads_after_resting_and_plays_only_when_asked() {
    let (mut app, _) = selected("play");
    app.run(0.5);
    assert!(!video(&app).is_playing());
    assert_eq!(video(&app).time(), 0.0);
    app.click("Play");
    app.until("play", |app| video(app).time() > 0.2);
    assert!(video(&app).is_playing());
    app.click("Pause");
    let at = video(&app).time();
    app.run(0.5);
    assert!(!video(&app).is_playing());
    assert_eq!(video(&app).time(), at);
}

#[test]
fn a_click_on_the_bar_seeks_there() {
    let (mut app, length) = selected("click");
    let (x, y) = along(&app, 0.5);
    app.rt.pointer_down(x, y);
    app.rt.pointer_up(x, y);
    app.until("the seek", |app| {
        let shown = video(app).presented_time();
        shown.is_some_and(|t| (t - length / 2.0).abs() < 0.1)
    });
    assert!(!video(&app).is_playing());
}

#[test]
fn scrubbing_goes_back_to_playing_or_stays_paused() {
    let (mut app, length) = selected("scrub");
    drag(&mut app, 0.6, 0.2);
    let_go(&mut app, 0.2);
    assert!(!video(&app).is_playing());
    assert!((video(&app).time() - 0.2 * length).abs() < 0.1);

    // early in the clip, so that it does not end while it is being played
    app.click("Play");
    drag(&mut app, 0.5, 0.25);
    assert!(!video(&app).is_playing(), "held");
    assert!((video(&app).time() - 0.25 * length).abs() < 0.1);
    let_go(&mut app, 0.25);
    assert!(video(&app).is_playing());
}

#[test]
fn enter_plays_the_large_preview_and_closing_pauses() {
    let (mut app, _) = selected("large");
    app.space();
    assert!(app.large());
    // the small one leaves the player to the large one
    assert!(app.rt.presented("scrub").is_none());
    assert_eq!(app.focused().as_deref(), Some("stage-video"));
    app.press(Key::Enter);
    app.until("play", |app| video(app).time() > 0.1);
    assert!(video(&app).is_playing());
    app.space();
    assert!(!app.large());
    assert!(!video(&app).is_playing());
}

#[test]
fn the_arrows_carry_on_playing() {
    let dir = folder("arrows", &["1.mp4", "2.mp4"]);
    let mut app = app_in(&dir, &["1.mp4", "2.mp4"]);
    app.click("1.mp4");
    app.space();
    loaded(&mut app);
    app.press(Key::Right);
    loaded(&mut app);
    assert!(!video(&app).is_playing(), "it was not playing");
    app.press(Key::Left);
    loaded(&mut app);
    app.press(Key::Enter);
    app.press(Key::Right);
    assert_eq!(app.selected(), "2.mp4");
    loaded(&mut app);
    assert!(video(&app).is_playing());
}

#[test]
fn a_file_windows_cannot_read_says_so() {
    let dir = folder("junk", &[]);
    std::fs::write(dir.join("junk.mp4"), "not a video".repeat(100)).unwrap();
    let mut app = app_in(&dir, &["junk.mp4"]);
    app.click("junk.mp4");
    app.until("the failure", |app| {
        app.rt.presented("unplayable").is_some()
    });
    app.click("Play");
    app.run(0.2);
    assert!(matches!(video(&app).state(), PlayerState::Failed(_)));
}

#[test]
fn a_loaded_file_can_be_renamed_and_deleted() {
    let (mut app, _) = selected("rename");
    app.click("Play");
    app.until("play", |app| video(app).time() > 0.1);
    let dir = folder("rename", &[]);
    std::fs::rename(dir.join("a.mp4"), dir.join("b.mp4")).unwrap();
    std::fs::remove_file(dir.join("b.mp4")).unwrap();
}
