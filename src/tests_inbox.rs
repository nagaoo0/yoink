// downloads are fed in by hand, but for the last test
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use rune::{Key, Runtime, TextEdit};
use yoink::inbox::{Advice, Download, Moved, Place as Folder, What};
use yoink::library::File;

use crate::inbox_view::Item;
use crate::state::{Place, State};
use crate::tests::{app, click, press, settle, type_text, wait};
use crate::tests_related::Window;

const DOWNLOADS: &str = r"C:\Users\Sam\Downloads";

fn download(name: &str, what: What) -> Item {
    let path = format!(r"{DOWNLOADS}\{name}");
    let file = match what {
        What::File => path.clone(),
        _ => format!(r"{path}\a.fbx"),
    };
    Item::new(Arc::new(Download {
        files: vec![Arc::new(File::new(file, 2048, 0))],
        path,
        what,
        size: 2048,
        name: name.into(),
        from: Some("https://user@www.polyhaven.com:443/a/kit?x=1".into()),
        note: None,
    }))
}

fn path_of(name: &str) -> String {
    format!(r"{DOWNLOADS}\{name}")
}

// the window open on two downloads
fn inbox() -> Runtime<State> {
    let mut rt = app();
    rt.update(|s, _| {
        s.inbox.folder = Some(DOWNLOADS.into());
        s.settings.inbox_on = true;
        s.inbox_found(vec![
            download("kit", What::Archive),
            download("b.wav", What::File),
        ]);
    });
    click(&mut rt, "Downloads inbox");
    rt
}

fn advice(folders: &[&str], tags: &[&str]) -> Advice {
    Advice {
        places: folders
            .iter()
            .map(|f| Folder {
                folder: format!(r"D:\Library\{f}"),
                why: format!("because of {f}"),
            })
            .collect(),
        tags: tags.iter().map(|t| t.to_string()).collect(),
    }
}

fn advise(rt: &mut Runtime<State>, name: &str, advice: Advice) {
    let path = path_of(name);
    rt.update(move |s, _| s.inbox_advised(&path, advice));
    settle(rt);
}

fn said(rt: &Runtime<State>, words: &str) -> bool {
    !rt.find_all_by_role("text", words).is_empty()
}

fn draft(rt: &Runtime<State>) -> &crate::inbox_view::Draft {
    rt.state.inbox.draft().expect("a draft")
}

#[test]
fn watching_is_off_until_started_and_can_be_stopped() {
    let mut rt = app();
    rt.update(|s, _| s.inbox.folder = Some(DOWNLOADS.into()));
    assert!(!rt.state.settings.inbox_on);
    click(&mut rt, "Downloads inbox");
    assert!(said(&rt, DOWNLOADS));
    click(&mut rt, "Start watching");
    assert!(rt.state.settings.inbox_on);
    assert!(said(&rt, "No new downloads"));
    click(&mut rt, "Stop watching");
    assert!(!rt.state.settings.inbox_on);
    assert!(rt.find("inbox-start").is_some());
    press(&mut rt, Key::Escape);
    assert!(!rt.state.inbox.open);
}

#[test]
fn choices_stay_through_other_rows_and_late_advice() {
    let mut rt = inbox();
    assert!(said(&rt, "Looking for a fitting folder"));
    assert!(said(&rt, "1 file: 1 model. 2.0 KB. From polyhaven.com"));
    // typed before the advice is there
    rt.click("inbox-new-tag");
    type_text(&mut rt, "Stone, old,");
    assert_eq!(draft(&rt).tag.text, "");
    rt.update(|s, _| s.inbox.draft_mut().unwrap().name = TextEdit::new("castle"));
    advise(
        &mut rt,
        "kit",
        advice(&["Packs", "Audio"], &["stone", "castle"]),
    );
    let tags = |rt: &Runtime<State>| draft(rt).tags.clone();
    let on = |name: &str, on: bool| (name.to_owned(), on);
    assert_eq!(
        tags(&rt),
        [on("stone", true), on("castle", true), on("old", true)]
    );
    assert_eq!(draft(&rt).folder.as_deref(), Some(r"D:\Library\Packs"));
    assert_eq!(draft(&rt).name.text, "castle");

    rt.click_by_role("checkbox", "castle");
    settle(&mut rt);
    rt.click_by_role("radio", r"D:\Library\Audio");
    settle(&mut rt);
    click(&mut rt, "b.wav");
    assert_eq!(draft(&rt).name.text, "b.wav");
    click(&mut rt, "kit");
    // and again, as the same download can be asked about twice
    advise(
        &mut rt,
        "kit",
        advice(&["Packs", "Audio"], &["stone", "castle"]),
    );
    assert_eq!(draft(&rt).folder.as_deref(), Some(r"D:\Library\Audio"));
    assert_eq!(draft(&rt).name.text, "castle");
    assert_eq!(tags(&rt)[1], on("castle", false));

    // a new list keeps what was chosen
    rt.update(|s, _| {
        s.inbox_found(vec![
            download("new", What::Folder),
            download("kit", What::Archive),
        ])
    });
    settle(&mut rt);
    assert_eq!(draft(&rt).name.text, "castle");
    assert!(rt.find(&format!("download-{}", path_of("b.wav"))).is_none());
}

