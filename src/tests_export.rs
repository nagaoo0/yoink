//! the export button up to the job it hands over: nothing is ever started

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};

use rune::{Key, Runtime};
use yoink::export::{App, Editor, OnConflict, Program, Sending};
use yoink::indexer::{Collection, Lists, Update};
use yoink::materials::Material;

use crate::exporting::{Done, Job, Target};
use crate::state::{Place, State};
use crate::tests::{app, click, pick, press, settle};

struct Worker {
    jobs: Receiver<Job>,
    answers: Sender<Done>,
}

impl Worker {
    fn on(rt: &mut Runtime<State>) -> Worker {
        let (jobs, answers) = rt.state.exporting.capture();
        Worker { jobs, answers }
    }

    // the next export, past the lookups for blender and the others
    fn job(&self) -> Option<Job> {
        self.jobs
            .try_iter()
            .find(|j| !matches!(j, Job::Blenders | Job::Apps))
    }

    fn answer(&self, rt: &mut Runtime<State>, done: Done) {
        self.answers.send(done).unwrap();
        rt.update(|s, tx| {
            s.poll(tx);
        });
        settle(rt);
    }
}

// two files selected and blender installed
fn selected() -> (Runtime<State>, Worker) {
    let mut rt = app();
    let worker = Worker::on(&mut rt);
    rt.state.exporting.blenders = vec![r"C:\Blender 5.2\blender.exe".into()];
    click(&mut rt, "knight_armor.obj");
    pick(&mut rt, "moss.mat", true, false);
    (rt, worker)
}

fn files(rt: &Runtime<State>) -> Vec<PathBuf> {
    rt.state
        .selection
        .paths()
        .into_iter()
        .map(Into::into)
        .collect()
}

fn focused(rt: &mut Runtime<State>) -> String {
    let mut key = String::new();
    rt.update(|_, tx| key = tx.focused().unwrap_or_default().to_owned());
    key
}

#[test]
fn the_button_sends_once_and_remembers_the_target() {
    let (mut rt, worker) = selected();
    click(&mut rt, "Export 2 to Blender");
    assert_eq!(worker.job(), Some(Job::Blender(files(&rt).into())));
    assert_eq!(rt.state.settings.target, "Blender");

    click(&mut rt, "Sending to Blender");
    assert_eq!(worker.job(), None);
    let said = rt.state.exporting.done.clone().unwrap();
    assert_eq!(said, "One export at a time. Still sending to Blender");

    worker.answer(&mut rt, Done::Sent(Ok("2 files sent to Blender".into())));
    assert!(rt.state.exporting.busy.is_none());
    assert!(rt.find("exported").is_some());
    assert!(rt.state.error.is_none());

    press(&mut rt, Key::Command('e'));
    assert_eq!(worker.job(), Some(Job::Blender(files(&rt).into())));
    worker.answer(&mut rt, Done::Sent(Err("Blender did not start".into())));
    assert_eq!(rt.state.error.as_deref(), Some("Blender did not start"));
}

#[test]
fn materials_are_sent_one_export_at_a_time() {
    let mut rt = app();
    let worker = Worker::on(&mut rt);
    let materials = vec![Material {
        name: "wood".into(),
        maps: Vec::new(),
        directx: false,
    }];
    let sending = Sending {
        materials: materials.clone(),
        ..Sending::default()
    };
    rt.update(|s, _| s.send_materials(Target::Folder, materials.clone()));
    assert_eq!(worker.job(), None);
    rt.update(|s, _| s.send_materials(Target::Unreal, materials.clone()));
    assert_eq!(worker.job(), Some(Job::FindUnreal(sending.clone())));
    rt.update(|s, _| s.send_materials(Target::Blender, materials.clone()));
    assert_eq!(worker.job(), None);
    let said = rt.state.exporting.done.clone().unwrap();
    assert_eq!(said, "One export at a time. Still sending to Unreal");
    worker.answer(&mut rt, Done::Sent(Ok("1 material sent".into())));
    rt.update(|s, _| s.send_materials(Target::Blender, materials.clone()));
    assert_eq!(worker.job(), Some(Job::Blender(sending)));
}

