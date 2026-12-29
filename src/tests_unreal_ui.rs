use rune::{Key, Runtime};

use crate::exporting::Job;
use crate::state::State;
use crate::tests::{click, names, pick, press, runtime, settle, type_text};
use crate::unreal_info;

fn project() -> Runtime<State> {
    let mut state = State::default();
    unreal_info::scene(&mut state);
    state.selection.clear();
    let mut rt = runtime(state);
    settle(&mut rt);
    rt
}

#[test]
fn packages_filter_by_what_they_hold_and_stay_engine_files() {
    let mut rt = project();
    let count = |rt: &Runtime<State>, chip: usize| {
        let kinds = crate::state::CHIPS[chip].1;
        kinds.iter().filter_map(|k| rt.state.counts.get(k)).sum()
    };
    let (models, textures, engine): (usize, usize, usize) =
        (count(&rt, 0), count(&rt, 1), count(&rt, 5));
    assert_eq!((models, textures, engine), (1, 2, 6));
    rt.state.toggle_chip(1);
    settle(&mut rt);
    assert_eq!(names(&rt), ["T_Rock_D.uasset", "T_Rock_N.uasset"]);
    rt.state.toggle_chip(1);
    rt.state.toggle_chip(5);
    settle(&mut rt);
    assert_eq!(names(&rt).len(), 6);
}

#[test]
fn the_class_is_searched() {
    for (words, found) in [
        ("static mesh", "SM_Rock.uasset"),
        ("blueprint", "BP_Door.uasset"),
        ("level", "Demo.umap"),
    ] {
        let mut rt = project();
        press(&mut rt, Key::Command('f'));
        type_text(&mut rt, words);
        assert_eq!(names(&rt), [found], "{words}");
    }
}

#[test]
fn details_name_the_class_and_the_files_it_needs() {
    let mut rt = project();
    click(&mut rt, "SM_Rock.uasset");
    let file = rt.state.selection.single().unwrap().clone();
    let facts = unreal_info::facts(&rt.state, &file);
    assert_eq!(facts[0], ("Class", "Static Mesh".to_owned()));
    assert_eq!(facts[1], ("Engine", "5.3".to_owned()));
    assert!(
        rt.find("linked-D:\\Library\\Cliffs\\Content\\Materials\\M_Rock.uasset")
            .is_some()
    );
    assert!(rt.find("gone-T_Rock_H").is_some());
}

#[test]
fn packages_are_not_offered_as_an_import() {
    let mut rt = project();
    let (jobs, _answers) = rt.state.exporting.capture();
    rt.state.exporting.blenders = vec![r"C:\Blender 5.2\blender.exe".into()];
    rt.state.settings.target = "Unreal Engine".into();
    click(&mut rt, "SM_Rock.uasset");
    assert!(unreal_info::export_note(&rt.state).is_some());
    assert_eq!(
        rt.state.last_target(),
        Some(crate::exporting::Target::Folder)
    );
    rt.click("export-targets");
    settle(&mut rt);
    assert!(rt.find("to-folder").is_some());
    assert!(rt.find("to-unreal").is_none());
    assert!(rt.find("to-blender").is_none());
    assert!(
        jobs.try_iter()
            .all(|j| matches!(j, Job::Blenders | Job::Apps))
    );
    press(&mut rt, Key::Escape);
    pick(&mut rt, "T_Rock_D.uasset", true, false);
    assert!(unreal_info::export_note(&rt.state).is_some());
}
