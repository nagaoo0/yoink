//! export presets from the editor to the job they hand over: nothing is converted

use std::path::PathBuf;
use std::sync::mpsc::Receiver;

use rune::{Key, Runtime, TextEdit};
use yoink::export::{App, Format, Preset, Sending, Turn};

use crate::exporting::{BLENDER, FOLDER, Job, UNREAL};
use crate::settings::Settings;
use crate::state::State;
use crate::tests::{app, click, pick, press, settle};

fn preset(name: &str, target: &str) -> Preset {
    Preset {
        name: name.into(),
        target: target.into(),
        ..Preset::default()
    }
}

// two files selected, blender installed, and these presets
fn selected(presets: Vec<Preset>) -> (Runtime<State>, Receiver<Job>) {
    let mut rt = app();
    let (jobs, _) = rt.state.exporting.capture();
    rt.state.exporting.blenders = vec!["blender.exe".into()];
    rt.state.settings.presets = presets;
    click(&mut rt, "knight_armor.obj");
    pick(&mut rt, "moss.mat", true, false);
    (rt, jobs)
}

// the next export, past the lookups for blender and the others
fn job(jobs: &Receiver<Job>) -> Option<Job> {
    jobs.try_iter()
        .find(|j| !matches!(j, Job::Blenders | Job::Apps))
}

fn files(rt: &Runtime<State>) -> Vec<PathBuf> {
    let paths = rt.state.selection.paths().into_iter();
    paths.map(Into::into).collect()
}

fn menu(rt: &mut Runtime<State>, item: &str) {
    click(rt, "Choose where to export");
    rt.click(item);
    settle(rt);
}

fn choose(rt: &mut Runtime<State>, name: &str) {
    rt.click_by_role("radio", name);
    settle(rt);
}

fn error(rt: &Runtime<State>) -> &str {
    let editing = rt.state.exporting.editing.as_ref().expect("still open");
    editing.error.as_deref().unwrap_or_default()
}

fn set(rt: &mut Runtime<State>, name: &str, scale: &str) {
    let editing = rt.state.exporting.editing.as_mut().unwrap();
    editing.name = TextEdit::new(name);
    editing.scale = TextEdit::new(scale);
    settle(rt);
}

#[test]
fn the_dialog_saves_what_was_chosen() {
    let (mut rt, jobs) = selected(Vec::new());
    menu(&mut rt, "new-preset");
    // the window behind takes no keys
    press(&mut rt, Key::Command('e'));
    assert_eq!(job(&jobs), None);

    set(&mut rt, " Props ", "0,5");
    choose(&mut rt, "Send to Unreal Engine");
    choose(&mut rt, "Largest texture side 2048");
    choose(&mut rt, "Texture format TGA");
    choose(&mut rt, "Turn Y up to Z up");
    click(&mut rt, "Save");
    let saved = Preset {
        side: 2048,
        format: Some(Format::Tga),
        scale: 0.5,
        turn: Turn::YToZ,
        ..preset("Props", UNREAL)
    };
    assert_eq!(rt.state.settings.presets, [saved]);
    assert!(rt.state.exporting.editing.is_none());
    assert_eq!(rt.state.settings.target, "Props");
    assert!(rt.find_by_role("button", "Export 2 with Props").is_ok());

    menu(&mut rt, "new-preset");
    press(&mut rt, Key::Escape);
    settle(&mut rt);
    assert!(rt.state.exporting.editing.is_none());
}

#[test]
fn a_taken_name_or_a_bad_scale_is_refused() {
    let (mut rt, _jobs) = selected(vec![preset("Props", UNREAL)]);
    menu(&mut rt, "new-preset");
    click(&mut rt, "Save");
    assert_eq!(error(&rt), "Give the preset a name.");
    for name in ["props", "BLENDER", "copy to folder", "Maya"] {
        set(&mut rt, name, "1");
        click(&mut rt, "Save");
        assert!(error(&rt).contains("is taken"), "{name}");
    }
    for scale in ["0", "-1", "inf", "big", ""] {
        set(&mut rt, "Small", scale);
        click(&mut rt, "Save");
        assert_eq!(error(&rt), "Scale must be a number above 0.", "{scale}");
    }
    set(&mut rt, "Small", "1");
    choose(&mut rt, "Send to Folder");
    click(&mut rt, "Save");
    assert_eq!(error(&rt), "Choose a folder.");
    assert_eq!(rt.state.settings.presets.len(), 1);

    // a program cannot take the name of a preset either
    rt.update(|s, _| s.add_program(r"C:\a\Props.exe".into()));
    assert_eq!(rt.state.settings.programs[0].name, "Props 2");
}

