//! state of the grid and sidebar extras: sorting, dragging onto collections, offline folders

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use rune::{DragItem, Tx};
use yoink::library::{Sort, SortBy};
use yoink::stacks::Stacks;

use crate::drag_picture;
use crate::settings::Settings;
use crate::state::{Place, State};

/// the order kept from last time; the default if there is none
pub fn saved_sort(settings: &Settings) -> Sort {
    let named = SORTS.iter().find(|(_, name)| *name == settings.sort);
    named.map_or_else(Sort::default, |&(by, _)| Sort {
        by,
        descending: settings.sort_descending,
    })
}

#[derive(Default)]
pub struct Browse {
    pub sort: Sort,
    // picked while there was text to search for, never saved
    pub search_sort: Option<Sort>,
    pub sort_open: bool,
    // the tile being dragged
    pub dragging: Option<String>,
    // when the pointer last moved over the files or pressed one
    pub pointed: Option<f64>,
    // the collection a drag is over
    pub drop_over: Option<i64>,
    // where the cursor was in the hits, which saves looking for it
    pub cursor_at: usize,
    // of the hits shown
    pub stacks: Stacks,
    // the keys of the stacks that are open
    pub open_stacks: HashSet<u64>,
    // how many files the search found, those inside stacks too
    pub found: usize,
}

/// in the order of the menu. the names are what settings.json keeps
pub const SORTS: &[(SortBy, &str)] = &[
    (SortBy::Relevance, "Best match"),
    (SortBy::Name, "Name"),
    (SortBy::Type, "Type"),
    (SortBy::Extension, "Extension"),
    (SortBy::Size, "Size"),
    (SortBy::Modified, "Date modified"),
    (SortBy::Rating, "Rating"),
];

/// seconds after the pointer has moved in which changed files wait, so that a click hits
/// what it was aimed at
const AIM: f64 = 0.5;

impl State {
    /// whether the files have to stay where they are for now
    pub fn hold_files(&self, tx: &mut Tx) -> bool {
        // a tile that moves while it's dragged is never told that the drag ended
        if self.browse.dragging.is_some() {
            return true;
        }
        // what the user asked for comes at once
        if self.scroll_top || self.related.reveal.is_some() {
            return false;
        }
        let left = self.browse.pointed.map_or(0.0, |at| at + AIM - tx.clock());
        if left > 0.0 {
            tx.wake_after(Duration::from_secs_f64(left));
        }
        left > 0.0
    }

    /// whether there is text to search for, typed or kept in a saved search
    pub fn searching(&self) -> bool {
        let saved = match self.place {
            Place::Collection(id) => self.collection(id).and_then(|c| c.query.as_ref()),
            _ => None,
        };
        !self.query.text.trim().is_empty()
            || saved.is_some_and(|q| !q.text.trim().is_empty())
            || self.similar_to().is_some()
    }

    /// the order in use: a search has the best hits first unless told otherwise
    pub fn sort(&self) -> Sort {
        if self.searching() {
            self.browse.search_sort.unwrap_or_default()
        } else {
            self.browse.sort
        }
    }

    /// picking the current order again turns it round
    pub fn sort_by(&mut self, by: SortBy) {
        let sort = self.sort();
        let descending = if sort.by == by {
            !sort.descending
        } else {
            // the largest, the newest and the best come first
            matches!(by, SortBy::Size | SortBy::Modified | SortBy::Rating)
        };
        self.set_sort(Sort { by, descending });
    }

    pub fn set_sort(&mut self, sort: Sort) {
        if self.sort() == sort {
            return;
        }
        if self.searching() {
            self.browse.search_sort = Some(sort);
        } else {
            self.browse.sort = sort;
            let named = SORTS.iter().find(|(by, _)| *by == sort.by);
            self.settings.sort = named.map_or_else(String::new, |(_, name)| (*name).to_owned());
            self.settings.sort_descending = sort.descending;
            self.save_settings();
        }
        self.query_changed();
    }

    /// whether this tile is one of those being dragged
    pub fn is_dragged(&self, path: &str) -> bool {
        self.browse.dragging.as_deref().is_some_and(|origin| {
            origin == path || self.selection.contains(origin) && self.selection.contains(path)
        })
    }

    /// what a drag from this tile carries, with its picture; nothing for a missing file
    pub fn tile_drag(&self, path: &str, scale: f32) -> Option<DragItem> {
        let item = self.drag_item(path);
        if item.paths().is_empty() {
            return None;
        }
        Some(
            match drag_picture::stack(self, path, item.paths().len(), scale) {
                Some(picture) => item.image(picture),
                None => item,
            },
        )
    }

    /// files dropped on a collection; only those in the index can be kept in one
    pub fn collect(&mut self, id: i64, paths: &[PathBuf]) {
        self.browse.drop_over = None;
        // a drag of ours carries temporary copies of packed files, so take the files dragged
        let own: Option<Vec<PathBuf>> = self.browse.dragging.as_deref().map(|origin| {
            let dragged = if self.selection.contains(origin) {
                self.selection.present_paths()
            } else {
                vec![origin.to_owned()]
            };
            dragged.into_iter().map(PathBuf::from).collect()
        });
        let paths = own.as_deref().unwrap_or(paths);
        let files = &self.lib.files;
        let known: Vec<String> = paths
            .iter()
            .filter_map(|p| p.to_str())
            .filter(|p| files.binary_search_by(|f| f.path.as_str().cmp(p)).is_ok())
            .map(str::to_owned)
            .collect();
        if known.len() < paths.len() {
            self.error = Some("Only indexed files can be collected.".into());
        }
        if !known.is_empty() {
            self.add_to(id, known);
        }
    }

    /// the folder of the library that cannot be read, if the place is in one
    pub fn offline_root(&self) -> Option<&str> {
        let Place::Folder(folder) = &self.place else {
            return None;
        };
        let mut offline = self.lib.offline.iter().map(String::as_str);
        offline.find(|root| {
            folder
                .strip_prefix(root.trim_end_matches('\\'))
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'))
        })
    }

    /// whether a chip, a tag or an extension narrows what is shown
    pub fn filtered(&self) -> bool {
        self.chips.contains(&true)
            || !self.tagged.is_empty()
            || !self.views.extensions.on.is_empty()
            || self.stars > 0
            || !self.labels.is_empty()
            || self.origin_filter.is_some()
    }

    pub fn copy_paths(&mut self, tx: &mut Tx) {
        let paths = self.selection.present_paths();
        if paths.is_empty() {
            self.error = Some("Missing files have no path to copy.".into());
        } else {
            tx.copy(paths.join("\r\n"));
        }
    }
}
