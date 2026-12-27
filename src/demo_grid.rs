//! demo scenes for tags, sorting, missing files and offline folders

use std::sync::Arc;

use yoink::indexer::{Lists, Tag, Update};
use yoink::library::{Library, SortBy};

use crate::demo::{demo, load, pick, refresh};
use crate::state::{Place, State};

fn path(name: &str) -> String {
    format!(r"D:\Library\{name}")
}

fn add_tags(s: &mut State) {
    let tag = |name: &str, files: &[&str]| Tag {
        name: name.into(),
        files: Arc::new(files.iter().map(|f| path(f)).collect()),
    };
    let mut lists = Lists::clone(&s.lists);
    lists.tags = vec![
        tag(
            "castle",
            &[
                r"Characters\Knight\knight_armor.obj",
                r"Environment\Rocks\rock_cliff_large_01.fbx",
                r"Environment\Rocks\moss.mat",
            ],
        ),
        tag("hero", &[r"Characters\Knight\knight_armor.obj"]),
    ];
    s.apply(Update::Lists(Arc::new(lists)));
}

pub fn tagged(s: &mut State) {
    demo(s);
    add_tags(s);
    s.toggle_tag("castle");
    refresh(s);
    pick(s, 1);
}

pub fn sorting(s: &mut State) {
    demo(s);
    s.sort_by(SortBy::Size);
    refresh(s);
    s.browse.sort_open = true;
}

// a collection with a member that is not there, and a drag over another one
pub fn missing(s: &mut State) {
    demo(s);
    add_tags(s);
    let mut lists = Lists::clone(&s.lists);
    let files = Arc::make_mut(&mut lists.collections[0].files);
    files.insert(path(r"Characters\Knight\knight_old_sculpt.blend"));
    s.apply(Update::Lists(Arc::new(lists)));
    s.set_place(Place::Collection(1));
    refresh(s);
    pick(s, 1);
    s.browse.drop_over = Some(2);
}

pub fn offline(s: &mut State) {
    demo(s);
    let mut lib = Library::clone(&s.lib);
    lib.offline = lib.roots.clone();
    s.apply(Update::Library(Arc::new(lib)));
    s.set_place(Place::Folder(r"D:\Library".into()));
    refresh(s);
}

pub fn offline_empty(s: &mut State) {
    let mut lib = Library::new(vec![r"E:\Kitbash".into()], Vec::new());
    lib.offline = lib.roots.clone();
    s.apply(Update::Library(Arc::new(lib)));
    s.set_place(Place::Folder(r"E:\Kitbash".into()));
    refresh(s);
}

pub fn list(s: &mut State) {
    demo(s);
    s.settings.list = true;
    s.browse.sort.by = SortBy::Name;
    refresh(s);
    pick(s, 2);
}

// enough files to need the scroll bar
pub fn scrolled(s: &mut State) {
    let names: Vec<String> = (0..300)
        .map(|i| format!(r"Props\crate_{i:03}.{}", ["fbx", "png", "wav"][i % 3]))
        .collect();
    load(s, &names);
    pick(s, 1);
}

pub fn extensions(s: &mut State) {
    demo(s);
    s.toggle_extension("fbx");
    s.toggle_extension("obj");
    refresh(s);
    s.views.extensions.open = true;
}

pub fn file_menu(s: &mut State) {
    list(s);
    let path = s.hits[2].path.clone();
    let at = rune::PointerPress { x: 420.0, y: 260.0 };
    crate::context::open(s, &path, at);
}
