use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use rune::{Key, Runtime};

use crate::state::State;
use crate::tests::{app, click, press, runtime, settle, wait};

fn shown(rt: &Runtime<State>, role: &str, name: &str) -> bool {
    !rt.find_all_by_role(role, name).is_empty()
}

#[test]
fn the_credit_and_the_licences_can_be_read_in_the_app() {
    let mut rt = app();
    click(&mut rt, "About Yoink");
    assert!(shown(&rt, "dialog", "Yoink"));
    assert!(shown(&rt, "link", "https://mihajlociric.com"));
    click(&mut rt, "Licence");
    assert!(shown(&rt, "dialog", "Licence"));
    click(&mut rt, "Back");
    click(&mut rt, "Third-party notices");
    assert!(shown(&rt, "dialog", "Third-party notices"));
    press(&mut rt, Key::Escape);
    assert!(rt.state.about.is_none());
}

#[test]
fn agents_can_be_allowed_and_their_tag_is_there_after_a_restart() {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/ui-test-agent")
        .join(std::process::id().to_string());
    let _ = fs::remove_dir_all(&base);
    let assets = base.join("assets");
    fs::create_dir_all(&assets).unwrap();
    fs::write(assets.join("rock.png"), "x").unwrap();
    let data = base.join("data");
    fs::create_dir_all(&data).unwrap();
    let root = assets.to_string_lossy().replace('/', "\\");

    let mut state = State::default();
    state.open(data.clone(), Arc::new(|| {}));
    let mut rt = runtime(state);
    wait(&mut rt, "load", |s| s.loaded);
    rt.update(|s, _| s.add_folders(vec![PathBuf::from(&root)]));
    wait(&mut rt, "scan", |s| s.hits.len() == 1);
    assert!(!data.join("agent.json").exists());
    click(&mut rt, "About Yoink");
    rt.click_by_role("checkbox", "Let coding agents make changes");
    settle(&mut rt);
    assert!(rt.state.settings.agents_on);
    assert!(data.join("agent.json").is_file());
    let file = rt.state.lib.files[0].path.clone();
    yoink::tools::app_request(
        &data,
        serde_json::json!({"action": "tag", "name": "prop", "files": [file]}),
    )
    .unwrap();
    wait(&mut rt, "tag in the open window", |s| {
        s.lists
            .tags
            .iter()
            .any(|t| t.name == "prop" && t.files.contains(&file))
    });
    drop(rt);

    let mut state = State::default();
    state.open(data.clone(), Arc::new(|| {}));
    let mut rt = runtime(state);
    wait(&mut rt, "reload", |s| {
        s.loaded && s.lists.tags.iter().any(|t| t.name == "prop")
    });
    assert!(rt.state.settings.agents_on);
    assert!(data.join("agent.json").is_file());
    drop(rt);
    assert!(!data.join("agent.json").exists());
    let _ = fs::remove_dir_all(base);
}

#[test]
fn a_move_is_tried_first_then_tags_follow_and_undo_puts_it_back() {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/ui-test-move")
        .join(std::process::id().to_string());
    let _ = fs::remove_dir_all(&base);
    let assets = base.join("assets");
    let props = assets.join("Props");
    fs::create_dir_all(&props).unwrap();
    fs::write(props.join("barrel.obj"), "v 0 0 0\n").unwrap();
    fs::write(props.join("wood.png"), "x").unwrap();
    let data = base.join("data");
    fs::create_dir_all(&data).unwrap();
    let root = assets.to_string_lossy().replace('/', "\\");

    let mut state = State::default();
    state.open(data.clone(), Arc::new(|| {}));
    let mut rt = runtime(state);
    wait(&mut rt, "load", |s| s.loaded);
    rt.update(|s, _| s.add_folders(vec![PathBuf::from(&root)]));
    wait(&mut rt, "scan", |s| s.hits.len() == 2);
    rt.update(|s, _| s.toggle_agents_setting());
    settle(&mut rt);
    let old_objs: Vec<String> = rt.state.lib.files.iter().map(|f| f.path.clone()).collect();
    let obj = old_objs
        .iter()
        .find(|p| p.ends_with("barrel.obj"))
        .unwrap()
        .clone();
    let png = old_objs
        .iter()
        .find(|p| p.ends_with("wood.png"))
        .unwrap()
        .clone();
    yoink::tools::app_request(
        &data,
        serde_json::json!({"action": "tag", "name": "prop", "files": [obj]}),
    )
    .unwrap();
    wait(&mut rt, "tagged", |s| {
        s.lists
            .tags
            .iter()
            .any(|t| t.name == "prop" && t.files.contains(&obj))
    });

    let sorted = props
        .join("Models")
        .join("barrel.obj")
        .to_string_lossy()
        .replace('/', "\\");
    let sorted_tex = props
        .join("Textures")
        .join("wood.png")
        .to_string_lossy()
        .replace('/', "\\");
    let moves = vec![
        (obj.clone(), sorted.clone()),
        (png.clone(), sorted_tex.clone()),
    ];
    let trial = yoink::tools::move_files(&data, moves.clone(), None).unwrap();
    assert_eq!(trial["dry_run"], true);
    assert_eq!(trial["ready"], true, "{trial}");
    let code = trial["code"].as_str().unwrap().to_owned();
    assert!(PathBuf::from(&obj).is_file(), "trial must change nothing");

    assert!(yoink::tools::move_files(&data, moves.clone(), Some("wrong".into())).is_err());
    let done = yoink::tools::move_files(&data, moves, Some(code)).unwrap();
    assert_eq!(done["dry_run"], false);
    assert!(PathBuf::from(&sorted).is_file());
    assert!(!PathBuf::from(&obj).exists());
    wait(&mut rt, "moved in the open window", |s| {
        s.lists
            .tags
            .iter()
            .any(|t| t.name == "prop" && t.files.contains(&sorted))
            && s.lib.files.iter().any(|f| f.path == sorted)
    });

    let undone = yoink::tools::undo(&data, None).unwrap();
    assert_eq!(undone["restored"], 2);
    assert!(PathBuf::from(&obj).is_file());
    assert!(!PathBuf::from(&sorted).exists());
    wait(&mut rt, "undo in the open window", |s| {
        s.lists
            .tags
            .iter()
            .any(|t| t.name == "prop" && t.files.contains(&obj))
            && s.lib.files.iter().any(|f| f.path == obj)
    });
    let import = assets.join("Import").to_string_lossy().replace('/', "\\");
    yoink::tools::app_request(
        &data,
        serde_json::json!({"action": "copy", "files": [obj], "to": import}),
    )
    .unwrap();
    assert!(PathBuf::from(&import).join("barrel.obj").is_file());
    wait(&mut rt, "copied file indexed", |s| {
        s.lib.files.iter().any(|f| f.path.starts_with(&import))
    });
    drop(rt);
    let _ = fs::remove_dir_all(base);
}
