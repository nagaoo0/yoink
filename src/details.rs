use std::sync::Arc;

use rune::{El, ScrollSpec, col, row, text};
use rune_kit::{Kit, ScrollBar};
use yoink::library::File;
use yoink::thumbs::SIDE;

use crate::compare;
use crate::exporting::export_button;
use crate::format::{date_label, grouped, size_label};
use crate::grid::extension;
use crate::marking;
use crate::material_view;
use crate::related;
use crate::scrollbar::kit_style;
use crate::state::{CHIPS, Place, State, parent_folder};
use crate::team_view;
use crate::theme;
use crate::unreal_info;
use crate::widgets::{filled_button, note, thumbnail};

pub fn details(s: &State, kit: &Kit) -> El {
    let panel = col()
        .key("details")
        .role("complementary")
        .label("Details")
        .w(s.details_w)
        .shrink_by(0.0)
        .h_full()
        .fill(theme::panel());
    if s.selection.is_empty() {
        return panel.child(note(
            "Nothing selected".into(),
            "Click a file to see its details.",
        ));
    }
    let body = col().w_full().padding(theme::GAP_WIDE).gap(theme::GAP_WIDE);
    let body = match s.selection.single() {
        Some(file) => one(s, body, file),
        None => several(s, body),
    };
    panel.child(
        col()
            .key("details-scroll")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(related::sections(s, collections(s, body)))
            .scroll_bar_styled(kit_style(kit)),
    )
}

// a share of a row, at the full size of a thumbnail
fn preview(s: &State, file: &Arc<File>) -> El {
    thumbnail(s, file, SIDE as f32, true)
        .w(0.0)
        .grow(1.0)
        .h_full()
}

fn title(name: String) -> El {
    text(name)
        .key("name")
        .w_full()
        .wrap()
        .wrap_anywhere()
        .font(theme::TITLE)
        .color(theme::text())
}

pub(crate) fn fact(label: &'static str, value: El) -> El {
    row()
        .w_full()
        .items_start()
        .child(
            text(label)
                .w(theme::FACT_LABEL_W)
                .shrink_by(0.0)
                .wrap()
                .font(theme::LABEL)
                .color(theme::text_dim()),
        )
        .child(col().w(0.0).grow(1.0).child(value))
}

pub(crate) fn value(value: String) -> El {
    text(value)
        .w_full()
        .wrap()
        .wrap_anywhere()
        .font(theme::LABEL)
        .color(theme::text())
}

fn copy_button(label: &str) -> El {
    filled_button("copy", label).on_press(State::copy_paths)
}

fn one(s: &State, body: El, file: &Arc<File>) -> El {
    let format = row()
        .gap(theme::GAP)
        .child(
            text(extension(file.name()))
                .font(theme::CAPTION)
                .color(theme::kind_color(file.kind)),
        )
        .child(if file.missing {
            text("Missing").font(theme::CAPTION).color(theme::danger())
        } else {
            text(size_label(file.size))
                .font(theme::CAPTION)
                .color(theme::text_dim())
        });
    let modified = if file.missing {
        "Unknown".into()
    } else {
        date_label(file.modified)
    };
    let mut facts = col()
        .w_full()
        .gap(theme::GAP)
        .child(fact("Kind", value(file.kind.label().into())));
    for (label, words) in unreal_info::facts(s, file) {
        facts = facts.child(fact(label, value(words)));
    }
    for (label, words) in s.related.file_facts(file, &s.lib) {
        facts = facts.child(fact(label, value(words.clone())));
    }
    if let Some(count) = s.previews.as_ref().and_then(|p| p.triangles(&file.path)) {
        facts = facts.child(fact("Triangles", value(grouped(count as usize))));
    }
    if let Some((repo, change)) = s.git.info(&file.path) {
        facts = facts.child(fact("Repository", value(repo.name.clone())));
        let state = match &repo.status {
            Ok(status) => {
                let branch = status.branch.as_deref().unwrap_or("detached");
                facts = facts.child(fact("Branch", value(branch.to_owned())));
                change.map(|c| c.words().to_owned())
            }
            Err(why) => Some(format!("Not checked: {why}")),
        };
        if let Some(state) = state {
            facts = facts.child(fact("Git", value(state)));
        }
    }
    let pointer = s.pointer(file);
    if let Some(real) = pointer {
        facts = facts.child(fact(
            "Git LFS",
            value(format!("Not downloaded ({})", size_label(real))),
        ));
    }
    let download = pointer
        .is_some()
        .then(|| download_button(s).on_press(State::download_selected));
    body.child(
        row()
            .w_full()
            .h(s.preview_h)
            .shrink_by(0.0)
            .child(crate::preview::inline(s, file)),
    )
    .child(crate::widgets::vhandle(
        "preview-handle",
        |s| &mut s.preview_h,
        1.0,
        (theme::PREVIEW_MIN, theme::PREVIEW_MAX),
    ))
    .child(
        col()
            .w_full()
            .gap(theme::GAP_TIGHT)
            .child(title(file.name().to_owned()))
            .child(format)
            .children(team_view::changed(s, &file.path)),
    )
    .child(marking::section(s))
    .children(download)
    .child(export_button(s))
    .children(unreal_info::export_note(s))
    .children(material_view::section(s))
    .child(
        row()
            .w_full()
            .gap(theme::GAP)
            .child(
                filled_button("reveal", "Show in Explorer")
                    .grow(1.0)
                    .on_press(State::reveal_selected),
            )
            .child(copy_button("Copy path").grow(1.0)),
    )
    .child(
        facts
            .child(fact("Modified", value(modified)))
            .child(fact("Folder", folder_link(file)))
            .key(format!("facts-{}", file.path)),
    )
}

