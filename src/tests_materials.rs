//! the materials in the details and the sphere window, up to the job handed over

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::thread::sleep;
use std::time::{Duration, Instant};

use rune::{Key, Runtime};
use yoink::export::Sending;
use yoink::indexer::Update;
use yoink::library::{File, Library};
use yoink::materials::{self, Material};
use yoink::viewer;

use crate::demo;
use crate::exporting::Job;
use crate::state::State;
use crate::tests::{app, click, pick, press, runtime, selected, settle};

const COLOR: &str = "knight_albedo_4k.png";

// no program to start, so the sphere says it cannot and nothing runs
fn silent(rt: &mut Runtime<State>) {
    rt.state.materials.exe = Some("no such program".into());
}

fn knight() -> Runtime<State> {
    let mut rt = app();
    silent(&mut rt);
    click(&mut rt, COLOR);
    rt
}

fn library(names: &[&str]) -> Runtime<State> {
    let mut state = State::default();
    let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
    demo::load(&mut state, &names);
    let mut rt = runtime(state);
    silent(&mut rt);
    rt
}

fn shown(rt: &Runtime<State>, name: &str) -> bool {
    rt.find_by_role("button", name).is_ok()
}

fn job(jobs: &Receiver<Job>) -> Option<Job> {
    jobs.try_iter().find(|j| *j != Job::Blenders)
}

fn found(rt: &Runtime<State>) -> Vec<Material> {
    let picked: Vec<Arc<File>> = rt.state.selection.iter().cloned().collect();
    materials::for_files(&rt.state.lib, &picked)
}

fn window(rt: &Runtime<State>) -> Option<&Material> {
    rt.state.materials.window.as_ref().map(|w| &w.material)
}

#[test]
fn one_map_shows_the_material_of_its_folder() {
    let rt = knight();
    assert!(shown(&rt, "knight: Colour, normal"));
    assert!(shown(&rt, "Send material to Unreal"));
    // no blender found, so nothing to send there
    assert!(!shown(&rt, "Send material to Blender"));
}

#[test]
fn a_lone_texture_shows_none() {
    let mut rt = library(&["wall_color.png", "photo.png"]);
    click(&mut rt, "photo.png");
    assert!(rt.find("materials").is_none());
    click(&mut rt, "wall_color.png");
    assert!(rt.find("materials").is_none());
}

#[test]
fn the_window_switches_the_normal_map_and_sends_the_choice() {
    let mut rt = knight();
    let (jobs, _answers) = rt.state.exporting.capture();
    rt.state.exporting.blenders = vec!["blender.exe".into()];
    settle(&mut rt);
    click(&mut rt, "knight: Colour, normal");
    assert!(!window(&rt).unwrap().directx);
    assert_eq!(rt.find_all_by_role("dialog", "knight").len(), 1);

    rt.click_by_role("radio", "DirectX");
    settle(&mut rt);
    let chosen = window(&rt).unwrap().clone();
    assert!(chosen.directx);
    let dialog = "material-dialog";
    rt.click_by_role_in(dialog, "button", "Send material to Blender");
    settle(&mut rt);
    let sending = Sending {
        materials: vec![chosen],
        ..Sending::default()
    };
    assert_eq!(job(&jobs), Some(Job::Blender(sending)));
    assert!(window(&rt).is_none());

    // the choice is not kept
    click(&mut rt, "knight: Colour, normal");
    assert!(!window(&rt).unwrap().directx);
}

#[test]
fn keys_stay_in_the_window_and_escape_closes_it() {
    let mut rt = knight();
    click(&mut rt, "knight: Colour, normal");
    press(&mut rt, Key::Down);
    press(&mut rt, Key::Right);
    press(&mut rt, Key::Command('a'));
    settle(&mut rt);
    assert_eq!(selected(&rt), [COLOR]);
    assert!(window(&rt).is_some());
    press(&mut rt, Key::Escape);
    settle(&mut rt);
    assert!(window(&rt).is_none());
    assert_eq!(selected(&rt), [COLOR]);
}

#[test]
fn two_sets_are_sent_together() {
    let mut rt = library(&[
        "oak_diff.jpg",
        "oak_rough.jpg",
        "pine_diff.jpg",
        "pine_nor_gl.jpg",
        "pine_arm.jpg",
    ]);
    let (jobs, _answers) = rt.state.exporting.capture();
    rt.state.exporting.blenders = vec!["blender.exe".into()];
    click(&mut rt, "oak_diff.jpg");
    for name in [
        "oak_rough.jpg",
        "pine_diff.jpg",
        "pine_nor_gl.jpg",
        "pine_arm.jpg",
    ] {
        pick(&mut rt, name, true, false);
    }
    settle(&mut rt);
    assert!(shown(&rt, "oak: Colour, roughness"));
    assert!(shown(
        &rt,
        "pine: Colour, normal, occlusion + roughness + metal"
    ));
    let materials = found(&rt);
    click(&mut rt, "Send 2 materials to Blender");
    let sending = Sending {
        materials,
        ..Sending::default()
    };
    assert_eq!(job(&jobs), Some(Job::Blender(sending)));
}

#[test]
fn only_eight_rows_show() {
    let names: Vec<String> = (10..20)
        .flat_map(|i| [format!("set{i}x_color.png"), format!("set{i}x_normal.png")])
        .collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut rt = library(&names);
    click(&mut rt, names[0]);
    press(&mut rt, Key::Command('a'));
    settle(&mut rt);
    assert!(rt.find("material-7").is_some() && rt.find("material-8").is_none());
    assert!(rt.find("more-materials").is_some());
    assert!(shown(&rt, "Send 10 materials to Unreal"));
}

// the real worker draws it, built next to the test
#[test]
fn the_sphere_is_drawn() {
    let dir = std::env::temp_dir().join(format!("yoink-sphere-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let files = ["brick_color.png", "brick_normal.png"].map(|name| {
        let path = dir.join(name);
        image::RgbImage::from_pixel(8, 8, image::Rgb([128, 128, 255]))
            .save(&path)
            .unwrap();
        Arc::new(File::new(path.to_string_lossy().into_owned(), 100, 0))
    });
    let mut state = State::default();
    let root = dir.to_string_lossy().into_owned();
    state.apply(Update::Library(Arc::new(Library::new(
        vec![root],
        files.to_vec(),
    ))));
    state.show(state.lib.search(&state.wanted()));
    let exe = std::env::current_exe().unwrap();
    let exe: PathBuf = exe.parent().unwrap().with_file_name("yoink.exe");
    assert!(exe.exists(), "cargo build first: {}", exe.display());
    state.materials.exe = Some(exe);
    let mut rt = runtime(state);
    click(&mut rt, "brick_color.png");
    click(&mut rt, "brick: Colour, normal");

    let ready = |rt: &mut Runtime<State>| {
        let start = Instant::now();
        loop {
            settle(rt);
            let status = rt.state.materials.window.as_ref().unwrap().viewer.status();
            match status.state {
                viewer::State::Ready => return status.stats,
                viewer::State::Loading if start.elapsed() < Duration::from_secs(30) => {
                    sleep(Duration::from_millis(5))
                }
                state => panic!("{state:?}"),
            }
        }
    };
    assert_eq!(ready(&mut rt), [("maps".to_owned(), 2)]);
    rt.click_by_role("radio", "DirectX");
    settle(&mut rt);
    ready(&mut rt);
    press(&mut rt, Key::Escape);
    settle(&mut rt);
    assert!(window(&rt).is_none());
    std::fs::remove_dir_all(dir).unwrap();
}
