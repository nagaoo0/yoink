use std::sync::Arc;

use rune::Runtime;
use yoink::health::{Progress, Report};
use yoink::library::File;

use crate::health_view::Scope;
use crate::state::{Place, State, parent_folder};
use crate::tests::{app, click, names, pick, settle, wait};
use crate::tests_related::Window;

fn report(path: &str, triangles: u64, bare: u64, missing: &[&str]) -> Report {
    Report {
        file: Arc::new(File::new(path.to_owned(), 10, 1_790_000_000)),
        triangles: Some(triangles),
        bare,
        missing: missing.iter().map(|n| (*n).to_owned()).collect(),
        failed: None,
    }
}

fn unread(path: &str) -> Report {
    Report {
        triangles: None,
        failed: Some("broken".into()),
        ..report(path, 0, 0, &[])
    }
}

// one of each kind, out of order
fn reports() -> Vec<Report> {
    vec![
        report(r"D:\e.fbx", 2_000_000, 0, &[]),
        report(r"D:\a.fbx", 120_000, 0, &[]),
        report(r"D:\c.obj", 100, 12, &["wood.png"]),
        unread(r"D:\d.glb"),
        report(r"D:\b.fbx", 600_000, 0, &[]),
    ]
}

fn progress(found: Vec<Report>, checked: usize, finished: bool) -> Progress {
    Progress {
        found,
        checked,
        skipped: 0,
        finished,
    }
}

// the window as after a check that is fed by hand, as a demo cannot run one
fn fed(rt: &mut Runtime<State>, found: Vec<Report>, finished: bool) {
    rt.update(|s, _| {
        s.open_health();
        s.health.begin(10);
        s.health.take(progress(found, 10, finished));
    });
    settle(rt);
}

fn listed(rt: &Runtime<State>) -> Vec<&str> {
    let h = &rt.state.health;
    let shown = h.shown.iter().map(|&i| h.reports[i].file.name());
    shown.collect()
}

fn said(rt: &Runtime<State>, words: &str) -> bool {
    !rt.find_all_by_role("text", words).is_empty()
}

fn press(rt: &mut Runtime<State>, key: &str) {
    rt.click(key);
    settle(rt);
}

#[test]
fn health_filters_and_the_limit_decide_what_is_listed() {
    let mut rt = app();
    let rt = &mut rt;
    fed(rt, reports(), true);
    // a.fbx has nothing but triangles under the limit of 500k
    assert_eq!(listed(rt), ["b.fbx", "c.obj", "d.glb", "e.fbx"]);
    assert!(said(rt, "Checked 10 of 10 models. 4 with problems."));
    press(rt, "health-missing");
    assert_eq!(listed(rt), ["c.obj"]);
    press(rt, "health-uvs");
    assert_eq!(listed(rt), ["c.obj"]);
    press(rt, "health-unread");
    assert_eq!(listed(rt), ["d.glb"]);
    press(rt, "health-triangles");
    assert_eq!(listed(rt), ["e.fbx", "b.fbx"]);
    press(rt, "health-limit-100k");
    assert_eq!(listed(rt), ["e.fbx", "b.fbx", "a.fbx"]);
    press(rt, "health-limit-5M");
    assert!(listed(rt).is_empty());
    assert!(said(rt, "No models with this problem."));
    press(rt, "health-problems");
    assert_eq!(listed(rt), ["c.obj", "d.glb"]);
}

#[test]
fn health_keeps_the_chosen_row_as_results_arrive() {
    let mut rt = app();
    let rt = &mut rt;
    fed(rt, vec![report(r"D:\m.obj", 100, 100, &[])], false);
    press(rt, r"model-D:\m.obj");
    assert!(said(rt, "No triangle has UVs."));
    rt.update(|s, _| s.health.take(progress(reports(), 20, false)));
    settle(rt);
    let h = &rt.state.health;
    let chosen = h.at.map(|i| h.reports[i].file.name());
    assert_eq!(chosen, Some("m.obj"));
    assert!(said(rt, "No triangle has UVs."));
    // a filter that does not list it shows no detail, and it is back with the next
    press(rt, "health-unread");
    assert!(rt.state.health.at.is_none());
    press(rt, "health-uvs");
    assert!(rt.state.health.at.is_some());
}

#[test]
fn health_says_so_when_nothing_is_wrong() {
    let mut rt = app();
    let rt = &mut rt;
    fed(rt, vec![report(r"D:\a.fbx", 120_000, 0, &[])], true);
    assert!(said(rt, "No problems found."));
    assert!(listed(rt).is_empty());
    press(rt, "health-collect");
    assert!(rt.state.health.open);
}

