use rune::{Color, DragItem, El, Key, KeyEvent, ScrollSpec, Tx, col, el, icon, row, text};
use rune_kit::glyphs::WARNING;
use yoink::library::File;
use yoink::packed;

use crate::format::size_label;
use crate::sources;
use crate::state::{Place, State, folder_name};
use crate::widgets::{filled_button, note, thumbnail};
use crate::{context, list, marking, scrollbar, stacking, theme};

pub fn add_folder_button(key: &'static str) -> El {
    filled_button(key, "Add folder")
        .h(theme::SEARCH_H)
        .px(theme::GAP_WIDE)
        .on_press(|_: &mut State, tx: &mut Tx| sources::pick_folders(tx))
}

// columns and tile width that fill the row exactly
fn layout(s: &State) -> (usize, f32) {
    let size = theme::TILE_SIZES[s.tile];
    // the first frame has not been measured yet
    let width = if s.grid_w > 0.0 { s.grid_w } else { 800.0 };
    let inner = width - 2.0 * theme::GAP_WIDE;
    let cols = ((inner + theme::GAP) / (size + theme::GAP))
        .floor()
        .max(1.0);
    let tile = ((inner - theme::GAP * (cols - 1.0)) / cols).floor();
    (cols as usize, tile)
}

pub fn columns(s: &State) -> usize {
    if s.settings.list { 1 } else { layout(s).0 }
}

/// files per row and how far apart the rows are, in either view
pub fn rows(s: &State) -> (usize, f32) {
    if s.settings.list {
        return (1, theme::LIST_ROW_H);
    }
    let (columns, width) = layout(s);
    (columns, tile_height(width) + theme::GAP)
}

// the thumbnail is square
fn tile_height(width: f32) -> f32 {
    theme::TILE_PAD
        + (width - 2.0 * theme::TILE_PAD)
        + theme::TILE_NAME_GAP
        + name_height()
        + theme::TILE_FACTS_GAP
        + theme::CAPTION.line_height
        + theme::TILE_BOTTOM
}

// room for two lines, so that tiles with short names line up with the rest
fn name_height() -> f32 {
    2.0 * theme::LABEL.line_height
}

fn unavailable(root: &str) -> String {
    format!("{root} is not available. Connect the drive or remove the folder.")
}

fn remove_button(root: &str) -> El {
    let root = root.to_owned();
    filled_button("remove-offline", "Remove from Yoink")
        .help("Files stay on disk.")
        .on_press(move |s: &mut State| s.remove_folder(&root))
}

/// the key of a place in the grid or the list, whichever file is there
pub fn place(i: usize) -> String {
    format!("place-{i}")
}

// said above the files of a folder that cannot be read, which stay listed
fn offline_banner(root: &str) -> El {
    row()
        .key("offline")
        .w_full()
        .shrink_by(0.0)
        .px(theme::GAP_WIDE)
        .py(theme::GAP_TIGHT)
        .gap(theme::GAP)
        .center_y()
        .child(icon(&WARNING, theme::ICON).color(theme::danger()))
        .child(
            text(unavailable(root))
                .w(0.0)
                .grow(1.0)
                .wrap()
                .font(theme::LABEL)
                .color(theme::danger()),
        )
        .child(remove_button(root))
}

// whether the place holds files that are all left out because code files are
fn only_code_hidden(s: &State) -> bool {
    !s.show_code
        && match &s.place {
            Place::All => !s.lib.files.is_empty(),
            Place::Folder(f) => s.lib.counts.get(f).is_some_and(|c| c.all > 0),
            Place::Collection(id) => s.collection(*id).is_some_and(|c| !c.files.is_empty()),
        }
}

// what the grid says when it has nothing to show
fn empty(s: &State) -> Option<El> {
    if !s.loaded {
        return Some(note("Loading".into(), ""));
    }
    if s.lib.roots.is_empty() && !matches!(s.place, Place::Collection(_)) {
        let first = note(
            "Add a folder to start".into(),
            "Yoink lists what is inside. It never moves or changes your files.",
        );
        return Some(first.child(add_folder_button("add-first-folder")));
    }
    if !s.hits.is_empty() {
        return None;
    }
    let chips = s.filtered();
    let query = s.query.text.trim();
    Some(match &s.scanning {
        Some(folder) if s.lib.files.is_empty() => {
            note(format!("Scanning {}", folder_name(folder)), "")
        }
        _ if s.search.is_busy() => col(),
        _ if chips || !query.is_empty() || s.look_showing() => {
            let title = if query.is_empty() {
                "No files match these filters".into()
            } else {
                format!("No files match \"{query}\"")
            };
            let mut none = note(title, "Check the spelling or clear the filters.");
            if !query.is_empty() && s.place != Place::All {
                let button = filled_button("search-everywhere", "Search everywhere");
                none = none.child(button.on_press(|s: &mut State| s.set_place(Place::All)));
            }
            if chips {
                none = none.child(
                    filled_button("clear-from-note", "Clear filters").on_press(State::clear_chips),
                );
            }
            none
        }
        _ if s.offline_root().is_some() => {
            let root = s.offline_root().unwrap_or_default();
            note(unavailable(root), "").child(remove_button(root))
        }
        _ if only_code_hidden(s) => note("Only code files here".into(), "They are hidden.").child(
            filled_button("show-code-from-note", "Show code files").on_press(State::toggle_code),
        ),
        _ if matches!(s.place, Place::Collection(_)) => note(
            "Drag files here to collect them".into(),
            "They stay where they are on disk.",
        ),
        _ => note("This folder is empty".into(), ""),
    })
}

