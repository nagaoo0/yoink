use std::fs;
use std::path::PathBuf;

use rune::Runtime;

use crate::state::State;
use crate::tests::{settle, wait};
use crate::tests_related::Window;

// runs the check to its end and shows the one set there is
fn check(rt: &mut Runtime<State>) {
    rt.click("find-duplicates");
    settle(rt);
    rt.click("duplicates-run");
    wait(rt, "checked", |s| s.duplicates.finished);
}

fn show_first(rt: &mut Runtime<State>) {
    let id = rt.state.duplicates.groups[0].id;
    rt.click(&format!("set-{id}"));
    wait(rt, "notes", |s| s.duplicates.told.is_some());
    settle(rt);
}

fn tick(rt: &mut Runtime<State>, path: &str) {
    rt.click(&format!("copy-{path}"));
    settle(rt);
}

fn said(rt: &Runtime<State>, words: &str) -> bool {
    !rt.find_all_by_role("text", words).is_empty()
}

// the paths as the index spells them
fn paths<const N: usize>(rt: &Runtime<State>, names: [&str; N]) -> [String; N] {
    names.map(|name| {
        let end = format!(r"\{name}");
        let file = rt.state.lib.files.iter().find(|f| f.path.ends_with(&end));
        file.expect("indexed").path.clone()
    })
}

const COPIES: [(&str, &str); 4] = [
    ("A\\wood.png", "same content"),
    ("B\\wood.png", "same content"),
    ("B\\wood2.png", "same content"),
    ("other.png", "something else"),
];

#[test]
fn copies_are_found_and_queued_only_as_picked_with_one_staying() {
    let mut w = Window::open("duplicates", &COPIES);
    let rt = &mut w.rt;
    let [a, b, c] = paths(rt, [r"A\wood.png", r"B\wood.png", r"B\wood2.png"]);
    check(rt);
    assert_eq!(rt.state.duplicates.groups.len(), 1);
    assert!(said(rt, "1 set of copies, 24 B to win back."));
    show_first(rt);
    assert!(rt.state.duplicates.picked.is_empty(), "picked by the app");

    tick(rt, &a);
    tick(rt, &b);
    tick(rt, &c);
    assert_eq!(rt.state.duplicates.picked.len(), 2);
    assert!(!rt.state.duplicates.picked.contains(&c));
    assert!(said(rt, "One copy always stays."));
    tick(rt, &b);
    assert_eq!(rt.state.duplicates.picked.len(), 1);
    tick(rt, &b);

    rt.click("duplicates-queue");
    wait(rt, "queued", |s| s.lists.queued.len() == 2);
    wait(rt, "answered", |s| s.duplicates.picked.is_empty());
    let reason = format!("Same content as {c}");
    assert!(rt.state.lists.queued.iter().all(|q| q.reason == reason));
    for path in [&a, &b, &c] {
        assert!(PathBuf::from(path).is_file());
    }
    // the queued ones no longer count as staying
    assert!(said(rt, "Already queued for deletion"));
    assert!(rt.find(&format!("copy-{a}")).is_none());
    tick(rt, &c);
    assert!(rt.state.duplicates.picked.is_empty());

    rt.click("duplicates-open-queued");
    settle(rt);
    assert!(!rt.state.duplicates.open && rt.state.queued_open);
    w.close();
}

#[test]
fn a_model_that_uses_a_copy_is_named() {
    let gltf = r#"{"asset":{"version":"2.0"},"images":[{"uri":"wood.png"}]}"#;
    let files = [
        ("A\\wood.png", "same content"),
        ("A\\chair.gltf", gltf),
        ("B\\wood.png", "same content"),
    ];
    let mut w = Window::open("duplicates-used", &files);
    let rt = &mut w.rt;
    check(rt);
    show_first(rt);
    assert!(said(rt, "Used by chair.gltf"));
    w.close();
}

#[test]
fn a_file_changed_since_the_check_is_not_queued_and_a_removed_one_goes() {
    let mut w = Window::open("duplicates-changed", &COPIES);
    let rt = &mut w.rt;
    let [a, b, c] = paths(rt, [r"A\wood.png", r"B\wood.png", r"B\wood2.png"]);
    check(rt);
    show_first(rt);
    tick(rt, &a);
    // pressed before the index has heard of the change
    fs::write(&a, "changed after the check").unwrap();
    rt.update(|s, _| s.queue_copies());
    for _ in 0..500 {
        if rt.state.duplicates.error.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        settle(rt);
    }
    let error = rt.state.duplicates.error.clone().unwrap_or_default();
    assert!(error.contains("changed since"), "{error}");
    assert!(rt.state.lists.queued.is_empty());

    wait(rt, "two left", |s| {
        s.duplicates
            .groups
            .first()
            .is_some_and(|g| g.files.len() == 2)
    });
    assert!(rt.state.duplicates.picked.is_empty());
    fs::remove_file(&b).unwrap();
    wait(rt, "gone", |s| s.duplicates.groups.is_empty());
    assert!(rt.state.duplicates.shown.is_none());
    assert!(PathBuf::from(&c).is_file());
    w.close();
}
