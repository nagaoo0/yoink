//! demo scenes for tags, sorting, missing files and offline folders

use std::sync::Arc;

use yoink::indexer::{Lists, Tag, Update};
use yoink::library::{Library, SortBy};
use yoink::marks::{Label, Mark};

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

fn add_marks(s: &mut State) {
    let mark = |name: &str, stars, label| (path(name), Mark { stars, label });
    let mut lists = Lists::clone(&s.lists);
    lists.marks = Arc::new(
        [
            mark(r"Characters\Knight\knight_armor.obj", 5, Some(Label::Red)),
            mark(
                r"Characters\Knight\knight_albedo_4k.png",
                4,
                Some(Label::Green),
            ),
            mark(r"Characters\Mage\mage_staff.glb", 3, None),
            mark(r"Environment\Rocks\moss.mat", 2, Some(Label::Yellow)),
            mark(
                r"Environment\Rocks\rock_cliff_large_01.fbx",
                4,
                Some(Label::Blue),
            ),
            mark(r"Audio\theme.mp3", 0, Some(Label::Purple)),
            mark(r"Video\turntable.mp4", 1, None),
        ]
        .into(),
    );
    s.apply(Update::Lists(Arc::new(lists)));
}

pub fn marks(s: &mut State) {
    demo(s);
    add_marks(s);
    s.stars = 2;
    s.details_open = Some(true);
    refresh(s);
    pick(s, 1);
}

pub fn marks_list(s: &mut State) {
    demo(s);
    add_marks(s);
    s.settings.list = true;
    s.sort_by(SortBy::Rating);
    refresh(s);
    pick(s, 1);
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

// one stack of each kind among files that stay on their own
pub fn stacks(s: &mut State) {
    let names = [
        r"Props\barrel.fbx",
        r"Props\barrel_LOD1.fbx",
        r"Props\barrel_LOD2.fbx",
        r"Props\barrel_LOD3.fbx",
        r"Props\crate_v001.blend",
        r"Props\crate_v002.blend",
        r"Props\crate_v003.blend",
        r"Props\lamp.glb",
        r"Props\rock_01.fbx",
        r"Props\rock_02.fbx",
        r"Props\wood_1k.png",
        r"Props\wood_2k.png",
        r"Props\wood_4k.png",
        r"Props\notes.txt",
    ];
    load(s, &names.map(str::to_owned));
}

pub fn stacks_open(s: &mut State) {
    stacks(s);
    let front = s.hits[0].clone();
    s.toggle_stack(&front);
    pick(s, 1);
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

// a zip opened as a folder
pub fn zip(s: &mut State) {
    let names = [
        r"Packs\props.zip",
        r"Packs\props.zip\barrel.fbx",
        r"Packs\props.zip\crate.obj",
        r"Packs\props.zip\Textures\crate_albedo.png",
        r"Packs\props.zip\Textures\crate_normal.png",
    ];
    load(s, &names.map(str::to_owned));
    s.set_place(Place::Folder(path(names[0])));
    refresh(s);
    pick(s, 1);
}

pub fn file_menu(s: &mut State) {
    list(s);
    let path = s.hits[2].path.clone();
    let at = rune::PointerPress { x: 420.0, y: 260.0 };
    crate::context::open(s, &path, at);
}
