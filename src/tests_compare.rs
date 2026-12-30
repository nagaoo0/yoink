//! the Compare window: when it is offered, and both views moving as one

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use rune::{Key, Runtime, WheelEvent};
use yoink::indexer::Update;
use yoink::library::{File, Library};
use yoink::viewer;

use crate::compare::{self, Side, View};
use crate::demo;
use crate::state::State;
use crate::tests::{click, pick, press, runtime, selected, settle};
use crate::tests_preview::{App, app_in};

fn shown(rt: &Runtime<State>) -> bool {
    rt.find_by_role("button", "Compare").is_ok()
}

fn library(names: &[&str]) -> Runtime<State> {
    let mut state = State::default();
    let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
    demo::load(&mut state, &names);
    state.compare_exe = Some("no such program".into());
    runtime(state)
}

fn also(rt: &mut Runtime<State>, name: &str) {
    pick(rt, name, true, false);
    settle(rt);
}

#[test]
fn offered_only_for_two_pictures_or_two_models() {
    let mut rt = library(&[
        "a.png", "b.jpg", "c.tga", "d.obj", "e.fbx", "f.wav", "g.wav",
    ]);
    click(&mut rt, "a.png");
    assert!(!shown(&rt));
    also(&mut rt, "b.jpg");
    assert!(shown(&rt));
    also(&mut rt, "c.tga");
    assert!(!shown(&rt));
    click(&mut rt, "d.obj");
    also(&mut rt, "e.fbx");
    assert!(shown(&rt));
    click(&mut rt, "a.png");
    also(&mut rt, "d.obj");
    assert!(!shown(&rt));
    click(&mut rt, "f.wav");
    also(&mut rt, "g.wav");
    assert!(!shown(&rt));
}

#[test]
fn not_offered_with_a_missing_file() {
    let files = [false, true].map(|missing| {
        let mut file = File::new(format!(r"D:\Library\{missing}.png"), 1, 0);
        file.missing = missing;
        Arc::new(file)
    });
    let mut state = State::default();
    state.apply(Update::Library(Arc::new(Library::new(
        vec![r"D:\Library".into()],
        files.to_vec(),
    ))));
    state.show(state.lib.search(&state.wanted()));
    let mut rt = runtime(state);
    click(&mut rt, "false.png");
    also(&mut rt, "true.png");
    assert_eq!(rt.state.selection.len(), 2);
    assert!(!shown(&rt));
    assert!(compare::offered(&rt.state).is_none());
}

#[test]
fn the_right_click_menu_opens_it() {
    let mut rt = library(&["a.png", "b.png"]);
    let right_click = |rt: &mut Runtime<State>| {
        let (x, y) = rt.find(r"D:\Library\a.png").expect("tile");
        rt.secondary_down(x, y);
        rt.secondary_up(x, y);
        settle(rt);
    };
    right_click(&mut rt);
    assert!(rt.find_by_role("menuitem", "Compare").is_err());
    press(&mut rt, Key::Escape);
    also(&mut rt, "b.png");
    right_click(&mut rt);
    rt.click_by_role("menuitem", "Compare");
    settle(&mut rt);
    let compare = rt.state.compare.as_ref().expect("open");
    // the first by path is on the left
    assert_eq!(compare.files[0].name(), "a.png");
}

#[test]
fn keys_stay_in_the_window_and_escape_closes_it() {
    let mut rt = library(&["a.png", "b.png", "c.png"]);
    click(&mut rt, "a.png");
    also(&mut rt, "b.png");
    click(&mut rt, "Compare");
    assert_eq!(rt.find_all_by_role("dialog", "Compare").len(), 1);
    for key in [
        Key::Right,
        Key::Down,
        Key::Text(" ".into()),
        Key::Command('a'),
    ] {
        press(&mut rt, key);
    }
    settle(&mut rt);
    assert_eq!(selected(&rt), ["a.png", "b.png"]);
    assert!(rt.state.compare.is_some());
    press(&mut rt, Key::Escape);
    settle(&mut rt);
    assert!(rt.state.compare.is_none());
    assert_eq!(selected(&rt), ["a.png", "b.png"]);
}

#[test]
fn sizes_of_one_shape_line_up_at_any_zoom() {
    let stage = [600.0, 500.0];
    for zoom in [1.0, 3.5] {
        let small = compare::shown(stage, [1024, 512], zoom);
        assert_eq!(small, compare::shown(stage, [4096, 2048], zoom));
    }
    let fitted = View {
        zoom: 1.0,
        pan: [0.0; 2],
    };
    let size = compare::shown(stage, [1024, 512], 1.0);
    let at = [100.0, -40.0];
    let view = compare::zoomed(fitted, 4.0, at, size);
    // the same fraction of the picture is under the point as before
    for i in 0..2 {
        let before = at[i] / size[i];
        let after = (at[i] - view.pan[i] * size[i] * 4.0) / (size[i] * 4.0);
        assert!((before - after).abs() < 1e-5, "{before} {after}");
    }
    assert_eq!(compare::zoomed(view, 0.5, at, size), fitted);
    // no edge comes further in than the stage's
    let far = View {
        pan: [9.0, -9.0],
        ..view
    };
    let held = compare::bounded(far, stage, &[[1024, 512]]);
    // 900 of 2400 points across, 350 of 1200 down
    assert_eq!(held.pan, [0.375, -350.0 / 1200.0]);
}

