use rune::{Key, KeyEvent, PhysicalKeyCode};
use yoink::marks::{Label, Mark};

use crate::state::State;
use crate::tests::{click, names, pick, press, settle, wait};
use crate::tests_related::Window;

fn mark(s: &State, name: &str) -> Mark {
    let mut marks = s.lists.marks.iter();
    let found = marks.find(|(path, _)| path.ends_with(name));
    found.map_or_else(Mark::default, |(_, mark)| *mark)
}

fn marked(stars: u8, label: Option<Label>) -> Mark {
    Mark { stars, label }
}

#[test]
fn files_are_rated_labelled_filtered_and_taken_back() {
    let mut w = Window::open("marks", &[("a.fbx", "x"), ("b.fbx", "x"), ("c.png", "x")]);
    let rt = &mut w.rt;
    rt.state.details_open = Some(true);
    assert!(rt.find("stars-3").is_none());
    click(rt, "a.fbx");
    click(rt, "3 stars");
    wait(rt, "rate", |s| mark(s, "a.fbx") == marked(3, None));

    // both at once, one of which had a rating already
    pick(rt, "b.fbx", true, false);
    press(rt, Key::Command('5'));
    press(rt, Key::Command('7'));
    let both = marked(5, Some(Label::Yellow));
    wait(rt, "keys", |s| {
        mark(s, "a.fbx") == both && mark(s, "b.fbx") == both
    });
    // the same label again takes it off, and ctrl 0 the stars
    press(rt, Key::Command('7'));
    wait(rt, "label off", |s| mark(s, "a.fbx").label.is_none());
    press(rt, Key::Command('0'));
    wait(rt, "unrated", |s| s.lists.marks.is_empty());

    // each gets back what it had
    press(rt, Key::Command('z'));
    wait(rt, "stars back", |s| mark(s, "b.fbx") == marked(5, None));
    press(rt, Key::Command('z'));
    press(rt, Key::Command('z'));
    wait(rt, "labels gone", |s| mark(s, "a.fbx") == marked(5, None));
    press(rt, Key::Command('z'));
    wait(rt, "mixed", |s| {
        mark(s, "a.fbx") == marked(3, None) && mark(s, "b.fbx") == Mark::default()
    });
    assert_eq!(
        rt.state.undo.said.as_deref(),
        Some("Took back: rating on 2 files")
    );

    // the chips narrow, and follow what is given while they are on
    settle(rt);
    rt.click("stars-3");
    settle(rt);
    assert_eq!(names(rt), ["a.fbx"]);
    press(rt, Key::Command('2'));
    wait(rt, "filtered out", |s| s.hits.is_empty());
    press(rt, Key::Command('z'));
    wait(rt, "back in", |s| s.hits.len() == 1);
    rt.click("stars-3");
    settle(rt);
    assert_eq!(rt.state.hits.len(), 3);

    click(rt, "a.fbx");
    click(rt, "Blue label");
    wait(rt, "blue", |s| mark(s, "a.fbx").label == Some(Label::Blue));
    settle(rt);
    click(rt, "Filter by blue label");
    assert_eq!(names(rt), ["a.fbx"]);
    click(rt, "Clear filters");
    assert_eq!(rt.state.hits.len(), 3);

    // and from the right click menu
    let path = rt.state.hits[1].path.clone();
    rt.update(|s, _| crate::context::open(s, &path, rune::PointerPress { x: 400.0, y: 300.0 }));
    settle(rt);
    rt.click_by_role("menuitem", "Label");
    settle(rt);
    rt.click_by_role("menuitemradio", "Purple");
    wait(rt, "purple", |s| {
        mark(s, "b.fbx").label == Some(Label::Purple)
    });
    assert!(rt.state.views.menu.is_none());

    // what ctrl+5 types on a french keyboard
    let five = KeyEvent {
        key: Key::Command('('),
        mods: rune::Mods {
            cmd: true,
            ..rune::Mods::NONE
        },
    };
    rt.key_with(five, PhysicalKeyCode::Digit5, None);
    wait(rt, "french five", |s| mark(s, "b.fbx").stars == 5);
    w.close();
}
