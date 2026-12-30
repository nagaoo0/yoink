//! made-up libraries for headless snapshots

use std::sync::Arc;

use rune::Mods;
use yoink::export::{Format, Preset, Turn};
use yoink::indexer::{Collection, Lists, Update};
use yoink::library::{File, Library};
use yoink::origins::{Origin, Sell};

use crate::about::Page;
use crate::demo_grid;
use crate::demo_sources;
use crate::exporting;
use crate::state::{Place, State};

type Scene = (&'static str, fn(&mut State));

pub const SCENES: &[Scene] = &[
    ("demo", demo),
    ("one", one),
    ("linked", linked),
    ("tagged", tagged),
    ("many", many),
    ("collection", collection),
    ("long", long),
    ("confirm", confirm),
    ("nomatch", nomatch),
    ("tray-notice", crate::tray::notice_scene),
    ("update-notice", crate::update::notice_scene),
    ("empty", empty),
    ("tagged", demo_grid::tagged),
    ("sorting", demo_grid::sorting),
    ("missing", demo_grid::missing),
    ("offline", demo_grid::offline),
    ("offline-empty", demo_grid::offline_empty),
    ("list", demo_grid::list),
    ("stacks", demo_grid::stacks),
    ("stacks-open", demo_grid::stacks_open),
    ("marks", demo_grid::marks),
    ("marks-list", demo_grid::marks_list),
    ("scrolled", demo_grid::scrolled),
    ("extensions", demo_grid::extensions),
    ("file-menu", demo_grid::file_menu),
    ("zip", demo_grid::zip),
    ("about", about),
    ("licence", licence),
    ("licence-panel", licence_panel),
    ("licence-edit", licence_edit),
    ("sources", demo_sources::sources),
    ("source-menu", demo_sources::menu),
    ("source-remove", demo_sources::remove),
    ("team-share", crate::team_view::share_scene),
    ("team-join", crate::team_view::join_scene),
    ("unreal", crate::unreal_info::scene),
    ("duplicates", crate::duplicates_view::scene),
    ("health", crate::health_view::scene),
    ("inbox", crate::inbox_view::scene),
    ("inbox-off", crate::inbox_view::scene_off),
    ("quick", crate::quick::scene),
    ("similar", crate::looking::scene),
    ("presets", presets),
    ("tabs", crate::tabs::scene),
    ("commands", crate::commands::scene),
    ("preset-editor", preset_editor),
    ("compare", crate::compare::scene),
    ("tour", crate::tour::scene),
    ("tour-first", crate::tour::first_scene),
];

const ROOT: &str = r"D:\Library";
const LONG: &str = r"A very long folder name that does not fit on one line";

const NAMES: [&str; 18] = [
    r"Characters\Knight\knight_body_lowpoly_final_v03.fbx",
    r"Characters\Knight\knight_armor.obj",
    r"Characters\Knight\knight_albedo_4k.png",
    r"Characters\Knight\knight_normal_4k.png",
    r"Characters\Knight\rig_test.blend",
    r"Characters\Mage\mage_staff.glb",
    r"Environment\Rocks\rock_cliff_large_01.fbx",
    r"Environment\Rocks\rock_cliff_large_02.fbx",
    r"Environment\Rocks\moss.mat",
    r"Environment\Rocks\rocks.uasset",
    r"Environment\Sky\overcast_evening.hdr",
    r"Audio\footstep_gravel_01.wav",
    r"Audio\theme.mp3",
    r"Video\turntable.mp4",
    r"Docs\style guide.pdf",
    r"Packs\props.zip",
    r"Packs\readme",
    r"Tools\export.py",
];

pub fn demo(s: &mut State) {
    load(s, &NAMES.map(str::to_owned));
}

pub fn load(s: &mut State, names: &[String]) {
    let mut files: Vec<Arc<File>> = (1u64..)
        .zip(names)
        .map(|(i, n)| {
            let path = format!(r"{ROOT}\{n}");
            Arc::new(File::new(path, i * 734_003, 1_790_000_000))
        })
        .collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    s.apply(Update::Library(Arc::new(Library::new(
        vec![ROOT.into()],
        files,
    ))));
    s.tree.set_expanded(&format!(r"{ROOT}\Characters"), true);
    let collection = |id, name: &str, members: &[usize]| Collection {
        query: None,
        shared: false,
        id,
        name: name.into(),
        files: Arc::new(
            members
                .iter()
                .filter_map(|&i| names.get(i))
                .map(|n| format!(r"{ROOT}\{n}"))
                .collect(),
        ),
    };
    s.apply(Update::Lists(Arc::new(Lists {
        favourites: vec![
            format!(r"{ROOT}\Characters\Knight"),
            format!(r"{ROOT}\Environment\Rocks"),
        ],
        collections: vec![
            collection(1, "Castle scene", &[0, 1, 6, 10]),
            collection(2, "To review", &[5]),
        ],
        ..Lists::default()
    })));
    refresh(s);
}

// searches on the spot: a snapshot does not wait for the search thread
pub fn refresh(s: &mut State) {
    let mut hits = s.lib.search(&s.wanted());
    if s.wants_stacks() {
        yoink::stacks::stack(&mut hits, &s.lib);
    }
    s.show(hits);
    // and again off the thread, or an older request would land on top
    s.query_changed();
}

pub fn pick(s: &mut State, count: usize) {
    let paths: Vec<String> = s.hits.iter().take(count).map(|f| f.path.clone()).collect();
    for path in paths {
        let mods = Mods {
            cmd: true,
            ..Mods::NONE
        };
        s.click(&path, mods);
    }
}

fn one(s: &mut State) {
    demo(s);
    s.set_place(Place::Folder(format!(r"{ROOT}\Characters\Knight")));
    refresh(s);
    pick(s, 1);
}

fn linked(s: &mut State) {
    one(s);
    s.details_open = Some(true);
    crate::related::scene(s);
    s.lists = Arc::new(tags(s));
}

// several files, some of the tags on only part of them
fn tagged(s: &mut State) {
    many(s);
    s.details_open = Some(true);
    s.lists = Arc::new(tags(s));
    s.related.tag = rune::TextEdit::new("e");
    s.related.pick = Some(0);
}

fn tags(s: &State) -> Lists {
    let paths = s.selection.paths();
    let tag = |name: &str, n: usize| yoink::indexer::Tag {
        name: name.into(),
        files: Arc::new(paths.iter().take(n).cloned().collect()),
    };
    Lists {
        tags: vec![
            tag("castle", usize::MAX),
            tag("review later", 2),
            tag(
                "a very long tag name that does not fit on one line of the panel",
                usize::MAX,
            ),
            tag("environment", 0),
            tag("needs retopo", 0),
        ],
        ..(*s.lists).clone()
    }
}

fn many(s: &mut State) {
    demo(s);
    s.chips[0] = true;
    s.chips[1] = true;
    refresh(s);
    pick(s, 5);
}

fn collection(s: &mut State) {
    demo(s);
    s.set_place(Place::Collection(1));
    refresh(s);
    pick(s, 2);
}

fn long(s: &mut State) {
    let mut names = NAMES.map(str::to_owned).to_vec();
    for i in 0..30 {
        names.push(format!(
            r"{LONG}\Volume {i:02}\High Poly Source Meshes\a_really_long_file_name_for_part_{i:02}_final_v2.fbx"
        ));
    }
    load(s, &names);
    let deep = format!(r"{ROOT}\{LONG}\Volume 01\High Poly Source Meshes");
    s.set_place(Place::Folder(deep));
    refresh(s);
    pick(s, 1);
}

fn confirm(s: &mut State) {
    collection(s);
    s.confirm_delete = Some(1);
}

fn nomatch(s: &mut State) {
    demo(s);
    s.query = rune::TextEdit::new("buckel");
    refresh(s);
}

pub fn empty(s: &mut State) {
    s.apply(Update::Library(Arc::default()));
}

fn presets(s: &mut State) {
    one(s);
    s.details_open = Some(true);
    s.settings.presets = vec![
        Preset {
            name: "Game props".into(),
            target: exporting::UNREAL.into(),
            side: 2048,
            ..Preset::default()
        },
        Preset {
            name: "Client delivery".into(),
            target: exporting::FOLDER.into(),
            folder: r"E:\Projects\Castle\Delivery\Models".into(),
            format: Some(Format::Png),
            scale: 0.01,
            turn: Turn::YToZ,
            ..Preset::default()
        },
    ];
    s.exporting.menu = true;
}

fn preset_editor(s: &mut State) {
    presets(s);
    s.exporting.menu = false;
    s.edit_preset(Some(1));
}

fn about(s: &mut State) {
    demo(s);
    s.about = Some(Page::About);
}

fn licence(s: &mut State) {
    demo(s);
    s.about = Some(Page::Licence);
}

// one file, its licence set on the folder, sent to two places
fn licence_panel(s: &mut State) {
    demo(s);
    s.set_place(Place::Folder(format!(r"{ROOT}\Characters\Knight")));
    refresh(s);
    s.click(
        &format!(r"{ROOT}\Characters\Knight\knight_armor.obj"),
        Mods::NONE,
    );
    s.details_open = Some(true);
    // so that the sections below it are in the picture
    s.preview_h = crate::theme::PREVIEW_MIN;
    let file = s.selection.paths().remove(0);
    let mut lists = Lists::clone(&s.lists);
    let records = Arc::make_mut(&mut lists.records);
    records.set_origin(
        &format!(r"{ROOT}\Characters\Knight"),
        Origin {
            source: "https://sketchfab.com/3d-models/knight-armour-set-4f1c".into(),
            licence: "CC BY".into(),
            sell: Sell::Credit,
        },
    );
    records.add_sent(&file, "Unreal: CastleSiege", 1_796_000_000);
    records.add_sent(&file, "Blender", 1_794_000_000);
    s.apply(Update::Lists(Arc::new(lists)));
    refresh(s);
}

fn licence_edit(s: &mut State) {
    licence_panel(s);
    s.edit_licence();
}
