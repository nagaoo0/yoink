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
fn a_newer_version_is_told_and_the_daily_check_can_be_turned_off() {
    let mut state = State::default();
    crate::update::notice_scene(&mut state);
    let mut rt = runtime(state);
    assert!(shown(&rt, "button", "Update and restart"));
    assert!(shown(&rt, "button", "What's new"));
    click(&mut rt, "Later");
    assert!(rt.find("update-notice").is_none());

    click(&mut rt, "About Yoink");
    assert!(shown(&rt, "button", "Check for updates"));
    assert!(shown(&rt, "text", "Yoink 0.2.0 is available"));
    rt.click_by_role("checkbox", "Look for updates once a day");
    settle(&mut rt);
    assert!(rt.state.settings.update_check_off);

    // nothing to install it with, so only the news
    rt.update(|s, _| {
        s.about = None;
        s.update = Default::default();
        crate::update::notice_scene(s);
        s.update.installed = false;
    });
    settle(&mut rt);
    assert!(shown(&rt, "button", "What's new"));
    assert!(!shown(&rt, "button", "Update and restart"));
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

    let last = yoink::moves::load_log(&data).unwrap().last().unwrap().id;
    let undone = yoink::tools::undo(&data, Some(last)).unwrap();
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

#[test]
fn queued_files_wait_for_the_user_and_keep_leaves_the_file_alone() {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/ui-test-queue")
        .join(std::process::id().to_string());
    let _ = fs::remove_dir_all(&base);
    let assets = base.join("assets");
    fs::create_dir_all(&assets).unwrap();
    fs::write(assets.join("wood.png"), "x").unwrap();
    fs::write(
        assets.join("chair.gltf"),
        r#"{"asset":{"version":"2.0"},"images":[{"uri":"wood.png"}]}"#,
    )
    .unwrap();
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
    let wood = rt
        .state
        .lib
        .files
        .iter()
        .find(|f| f.name() == "wood.png")
        .unwrap()
        .path
        .clone();
    assert!(rt.find("queued-heading").is_none());

    let answer =
        yoink::tools::queue_delete(&data, vec![wood.clone()], Some("unused copy".into()), false)
            .unwrap();
    assert_eq!(answer["queued"], 1);
    assert!(PathBuf::from(&wood).is_file());
    wait(&mut rt, "queued in the sidebar", |s| {
        s.lists.queued.len() == 1
            && s.lists.queued[0].reason == "unused copy"
            && s.lists.queued[0]
                .used_by
                .iter()
                .any(|p| p.ends_with("chair.gltf"))
            && s.lists.queued[0].size == 1
    });
    settle(&mut rt);
    assert!(rt.find("queued-heading").is_some());
    rt.click("queued-heading");
    settle(&mut rt);
    assert!(rt.find("queued-dialog").is_some());
    rt.click("queued-keep-0");
    settle(&mut rt);
    wait(&mut rt, "kept", |s| s.lists.queued.is_empty());
    assert!(PathBuf::from(&wood).is_file());

    // an agent cannot delete through the listener; unknown actions are refused
    let refused = yoink::tools::app_call(
        &data,
        serde_json::json!({"action": "delete", "files": [wood]}),
    );
    assert!(refused.is_err());
    drop(rt);
    let _ = fs::remove_dir_all(base);
}

#[test]
fn a_queued_folder_says_what_goes_and_keeps_to_the_size_limit() {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/ui-test-queue-folder")
        .join(std::process::id().to_string());
    let _ = fs::remove_dir_all(&base);
    let kit = base.join("assets").join("Kit");
    fs::create_dir_all(&kit).unwrap();
    fs::write(kit.join("a.png"), "x").unwrap();
    // hidden files are not indexed, the delete takes them all the same
    fs::write(kit.join("._big"), vec![0; 2 << 20]).unwrap();
    let data = base.join("data");
    fs::create_dir_all(&data).unwrap();
    let root = base.join("assets").to_string_lossy().replace('/', "\\");

    let mut state = State::default();
    state.open(data.clone(), Arc::new(|| {}));
    let mut rt = runtime(state);
    wait(&mut rt, "load", |s| s.loaded);
    rt.update(|s, _| s.add_folders(vec![PathBuf::from(&root)]));
    wait(&mut rt, "scan", |s| s.hits.len() == 1);
    rt.update(|s, _| s.toggle_agents_setting());
    settle(&mut rt);
    let folder = format!(r"{root}\Kit");
    yoink::tools::queue_delete(&data, vec![folder.clone()], Some("old kit".into()), false).unwrap();
    wait(&mut rt, "queued", |s| s.lists.queued.len() == 1);
    settle(&mut rt);
    rt.click("queued-heading");
    settle(&mut rt);
    assert!(shown(
        &rt,
        "text",
        "Delete recycles everything in this folder, including files Yoink doesn't list."
    ));
    // a file added to the folder between the two presses
    rt.click("queued-delete-0");
    settle(&mut rt);
    fs::write(PathBuf::from(&folder).join("new.png"), "x").unwrap();
    wait(&mut rt, "new file", |s| {
        s.lib.files.iter().any(|f| f.path.ends_with("new.png"))
    });
    settle(&mut rt);
    assert!(rt.find("queued-real-0").is_none(), "still armed");

    rt.update(|s, _| s.settings.max_delete_mb = 1);
    rt.click("queued-delete-0");
    settle(&mut rt);
    rt.click("queued-real-0");
    settle(&mut rt);
    let error = rt.state.error.clone().unwrap_or_default();
    assert!(error.contains("delete limit"), "{error}");
    assert!(PathBuf::from(&folder).is_dir());
    rt.click("queued-keep-0");
    wait(&mut rt, "kept", |s| s.lists.queued.is_empty());
    drop(rt);
    let _ = fs::remove_dir_all(base);
}

#[test]
fn a_double_click_on_delete_deletes_nothing() {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/ui-test-double-click")
        .join(std::process::id().to_string());
    let _ = fs::remove_dir_all(&base);
    let assets = base.join("assets");
    fs::create_dir_all(&assets).unwrap();
    fs::write(assets.join("a.png"), "x").unwrap();
    fs::write(assets.join("b.png"), "x").unwrap();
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
    let queue = |name: &str| {
        let file = format!(r"{root}\{name}");
        yoink::tools::queue_delete(&data, vec![file], Some("old".into()), false).unwrap();
    };
    queue("b.png");
    wait(&mut rt, "queued", |s| s.lists.queued.len() == 1);
    settle(&mut rt);
    rt.click("queued-heading");
    settle(&mut rt);

    let delete = rt.find("queued-delete-0").unwrap();
    rt.click("queued-delete-0");
    settle(&mut rt);
    assert_eq!(rt.find("queued-delete-0").unwrap(), delete, "Cancel moved");
    rt.click("queued-delete-0");
    settle(&mut rt);
    assert!(rt.state.armed_delete.is_none());

    // a row that sorts first arrives between the two presses
    rt.click("queued-delete-0");
    settle(&mut rt);
    queue("a.png");
    wait(&mut rt, "second row", |s| s.lists.queued.len() == 2);
    settle(&mut rt);
    assert!(rt.find("queued-real-0").is_none() && rt.find("queued-real-1").is_none());
    rt.click("queued-delete-0");
    settle(&mut rt);
    assert!(assets.join("a.png").is_file() && assets.join("b.png").is_file());
    rt.click("queued-close");
    settle(&mut rt);
    assert!(rt.state.armed_delete.is_none());

    // the file changes between the two presses, its row stays where it is
    rt.click("queued-heading");
    settle(&mut rt);
    rt.click("queued-delete-0");
    settle(&mut rt);
    assert!(rt.find("queued-real-0").is_some());
    let first = rt.state.lists.queued[0].path.clone();
    fs::write(&first, "changed").unwrap();
    wait(&mut rt, "change", |s| {
        s.lib.files.iter().any(|f| f.path == first && f.size == 7)
    });
    settle(&mut rt);
    assert!(rt.find("queued-real-0").is_none() && rt.find("queued-delete-0").is_some());
    drop(rt);
    let _ = fs::remove_dir_all(base);
}
