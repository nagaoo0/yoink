use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use rune::{Key, Mods, Runtime};
use yoink::indexer::{Lists, Tag, Update};
use yoink::library::{File, Library, Sort, SortBy};

use crate::browse::saved_sort;
use crate::settings::Settings;
use crate::state::{Place, State};
use crate::tests::{app, click, names, pick, press, runtime, selected, settle, type_text, wait};
use crate::theme::Highlight;
use crate::{demo, demo_grid};

const ARMOR: &str = r"D:\Library\Characters\Knight\knight_armor.obj";

fn scene(build: fn(&mut State)) -> Runtime<State> {
    let mut state = State::default();
    build(&mut state);
    let mut rt = runtime(state);
    settle(&mut rt);
    rt
}

#[test]
fn the_sort_menu_orders_the_grid_and_flips() {
    let mut rt = app();
    let bytes = |rt: &Runtime<State>| rt.state.hits.iter().map(|f| f.size).collect::<Vec<_>>();
    rt.click("sort");
    rt.frame(1.0 / 60.0);
    rt.click_by_role("menuitemradio", "Size");
    settle(&mut rt);
    assert!(!rt.state.browse.sort_open);
    let largest_first = bytes(&rt);
    assert!(largest_first.is_sorted_by(|a, b| a >= b));
    // the same again turns it round
    rt.click("sort");
    rt.frame(1.0 / 60.0);
    rt.click_by_role("menuitemradio", "Size");
    settle(&mut rt);
    assert!(bytes(&rt).is_sorted());
    rt.click("sort");
    rt.frame(1.0 / 60.0);
    rt.click_by_role("menuitemradio", "Name");
    settle(&mut rt);
    let sort = Sort {
        by: SortBy::Name,
        descending: false,
    };
    assert_eq!(rt.state.browse.sort, sort);
    assert_eq!(names(&rt)[0], "footstep_gravel_01.wav");
    // the choice stays in other places
    rt.update(|s, _| s.set_place(Place::Folder(r"D:\Library\Audio".into())));
    settle(&mut rt);
    assert_eq!(rt.state.browse.sort, sort);
}

#[test]
fn a_search_has_the_best_hits_first_and_keeps_the_saved_sort() {
    let mut rt = app();
    rt.update(|s, _| s.sort_by(SortBy::Size));
    settle(&mut rt);
    let saved = rt.state.sort();
    type_text(&mut rt, "rock");
    assert_eq!(rt.state.sort(), Sort::default());
    assert!(
        rt.find_by_role("button", "Sort: Best match, ascending")
            .is_ok()
    );
    // a pick holds while there is text, and is not saved
    rt.update(|s, _| s.sort_by(SortBy::Name));
    settle(&mut rt);
    type_text(&mut rt, " cliff");
    assert_eq!(rt.state.sort().by, SortBy::Name);
    assert_eq!(rt.state.settings.sort, "Size");
    click(&mut rt, "Clear");
    assert_eq!(rt.state.sort(), saved);
    type_text(&mut rt, "rock");
    assert_eq!(rt.state.sort(), Sort::default());

    // the text of a saved search counts too
    rt.click("save-search");
    rt.update(|s, _| s.clear_query());
    settle(&mut rt);
    assert_eq!(rt.state.sort(), saved);
    let id = rt.state.lists.collections.iter().map(|c| c.id).max();
    rt.update(|s, _| s.set_place(Place::Collection(id.unwrap())));
    settle(&mut rt);
    assert_eq!(rt.state.sort(), Sort::default());
}

#[test]
fn a_search_that_finds_nothing_here_can_go_everywhere() {
    let mut rt = app();
    rt.update(|s, _| s.set_place(Place::Folder(r"D:\Library\Audio".into())));
    settle(&mut rt);
    type_text(&mut rt, "knight");
    assert!(rt.state.hits.is_empty());
    click(&mut rt, "Search everywhere");
    assert!(rt.state.place == Place::All);
    assert_eq!(rt.state.query.text, "knight");
    assert!(!rt.state.hits.is_empty());
}