#[test]
fn installed_apps_are_offered_and_remembered() {
    let (mut rt, worker) = selected();
    rt.state.exporting.apps = vec![App::Houdini, App::Painter];
    click(&mut rt, "Choose where to export");
    // no maya here
    assert!(rt.find("to-maya").is_none() && rt.find("to-painter").is_some());
    rt.click("to-houdini");
    settle(&mut rt);
    assert_eq!(worker.job(), Some(Job::App(App::Houdini, files(&rt), None)));
    assert_eq!(rt.state.settings.target, "Houdini");
    worker.answer(&mut rt, Done::Sent(Ok("1 file sent to Houdini".into())));
    assert!(rt.find_by_role("button", "Export 2 to Houdini").is_ok());

    // gone from the computer: back to blender
    rt.state.exporting.apps.clear();
    settle(&mut rt);
    assert!(rt.find_by_role("button", "Export 2 to Blender").is_ok());

    // nothing it takes: a copy
    rt.state.exporting.apps = vec![App::Houdini];
    click(&mut rt, "moss.mat");
    assert!(rt.find_by_role("button", "Copy to folder").is_ok());

    rt.update(|s, _| s.add_program(r"C:\a\Maya.exe".into()));
    assert_eq!(rt.state.settings.programs[0].name, "Maya 2");
}

#[test]
fn files_blender_cannot_take_are_offered_a_copy() {
    let mut rt = app();
    rt.state.exporting.blenders = vec!["blender.exe".into()];
    click(&mut rt, "moss.mat");
    assert!(rt.find_by_role("button", "Copy to folder").is_ok());
    rt.click("export-targets");
    settle(&mut rt);
    assert!(rt.find("to-blender").is_none() && rt.find("to-unreal").is_none());
}

#[test]
fn a_partial_failure_shows_as_an_error() {
    let (mut rt, worker) = selected();
    press(&mut rt, Key::Command('e'));
    let words = "1 file copied to out. Failed: moss.mat (denied)";
    worker.answer(&mut rt, Done::Sent(Ok(words.into())));
    assert_eq!(rt.state.error.as_deref(), Some(words));
}

#[test]
fn without_a_target_or_blender_the_list_opens() {
    let (mut rt, worker) = selected();
    rt.state.exporting.blenders.clear();
    press(&mut rt, Key::Command('i'));
    press(&mut rt, Key::Command('e'));
    settle(&mut rt);
    assert!(rt.state.details_shown() && rt.state.exporting.menu);
    assert!(rt.find("to-unreal").is_some());
    assert!(rt.find("to-blender").is_none());
    assert_eq!(worker.job(), None);
}

#[test]
fn ctrl_e_works_from_the_search_field_and_needs_a_selection() {
    let mut rt = app();
    let worker = Worker::on(&mut rt);
    rt.state.exporting.blenders = vec!["blender.exe".into()];
    press(&mut rt, Key::Command('e'));
    assert_eq!(worker.job(), None);
    click(&mut rt, "knight_armor.obj");
    press(&mut rt, Key::Command('f'));
    press(&mut rt, Key::Command('e'));
    assert!(matches!(worker.job(), Some(Job::Blender(s)) if s.files.len() == 1));
}

