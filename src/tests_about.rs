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