#[test]
fn health_makes_a_collection_of_what_is_listed_and_shows_a_model() {
    let files = [("a.obj", "x"), ("sub\\b.obj", "x"), ("c.obj", "x")];
    let mut w = Window::open("health-collection", &files);
    let rt = &mut w.rt;
    let found = rt.state.lib.files.iter().map(|f| {
        let missing = if f.name() == "c.obj" {
            &[][..]
        } else {
            &["x.png"]
        };
        Report {
            file: f.clone(),
            ..report(&f.path, 10, 0, missing)
        }
    });
    let found: Vec<Report> = found.collect();
    let b = found.iter().find(|r| r.file.name() == "b.obj");
    let b = b.expect("indexed").file.path.clone();
    fed(rt, found, true);

    press(rt, &format!("model-{b}"));
    press(rt, "health-show");
    assert!(!rt.state.health.open);
    // as the index spells it
    let folder = parent_folder(&b).expect("in a folder");
    assert!(folder.ends_with(r"\sub"));
    assert!(rt.state.place == Place::Folder(folder));
    assert_eq!(rt.state.selection.paths(), [b]);

    press(rt, "check-models");
    press(rt, "health-collect");
    assert!(!rt.state.health.open);
    wait(rt, "collection", |s| !s.lists.collections.is_empty());
    assert_eq!(rt.state.lists.collections[0].files.len(), 2);
    w.close();
}

#[test]
fn health_checks_the_selection_if_several_models_are_selected() {
    let files = [("a.obj", "x"), ("b.obj", "x"), ("c.png", "x")];
    let mut w = Window::open("health-scope", &files);
    let rt = &mut w.rt;
    let reopen = |rt: &mut Runtime<State>| {
        press(rt, "health-close");
        press(rt, "check-models");
    };
    press(rt, "check-models");
    assert_eq!(rt.state.health.scope, Scope::Shown);
    assert!(rt.find("health-selected").is_none());
    click(rt, "Shown now (2)");
    click(rt, "All models (2)");
    assert_eq!(rt.state.health.scope, Scope::All);

    press(rt, "health-close");
    assert_eq!(names(rt), ["a.obj", "b.obj", "c.png"]);
    click(rt, "a.obj");
    pick(rt, "c.png", true, false);
    press(rt, "check-models");
    // one model among what is selected
    assert_eq!(rt.state.health.scope, Scope::Shown);
    assert!(rt.find("health-selected").is_some());
    press(rt, "health-close");
    pick(rt, "b.obj", true, false);
    press(rt, "check-models");
    assert_eq!(rt.state.health.scope, Scope::Selected);

    // a stopped check keeps its scope, so that Continue goes on with it
    press(rt, "health-all");
    rt.update(|s, _| {
        s.health.begin(2);
        s.stop_health();
    });
    reopen(rt);
    assert_eq!(rt.state.health.scope, Scope::All);
    assert!(rt.find_by_role("button", "Continue").is_ok());
    press(rt, "health-shown");
    assert!(rt.find_by_role("button", "Start").is_ok());
    w.close();
}

// needs the app built next to the test, which reads the models
#[test]
fn health_check_finds_an_obj_without_uvs_and_one_without_its_texture() {
    let corners = "v 0 0 0\nv 1 0 0\nv 0 1 0\n";
    let bare = format!("{corners}f 1 2 3\n");
    let chair =
        format!("mtllib chair.mtl\n{corners}vt 0 0\nvt 1 0\nvt 0 1\nusemtl m\nf 1/1 2/2 3/3\n");
    let files = [
        ("bare.obj", bare.as_str()),
        ("chair.obj", chair.as_str()),
        ("chair.mtl", "newmtl m\nmap_Kd gone.png\n"),
    ];
    let mut w = Window::open("health-check", &files);
    let rt = &mut w.rt;
    press(rt, "check-models");
    press(rt, "health-run");
    wait(rt, "checked", |s| s.health.finished);
    assert_eq!(listed(rt), ["bare.obj", "chair.obj"]);
    let [bare, chair] = &rt.state.health.reports[..] else {
        panic!("{:?}", rt.state.health.reports);
    };
    assert_eq!((bare.triangles, bare.bare), (Some(1), 1));
    assert!(bare.missing.is_empty());
    assert_eq!(chair.bare, 0);
    assert_eq!(chair.missing.len(), 1);
    assert!(chair.missing[0].ends_with("gone.png"));
    w.close();
}