#[test]
fn the_list_is_used_with_the_keyboard() {
    let (mut rt, worker) = selected();
    rt.focus_by_role("button", "Export 2 to Blender");
    press(&mut rt, Key::Tab);
    assert_eq!(focused(&mut rt), "export-targets");
    press(&mut rt, Key::Enter);
    settle(&mut rt);
    assert!(rt.state.exporting.menu);
    assert_eq!(focused(&mut rt), "to-blender");
    press(&mut rt, Key::Escape);
    settle(&mut rt);
    assert!(!rt.state.exporting.menu);
    assert_eq!(focused(&mut rt), "export-targets");

    press(&mut rt, Key::Enter);
    settle(&mut rt);
    press(&mut rt, Key::Down);
    press(&mut rt, Key::Enter);
    settle(&mut rt);
    assert_eq!(worker.job(), Some(Job::FindUnreal(files(&rt).into())));
    assert!(!rt.state.exporting.menu);
    assert_eq!(rt.state.settings.target, "Unreal Engine");
}

#[test]
fn unreal_asks_to_try_again_or_which_project() {
    let (mut rt, worker) = selected();
    let files: Sending = files(&rt).into();
    rt.state.settings.target = "Unreal Engine".into();
    settle(&mut rt);
    click(&mut rt, "Export 2 to Unreal");
    assert_eq!(worker.job(), Some(Job::FindUnreal(files.clone())));
    let none = Done::NoEditor("No Unreal editor answered.".into(), files.clone());
    worker.answer(&mut rt, none);
    assert_eq!(focused(&mut rt), "try-again");
    // the window behind the dialog takes no keys
    press(&mut rt, Key::Command('e'));
    assert_eq!(worker.job(), None);
    press(&mut rt, Key::Enter);
    settle(&mut rt);
    assert_eq!(worker.job(), Some(Job::FindUnreal(files.clone())));
    assert!(rt.state.exporting.dialog.is_none());

    let editor = |project: &str| Editor {
        node: project.into(),
        project: project.into(),
    };
    let editors = vec![editor("Castle"), editor("Forest")];
    worker.answer(&mut rt, Done::Editors(editors, files.clone()));
    click(&mut rt, "Forest");
    assert_eq!(worker.job(), Some(Job::Unreal(editor("Forest"), files)));
}

#[test]
fn taken_names_are_asked_about_and_skip_is_first() {
    let (mut rt, worker) = selected();
    let files = files(&rt);
    let folder = PathBuf::from(r"E:\Out\Props");
    let job = |how| Job::Copy {
        folder: folder.clone(),
        files: files.clone(),
        how,
        roots: vec![r"D:\Library".into()],
        preset: None,
        made: None,
    };
    let taken = |rt: &mut Runtime<State>| {
        rt.update(|s, _| s.copy_into(folder.clone(), files.clone(), None));
        assert_eq!(worker.job(), Some(job(None)));
        let done = Done::Conflicts(folder.clone(), files.clone(), 3, None);
        worker.answer(rt, done);
    };
    taken(&mut rt);
    assert_eq!(
        rt.find_all_by_role("dialog", "3 files already exist in Props")
            .len(),
        1
    );
    assert_eq!(focused(&mut rt), "skip");
    press(&mut rt, Key::Enter);
    settle(&mut rt);
    assert_eq!(worker.job(), Some(job(Some(OnConflict::Skip))));
    worker.answer(&mut rt, Done::Sent(Ok("0 files copied to Props".into())));

    for (name, how) in [
        ("Keep both", OnConflict::KeepBoth),
        ("Replace", OnConflict::Replace),
    ] {
        taken(&mut rt);
        click(&mut rt, name);
        assert_eq!(worker.job(), Some(job(Some(how))));
        worker.answer(&mut rt, Done::Sent(Ok("done".into())));
    }
    taken(&mut rt);
    press(&mut rt, Key::Escape);
    settle(&mut rt);
    assert!(rt.state.exporting.dialog.is_none());
    assert_eq!(worker.job(), None);
}