/// `scale` is device pixels per point
pub fn grid(s: &State, scale: f32) -> El {
    let mut area = col().key("grid-area").w_full().grow(1.0).min_h(0.0);
    if let Place::Collection(id) = s.place {
        area = takes_files(s, area, id);
    }
    // the note for an empty folder says it itself
    let filtered = s.filtered() || !s.query.text.is_empty();
    if let Some(root) = s.offline_root()
        && (!s.hits.is_empty() || filtered)
    {
        area = area.child(offline_banner(root));
    }
    if let Some(note) = empty(s) {
        return area.child(note);
    }
    if s.settings.list {
        return area.child(list::list(s, scale));
    }
    let (cols, width) = layout(s);
    let height = tile_height(width);
    let tiles = col()
        .key("grid")
        .w_full()
        .gap(theme::GAP)
        .virtual_grid(
            s.hits.len(),
            (width, height),
            |_: &State, i| place(i).into(),
            move |s: &State, i| el().child(tile(s, i, width, height, scale)),
        )
        .virtual_grid_cols(cols)
        // with a place for a key a new order costs nothing. for the path of every file in a
        // big library it's half a second
        .virtual_rows_append_only()
        .virtual_rows_version(cols);
    let viewport = col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .padding(theme::GAP_WIDE)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(tiles);
    area.child(scrollbar::main_view(&s.views.bar, "grid-scroll", viewport))
}

// the collection being shown takes files from Explorer. its own tiles are not offered
// to it, or dragging one out would light up the whole grid
fn takes_files(s: &State, area: El, id: i64) -> El {
    let over = s.browse.drop_over == Some(id);
    area.border(
        theme::LINE_W,
        if over {
            theme::accent()
        } else {
            Color::TRANSPARENT
        },
    )
    .on_drop_files(move |s: &mut State, paths, _| s.collect(id, paths))
    .accepts_drag(move |s: &State, paths| {
        s.collection(id).is_some_and(|c| {
            paths
                .iter()
                .any(|p| p.to_str().is_none_or(|p| !c.files.contains(p)))
        })
    })
    .on_drop_hover(move |s: &mut State, over, _| s.browse.drop_over = over.then_some(id))
}

pub fn extension(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((_, ext)) if !ext.is_empty() => ext.chars().take(8).collect::<String>().to_uppercase(),
        _ => "FILE".into(),
    }
}

