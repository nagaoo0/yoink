//! resting the pointer on a thumbnail, with real workers and no sound

use std::path::Path;

use rune::PlayerState;
use yoink::player;
use yoink::viewer;

use crate::hover::Hover;
use crate::tests_preview::{App, app_in, files, sounds};
use crate::tests_video::folder;

fn hover(app: &App) -> &Hover {
    &app.rt.state.previews.as_ref().unwrap().hover
}

/// a point on the file's thumbnail, `across` it from left to right
fn thumb(app: &App, dir: &Path, name: &str, across: f32) -> (f32, f32) {
    let key = format!("hover-{}", dir.join(name).to_string_lossy());
    let [x, y, w, h] = app.rt.presented(&key).expect("a thumbnail").0;
    (x + w * across, y + h / 2.0)
}

fn rest_at(app: &mut App, dir: &Path, name: &str, across: f32) {
    let (x, y) = thumb(app, dir, name, across);
    app.rt.pointer_move(x, y);
    app.run(0.5);
}

fn rest(app: &mut App, dir: &Path, name: &str) {
    rest_at(app, dir, name, 0.5);
}

fn leave(app: &mut App) {
    app.rt.pointer_move(2.0, 2.0);
    app.run(0.1);
}

fn silent(app: &App) -> bool {
    hover(app).sound().path.as_os_str().is_empty()
}

fn playing(app: &mut App) {
    app.until("the sound", |app| {
        hover(app).sound().state == player::State::Playing
    });
}

fn sound_app() -> App {
    app_in(sounds(), &["1.wav", "3.wav"])
}

#[test]
fn a_sound_plays_after_resting_and_is_let_go_on_leaving() {
    let mut app = sound_app();
    rest(&mut app, sounds(), "1.wav");
    playing(&mut app);
    assert!(hover(&app).sound().path.ends_with("1.wav"));
    leave(&mut app);
    assert!(silent(&app));
}

#[test]
fn a_row_of_the_list_plays_too() {
    let mut app = sound_app();
    app.rt.update(|s, _| s.settings.list = true);
    app.run(0.1);
    rest(&mut app, sounds(), "3.wav");
    playing(&mut app);
    leave(&mut app);
    assert!(silent(&app));
}

#[test]
fn a_quick_pass_starts_nothing() {
    let mut app = sound_app();
    let (x, y) = thumb(&app, sounds(), "1.wav", 0.5);
    // by the frame, as `run` takes far bigger steps than it says
    let step = |app: &mut App, seconds: f64| {
        app.rt.frame(seconds);
        app.rt.update(|s, tx| {
            s.poll(tx);
        });
    };
    app.rt.pointer_move(x, y);
    step(&mut app, 0.1);
    assert!(silent(&app));
    app.rt.pointer_move(2.0, 2.0);
    step(&mut app, 0.5);
    assert!(silent(&app));
}

#[test]
fn a_model_spins_and_is_closed_on_leaving() {
    let mut app = app_in(files(), &["c.obj"]);
    rest(&mut app, files(), "c.obj");
    let picture = |app: &App| hover(app).model().picture.rgba().to_vec();
    app.until("the model", |app| {
        hover(app).model().state == viewer::State::Ready && !picture(app).is_empty()
    });
    let first = picture(&app);
    app.run(1.0);
    app.until("another view", |app| picture(app) != first);
    let second = picture(&app);
    app.until("and another", |app| picture(app) != second);
    leave(&mut app);
    assert_eq!(hover(&app).model().state, viewer::State::Closed);
}

#[test]
fn a_video_follows_the_pointer_without_playing() {
    let dir = folder("hover", &["a.mp4"]);
    let mut app = app_in(&dir, &["a.mp4"]);
    rest_at(&mut app, &dir, "a.mp4", 0.2);
    let video = |app: &App| hover(app).video().expect("a clip");
    let near = |app: &mut App, across: f64| {
        app.until("the time", |app| {
            let v = video(app);
            let shown = v.duration().zip(v.presented_time());
            shown.is_some_and(|(length, t)| (t - across * length).abs() < 0.1)
        });
        assert!(!video(app).is_playing());
        assert!(!matches!(video(app).state(), PlayerState::Failed(_)));
    };
    near(&mut app, 0.2);
    let (x, y) = thumb(&app, &dir, "a.mp4", 0.8);
    app.rt.pointer_move(x, y);
    near(&mut app, 0.8);
    let (x, y) = thumb(&app, &dir, "a.mp4", 0.4);
    app.rt.pointer_move(x, y);
    near(&mut app, 0.4);
    leave(&mut app);
    assert!(hover(&app).video().is_none());
}

