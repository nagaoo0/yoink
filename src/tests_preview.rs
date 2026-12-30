//! the preview in the details and the large one, with real workers and no sound

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::thread::sleep;
use std::time::{Duration, Instant};

use rune::{Env, Key, KeyEvent, Mods, Runtime, WheelEvent};
use yoink::indexer::Update;
use yoink::library::{File, Library};
use yoink::player;
use yoink::viewer;

use crate::preview::Previews;
use crate::state::State;
use crate::ui;

pub(crate) struct App {
    pub(crate) rt: Runtime<State>,
    now: f64,
}

impl App {
    fn frame(&mut self) {
        self.now += 1.0 / 60.0;
        self.rt.frame(self.now);
    }

    // stands in for the waker and the clock until `done`, or for `seconds`
    pub(crate) fn run(&mut self, seconds: f64) {
        for _ in 0..(seconds * 60.0) as usize {
            self.frame();
            self.rt.update(|s, tx| {
                s.poll(tx);
            });
        }
        while self.rt.state.search.is_pending() {
            sleep(Duration::from_millis(1));
        }
        self.frame();
    }

    pub(crate) fn until(&mut self, what: &str, done: impl Fn(&mut App) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "waiting for {what}"
            );
            sleep(Duration::from_millis(5));
            self.run(0.02);
        }
    }

    pub(crate) fn press(&mut self, key: Key) {
        self.rt.key(KeyEvent {
            key,
            mods: Mods::NONE,
        });
        self.run(0.05);
    }

    pub(crate) fn space(&mut self) {
        self.press(Key::Text(" ".into()));
    }

    pub(crate) fn click(&mut self, name: &str) {
        self.rt.click_by_role("button", name);
        self.run(0.05);
    }

    pub(crate) fn focused(&self) -> Option<String> {
        self.rt.presented_focus_key().map(str::to_owned)
    }

    pub(crate) fn large(&self) -> bool {
        crate::preview::is_open(&self.rt.state)
    }

    pub(crate) fn selected(&self) -> String {
        let file = self.rt.state.selection.single().expect("one file");
        file.name().to_owned()
    }
}

fn wav(seconds: u32) -> Vec<u8> {
    let data = seconds * 16000;
    let mut b = b"RIFF".to_vec();
    b.extend((36 + data).to_le_bytes());
    b.extend(b"WAVEfmt ");
    for v in [16u32, 0x0001_0001, 8000, 16000, 0x0010_0002] {
        b.extend(v.to_le_bytes());
    }
    b.extend(b"data");
    b.extend(data.to_le_bytes());
    b.resize(b.len() + data as usize, 0);
    b
}

// a folder of small made up files, gone with the process's temp files
pub(crate) fn files() -> &'static PathBuf {
    // written once: the tests run side by side
    static FILES: OnceLock<PathBuf> = OnceLock::new();
    FILES.get_or_init(write_files)
}

fn write_files() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("yoink-preview-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.wav"), wav(4)).unwrap();
    image::RgbaImage::from_pixel(2000, 1000, image::Rgba([200, 40, 40, 128]))
        .save(dir.join("b.png"))
        .unwrap();
    let obj = "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n";
    std::fs::write(dir.join("c.obj"), obj).unwrap();
    std::fs::write(dir.join("d.txt"), "words").unwrap();
    dir
}

// sounds next to each other, the middle one short
pub(crate) fn sounds() -> &'static PathBuf {
    static SOUNDS: OnceLock<PathBuf> = OnceLock::new();
    SOUNDS.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("yoink-sounds-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, seconds) in [("1.wav", 4), ("2.wav", 1), ("3.wav", 4)] {
            std::fs::write(dir.join(name), wav(seconds)).unwrap();
        }
        dir
    })
}

fn app() -> App {
    app_in(files(), &["a.wav", "b.png", "c.obj", "d.txt"])
}

pub(crate) fn app_in(dir: &Path, names: &[&str]) -> App {
    let root = dir.to_string_lossy().into_owned();
    let files = names.iter().map(|name| {
        let path = dir.join(name).to_string_lossy().into_owned();
        Arc::new(File::new(path, 1000, 1_790_000_000))
    });
    let mut state = State::default();
    state.apply(Update::Library(Arc::new(Library::new(
        vec![root],
        files.collect(),
    ))));
    state.show(state.lib.search(&state.wanted()));
    // the workers are the app itself, built next to the test
    let exe = std::env::current_exe().unwrap();
    let exe = exe.parent().unwrap().with_file_name("yoink.exe");
    assert!(exe.exists(), "cargo build first: {}", exe.display());
    state.previews = Some(Previews::silent(exe, Arc::new(|| {})));
    let env = Env::new(true, 1.0);
    let mut rt = Runtime::new(state, ui::view, (1280.0, 800.0), env);
    rt.on_key = Some(ui::on_key);
    rt.double_click_interval = 0.5;
    let mut app = App { rt, now: 0.0 };
    app.run(0.1);
    app
}

