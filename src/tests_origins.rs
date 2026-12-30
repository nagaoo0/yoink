//! the licence and "sent to" parts of the details, the filter and what exports record.
//! a demo window has no index, so what it saves stays in its own lists

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};

use rune::{Env, Key, Runtime};
use yoink::export::{Editor, Preset, Program};
use yoink::indexer::{Lists, Update};
use yoink::materials::{Map, Material, Role};
use yoink::origins::{Origin, OriginFilter, Records, Sell};

use crate::exporting::{Done, Job, Target, arrived};
use crate::state::State;
use crate::tests::{click, names, pick, press, settle, type_text, wait};
use crate::tests_related::Window;
use crate::{demo, ui};

const KNIGHT: &str = r"D:\Library\Characters\Knight";
const UNSURE: &str = "Not known whether you can sell work made with this";

// tall, so that the whole of the details can be pressed
fn app() -> Runtime<State> {
    let mut state = State::default();
    demo::demo(&mut state);
    let mut rt = Runtime::new(state, ui::view, (1280.0, 1800.0), Env::new(true, 1.0));
    rt.on_key = Some(ui::on_key);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt
}

fn keep(rt: &mut Runtime<State>, change: impl FnOnce(&mut Records)) {
    let mut lists = Lists::clone(&rt.state.lists);
    change(Arc::make_mut(&mut lists.records));
    rt.update(|s, _| s.apply(Update::Lists(Arc::new(lists))));
    settle(rt);
}

fn origin(licence: &str, sell: Sell) -> Origin {
    Origin {
        source: String::new(),
        licence: licence.into(),
        sell,
    }
}

fn knight(name: &str) -> String {
    format!(r"{KNIGHT}\{name}")
}

fn says(rt: &mut Runtime<State>, words: &str) -> bool {
    !rt.find_all_by_role("text", words).is_empty()
}

#[test]
fn the_panel_says_what_holds() {
    let mut rt = app();
    click(&mut rt, "knight_armor.obj");
    assert!(says(&mut rt, UNSURE));
    assert!(rt.find_by_role("button", "Set licence").is_ok());

    keep(&mut rt, |r| {
        r.set_origin(KNIGHT, origin("CC BY", Sell::Credit));
    });
    let credit = "You can sell work made with this if you credit the author";
    assert!(says(&mut rt, credit) && says(&mut rt, "CC BY"));
    assert!(says(&mut rt, "Set for the folder Knight"));
    assert!(rt.find_by_role("button", "Change licence").is_ok());

    keep(&mut rt, |r| {
        let own = Origin {
            source: "https://example.com/a".into(),
            ..origin("Personal use only", Sell::No)
        };
        r.set_origin(&knight("knight_armor.obj"), own);
    });
    assert!(says(&mut rt, "Not for work you sell"));
    assert!(!says(&mut rt, "Set for the folder Knight"));
    assert!(rt.find("source-link").is_some());

    pick(&mut rt, "rig_test.blend", true, false);
    assert!(says(&mut rt, "These files differ"));
    assert!(rt.find("source-link").is_none());

    // two that get theirs from the same folder
    click(&mut rt, "rig_test.blend");
    pick(&mut rt, "knight_albedo_4k.png", true, false);
    assert!(says(&mut rt, credit) && says(&mut rt, "Set for the folder Knight"));

    // only an address is a link
    keep(&mut rt, |r| {
        let shop = Origin {
            source: "a shop".into(),
            ..origin("CC0", Sell::Yes)
        };
        r.set_origin(KNIGHT, shop);
    });
    assert!(says(&mut rt, "a shop") && rt.find("source-link").is_none());
}