// pressing it opens the folder here; a missing file has nothing to show there
fn folder_link(file: &Arc<File>) -> El {
    let folder = parent_folder(&file.path).unwrap_or_default();
    let words = value(folder.clone()).font(theme::MONO);
    if file.missing {
        return words;
    }
    let go = file.clone();
    col()
        .key("open-folder")
        .role("button")
        .label(format!("Open folder {folder}"))
        .help("Show in its folder")
        .w_full()
        .radius(theme::RADIUS)
        .hover_fill(theme::hover())
        .focusable(true)
        .press_on_return()
        .focus_ring(theme::MARK_W, theme::MARK_W, theme::focus())
        .child(words.color(theme::accent_hover()))
        .on_press(move |s: &mut State| s.show_in_folder(&go))
}

fn download_button(s: &State) -> El {
    let busy = s.git.downloading();
    let label = if busy { "Downloading" } else { "Download" };
    filled_button("download", label).disabled(busy)
}

/// whether some of a selection is still to download. remembered, so that a large
/// one is not read from disk on every draw
pub(crate) fn any_pointer(s: &State) -> bool {
    let key = (
        s.selection.mark(),
        Arc::as_ptr(&s.lib) as usize,
        s.git.repos.len(),
    );
    if let Some((of, any)) = s.pointers.get()
        && of == key
    {
        return any;
    }
    let any = s.small_in_repos().take(500).any(|f| s.pointer(f).is_some());
    s.pointers.set(Some((key, any)));
    any
}

fn several(s: &State, body: El) -> El {
    let n = grouped(s.selection.len());
    let files = s.selection.sample(4);
    let mut tiles = col()
        .w_full()
        .h(s.preview_h)
        .shrink_by(0.0)
        .gap(theme::GAP_TIGHT);
    for pair in files.chunks(2) {
        let cells = row()
            .w_full()
            .h(0.0)
            .grow(1.0)
            .gap(theme::GAP_TIGHT)
            .children(pair.iter().map(|f| preview(s, f)));
        tiles = tiles.child(cells);
    }
    let mut facts = col()
        .w_full()
        .gap(theme::GAP)
        .child(fact("Total size", value(size_label(s.selection.bytes()))));
    for (label, kinds) in CHIPS {
        let count: usize = kinds.iter().map(|&k| s.selection.count(k)).sum();
        if count > 0 {
            facts = facts.child(fact(label, value(grouped(count))));
        }
    }
    body.child(tiles)
        .child(crate::widgets::vhandle(
            "preview-handle",
            |s| &mut s.preview_h,
            1.0,
            (theme::PREVIEW_MIN, theme::PREVIEW_MAX),
        ))
        .child(title(format!("{n} files selected")))
        .child(marking::section(s))
        .children(any_pointer(s).then(|| download_button(s).on_press(State::download_selected)))
        .children(compare::button(s))
        .child(export_button(s))
        .children(unreal_info::export_note(s))
        .children(material_view::section(s))
        .child(row().w_full().child(copy_button("Copy paths").grow(1.0)))
        .child(facts)
}

// the collections the selection is in, and adding it to more
fn collections(s: &State, body: El) -> El {
    let single = s.selection.single();
    let holds = |files: &std::collections::BTreeSet<String>| {
        single.is_some_and(|f| files.contains(&f.path))
    };
    let mut list = col().w_full().gap(theme::GAP_TIGHT).child(
        text("Collections")
            .font(theme::SECTION)
            .color(theme::text_dim()),
    );
    for c in s.lists.collections.iter().filter(|c| holds(&c.files)) {
        let id = c.id;
        list = list.child(
            filled_button(format!("in-{id}"), &c.name)
                .on_press(move |s: &mut State| s.set_place(Place::Collection(id))),
        );
    }
    if let Place::Collection(id) = s.place {
        list = list.child(
            filled_button("remove-from", "Remove from collection")
                .on_press(move |s: &mut State| s.remove_selection_from(id)),
        );
    }
    list = list.child(
        filled_button("add", "Add to collection")
            .checked(s.adding)
            .on_press(|s: &mut State| s.adding = !s.adding),
    );
    if s.adding {
        for c in s.lists.collections.iter().filter(|c| !holds(&c.files)) {
            if s.place == Place::Collection(c.id) {
                continue;
            }
            let id = c.id;
            list = list.child(
                filled_button(format!("add-to-{id}"), &c.name)
                    .on_press(move |s: &mut State| s.add_selection_to(id)),
            );
        }
        list = list.child(
            filled_button("add-to-new", "New collection")
                .on_press(|s: &mut State| s.new_collection(s.selection.paths())),
        );
    }
    body.child(list)
}