#[test]
fn presets_lead_the_menu_and_send_their_job() {
    let gone = preset("For Maya", "Maya");
    let folder = Preset {
        folder: r"E:\Out".into(),
        ..preset("Delivery", FOLDER)
    };
    let blender = preset("Small", BLENDER);
    let houdini = preset("Sim", "Houdini");
    let all = vec![gone, blender.clone(), houdini.clone(), folder.clone()];
    let (mut rt, jobs) = selected(all);
    rt.state.exporting.apps = vec![App::Houdini];

    click(&mut rt, "Choose where to export");
    assert!(rt.find("to-preset-0").is_none() && rt.find("to-preset-3").is_some());
    let mut focused = String::new();
    rt.update(|_, tx| focused = tx.focused().unwrap_or_default().to_owned());
    assert_eq!(focused, "to-preset-1");
    press(&mut rt, Key::Escape);

    menu(&mut rt, "to-preset-1");
    let sending = Sending {
        preset: Some(blender),
        ..files(&rt).into()
    };
    assert_eq!(job(&jobs), Some(Job::Blender(sending)));
    assert_eq!(rt.state.settings.target, "Small");

    rt.state.exporting.busy = None;
    menu(&mut rt, "to-preset-2");
    let sent = Job::App(App::Houdini, files(&rt), Some(houdini));
    assert_eq!(job(&jobs), Some(sent));

    // no folder dialog for a preset
    rt.state.exporting.busy = None;
    menu(&mut rt, "to-preset-3");
    let copy = Job::Copy {
        folder: folder.folder.clone(),
        files: files(&rt),
        how: None,
        roots: vec![r"D:\Library".into()],
        preset: Some(folder),
        made: None,
    };
    assert_eq!(job(&jobs), Some(copy));
}

#[test]
fn the_last_preset_is_remembered_while_its_program_is_there() {
    let (mut rt, jobs) = selected(vec![preset("Sim", "Houdini")]);
    rt.state.exporting.apps = vec![App::Houdini];
    rt.state.settings.target = "Sim".into();
    settle(&mut rt);
    assert!(rt.find_by_role("button", "Export 2 with Sim").is_ok());

    // houdini is gone: as if houdini itself had been used
    rt.state.exporting.apps.clear();
    settle(&mut rt);
    assert!(rt.find_by_role("button", "Export 2 to Blender").is_ok());

    // nothing it takes: a copy
    rt.state.exporting.apps = vec![App::Houdini];
    click(&mut rt, "moss.mat");
    assert!(rt.find_by_role("button", "Copy to folder").is_ok());
    assert_eq!(job(&jobs), None);
}

#[test]
fn a_preset_is_renamed_and_deleted_from_the_menu() {
    let (mut rt, _jobs) = selected(vec![preset("Props", UNREAL)]);
    let edit = |rt: &mut Runtime<State>, name: &str| {
        menu(rt, "edit-preset");
        rt.click_by_role("menuitem", &format!("Edit {name}"));
        settle(rt);
    };
    edit(&mut rt, "Props");
    set(&mut rt, "Props", "100");
    click(&mut rt, "Save");
    assert_eq!(rt.state.settings.presets[0].scale, 100.0);

    edit(&mut rt, "Props");
    set(&mut rt, "Game", "100");
    click(&mut rt, "Save");
    assert_eq!(rt.state.settings.target, "Game");

    edit(&mut rt, "Game");
    click(&mut rt, "Delete");
    assert!(rt.state.settings.presets.is_empty());
    assert_eq!(rt.state.settings.target, "");
}

#[test]
fn a_folder_that_is_gone_is_said_before_anything_is_made() {
    let done = crate::exporting::perform(Job::Copy {
        folder: r"E:\no\such\folder".into(),
        files: Vec::new(),
        how: None,
        roots: Vec::new(),
        preset: Some(preset("Delivery", FOLDER)),
        made: None,
    });
    assert!(matches!(done, crate::exporting::Done::Sent(Err(e)) if e.contains("is gone")));
}

#[test]
fn settings_from_before_presets_load() {
    let old: Settings = serde_json::from_str(r#"{"target":"Blender"}"#).unwrap();
    assert!(old.presets.is_empty() && old.target == "Blender");
}

// the real thing, in a folder of its own
#[test]
fn a_taken_name_waits_with_the_changed_copy_and_cancel_drops_it() {
    use crate::exporting::{Done, perform};
    use yoink::export::OnConflict;
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/preset-test")
        .join(std::process::id().to_string());
    let out = base.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let model = base.join("a.obj");
    std::fs::write(&model, "v 1 2 3\n").unwrap();
    std::fs::write(base.join("b.ply"), "ply").unwrap();
    std::fs::write(out.join("a.obj"), "old").unwrap();
    let job = |files, how, made| Job::Copy {
        folder: out.clone(),
        files,
        how,
        roots: Vec::new(),
        preset: Some(Preset {
            scale: 2.0,
            ..preset("Delivery", FOLDER)
        }),
        made,
    };
    let ask = || match perform(job(vec![model.clone(), base.join("b.ply")], None, None)) {
        Done::Conflicts(_, files, 1, made) => (files, made),
        other => panic!("{other:?}"),
    };
    let (files, made) = ask();
    assert!(files[0].is_file());
    drop(made);
    assert!(!files[0].exists());

    let (files, made) = ask();
    let done = perform(job(files.clone(), Some(OnConflict::Replace), made));
    let Done::Sent(Ok(said)) = done else {
        panic!("{done:?}")
    };
    assert!(
        said.contains("2 files copied") && said.contains("Left as is: b.ply"),
        "{said}"
    );
    assert_eq!(
        std::fs::read_to_string(out.join("a.obj")).unwrap(),
        "v 2 4 6\n"
    );
    assert_eq!(std::fs::read_to_string(&model).unwrap(), "v 1 2 3\n");
    assert!(!files[0].exists());
    std::fs::remove_dir_all(base).unwrap();
}