#[test]
fn moving_needs_a_folder_in_the_library_and_a_name() {
    let mut rt = inbox();
    let idle = |rt: &mut Runtime<State>| {
        click(rt, "Unpack and move");
        assert!(rt.find("inbox-progress").is_none());
    };
    idle(&mut rt);
    let path = path_of("kit");
    rt.update(|s, _| s.choose_place(&path, r"E:\Elsewhere".into()));
    settle(&mut rt);
    assert!(said(&rt, "Choose a folder inside your library."));
    assert_eq!(draft(&rt).folder, None);
    idle(&mut rt);
    rt.update(|s, _| s.choose_place(&path, r"d:\library\Packs".into()));
    settle(&mut rt);
    assert!(draft(&rt).error.is_none());
    assert_eq!(draft(&rt).folder.as_deref(), Some(r"d:\library\Packs"));
    rt.update(|s, _| s.inbox.draft_mut().unwrap().name = TextEdit::new("  "));
    settle(&mut rt);
    idle(&mut rt);
}

#[test]
fn leaving_one_shows_the_next() {
    let mut rt = inbox();
    click(&mut rt, "Leave in Downloads");
    assert_eq!(rt.state.inbox.items.len(), 1);
    assert_eq!(rt.state.inbox.shown, Some(path_of("b.wav")));
    // a single file is not a zip
    assert!(rt.find("inbox-recycle").is_none());
    click(&mut rt, "Leave in Downloads");
    assert!(rt.state.inbox.shown.is_none());
    assert!(said(&rt, "No new downloads"));
}

#[test]
fn a_moved_file_can_be_shown_and_a_failed_move_stays() {
    let mut rt = inbox();
    let kit = path_of("kit");
    rt.update(|s, _| s.move_ended(&kit, false, Err("The drive is full.".into())));
    settle(&mut rt);
    assert_eq!(rt.state.inbox.items.len(), 2);
    assert!(said(&rt, "The drive is full."));

    let moved = r"D:\Library\Audio\theme.mp3".to_owned();
    let result = Moved {
        path: moved.clone(),
        files: vec![moved.clone()],
        note: Some("The ZIP was kept.".into()),
    };
    rt.update(|s, _| s.move_ended(&kit, false, Ok(result)));
    settle(&mut rt);
    assert_eq!(rt.state.inbox.items.len(), 1);
    assert!(said(&rt, r"Moved to D:\Library\Audio"));
    assert!(said(&rt, "The ZIP was kept."));
    click(&mut rt, "Show");
    assert!(!rt.state.inbox.open);
    assert!(rt.state.place == Place::Folder(r"D:\Library\Audio".into()));
    assert_eq!(rt.state.selection.paths(), [moved]);
}

#[test]
fn a_new_zip_is_found_unpacked_into_the_library_and_tagged() {
    let files = [
        ("Props\\Medieval Barrels\\barrel.fbx", "x"),
        ("Props\\Garden Chairs\\chair.fbx", "x"),
        ("Audio\\creak.wav", "x"),
    ];
    let mut w = Window::open("inbox", &files);
    let downloads = Path::new(&w.root).parent().unwrap().join("Downloads");
    fs::create_dir_all(&downloads).unwrap();
    fs::write(downloads.join("old.fbx"), "old").unwrap();
    let rt = &mut w.rt;
    let watched = downloads.clone();
    rt.update(|s, _| s.inbox.folder = Some(watched));
    click(rt, "Downloads inbox");
    click(rt, "Start watching");
    let noted = Path::new(&w.root).parent().unwrap().join("data/inbox.json");
    wait(rt, "first look", |_| noted.is_file());

    let zip = downloads.join("wooden_barrel_pack (1).zip");
    let mut out = zip::ZipWriter::new(fs::File::create(&zip).unwrap());
    for name in ["pack/barrel_a.fbx", "pack/Textures/barrel_albedo.png"] {
        let options = zip::write::SimpleFileOptions::default();
        out.start_file(name, options).unwrap();
        out.write_all(b"new").unwrap();
    }
    out.finish().unwrap();
    wait(rt, "found", |s| s.inbox.items.len() == 1);
    wait(rt, "advice", |s| {
        s.inbox.draft().is_some_and(|d| d.advice.is_some())
    });
    let props = format!(r"{}\Props", w.root);
    // the tests run inside a git repo, where nothing is suggested
    let (path, chosen) = (rt.state.inbox.shown.clone().unwrap(), props.clone());
    rt.update(move |s, _| s.choose_place(&path, chosen));
    assert!(draft(rt).tags.iter().any(|t| t.0 == "barrel" && t.1));

    click(rt, "Unpack and move");
    wait(rt, "moved", |s| {
        let error = s.inbox.draft().and_then(|d| d.error.as_ref());
        assert_eq!(error, None);
        s.inbox.done.is_some()
    });
    let folder = format!(r"{props}\wooden_barrel_pack");
    let barrel = format!(r"{folder}\barrel_a.fbx");
    assert_eq!(fs::read_to_string(&barrel).unwrap(), "new");
    wait(rt, "tagged and listed", |s| {
        let mut tags = s.lists.tags.iter();
        tags.any(|t| t.name == "barrel" && t.files.contains(&barrel))
            && s.lib.files.iter().any(|f| f.path == barrel)
    });
    click(rt, "Show");
    wait(rt, "shown", |s| s.place == Place::Folder(folder.clone()));
    assert!(!rt.state.inbox.open && downloads.join("old.fbx").is_file());
    w.close();
}
