//! the source folders: adding, dropping, naming, their menu and removing

use std::collections::HashSet;
use std::path::PathBuf;

use rune::{El, FileDialogOptions, PointerPress, Tx, col, row, spacer, text};
use rune_kit::{Kit, MenuItem, context_menu};

use crate::format::grouped;
use crate::state::{State, folder_name, parent_folder};
use crate::team_view;
use crate::theme;
use crate::widgets::filled_button;

#[derive(Default)]
pub struct Sources {
    // the folder that was right clicked, and where
    pub menu: Option<(String, PointerPress)>,
    // waiting for a yes to being removed
    pub remove: Option<String>,
}

/// asks for folders, several at once
pub fn pick_folders(tx: &mut Tx) {
    let options = FileDialogOptions {
        title: "Add folders (Ctrl+click picks several)".into(),
        ..Default::default()
    };
    tx.open_folders(options, |s: &mut State, answer, _| match answer {
        Ok(Some(paths)) => s.add_folders(paths),
        Ok(None) => {}
        Err(e) => s.error = Some(format!("Could not show the folder dialog: {e}")),
    });
}

/// the name of a source folder, with as much of its path as it takes to tell it from the others
pub fn root_name(root: &str, roots: &[String]) -> String {
    let name = folder_name(root);
    let lower = name.to_lowercase();
    let mut others: Vec<&str> = roots
        .iter()
        .filter(|r| *r != root && folder_name(r).to_lowercase() == lower)
        .map(String::as_str)
        .collect();
    let mut parents = Vec::new();
    let mut at = parent_folder(root);
    // walk up until no namesake has the same folders above it
    let mut above: Vec<Option<String>> = others.iter().map(|r| parent_folder(r)).collect();
    while !others.is_empty()
        && let Some(parent) = at
    {
        let part = folder_name(&parent).to_lowercase();
        parents.push(folder_name(&parent).to_owned());
        at = parent_folder(&parent);
        let same = |p: &Option<String>| {
            p.as_deref()
                .is_some_and(|p| folder_name(p).to_lowercase() == part)
        };
        (others, above) = others
            .into_iter()
            .zip(above)
            .filter(|(_, p)| same(p))
            .map(|(r, p)| (r, p.as_deref().and_then(parent_folder)))
            .unzip();
    }
    if parents.is_empty() {
        return name.to_owned();
    }
    parents.reverse();
    format!("{name} ({})", parents.join("\\"))
}

impl State {
    /// folders dropped onto the window; a drag of our own tiles is not for it
    pub fn drop_folders(&mut self, paths: &[PathBuf]) {
        if self.browse.dragging.is_some() {
            return;
        }
        if let Some(indexer) = &self.indexer {
            indexer.drop_folders(paths.to_vec());
        }
    }

    /// how many files of this source are tagged, rated, labelled or in a collection
    pub fn marked_below(&self, root: &str) -> usize {
        let root = root.trim_end_matches('\\');
        let below = |p: &&String| {
            p.strip_prefix(root)
                .is_some_and(|rest| rest.starts_with('\\'))
        };
        let tags = self.lists.tags.iter().flat_map(|t| t.files.iter());
        let collections = self.lists.collections.iter().flat_map(|c| c.files.iter());
        let given = tags.chain(collections).chain(self.lists.marks.keys());
        let marked: HashSet<&String> = given.filter(below).collect();
        marked.len()
    }

    /// removes at once, unless there is something of the user's to lose sight of
    pub fn ask_remove(&mut self, root: &str) {
        if self.marked_below(root) == 0 {
            self.remove_folder(root);
        } else {
            self.sources.remove = Some(root.to_owned());
        }
    }

    pub fn open_source_menu(&mut self, root: &str, press: PointerPress) {
        self.sources.menu = Some((root.to_owned(), press));
    }

    pub(crate) fn rescan_folder(&mut self, root: &str) {
        if let Some(indexer) = &self.indexer {
            indexer.rescan(root);
        }
    }

    pub(crate) fn show_folder(&mut self, root: &str, tx: &mut Tx) {
        if let Err(e) = tx.reveal_path(yoink::packed::container(root)) {
            self.error = Some(format!("Could not open Explorer: {e}"));
        }
    }
}

// an item that closes the menu and then acts on its folder
fn item(label: &str, root: &str, act: fn(&mut State, &str, &mut Tx)) -> MenuItem {
    let root = root.to_owned();
    MenuItem::new(label).on_select_tx(move |s: &mut State, tx| {
        s.sources.menu = None;
        act(s, &root, tx);
    })
}

/// the right click menu of a source folder; the element goes anywhere in the window
pub fn menu(s: &State, kit: &Kit, layer: &mut Vec<El>) -> Option<El> {
    let (root, press) = s.sources.menu.as_ref()?;
    // a shared folder that is no longer a source of its own has no rescan or removal
    let source = s.lib.roots.contains(root);
    let (label, act) = team_view::action(s, root);
    let target = root.clone();
    let team = MenuItem::new(label).on_select(move |s: &mut State| {
        s.sources.menu = None;
        act(s, &target);
    });
    let mut menu = context_menu("source-menu", col(), Some(*press))
        .label(folder_name(root).to_owned())
        .on_close(|s: &mut State| s.sources.menu = None);
    if source {
        menu = menu.item(item("Rescan", root, |s, root, _| s.rescan_folder(root)));
    }
    menu = menu
        .item(item("Show in Explorer", root, State::show_folder))
        .item(team);
    if source {
        menu = menu.separator().item(item(
            "Remove from Yoink (keeps files)",
            root,
            |s, root, _| s.ask_remove(root),
        ));
    }
    Some(menu.build(kit, layer))
}

/// the question before removing a folder with tagged or collected files
pub fn confirm(s: &State) -> Option<El> {
    let root = s.sources.remove.clone()?;
    let n = s.marked_below(&root);
    let files = if n == 1 {
        "file in it is"
    } else {
        "files in it are"
    };
    let note = format!(
        "{} {files} tagged, rated, labelled or in a collection. The folder only leaves Yoink: every file stays on disk, and adding it again brings all of that back.",
        grouped(n)
    );
    let dialog = col()
        .key("dialog")
        .role("dialog")
        .label("Remove folder")
        .modal(true, |s: &mut State| s.sources.remove = None)
        .w(theme::DIALOG_W)
        .padding(theme::GAP_WIDE)
        .gap(theme::GAP_WIDE)
        .radius(theme::RADIUS_TILE)
        .fill(theme::panel())
        .border(theme::LINE_W, theme::line())
        .child(
            text(format!("Remove \"{}\" from Yoink?", folder_name(&root)))
                .w_full()
                .font(theme::TITLE)
                .color(theme::text())
                .truncate_middle(),
        )
        .child(
            text(note)
                .w_full()
                .wrap()
                .font(theme::BODY)
                .color(theme::text_dim()),
        )
        .child(
            row()
                .gap(theme::GAP)
                .child(spacer())
                .child(
                    filled_button("cancel-remove", "Cancel")
                        .on_press(|s: &mut State| s.sources.remove = None),
                )
                .child(
                    filled_button("confirm-remove", "Remove").on_press(move |s: &mut State| {
                        s.sources.remove = None;
                        s.remove_folder(&root);
                    }),
                ),
        );
    Some(
        col()
            .key("scrim")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(theme::scrim())
            .center()
            .child(dialog),
    )
}