fn pictures() -> &'static PathBuf {
    static FILES: OnceLock<PathBuf> = OnceLock::new();
    FILES.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("yoink-compare-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, w) in [("small.png", 400), ("wide.png", 2000)] {
            image::RgbaImage::from_pixel(w, w / 2, image::Rgba([200, 40, 40, 128]))
                .save(dir.join(name))
                .unwrap();
        }
        dir
    })
}

// two files selected and the window open
fn open(dir: &Path, names: [&str; 2]) -> App {
    let mut app = app_in(dir, &names);
    app.rt.state.compare_exe = Some(
        std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .with_file_name("yoink.exe"),
    );
    app.click(names[0]);
    pick(&mut app.rt, names[1], true, false);
    app.run(0.1);
    app.click("Compare");
    app.run(0.1);
    app
}

fn rect(app: &App, key: &str) -> [f32; 4] {
    app.rt.presented(key).unwrap_or_else(|| panic!("{key}")).0
}

// a picture as seen from its stage
fn placed(app: &App, i: usize, stage: &str) -> [f32; 4] {
    let [x, y, w, h] = rect(app, &format!("compare-picture-{i}"));
    let [left, top, ..] = rect(app, stage);
    [x - left, y - top, w, h]
}

fn near(a: [f32; 4], b: [f32; 4]) -> bool {
    a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1.5)
}

#[test]
fn pictures_line_up_zoom_together_and_go_back() {
    let mut app = open(pictures(), ["small.png", "wide.png"]);
    app.until("both pictures", |app| {
        (0..2).all(|i| app.rt.presented(&format!("compare-picture-{i}")).is_some())
    });
    let both = |app: &App| [0, 1].map(|i| placed(app, i, &format!("compare-stage-{i}")));
    let [left, right] = both(&app);
    assert!(near(left, right), "{left:?} {right:?}");
    // the slider's stage is wider, and it is measured again on the way back
    app.rt.click_by_role("radio", "Slider");
    app.run(0.2);
    assert!(placed(&app, 0, "compare-stage")[2] > left[2] * 1.5);
    app.rt.click_by_role("radio", "Side by side");
    app.run(0.2);
    assert!(near(both(&app)[0], left), "{:?} {left:?}", both(&app));

    let [x, y, w, h] = rect(&app, "compare-stage-0");
    // to the right of the middle, level with it
    let (px, py) = (x + w * 0.7, y + h / 2.0);
    let spot =
        |app: &App| both(app).map(|[left, top, w, h]| [(px - x - left) / w, (py - y - top) / h]);
    let before = spot(&app);
    app.rt.wheel_event(WheelEvent::new(0.0, 400.0).at(px, py));
    app.run(0.5);
    let [zoomed, other] = both(&app);
    assert!(zoomed[2] > left[2] * 1.5, "{zoomed:?} {left:?}");
    assert!(near(zoomed, other), "{zoomed:?} {other:?}");
    for (a, b) in before.iter().zip(spot(&app)) {
        assert!(
            (a[0] - b[0]).abs() < 0.005 && (a[1] - b[1]).abs() < 0.005,
            "{a:?} {b:?}"
        );
    }

    let double = |app: &mut App| {
        for _ in 0..2 {
            app.rt.pointer_move(px, py);
            app.rt.pointer_down(px, py);
            app.rt.pointer_up(px, py);
        }
        app.run(1.0);
    };
    double(&mut app);
    assert!(near(both(&app)[0], left), "back to fit");
    double(&mut app);
    // 100% of the larger one, and the smaller one just as large
    for now in both(&app) {
        assert!((now[2] - 2000.0).abs() < 1.5, "{now:?}");
    }
    app.press(Key::Text("0".into()));
    assert!(near(both(&app)[0], left), "0 goes back");
}