#[test]
fn programs_are_added_used_and_removed() {
    let (mut rt, worker) = selected();
    rt.update(|s, _| {
        s.add_program(r"C:\a\Paint.exe".into());
        s.add_program(r"C:\b\paint.exe".into());
        s.add_program(r"C:\b\paint.exe".into());
        s.add_program(r"C:\c\Blender.exe".into());
    });
    settle(&mut rt);
    let names: Vec<&str> = rt
        .state
        .settings
        .programs
        .iter()
        .map(|p| p.name.as_str())
        .collect();
    assert_eq!(names, ["Paint", "paint 2", "Blender 2"]);

    click(&mut rt, "Choose where to export");
    rt.click("to-program-0");
    settle(&mut rt);
    let paint = Program {
        name: "Paint".into(),
        exe: r"C:\a\Paint.exe".into(),
    };
    assert_eq!(worker.job(), Some(Job::Program(paint, files(&rt))));
    worker.answer(&mut rt, Done::Sent(Ok("2 files opened in Paint".into())));

    click(&mut rt, "Choose where to export");
    rt.click("remove-program");
    settle(&mut rt);
    rt.click_by_role("menuitem", "Remove Paint");
    settle(&mut rt);
    assert_eq!(rt.state.settings.programs.len(), 2);
    // the removed one was the last target
    assert!(rt.find_all_by_role("button", "Export 2 to Blender").len() == 1);
}

#[test]
fn missing_files_are_left_out() {
    let mut rt = app();
    let worker = Worker::on(&mut rt);
    rt.state.exporting.blenders = vec!["blender.exe".into()];
    let there = r"D:\Library\Characters\Knight\knight_armor.obj";
    let gone = [r"D:\Library\gone.fbx", r"D:\Library\lost.fbx"];
    let lists = Lists {
        collections: vec![Collection {
            query: None,
            shared: false,
            id: 1,
            name: "Some gone".into(),
            files: Arc::new([there, gone[0], gone[1]].map(String::from).into()),
        }],
        ..Lists::default()
    };
    rt.update(|s, _| {
        s.apply(Update::Lists(Arc::new(lists)));
        s.set_place(Place::Collection(1));
    });
    settle(&mut rt);

    click(&mut rt, "gone.fbx");
    press(&mut rt, Key::Command('e'));
    assert_eq!(worker.job(), None);
    assert!(rt.state.error.as_deref().unwrap().contains("missing"));

    press(&mut rt, Key::Command('a'));
    press(&mut rt, Key::Command('e'));
    assert_eq!(worker.job(), Some(Job::Blender(vec![there.into()].into())));
    worker.answer(&mut rt, Done::Sent(Ok("1 file sent to Blender".into())));
    let said = rt.state.exporting.done.clone().unwrap();
    assert_eq!(said, "1 file sent to Blender. 2 missing files left out");
}

// the real copy, which is the one export safe to run in a test
#[test]
fn copying_asks_before_replacing_and_refuses_the_library() {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/export-test")
        .join(std::process::id().to_string());
    let (library, out) = (base.join("library"), base.join("out"));
    std::fs::create_dir_all(&library).unwrap();
    std::fs::create_dir_all(&out).unwrap();
    let file = library.join("a.txt");
    std::fs::write(&file, "new").unwrap();
    std::fs::write(out.join("a.txt"), "old").unwrap();
    let copy = |folder: &PathBuf, how| {
        crate::exporting::perform(Job::Copy {
            folder: folder.clone(),
            files: vec![file.clone()],
            how,
            roots: vec![library.clone()],
            preset: None,
            made: None,
        })
    };
    assert!(matches!(copy(&out, None), Done::Conflicts(_, _, 1, None)));
    assert_eq!(std::fs::read_to_string(out.join("a.txt")).unwrap(), "old");
    assert!(matches!(
        copy(&out, Some(OnConflict::KeepBoth)),
        Done::Sent(Ok(_))
    ));
    assert!(out.join("a (2).txt").exists());
    // refused before any question about the name that is taken there
    assert!(matches!(copy(&library, None), Done::Sent(Err(_))));
    std::fs::remove_dir_all(base).unwrap();
}