#[test]
fn the_editor_starts_from_what_holds_and_offers_the_folders_above() {
    let mut rt = app();
    keep(&mut rt, |r| {
        r.set_origin(KNIGHT, origin("CC BY", Sell::Credit));
    });
    click(&mut rt, "knight_armor.obj");
    click(&mut rt, "Change licence");
    let editor = rt.state.licence_editor().unwrap();
    let above = [KNIGHT, r"D:\Library\Characters", r"D:\Library"];
    assert_eq!(editor.folders, above);
    assert_eq!((editor.place, editor.sell), (1, Sell::Credit));
    assert_eq!(rt.state.origin_view.licence.text, "CC BY");

    // another selection drops it, and coming back does not bring it back
    click(&mut rt, "moss.mat");
    assert!(rt.state.licence_editor().is_none());
    click(&mut rt, "knight_armor.obj");
    assert!(rt.state.licence_editor().is_none());

    pick(&mut rt, "mage_staff.glb", true, false);
    click(&mut rt, "Change licence");
    let editor = rt.state.licence_editor().unwrap();
    assert_eq!(editor.folders, above[1..]);
    assert_eq!(editor.place, 0);
    assert_eq!(rt.state.origin_view.licence.text, "");
    assert!(rt.find_by_role("button", "Use for: These 2 files").is_ok());

    rt.click("licence-source");
    press(&mut rt, Key::Escape);
    assert!(rt.state.licence_editor().is_none());
    assert_eq!(rt.state.selection.len(), 2);
    // and with no field focused
    click(&mut rt, "Change licence");
    rt.update(|s, _| s.escape());
    assert!(rt.state.licence_editor().is_none());
    assert_eq!(rt.state.selection.len(), 2);
}

#[test]
fn a_picked_licence_says_whether_it_sells_and_is_saved() {
    let mut rt = app();
    click(&mut rt, "knight_armor.obj");
    click(&mut rt, "Set licence");
    click(&mut rt, "Licence: Choose a licence");
    rt.click("licence-5");
    settle(&mut rt);
    assert_eq!(rt.state.origin_view.licence.text, "CC BY-NC");
    assert_eq!(rt.state.licence_editor().unwrap().sell, Sell::No);
    rt.click_by_role("radio", "Sell: With credit");
    settle(&mut rt);

    click(&mut rt, "Use for: This file");
    rt.click("use-for-1");
    settle(&mut rt);
    rt.click("licence-source");
    type_text(&mut rt, "a friend ");
    press(&mut rt, Key::Enter);
    settle(&mut rt);
    assert!(rt.state.licence_editor().is_none());
    let (at, saved) = rt.state.lists.records.origin(&knight("x")).unwrap();
    assert_eq!(at, KNIGHT);
    let wanted = Origin {
        source: "a friend".into(),
        ..origin("CC BY-NC", Sell::Credit)
    };
    assert_eq!(saved, &wanted);
}

#[test]
fn saving_for_a_folder_takes_the_place_of_the_files_own_entry() {
    let mut rt = app();
    let file = knight("knight_armor.obj");
    click(&mut rt, "knight_armor.obj");
    keep(&mut rt, |r| r.set_origin(&file, origin("CC0", Sell::Yes)));
    rt.update(|s, _| s.edit_licence());
    settle(&mut rt);
    click(&mut rt, "Licence: CC0");
    rt.click("licence-2");
    settle(&mut rt);
    click(&mut rt, "Use for: This file");
    rt.click("use-for-1");
    settle(&mut rt);
    click(&mut rt, "Save");
    let found = rt.state.lists.records.origin(&file);
    assert_eq!(found, Some((KNIGHT, &origin("CC BY", Sell::Credit))));
}

// a window with its indexer, a licence file on disk and the database
#[test]
fn a_licence_found_beside_a_file_is_used_and_kept() {
    let files = [
        (
            "pack/license.txt",
            "CC-BY-4.0\nsource: https://example.com/pack",
        ),
        ("pack/a.fbx", "x"),
    ];
    let mut w = Window::open("licence", &files);
    let rt = &mut w.rt;
    rt.state.preview_h = crate::theme::PREVIEW_MIN;
    click(rt, "a.fbx");
    wait(rt, "hint", |s| {
        let file = s.selection.single().unwrap();
        s.related.hint(file, &s.lib).is_some()
    });
    assert!(says(rt, "Found: CC BY, https://example.com/pack"));
    click(rt, "Use for folder pack");
    let file = rt.state.selection.paths().remove(0);
    wait(rt, "saved", |s| s.lists.records.sell(&file) == Sell::Credit);
    rt.update(|s, _| s.add_sent(vec![file.clone()], "Blender"));
    wait(rt, "sent", |s| s.lists.records.sent_to(&file).len() == 1);
    assert!(rt.state.error.is_none());
    w.close();
}