#[test]
fn space_opens_and_closes_and_the_arrows_move_on() {
    let mut app = app();
    app.click("b.png");
    let tile = app.focused();
    app.space();
    assert!(app.large());
    app.press(Key::Right);
    assert_eq!(app.selected(), "c.obj");
    app.press(Key::Left);
    app.press(Key::Left);
    assert_eq!(app.selected(), "a.wav");
    app.space();
    assert!(!app.large());
    // focus is on the tile it ended on
    assert!(app.focused().is_some_and(|k| k.ends_with("a.wav")));

    app.click("b.png");
    app.space();
    app.press(Key::Escape);
    assert!(!app.large());
    assert_eq!(app.focused(), tile);
}

#[test]
fn space_in_the_search_field_types_a_space() {
    let mut app = app();
    app.click("b.png");
    app.rt.update(|_, tx| tx.focus("search", true));
    app.run(0.05);
    app.space();
    assert!(!app.large());
    assert_eq!(app.rt.state.query.text, " ");
}

#[test]
fn space_presses_a_button_instead() {
    let mut app = app();
    app.click("b.png");
    // back out of the grid to a control that comes before it
    let shift = Mods {
        shift: true,
        ..Mods::NONE
    };
    while app.focused().is_some_and(|key| key.contains('\\')) {
        app.rt.key(KeyEvent {
            key: Key::Tab,
            mods: shift,
        });
        app.run(0.05);
    }
    app.space();
    assert!(!app.large());
}

#[test]
fn keys_do_not_reach_the_grid_behind_the_large_preview() {
    let mut app = app();
    app.click("b.png");
    app.space();
    app.press(Key::Down);
    app.press(Key::Command('a'));
    assert!(app.large());
    assert_eq!(app.selected(), "b.png");
}

#[test]
fn sound_loads_when_the_selection_rests_and_stops_when_it_moves() {
    let mut app = app();
    app.click("a.wav");
    let previews = |app: &App| app.rt.state.previews.as_ref().unwrap().sound();
    app.until("the length", |app| !previews(app).duration.is_zero());
    assert_eq!(previews(&app).state, player::State::Stopped);
    app.click("Play");
    // paused before it has moved, it would count as stopped
    app.until("play", |app| !previews(app).position.is_zero());
    app.click("Pause");
    app.until("pause", |app| previews(app).state == player::State::Paused);
    // a click in the middle of the waveform seeks there
    let [x, y, w, h] = app.rt.presented("wave").unwrap().0;
    app.rt.pointer_down(x + w / 2.0, y + h / 2.0);
    app.rt.pointer_up(x + w / 2.0, y + h / 2.0);
    app.until("the seek", |app| {
        (previews(app).fraction() - 0.5).abs() < 0.02
    });
    app.click("d.txt");
    app.run(0.1);
    assert!(previews(&app).path.as_os_str().is_empty());
}

#[test]
fn sound_in_the_large_preview_plays_on_enter_and_pauses_on_closing() {
    let mut app = app();
    app.click("a.wav");
    app.space();
    let previews = |app: &App| app.rt.state.previews.as_ref().unwrap().sound();
    app.until("the length", |app| !previews(app).duration.is_zero());
    app.press(Key::Enter);
    app.until("play", |app| previews(app).state == player::State::Playing);
    app.space();
    assert!(!app.large());
    // paused, or stopped when it had not moved yet
    app.until("quiet", |app| previews(app).state != player::State::Playing);
}

