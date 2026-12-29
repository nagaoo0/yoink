//! the right click menu of a file, the same in grid and list

use rune::{El, PointerPress, Tx};
use rune_kit::{Kit, Menu, MenuEntry, MenuItem};
use yoink::thumbs::has_maker;

use crate::preview;
use crate::state::{Place, State};
use crate::theme;

pub struct ContextMenu {
    // the file clicked
    path: String,
    at: PointerPress,
    collections_open: bool,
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
        collections_open: false,
    });
}

fn reveal(s: &mut State, path: &str, tx: &mut Tx) {
    if s.selection.get(path).is_some_and(|f| f.missing) {
        s.error = Some("This file is missing, there is nothing to show.".into());
    } else if let Err(e) = tx.reveal_path(path) {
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
    if let Some(file) = similar {
        list = list.item(item("Find similar", move |s, _| {
            s.find_similar(file.clone())
        }));
    }
    list.item(item("Show in Explorer", move |s, tx| reveal(s, &shown, tx)))
        .item(item("Show in its folder", move |s, _| {
            open_folder(s, &folder_of)
        }))
        .item(item(copy, State::copy_paths))
        .separator()
        .item(
            MenuItem::new("Add to collection")
                .submenu(collections, menu.collections_open)
                .on_submenu(|s: &mut State, open| {
                    if let Some(menu) = &mut s.views.menu {
                        menu.collections_open = open;
                    }
                }),
        )
        .item(item("Export", State::export_last))
        .build_overlay(kit, layer);
}