#[test]
fn places_sent_to_are_listed_added_and_removed() {
    let mut rt = app();
    keep(&mut rt, |r| {
        for i in 0..10 {
            r.add_sent(&knight("knight_armor.obj"), &format!("Project {i}"), i);
        }
        r.add_sent(&knight("rig_test.blend"), "Project 9", 20);
    });
    click(&mut rt, "knight_armor.obj");
    assert!(rt.find("forget-Project 2").is_some() && rt.find("forget-Project 1").is_none());
    click(&mut rt, "Show all 10");
    assert!(rt.find("forget-Project 0").is_some());

    // of several, those all of them went to
    pick(&mut rt, "rig_test.blend", true, false);
    assert!(rt.find("forget-Project 9").is_some() && rt.find("forget-Project 8").is_none());
    click(&mut rt, "Remove Project 9");
    assert!(
        rt.state
            .lists
            .records
            .targets()
            .iter()
            .all(|t| *t != "Project 9")
    );

    rt.click("add-project");
    type_text(&mut rt, "Castle");
    press(&mut rt, Key::Enter);
    settle(&mut rt);
    assert!(rt.state.origin_view.project.text.is_empty());
    assert!(rt.find("forget-Castle").is_some());

    click(&mut rt, "Show files sent to Castle");
    assert_eq!(names(&rt), ["knight_armor.obj", "rig_test.blend"]);
}

#[test]
fn the_filter_shows_by_licence_and_target_and_is_cleared() {
    let mut rt = app();
    let all = rt.state.hits.len();
    assert!(rt.find("licence-filter").is_none());
    keep(&mut rt, |r| {
        r.set_origin(KNIGHT, origin("CC0", Sell::Yes));
        r.add_sent(&knight("rig_test.blend"), "Blender", 1);
    });
    let choose = |rt: &mut Runtime<State>, item: &str| {
        rt.click("licence-filter");
        settle(rt);
        rt.click_by_role("menuitemradio", item);
        settle(rt);
    };
    choose(&mut rt, "Can sell");
    assert_eq!(rt.state.hits.len(), 5);
    assert!(rt.state.filtered());
    assert!(
        rt.find_by_role("button", "Licence filter: Can sell")
            .is_ok()
    );
    choose(&mut rt, "Can sell");
    assert_eq!(rt.state.hits.len(), all);

    rt.click("licence-filter");
    settle(&mut rt);
    rt.click("filter-sent");
    settle(&mut rt);
    rt.click_by_role("menuitemradio", "Blender");
    settle(&mut rt);
    assert_eq!(names(&rt), ["rig_test.blend"]);

    // a change of the records searches again
    keep(&mut rt, |r| {
        r.add_sent(&knight("knight_armor.obj"), "Blender", 2)
    });
    assert_eq!(names(&rt), ["knight_armor.obj", "rig_test.blend"]);

    // a saved search keeps the choice, not the records
    rt.update(|s, _| s.save_search());
    let saved = rt.state.lists.collections.last().unwrap();
    let query = saved.query.as_ref().unwrap();
    assert_eq!(query.origin, Some(OriginFilter::SentTo("Blender".into())));
    assert!(query.records.is_empty());

    click(&mut rt, "Clear filters");
    assert!(rt.state.origin_filter.is_none());
    assert_eq!(rt.state.hits.len(), all);
}

#[test]
fn what_arrived_is_what_gets_recorded() {
    let files = || vec![r"D:\a\rock.fbx".to_owned(), r"D:\a\big rock.fbx".to_owned()];
    let going = |to: &str| (files(), to.to_owned());
    let ok = Ok("2 files sent".to_owned());
    let all = arrived(going("Blender"), None, &ok);
    assert_eq!(all, Some((files(), "Blender".to_owned())));
    let unreal = arrived(going("Unreal Engine"), Some("Castle"), &ok);
    assert_eq!(unreal.unwrap().1, "Unreal: Castle");

    let part = Ok("1 file sent. Failed: rock.fbx (no), x.png (no)".to_owned());
    let (arrived_files, _) = arrived(going("Blender"), None, &part).unwrap();
    assert_eq!(arrived_files, [r"D:\a\big rock.fbx"]);
    let none = Ok("Failed: x. Failed: rock.fbx (no), big rock.fbx (no)".to_owned());
    assert_eq!(arrived(going("Blender"), None, &none), None);
    assert_eq!(arrived(going("Blender"), None, &Err("no".into())), None);
}

// the jobs are taken in and never run
struct Worker {
    _jobs: Receiver<Job>,
    answers: Sender<Done>,
}

impl Worker {
    fn answer(&self, rt: &mut Runtime<State>, done: Done) {
        self.answers.send(done).unwrap();
        rt.update(|s, tx| {
            s.poll(tx);
        });
        settle(rt);
    }
}