#[test]
fn a_picture_is_decoded_zoomed_and_let_go() {
    let mut app = app();
    app.click("b.png");
    app.click("Open large preview");
    assert!(app.large());
    let zoom = |app: &App| app.rt.state.previews.as_ref().unwrap().shown_zoom();
    app.until("the picture", |app| zoom(app).is_some());
    let fit = zoom(&app).unwrap();
    assert!(fit < 1.0, "{fit}");
    let [x, y, w, h] = app.rt.presented("stage-picture").unwrap().0;
    let (x, y) = (x + w / 2.0, y + h / 2.0);
    let double = |app: &mut App| {
        for _ in 0..2 {
            app.rt.pointer_move(x, y);
            app.rt.pointer_down(x, y);
            app.rt.pointer_up(x, y);
        }
        app.run(1.0);
    };
    double(&mut app);
    assert_eq!(zoom(&app), Some(1.0));
    double(&mut app);
    assert_eq!(zoom(&app), Some(fit));
    app.rt.wheel_event(WheelEvent::new(0.0, 200.0).at(x, y));
    app.run(0.5);
    // wheel away from you comes closer
    assert!(zoom(&app).unwrap() > fit);
    app.press(Key::Text("0".into()));
    assert_eq!(zoom(&app), Some(fit));
    app.press(Key::Escape);
    assert_eq!(zoom(&app), None);
}

#[test]
fn a_drag_turns_the_thumbnail_into_the_live_view() {
    let mut app = app();
    app.click("c.obj");
    let live = |app: &App| app.rt.state.previews.as_ref().unwrap().live_view();
    app.until("the model", |app| live(app).1);
    assert!(!live(&app).0);
    let [x, y, w, h] = app.rt.presented("view3d").unwrap().0;
    let (x, y) = (x + w / 2.0, y + h / 2.0);
    app.rt.pointer_down(x, y);
    app.rt.pointer_move(x + 40.0, y);
    app.rt.pointer_up(x + 40.0, y);
    app.run(0.1);
    assert!(live(&app).0);
    app.click("d.txt");
    app.run(0.1);
    assert_eq!(live(&app), (false, false));
}

#[test]
fn a_screenshot_says_so_on_the_preview_until_the_next_file() {
    let mut app = app();
    app.rt.state.data_dir = Some(files().clone());
    app.click("c.obj");
    let live = |app: &App| app.rt.state.previews.as_ref().unwrap().live_view();
    app.until("the model", |app| live(app).1);
    app.click("Full screen");
    app.run(0.3);
    app.until("the large view", |app| {
        app.rt.presented("view-screenshot").is_some()
    });
    app.click("Stats");
    app.until("the picture", |app| {
        app.click("Screenshot");
        app.run(0.1);
        files().join("screenshots").join("c.png").exists()
    });
    let note = app.rt.presented("note").unwrap().0;
    let stats = app.rt.presented("stats").unwrap().0;
    assert!(stats[1] + stats[3] <= note[1], "{stats:?} {note:?}");
    assert_eq!(app.rt.state.error, None);
    app.press(Key::Right);
    app.run(0.1);
    app.press(Key::Left);
    app.until("the model again", |app| live(app).1);
    app.run(0.1);
    assert!(app.rt.presented("note").is_none());
}

#[test]
fn the_arrows_carry_on_listening_only_while_a_sound_plays() {
    let mut app = app_in(sounds(), &["1.wav", "2.wav", "3.wav"]);
    let sound = |app: &App| app.rt.state.previews.as_ref().unwrap().sound();
    let loaded = |app: &mut App, name: &str| {
        app.until(name, |app| {
            sound(app).path.ends_with(name) && !sound(app).duration.is_zero()
        });
        app.run(0.2);
    };
    let playing = |app: &mut App, name: &str| {
        app.until(name, |app| {
            sound(app).path.ends_with(name) && sound(app).state == player::State::Playing
        });
    };
    app.click("1.wav");
    app.space();
    loaded(&mut app, "1.wav");
    assert_eq!(sound(&app).state, player::State::Stopped, "opening");
    app.press(Key::Right);
    loaded(&mut app, "2.wav");
    assert_eq!(
        sound(&app).state,
        player::State::Stopped,
        "it was not playing"
    );
    app.press(Key::Left);
    loaded(&mut app, "1.wav");
    app.press(Key::Enter);
    playing(&mut app, "1.wav");
    app.press(Key::Right);
    playing(&mut app, "2.wav");
    app.until("the end", |app| sound(app).state == player::State::Stopped);
    app.press(Key::Right);
    playing(&mut app, "3.wav");
    app.until("some of it", |app| !sound(app).position.is_zero());
    app.press(Key::Enter);
    app.until("pause", |app| sound(app).state == player::State::Paused);
    app.press(Key::Left);
    loaded(&mut app, "2.wav");
    assert_eq!(sound(&app).state, player::State::Stopped, "it was paused");
}