#[test]
fn a_click_still_selects_and_the_details_keep_their_own_preview() {
    let mut app = sound_app();
    rest(&mut app, sounds(), "1.wav");
    playing(&mut app);
    let (x, y) = thumb(&app, sounds(), "1.wav", 0.5);
    app.rt.pointer_down(x, y);
    app.rt.pointer_up(x, y);
    app.run(0.1);
    assert_eq!(app.selected(), "1.wav");
    let details = |app: &App| app.rt.state.previews.as_ref().unwrap().sound();
    app.until("the length", |app| !details(app).duration.is_zero());
    assert_eq!(details(&app).state, player::State::Stopped);
}

#[test]
fn a_hovered_sound_is_quiet_while_the_details_play_one() {
    let mut app = sound_app();
    app.click("1.wav");
    let details = |app: &App| app.rt.state.previews.as_ref().unwrap().sound();
    app.until("the length", |app| !details(app).duration.is_zero());
    app.click("Play");
    app.until("play", |app| details(app).state == player::State::Playing);
    rest(&mut app, sounds(), "3.wav");
    assert!(silent(&app));
    assert_eq!(details(&app).state, player::State::Playing);
}

#[test]
fn a_drag_stops_it() {
    let mut app = sound_app();
    rest(&mut app, sounds(), "1.wav");
    playing(&mut app);
    // headless windows have no drags of their own
    app.rt.set_os_drag(true);
    app.run(0.1);
    let (x, y) = thumb(&app, sounds(), "1.wav", 0.5);
    app.rt.pointer_down(x, y);
    app.rt.pointer_move(x, y + 60.0);
    // taken as a window would, or the drag is over by the next frame
    assert!(app.rt.take_drag_out().is_some());
    app.run(0.1);
    assert!(app.rt.state.browse.dragging.is_some());
    assert!(silent(&app));
}

#[test]
fn the_large_preview_stops_it() {
    let mut app = sound_app();
    app.click("1.wav");
    // a press ends the wait, the pointer has to move again
    app.rt.pointer_move(2.0, 2.0);
    rest(&mut app, sounds(), "3.wav");
    playing(&mut app);
    app.space();
    assert!(app.large());
    app.run(0.5);
    assert!(silent(&app));
}

#[test]
fn turned_off_nothing_starts() {
    let mut app = sound_app();
    let (x, y) = thumb(&app, sounds(), "1.wav", 0.5);
    app.rt.update(|s, _| s.settings.hover_off = true);
    app.run(0.1);
    app.rt.pointer_move(x, y);
    app.run(0.5);
    assert!(silent(&app));
}

#[test]
fn a_closed_stack_previews_its_front_and_its_badge_still_opens_it() {
    let dir = std::env::temp_dir().join(format!("yoink-hover-stack-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let names = ["rock_LOD0.obj", "rock_LOD1.obj"];
    for name in names {
        std::fs::copy(files().join("c.obj"), dir.join(name)).unwrap();
    }
    let mut app = app_in(&dir, &names);
    assert_eq!(app.rt.state.hits.len(), 1);
    rest(&mut app, &dir, names[0]);
    app.until("the model", |app| {
        hover(app).model().state == viewer::State::Ready
    });
    assert!(hover(&app).model().path.ends_with(names[0]));
    app.click("Open stack, 2 LODs");
    assert_eq!(app.rt.state.hits.len(), 2);
}

#[test]
fn another_file_under_a_still_pointer_stops_the_first() {
    let mut app = sound_app();
    rest(&mut app, sounds(), "1.wav");
    playing(&mut app);
    app.rt.update(|s, _| {
        s.hits.remove(0);
    });
    app.run(0.1);
    assert!(!hover(&app).sound().path.ends_with("1.wav"));
}
