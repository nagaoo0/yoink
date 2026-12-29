//! search by look, with made-up vectors in place of the model

use std::path::PathBuf;
use std::sync::Arc;

use rune::{Key, Runtime};
use yoink::look::{self, Looks};

use crate::looking::Mode;
use crate::state::{Place, State};
use crate::tests::{app, click, names, press, settle};

const KNIGHT: &str = "knight_albedo_4k.png";

// the demo library with three pictures looked at: the knight, then a wall close to
// it and a sky far from it
fn looked(name: &str) -> (Runtime<State>, PathBuf) {
    let dir = std::env::temp_dir().join(format!("yoink-looking-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut rt = app();
    let looks: Vec<_> = [
        (KNIGHT, [127, 0]),
        ("rock_cliff_large_01.fbx", [100, 60]),
        ("overcast_evening.hdr", [0, 127]),
    ]
    .into_iter()
    .map(|(name, lean)| {
        let file = rt.state.hits.iter().find(|f| f.name() == name).unwrap();
        let mut vector = [0; 512];
        vector[..2].copy_from_slice(&lean);
        (look::key(&file.path, file.size, file.modified), vector)
    })
    .collect();
    look::store(&mut look::open_db(&dir).unwrap(), &looks).unwrap();
    rt.update(|s, _| {
        s.looking.looks = Arc::new(Looks::new(dir.clone(), &[]));
    });
    rt.frame(1.0 / 60.0);
    (rt, dir)
}

fn find_similar(rt: &mut Runtime<State>, name: &str) {
    let path = rt.state.hits.iter().find(|f| f.name() == name);
    let (x, y) = rt.find(&path.expect("shown").path).expect("built");
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    settle(rt);
    rt.click_by_role("menuitem", "Find similar");
    settle(rt);
}

const RANKED: [&str; 3] = [KNIGHT, "rock_cliff_large_01.fbx", "overcast_evening.hdr"];

#[test]
fn find_similar_ranks_and_the_chip_ends_it() {
    let (mut rt, dir) = looked("chip");
    let all = rt.state.hits.len();
    find_similar(&mut rt, KNIGHT);
    assert_eq!(names(&rt), RANKED);
    assert!(rt.state.look_showing());
    assert!(rt.find("similar").is_some());
    click(&mut rt, &format!("Remove Similar to {KNIGHT}"));
    assert_eq!(rt.state.hits.len(), all);
    assert!(rt.find("similar").is_none());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn escape_and_all_end_it() {
    let (mut rt, dir) = looked("escape");
    let all = rt.state.hits.len();
    find_similar(&mut rt, KNIGHT);
    // the selection goes first
    press(&mut rt, Key::Escape);
    assert!(rt.state.similar_to().is_some());
    press(&mut rt, Key::Escape);
    settle(&mut rt);
    assert!(matches!(rt.state.looking.mode, Mode::Off));
    assert_eq!(rt.state.hits.len(), all);
    find_similar(&mut rt, KNIGHT);
    click(&mut rt, "All");
    assert_eq!(rt.state.hits.len(), all);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_folder_narrows_what_is_similar() {
    let (mut rt, dir) = looked("folder");
    find_similar(&mut rt, KNIGHT);
    let folder = Place::Folder(r"D:\Library\Environment".into());
    rt.update(|s, _| s.set_place(folder));
    settle(&mut rt);
    assert_eq!(names(&rt), RANKED[1..]);
    assert!(rt.find("similar").is_some());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn another_order_keeps_the_same_files() {
    let (mut rt, dir) = looked("order");
    find_similar(&mut rt, KNIGHT);
    rt.update(|s, _| s.sort_by(yoink::library::SortBy::Name));
    settle(&mut rt);
    let mut wanted = RANKED;
    wanted.sort_unstable();
    assert_eq!(names(&rt), wanted);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_file_that_was_not_looked_at_says_so() {
    let (mut rt, dir) = looked("unseen");
    find_similar(&mut rt, "mage_staff.glb");
    assert!(rt.state.hits.is_empty());
    let error = rt.state.error.clone().unwrap_or_default();
    assert!(
        error.starts_with("mage_staff.glb has not been looked at"),
        "{error}"
    );
    let _ = std::fs::remove_dir_all(dir);
}
