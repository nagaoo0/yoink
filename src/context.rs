//! the right click menu of a file, the same in grid and list

use rune::{El, PointerPress, Tx};
use rune_kit::{Kit, Menu, MenuEntry, MenuItem};
use yoink::marks::{Give, Label};
use yoink::packed;
use yoink::thumbs::has_maker;

use crate::exporting::Target;
use crate::marking::stars_name;
use crate::preview;
use crate::state::{Place, State};
use crate::tags::counted;
use crate::theme;

pub struct ContextMenu {
    // the file clicked
    path: String,
    at: PointerPress,
    open: Option<Sub>,
}

#[derive(Clone, Copy, PartialEq)]
enum Sub {
    Collections,
    Rating,
    Label,
}

/// an unselected file is selected first, a selected one keeps the others
pub fn open(s: &mut State, path: &str, at: PointerPress) {
    if !s.selection.contains(path) {
        s.click(path, rune::Mods::NONE);
    }
    s.cursor = Some(path.to_owned());
    s.views.menu = Some(ContextMenu {
        path: path.to_owned(),
        at,
        open: None,
    });
}

fn reveal(s: &mut State, path: &str, tx: &mut Tx) {
    if s.selection.get(path).is_some_and(|f| f.missing) {
        s.error = Some("This file is missing, there is nothing to show.".into());
    } else if let Err(e) = tx.reveal_path(packed::container(path)) {
        s.error = Some(format!("Could not open Explorer: {e}"));
    }
}

fn open_folder(s: &mut State, path: &str) {
    match s.selection.get(path).cloned() {
        Some(file) if !file.missing => s.show_in_folder(&file),
        _ => s.error = Some("This file is missing, there is nothing to show.".into()),
    }
}

// an item that closes the menu and then acts
fn item(label: &str, act: impl Fn(&mut State, &mut Tx) + 'static) -> MenuItem {
    MenuItem::new(label).on_select_tx(move |s: &mut State, tx: &mut Tx| {
        s.views.menu = None;
        act(s, tx);
    })
}

fn submenu(menu: &ContextMenu, which: Sub, label: &str, entries: Vec<MenuEntry>) -> MenuItem {
    MenuItem::new(label)
        .submenu(entries, menu.open == Some(which))
        .on_submenu(move |s: &mut State, open| {
            let Some(menu) = &mut s.views.menu else {
                return;
            };
            // one closing must not shut another that has just opened
            if open {
                menu.open = Some(which);
            } else if menu.open == Some(which) {
                menu.open = None;
            }
        })
}

pub fn menu(s: &State, kit: &Kit, layer: &mut Vec<El>) {
    let Some(menu) = &s.views.menu else { return };
    let path = menu.path.clone();
    let here = match s.place {
        Place::Collection(id) => Some(id),
        _ => None,
    };
    let mut collections: Vec<MenuEntry> = s
        .lists
        .collections
        .iter()
        .filter(|c| Some(c.id) != here)
        .map(|c| {
            let id = c.id;
            MenuEntry::item(item(&c.name, move |s, _| s.add_selection_to(id)))
        })
        .collect();
    collections.push(MenuEntry::item(item("New collection", |s, _| {
        s.new_collection(s.selection.paths())
    })));
    let (preview_of, shown, folder_of) = (path.clone(), path.clone(), path.clone());
    let copy = if s.selection.len() > 1 {
        "Copy paths"
    } else {
        "Copy path"
    };
    let similar = s.selection.get(&menu.path).cloned();
    let similar = similar.filter(|_| has_maker(&menu.path));
    let mut list = Menu::new("file-menu")
        .label("File")
        .at(menu.at.x, menu.at.y)
        .open(true)
        .min_width(theme::MENU_W)
        .focus_return(path)
        .on_close(|s: &mut State| s.views.menu = None)
        .item(item("Open preview", move |s, tx| {
            s.cursor = Some(preview_of.clone());
            preview::open_current(s, tx);
        }));
    if crate::compare::offered(s).is_some() {
        list = list.item(item("Compare", |s, _| s.open_compare()));
    }
    if let Some(file) = similar {
        list = list.item(item("Find similar", move |s, _| {
            s.find_similar(file.clone())
        }));
    }
    if let Some(file) = s.selection.get(&menu.path).cloned()
        && s.browse.stacks.get(&file).is_some()
    {
        let label = if s.in_open_stack(&file) {
            "Close stack"
        } else {
            "Open stack"
        };
        list = list.item(item(label, move |s, _| s.toggle_stack(&file)));
    }
    let mut stacks = s.selected_stacks().map(|s| s.key);
    if let Some(first) = stacks.next() {
        let label = if stacks.any(|key| key != first) {
            "Select whole stacks"
        } else {
            "Select whole stack"
        };
        list = list.item(item(label, |s, _| s.select_whole_stacks()));
    }
    if s.holds_files(&menu.path) {
        let zip = menu.path.clone();
        list = list.item(item("Look inside", move |s, _| {
            s.set_place(Place::Folder(zip.clone()))
        }));
    }
    if let Some(archive) = packed::zip_in(&s.lib.files, &menu.path) {
        let label = format!("Copy out of the {}...", packed::format(archive));
        list = list.item(item(&label, |s, tx| s.export_to(Target::Folder, tx)));
    }
    let now = counted(s).mark;
    let give = |name: &str, give: Give| {
        item(name, move |s, _| {
            s.give_mark(give, s.selection.paths());
        })
    };
    let ratings = (0..=5).rev().map(|n| {
        let name = if n == 0 {
            "No rating".to_owned()
        } else {
            stars_name(n)
        };
        MenuEntry::item(give(&name, Give::Stars(n)).radio(now.stars == n))
    });
    let labels = Label::ALL.into_iter().map(Some).chain([None]).map(|label| {
        let name = label.map_or("No label", Label::name);
        MenuEntry::item(give(name, Give::Label(label)).radio(now.label == label))
    });
    list.item(item("Show in Explorer", move |s, tx| reveal(s, &shown, tx)))
        .item(item("Show in its folder", move |s, _| {
            open_folder(s, &folder_of)
        }))
        .item(item(copy, State::copy_paths))
        .separator()
        .item(submenu(
            menu,
            Sub::Collections,
            "Add to collection",
            collections,
        ))
        .item(submenu(menu, Sub::Rating, "Rating", ratings.collect()))
        .item(submenu(menu, Sub::Label, "Label", labels.collect()))
        .item(item("Export", State::export_last))
        .build_overlay(kit, layer);
}