#[test]
fn the_sort_choice_is_saved() {
    let dir = std::env::temp_dir().join(format!("yoink-sort-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // a settings file from before there was a choice
    std::fs::write(dir.join("settings.json"), r#"{ "highlight": "blue" }"#).unwrap();
    let old = Settings::load(&dir);
    assert!(old.highlight == Highlight::Blue);
    assert_eq!(saved_sort(&old), Sort::default());
    let settings = Settings {
        sort: "Date modified".into(),
        sort_descending: true,
        ..old
    };
    settings.save(&dir).unwrap();
    let newest_first = Sort {
        by: SortBy::Modified,
        descending: true,
    };
    assert_eq!(saved_sort(&Settings::load(&dir)), newest_first);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_sort_menu_works_with_keys() {
    let mut rt = app();
    rt.focus_by_role("button", "Sort: Best match, ascending");
    press(&mut rt, Key::Enter);
    assert!(rt.state.browse.sort_open);
    press(&mut rt, Key::Down);
    press(&mut rt, Key::Enter);
    settle(&mut rt);
    assert!(!rt.state.browse.sort_open);
    assert!(
        rt.state.selection.is_empty(),
        "the arrows stayed in the menu"
    );
    assert_ne!(rt.state.browse.sort, Sort::default());
    press(&mut rt, Key::Enter);
    press(&mut rt, Key::Escape);
    assert!(!rt.state.browse.sort_open);
}

#[test]
fn tags_are_found_by_text_and_chosen_as_filters() {
    let mut rt = app();
    assert!(rt.find("section-3").is_none(), "no tags, no section");
    type_text(&mut rt, "castle");
    assert!(names(&rt).is_empty());
    // the search follows when the tags arrive
    rt.update(|s, _| {
        demo_grid::tagged(s);
        s.tagged.clear();
    });
    rt.update(|s, _| s.query_changed());
    settle(&mut rt);
    assert_eq!(names(&rt).len(), 3);
    click(&mut rt, "Clear");

    let all = rt.state.hits.len();
    rt.click("tag-castle");
    settle(&mut rt);
    assert_eq!(rt.state.hits.len(), 3);
    rt.click("tag-hero");
    settle(&mut rt);
    assert_eq!(names(&rt), ["knight_armor.obj"]);
    // the chip takes it away again
    click(&mut rt, "Remove tag filter castle");
    assert_eq!(rt.state.tagged, ["hero"]);
    click(&mut rt, "Clear filters");
    assert!(rt.state.tagged.is_empty());
    assert_eq!(rt.state.hits.len(), all);

    press(&mut rt, Key::Command('f'));
    type_text(&mut rt, "#her");
    assert_eq!(names(&rt), ["knight_armor.obj"]);

    // a tag that goes is no longer a filter
    rt.update(|s, _| {
        s.toggle_tag("hero");
        let mut lists = Lists::clone(&s.lists);
        lists.tags.pop();
        s.apply(Update::Lists(Arc::new(lists)));
    });
    settle(&mut rt);
    assert!(rt.state.tagged.is_empty());
    assert!(names(&rt).is_empty());
}

#[test]
fn a_new_tag_file_shows_under_a_chosen_tag() {
    let mut rt = scene(demo_grid::tagged);
    assert_eq!(rt.state.hits.len(), 3);
    rt.update(|s, _| {
        let mut lists = Lists::clone(&s.lists);
        let castle: &mut Tag = &mut lists.tags[0];
        Arc::make_mut(&mut castle.files).insert(r"D:\Library\Audio\theme.mp3".into());
        s.apply(Update::Lists(Arc::new(lists)));
    });
    settle(&mut rt);
    assert_eq!(rt.state.hits.len(), 4);
}

#[test]
fn missing_members_stay_selected_and_are_left_out_of_drags() {
    let mut rt = scene(demo_grid::missing);
    let old = r"D:\Library\Characters\Knight\knight_old_sculpt.blend";
    let gone = |rt: &Runtime<State>| rt.state.hits.iter().filter(|f| f.missing).count();
    assert_eq!(gone(&rt), 1);
    rt.update(|s, _| s.selection.clear());
    click(&mut rt, "knight_old_sculpt.blend");
    assert!(rt.state.tile_drag(old, 1.0).is_none());
    rt.update(|s, tx| s.reveal_selected(tx));
    assert!(
        rt.state
            .error
            .as_deref()
            .is_some_and(|e| e.contains("missing"))
    );
    rt.update(|s, tx| s.copy_paths(tx));
    assert!(
        rt.state
            .error
            .as_deref()
            .is_some_and(|e| e.contains("copy"))
    );

    // a second member vanishes from disk while selected
    pick(&mut rt, "knight_armor.obj", true, false);
    assert_eq!(rt.state.drag_item(ARMOR).paths(), [PathBuf::from(ARMOR)]);
    let mut lib = Library::clone(&rt.state.lib);
    lib.files.retain(|f| f.path != ARMOR);
    rt.update(|s, _| s.apply(Update::Library(Arc::new(lib))));
    // files stay where they are for a moment after a click
    rt.frame(5.0);
    settle(&mut rt);
    assert_eq!(
        selected(&rt),
        ["knight_armor.obj", "knight_old_sculpt.blend"]
    );
    assert_eq!(gone(&rt), 2);
    assert!(rt.state.drag_item(ARMOR).paths().is_empty());
}

#[test]
fn offline_folders_are_not_missing_and_can_be_removed() {
    let rt = scene(demo_grid::offline);
    assert_eq!(rt.state.offline_root(), Some(r"D:\Library"));
    assert!(!rt.state.hits.is_empty());
    assert!(rt.state.hits.iter().all(|f| !f.missing));
    assert!(rt.find("offline").is_some());
    assert!(rt.find("remove-offline").is_some());
    let rt = scene(demo_grid::offline_empty);
    assert!(rt.find("offline").is_none(), "the empty note says it");
    assert!(rt.find("remove-offline").is_some());
}

#[test]
fn a_collection_of_hidden_files_is_not_called_empty() {
    let mut rt = app();
    rt.update(|s, _| {
        let mut lists = Lists::clone(&s.lists);
        lists.collections[1].files = Arc::new([r"D:\Library\Tools\export.py".into()].into());
        s.apply(Update::Lists(Arc::new(lists)));
        s.set_place(Place::Collection(2));
    });
    settle(&mut rt);
    assert!(rt.state.hits.is_empty());
    rt.click("show-code-from-note");
    settle(&mut rt);
    assert_eq!(names(&rt), ["export.py"]);
}

#[test]
fn drops_on_a_collection_row_take_indexed_files_only() {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/ui-test-grid")
        .join(std::process::id().to_string());
    let assets = base.join("assets");
    std::fs::create_dir_all(&assets).unwrap();
    for name in ["a.fbx", "b.fbx"] {
        std::fs::write(assets.join(name), "x").unwrap();
    }
    let root = assets.to_string_lossy().replace('/', "\\");
    let mut state = State::default();
    state.open(base.join("data"), Arc::new(|| {}));
    let mut rt = runtime(state);
    wait(&mut rt, "load", |s| s.loaded);
    rt.update(|s, _| s.add_folders(vec![PathBuf::from(&root)]));
    wait(&mut rt, "scan", |s| s.hits.len() == 2);
    rt.update(|s, _| s.new_collection(Vec::new()));
    wait(&mut rt, "create", |s| s.rename.is_some());
    press(&mut rt, Key::Escape);
    let id = rt.state.lists.collections[0].id;
    let row = rt.find(&format!("collection-{id}")).expect("row");

    let a = PathBuf::from(format!(r"{root}\a.fbx"));
    let other = PathBuf::from(format!(r"{root}\not there.fbx"));
    rt.drag_files(vec![a.clone()], Some(row));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.browse.drop_over, Some(id));
    rt.drop_files(vec![a.clone(), other.clone()], Some(row));
    wait(&mut rt, "add", |s| s.lists.collections[0].files.len() == 1);
    assert_eq!(rt.state.browse.drop_over, None);
    let said = rt.state.error.take();
    assert_eq!(
        said.as_deref(),
        Some("Only indexed files can be collected.")
    );

    // the grid of the collection takes files too, but not its own
    rt.update(|s, _| s.set_place(Place::Collection(id)));
    settle(&mut rt);
    let grid = rt.find("grid-area").expect("grid");
    rt.drag_files(vec![a.clone()], Some(grid));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.browse.drop_over, None);
    rt.drag_files_leave();
    let b = PathBuf::from(format!(r"{root}\b.fbx"));
    rt.drop_files(vec![b], Some(grid));
    wait(&mut rt, "add to grid", |s| s.hits.len() == 2);
    assert!(rt.state.error.is_none());
    drop(rt);
    std::fs::remove_dir_all(base).ok();
}

#[test]
fn a_drag_carries_a_stack_and_dims_what_is_dragged() {
    let mut state = State::default();
    demo::demo(&mut state);
    let paths: Vec<String> = state.hits.iter().map(|f| f.path.clone()).collect();
    state.select_all();
    let item = state.tile_drag(&paths[0], 2.0).expect("files");
    assert_eq!(item.paths().len(), paths.len());
    assert!(item.drops_within_app());
    let picture = item.drag_image().expect("picture");
    // three cards of 64 points, two steps apart, and room for the badge
    assert_eq!(picture.points(), Some((76.0, 86.0)));
    // to look at
    let out = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/drag.png");
    std::fs::write(out, picture.png_data()).unwrap();
    state.browse.dragging = Some(paths[0].clone());
    assert!(state.is_dragged(&paths[1]));
    state.selection.clear();
    assert!(!state.is_dragged(&paths[1]));
    let one = state.tile_drag(&paths[0], 1.0).expect("a file");
    assert_eq!(
        one.drag_image().and_then(|p| p.points()),
        Some((64.0, 64.0))
    );
}

// not a benchmark, only that nothing is quadratic or slow to notice
#[test]
fn everything_selected_stays_quick() {
    let files: Vec<_> = (0..47_000)
        .map(|i| Arc::new(File::new(format!(r"D:\Library\f{i:06}.png"), 1, 0)))
        .collect();
    let mut state = State::default();
    state.apply(Update::Library(Arc::new(Library::new(
        vec![r"D:\Library".into()],
        files,
    ))));
    state.hits = state.lib.files.clone();
    let last = state.hits[46_999].path.clone();
    let time = |what: &str, start: Instant| println!("{what}: {:?}", start.elapsed());
    state.select_all();
    let start = Instant::now();
    assert_eq!(state.drag_item(&last).paths().len(), 47_000);
    time("drag item", start);
    let start = Instant::now();
    state.tile_drag(&last, 1.0);
    time("drag with picture", start);
    let start = Instant::now();
    state.click(&last, Mods::NONE);
    time("click", start);
    state.select_all();
    let start = Instant::now();
    state.selection.refresh(&state.lib.files, None);
    time("refresh", start);
}

#[test]
fn a_zip_opens_as_a_folder() {
    let mut rt = scene(demo_grid::zip);
    let zip = r"D:\Library\Packs\props.zip";
    rt.update(|s, _| s.set_place(Place::Folder(r"D:\Library\Packs".into())));
    settle(&mut rt);
    pick(&mut rt, "props.zip", false, false);
    press(&mut rt, Key::Enter);
    assert!(rt.state.place == Place::Folder(zip.into()));
    wait(&mut rt, "open", |s| s.hits.len() == 4);
}

#[test]
fn a_packed_file_is_shown_as_its_zip_and_dragged_as_a_real_one() {
    let folder = std::env::temp_dir().join(format!("yoink-ui-zip-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let zip = folder.join("props.zip");
    let mut out = zip::ZipWriter::new(std::fs::File::create(&zip).unwrap());
    let options = zip::write::SimpleFileOptions::default();
    out.start_file("wood.png", options).unwrap();
    out.finish().unwrap();
    let file =
        |path: &std::path::Path| Arc::new(File::new(path.to_str().unwrap().to_owned(), 0, 1));
    let packed = zip.join("wood.png");
    let lib = Library::new(
        vec![folder.to_str().unwrap().to_owned()],
        vec![file(&zip), file(&packed)],
    );
    let mut rt = app();
    rt.update(|s, _| s.apply(Update::Library(Arc::new(lib))));
    settle(&mut rt);
    pick(&mut rt, "wood.png", false, false);
    rt.take_path_requests();
    rt.update(|s, tx| s.reveal_selected(tx));
    assert_eq!(rt.take_path_requests()[0].path, zip);

    let path = packed.to_str().unwrap();
    let dragged = rt.state.drag_item(path).paths().to_vec();
    assert_ne!(dragged, std::slice::from_ref(&packed));
    assert!(dragged[0].is_file());
    // our own collections take the packed file, not the copy
    rt.update(|s, _| {
        s.collect(1, &dragged);
        assert!(s.error.is_some());
        s.error = None;
        s.browse.dragging = Some(path.to_owned());
        s.collect(1, &dragged);
    });
    assert_eq!(rt.state.error, None);
    std::fs::remove_dir_all(dragged[0].parent().unwrap()).unwrap();
    std::fs::remove_dir_all(folder).unwrap();
}