#[test]
fn the_divider_moves_and_the_view_stays() {
    let mut app = open(pictures(), ["small.png", "wide.png"]);
    app.rt.click_by_role("radio", "Slider");
    app.run(0.1);
    app.until("both pictures", |app| {
        app.rt.presented("compare-picture-0").is_some()
            && app.rt.presented("compare-picture-1").is_some()
    });
    // a press on the stage gives it the keys
    let [sx, sy, ..] = rect(&app, "compare-stage");
    app.rt.pointer_down(sx + 50.0, sy + 50.0);
    app.rt.pointer_up(sx + 50.0, sy + 50.0);
    for _ in 0..4 {
        app.press(Key::Text("+".into()));
    }
    let zoom = app.rt.state.compare.as_ref().unwrap().view.zoom;
    assert!(zoom > 2.0, "{zoom}");
    let views = |app: &App| [0, 1].map(|i| placed(app, i, "compare-stage"));
    let before = views(&app);
    let split = |app: &App| app.rt.state.compare.as_ref().unwrap().split;
    let [x, y, w, h] = rect(&app, "compare-divider");
    let (x, y) = (x + w / 2.0, y + h / 2.0);
    let stage = rect(&app, "compare-stage")[2];
    let drag = |app: &mut App, from: f32, to: f32| {
        app.rt.pointer_move(from, y);
        app.rt.pointer_down(from, y);
        app.rt.pointer_move(to, y);
        app.rt.pointer_up(to, y);
        app.run(0.5);
    };
    drag(&mut app, x, x + 100.0);
    assert!((split(&app) - 0.5 - 100.0 / stage).abs() < 0.005);
    assert_eq!(views(&app), before);
    app.rt.focus_by_role("slider", "Divider");
    app.press(Key::Right);
    assert!((split(&app) - 0.55 - 100.0 / stage).abs() < 0.005);
    assert_eq!(views(&app), before);
    let [x, ..] = rect(&app, "compare-divider");
    drag(&mut app, x + w / 2.0, 5000.0);
    assert_eq!(split(&app), 1.0);
    // anywhere else moves the view
    let [sx, ..] = rect(&app, "compare-stage");
    drag(&mut app, sx + 200.0, sx + 260.0);
    assert!(views(&app)[0][0] > before[0][0] + 30.0);
    assert_eq!(views(&app)[0], views(&app)[1]);
}

fn models() -> &'static PathBuf {
    static FILES: OnceLock<PathBuf> = OnceLock::new();
    FILES.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("yoink-compare-3d-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let obj = "v 0 0 0\nv 1 0 0\nv 0 1 0\nv 0 0 1\nf 1 2 3\nf 1 3 4\n";
        std::fs::write(dir.join("a.obj"), obj).unwrap();
        std::fs::write(dir.join("b.obj"), obj).unwrap();
        std::fs::write(dir.join("broken.glb"), "junk").unwrap();
        dir
    })
}

fn status(app: &App, i: usize) -> viewer::Status {
    match &app.rt.state.compare.as_ref().unwrap().sides[i] {
        Side::Model(viewer) => viewer.status(),
        Side::Picture { .. } => panic!("a picture"),
    }
}

// both frames, once neither has changed for a while
fn frames(app: &mut App) -> [Vec<u8>; 2] {
    let now = |app: &App| [0, 1].map(|i| status(app, i).picture.rgba().to_vec());
    let mut last = now(app);
    let mut still = 0;
    while still < 40 {
        std::thread::sleep(std::time::Duration::from_millis(10));
        app.run(0.02);
        let new = now(app);
        still = if new == last { still + 1 } else { 0 };
        last = new;
    }
    last
}

fn both_changed(a: &[Vec<u8>; 2], b: &[Vec<u8>; 2]) -> bool {
    a[0] != b[0] && a[1] != b[1]
}

#[test]
fn a_drag_a_mode_and_a_reset_reach_both_models() {
    let mut app = open(models(), ["a.obj", "b.obj"]);
    app.until("both models", |app| {
        (0..2).all(|i| {
            let status = status(app, i);
            status.state == viewer::State::Ready && status.picture.size() != (0, 0)
        })
    });
    let start = frames(&mut app);
    let [x, y, w, h] = rect(&app, "compare-stage-0");
    let (x, y) = (x + w / 2.0, y + h / 2.0);
    app.rt.pointer_down(x, y);
    app.rt.pointer_move(x + 80.0, y + 30.0);
    app.rt.pointer_up(x + 80.0, y + 30.0);
    let turned = frames(&mut app);
    assert!(both_changed(&start, &turned));
    app.click("Reset view");
    assert!(frames(&mut app) == start, "reset reaches both");
    app.rt.click_by_role("radio", "Wireframe");
    assert!(both_changed(&start, &frames(&mut app)));
}

#[test]
fn one_broken_model_leaves_the_other_shown() {
    let mut app = open(models(), ["a.obj", "broken.glb"]);
    app.until("both answers", |app| {
        (0..2).all(|i| status(app, i).state != viewer::State::Loading)
    });
    app.run(0.1);
    assert_eq!(status(&app, 0).state, viewer::State::Ready);
    assert!(matches!(status(&app, 1).state, viewer::State::Failed(_)));
    assert!(app.rt.presented("compare-note-0").is_none());
    assert!(app.rt.presented("compare-note-1").is_some());
    assert!(app.rt.presented("compare-fact-0-3").is_some());
    assert!(app.rt.presented("compare-fact-1-3").is_none());
}