#[test]
fn the_details_know_the_size_of_a_picture_and_the_triangles_of_a_model() {
    let mut app = app();
    app.click("b.png");
    app.until("the size", |app| {
        let s = &app.rt.state;
        let file = s.selection.single().unwrap();
        let facts = s.related.file_facts(file, &s.lib);
        facts.iter().any(|(_, words)| words == "2000 × 1000")
    });
    app.click("c.obj");
    app.until("the triangles", |app| {
        let s = &app.rt.state;
        let path = &s.selection.single().unwrap().path;
        s.previews.as_ref().unwrap().triangles(path) == Some(1)
    });
}

// a model and a sky that cannot be read
fn lit() -> &'static PathBuf {
    static LIT: OnceLock<PathBuf> = OnceLock::new();
    LIT.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("yoink-lit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let obj = "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n";
        std::fs::write(dir.join("c.obj"), obj).unwrap();
        std::fs::write(dir.join("broken.hdr"), "not a picture").unwrap();
        dir
    })
}

fn large_model(app: &mut App) {
    app.click("c.obj");
    app.space();
    app.until("the model", |app| app.rt.presented("view-stats").is_some());
}

#[test]
fn checker_is_a_mode_and_wireframe_goes_on_top_of_any() {
    let mut app = app_in(lit(), &["c.obj"]);
    large_model(&mut app);
    let tools = |app: &App| {
        let tools = &app.rt.state.previews.as_ref().unwrap().tools;
        (tools.mode, tools.wire, tools.real)
    };
    app.click("Checker");
    app.click("Wireframe");
    assert_eq!(tools(&app), (2, true, false));
    app.click("Clay");
    assert_eq!(tools(&app), (1, true, false));
    app.click("Wireframe");
    assert_eq!(tools(&app), (1, false, false));
    // a model without uvs or clips has no sheet and no bar
    assert!(app.rt.presented("view-uvs").is_none());
    assert!(app.rt.presented("anim-track").is_none());
    assert!(app.rt.presented("real-size").is_none());
    app.click("Real size");
    assert!(app.rt.presented("real-size").is_some());
    // the file says nothing about its unit, so metres, until it is chosen
    app.click("Unit: m (guess)");
    app.click("Unit: in");
    app.click("Unit: mm");
}

#[test]
fn the_light_panel_opens_and_escape_closes_only_it() {
    let mut app = app_in(lit(), &["broken.hdr", "c.obj"]);
    large_model(&mut app);
    app.click("Light");
    app.until("the list", |app| {
        app.rt.presented("light-studio").is_some() && app.rt.presented("light-behind").is_none()
    });
    let sky = lit().join("broken.hdr").to_string_lossy().into_owned();
    app.until("the sky", |app| {
        app.rt.presented(&format!("light-{sky}")).is_some()
    });
    app.click("broken.hdr");
    app.until("the reason", |app| {
        app.rt.presented("light-failed").is_some()
    });
    // the light stays studio, and the model stays up
    assert!(app.rt.presented("light-turn").is_none());
    assert!(app.rt.state.previews.as_ref().unwrap().live_view().1);
    assert_eq!(app.rt.state.settings.light.as_deref(), Some(sky.as_str()));
    app.rt.update(|_, tx| tx.focus("light-find", true));
    app.run(0.05);
    app.press(Key::Text("z".into()));
    app.space();
    app.press(Key::Right);
    assert!(app.large(), "the field keeps its keys");
    assert_eq!(app.selected(), "c.obj");
    app.press(Key::Escape);
    assert!(app.large());
    assert!(app.rt.presented("light-panel").is_none());
    app.press(Key::Escape);
    assert!(!app.large());
}

#[test]
fn the_light_is_saved_and_used_again_in_the_details() {
    let data = lit().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let sky = lit().join("broken.hdr").to_string_lossy().into_owned();
    let settings = crate::settings::Settings {
        light: Some(sky),
        light_turn: 90.0,
        light_behind: true,
        ..Default::default()
    };
    settings.save(&data).unwrap();
    let back = crate::settings::Settings::load(&data);
    assert!(back.light == settings.light && back.light_turn == 90.0 && back.light_behind);

    let mut app = app_in(lit(), &["c.obj"]);
    app.rt.state.settings = back;
    app.click("c.obj");
    // the viewer got it without anyone asking
    app.until("the sky", |app| {
        let previews = app.rt.state.previews.as_ref().unwrap();
        matches!(previews.viewer.status().light, viewer::Light::Failed(_))
    });
}