fn tile(s: &State, i: usize, width: f32, height: f32, scale: f32) -> El {
    let file = &s.hits[i];
    let name = file.name().to_owned();
    let on = s.selection.contains(&file.path);
    let format = extension(&name);
    let ink = theme::kind_color(file.kind);
    let side = width - 2.0 * theme::TILE_PAD;
    let thumb = thumbnail(s, file, side * scale, false)
        .size(side, side)
        .shrink_by(0.0);
    let mut thumb = crate::hover::over(s, file, thumb, side * scale, scale);
    if let Some(badge) = stacking::badge(s, file) {
        let corner = Some(theme::GAP_TIGHT);
        thumb = thumb.child(badge.pin(None, corner, corner, None));
    }
    if let Some(change) = s.git.change_for(&file.path) {
        let letter = match change {
            crate::git::Change::Modified => "M",
            crate::git::Change::New => "N",
            crate::git::Change::Conflicted => "!",
        };
        thumb = thumb.child(
            text(letter.to_owned())
                .pin(Some(theme::GAP_TIGHT), None, None, Some(theme::GAP_TIGHT))
                .px(theme::GAP_TIGHT)
                .radius(theme::RADIUS)
                .fill(theme::panel())
                .font(theme::CAPTION)
                .color(theme::accent_hover())
                .help(change.words().to_owned()),
        );
    }
    if let Some(zip) = packed::zip_in(&s.lib.files, &file.path) {
        thumb = thumb.child(
            text(packed::format(zip).to_owned())
                .pin(Some(theme::GAP_TIGHT), Some(theme::GAP_TIGHT), None, None)
                .px(theme::GAP_TIGHT)
                .radius(theme::RADIUS)
                .fill(theme::panel())
                .font(theme::CAPTION)
                .color(theme::accent_hover())
                .help(format!("Inside {}", folder_name(zip))),
        );
    }
    if let Some(mark) = s.lists.marks.get(&file.path) {
        thumb = thumb.child(marking::pill(*mark));
    }
    if file.missing {
        thumb = thumb.opacity(theme::FADED);
    }
    let title = text(name.clone())
        .w_full()
        .h(name_height())
        .px(theme::TILE_TEXT_INSET)
        // names joined by underscores have no spaces to break at
        .wrap_anywhere()
        .max_lines(2)
        .elide_middle()
        .help_when_truncated(name.clone())
        .font(theme::LABEL)
        .color(theme::text());
    let facts = row()
        .w_full()
        .px(theme::TILE_TEXT_INSET)
        .gap(theme::GAP_TIGHT);
    let facts = if file.missing {
        facts
            .center_y()
            .child(icon(&WARNING, theme::ICON_SMALL).color(theme::danger()))
            .child(text("Missing").font(theme::CAPTION).color(theme::danger()))
    } else if let Some(real) = s.pointer(file) {
        facts
            .child(
                text("Not downloaded".to_owned())
                    .font(theme::CAPTION)
                    .color(theme::danger()),
            )
            .child(rune::spacer())
            .child(
                text(size_label(real))
                    .font(theme::CAPTION)
                    .color(theme::text_dim()),
            )
    } else {
        facts
            .child(text(format).font(theme::CAPTION).color(ink))
            .child(rune::spacer())
            .child(
                text(size_label(file.size))
                    .font(theme::CAPTION)
                    .color(theme::text_dim()),
            )
    };
    let border = if on { theme::MARK_W } else { theme::LINE_W };
    let tile = col()
        .size(width, height)
        // the border is painted over the padding
        .padding(theme::TILE_PAD)
        .radius(theme::RADIUS_TILE)
        .fill(if on {
            theme::selected()
        } else if s.in_open_stack(file) {
            theme::panel()
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(if on {
            theme::selected()
        } else {
            theme::panel()
        })
        .outline(
            border,
            -border,
            if on {
                theme::accent()
            } else {
                Color::TRANSPARENT
            },
        )
        .hover_border(if on {
            theme::accent_hover()
        } else {
            theme::line_strong()
        })
        .border(theme::LINE_W, Color::TRANSPARENT)
        .child(stacking::plates(s, file, thumb, side))
        .child(col().w_full().h(theme::TILE_NAME_GAP))
        .child(title)
        .child(col().w_full().h(theme::TILE_FACTS_GAP))
        .child(facts);
    file_item(s, tile, file, scale)
}

/// what a file does in the grid and the list, whatever it looks like there
pub fn file_item(s: &State, item: El, file: &File, scale: f32) -> El {
    let (press, open, menu) = (file.path.clone(), file.path.clone(), file.path.clone());
    let (drag, dragged) = (file.path.clone(), file.path.clone());
    let faded = if s.is_dragged(&file.path) {
        theme::FADED
    } else {
        1.0
    };
    item.key(file.path.as_str())
        .opacity(faded)
        .role("button")
        .label(file.name().to_owned())
        .a11y_selected(s.selection.contains(&file.path))
        .focusable(true)
        .focus_ring(theme::MARK_W, theme::MARK_W, theme::focus())
        .on_press(move |s: &mut State, tx: &mut Tx| {
            s.browse.pointed = Some(tx.clock());
            s.click(&press, tx.mods());
        })
        .on_double_press(move |s: &mut State, tx: &mut Tx| {
            s.click(&open, rune::Mods::NONE);
            s.open_selected(tx);
        })
        .on_secondary_press(move |s: &mut State, at, _| context::open(s, &menu, at))
        .on_key(|s: &mut State, ev: &KeyEvent, tx| {
            // enter shows the file rather than pressing it again
            let enter = ev.key == Key::Enter;
            if enter {
                s.open_selected(tx);
            }
            enter
        })
        .drag_out(move |s: &State| -> Option<DragItem> { s.tile_drag(&drag, scale) })
        .on_drag_start(move |s: &mut State, _| s.browse.dragging = Some(dragged.clone()))
        .on_drag_end(|s: &mut State, _, tx: &mut Tx| {
            s.browse.dragging = None;
            s.poll(tx);
        })
}