// a model blender takes and a material file it does not
fn exporting() -> (Runtime<State>, Worker) {
    let mut rt = app();
    let (jobs, answers) = rt.state.exporting.capture();
    click(&mut rt, "knight_armor.obj");
    pick(&mut rt, "moss.mat", true, false);
    let worker = Worker {
        _jobs: jobs,
        answers,
    };
    (rt, worker)
}

fn send(rt: &mut Runtime<State>, target: Target) {
    rt.update(|s, tx| s.export_to(target, tx));
    settle(rt);
}

// the names of the files recorded as sent there
fn sent(rt: &Runtime<State>, to: &str) -> Vec<String> {
    let records = &rt.state.lists.records;
    let went = |path: &str| records.sent_to(path).iter().any(|t| t.0 == to);
    let files = rt.state.lib.files.iter().filter(|f| went(&f.path));
    files.map(|f| f.name().to_owned()).collect()
}

fn done(words: &str) -> Done {
    Done::Sent(Ok(words.into()))
}

#[test]
fn each_target_records_the_files_it_takes() {
    let (mut rt, worker) = exporting();
    keep(&mut rt, |r| {
        r.set_origin(KNIGHT, origin("CC BY-NC", Sell::No));
    });
    send(&mut rt, Target::Blender);
    worker.answer(&mut rt, done("1 file sent to Blender"));
    assert_eq!(sent(&rt, "Blender"), ["knight_armor.obj"]);
    let said = rt.state.exporting.done.clone().unwrap();
    assert!(said.ends_with(". 1 of these files is not for work you sell"));

    let program = Program {
        name: "Viewer".into(),
        exe: r"C:\a\viewer.exe".into(),
    };
    send(&mut rt, Target::Program(program));
    worker.answer(&mut rt, done("2 files opened in Viewer"));
    assert_eq!(sent(&rt, "Viewer"), ["knight_armor.obj", "moss.mat"]);

    send(&mut rt, Target::Unreal);
    let editor = Editor {
        node: "1".into(),
        project: "Castle".into(),
    };
    let sending = Default::default();
    worker.answer(&mut rt, Done::Editors(vec![editor], sending));
    click(&mut rt, "Castle");
    let words = Ok("1 file sent to Unreal (Castle)".to_owned());
    worker.answer(&mut rt, Done::Imported("Castle".into(), words));
    assert_eq!(sent(&rt, "Unreal: Castle"), ["knight_armor.obj"]);

    click(&mut rt, "knight_albedo_4k.png");
    send(&mut rt, Target::Unreal);
    let words = Ok("1 file sent to Unreal (Castle)".to_owned());
    worker.answer(&mut rt, Done::Imported("Castle".into(), words));
    let both = ["knight_albedo_4k.png", "knight_armor.obj"];
    assert_eq!(sent(&rt, "Unreal: Castle"), both);

    send(&mut rt, Target::Blender);
    worker.answer(&mut rt, Done::Sent(Err("Blender did not start".into())));
    assert!(rt.state.exporting.going.is_none());
}

#[test]
fn a_copy_is_recorded_after_the_question_about_names() {
    let (mut rt, worker) = exporting();
    let preset = Preset {
        name: "Client".into(),
        target: "Copy to folder".into(),
        folder: r"E:\Out".into(),
        ..Preset::default()
    };
    let conflict = || Done::Conflicts(r"E:\Out".into(), Vec::new(), 1, None);
    send(&mut rt, Target::Preset(preset.clone()));
    worker.answer(&mut rt, conflict());
    click(&mut rt, "Cancel");
    assert!(rt.state.exporting.going.is_none());

    send(&mut rt, Target::Preset(preset));
    worker.answer(&mut rt, conflict());
    click(&mut rt, "Keep both");
    worker.answer(
        &mut rt,
        done("1 file copied to Out. Failed: moss.mat (denied)"),
    );
    assert_eq!(sent(&rt, r"E:\Out"), ["knight_armor.obj"]);
}

#[test]
fn the_maps_of_a_material_are_recorded() {
    let (mut rt, worker) = exporting();
    let material = Material {
        name: "knight".into(),
        maps: vec![Map {
            role: Role::Color,
            path: knight("knight_albedo_4k.png").into(),
        }],
        directx: false,
    };
    rt.update(|s, _| s.send_materials(Target::Blender, vec![material]));
    worker.answer(&mut rt, done("1 material sent to Blender"));
    assert_eq!(sent(&rt, "Blender"), ["knight_albedo_4k.png"]);
}
