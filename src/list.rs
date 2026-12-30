//! the list view, the switch between it and the grid, and the state of both views' extras

use std::f32::consts::PI;
use std::sync::Arc;

use rune::{Color, El, GrowthSpec, Icon, ScrollSpec, Tx, col, el, icon, row, text};
use rune_kit::glyphs::{CHEVRON_DOWN, WARNING};
use yoink::library::{File, SortBy};

use crate::context::ContextMenu;
use crate::extensions::Extensions;
use crate::format::{date_label, size_label};
use crate::marking;
use crate::scrollbar::MainBar;
use crate::selection::index_of;
use crate::state::{State, parent_folder};
use crate::widgets::{button, hline, thumbnail};
use crate::{grid, scrollbar, stacking, theme};

/// what the views of the files add to the state
#[derive(Default)]
pub struct Views {
    pub extensions: Extensions,
    pub menu: Option<ContextMenu>,
    pub bar: MainBar,
}

struct Column {
    title: &'static str,
    sort: Option<SortBy>,
    // none shares what is left
    width: Option<f32>,
    // left out of a middle column narrower than this
    from: f32,
}

const fn column(
    title: &'static str,
    sort: Option<SortBy>,
    width: Option<f32>,
    from: f32,
) -> Column {
    Column {
        title,
        sort,
        width,
        from,
    }
}

// after the thumbnail
const COLUMNS: [Column; 7] = [
    column("Name", Some(SortBy::Name), None, 0.0),
    column(
        "Type",
        Some(SortBy::Type),
        Some(theme::COLUMN_TYPE_W),
        theme::LIST_TYPE_FROM,
    ),
    column(
        "Extension",
        Some(SortBy::Extension),
        Some(theme::COLUMN_EXTENSION_W),
        0.0,
    ),
    column("Size", Some(SortBy::Size), Some(theme::COLUMN_SIZE_W), 0.0),
    column(
        "Rating",
        Some(SortBy::Rating),
        Some(theme::COLUMN_RATING_W),
        theme::LIST_MODIFIED_FROM,
    ),
    column(
        "Modified",
        Some(SortBy::Modified),
        Some(theme::COLUMN_MODIFIED_W),
        theme::LIST_MODIFIED_FROM,
    ),
    column("Folder", None, None, theme::LIST_FOLDER_FROM),
];

fn shown(s: &State) -> impl Iterator<Item = &'static Column> {
    let width = if s.grid_w > 0.0 { s.grid_w } else { 800.0 };
    COLUMNS.iter().filter(move |c| width >= c.from)
}

// one cell of a column, in the header or a row
fn cell(column: &Column) -> El {
    let cell = row().center_y().gap(theme::GAP_TIGHT);
    match column.width {
        Some(width) => cell.w(width).shrink_by(0.0),
        None => cell.w(0.0).grow(1.0).min_w(0.0),
    }
}

fn header(s: &State) -> El {
    let sort = s.sort();
    let mut header = row()
        .key("list-header")
        .w_full()
        .h(theme::ROW_H)
        .shrink_by(0.0)
        // as far in as the rows: the padding of the scroll area and of a row
        .px(theme::GAP_WIDE + theme::GAP)
        .gap(theme::GAP)
        .center_y()
        .child(el().w(theme::LIST_THUMB).shrink_by(0.0));
    for column in shown(s) {
        let on = column.sort == Some(sort.by);
        let title = text(column.title)
            .shrink()
            .min_w(0.0)
            .truncate()
            .font(theme::SECTION)
            .color(if on { theme::text() } else { theme::text_dim() });
        let Some(by) = column.sort else {
            header = header.child(cell(column).child(title));
            continue;
        };
        let way = match (on, sort.descending) {
            (false, _) => "",
            (true, false) => ", ascending",
            (true, true) => ", descending",
        };
        let name = format!("Sort by {}{way}", column.title.to_lowercase());
        let mut head = button(format!("column-{}", column.title), &name)
            .h_full()
            .px(0.0)
            .justify_start()
            .gap(theme::GAP_TIGHT)
            .child(title)
            .on_press(move |s: &mut State| s.sort_by(by));
        if on {
            let turn = if sort.descending { 0.0 } else { PI };
            head = head.child(
                icon(&CHEVRON_DOWN, theme::ICON_SMALL)
                    .color(theme::text())
                    .icon_rotation(turn),
            );
        }
        head = match column.width {
            Some(width) => head.w(width),
            None => head.w(0.0).grow(1.0).min_w(0.0).shrink_by(1.0),
        };
        header = header.child(head);
    }
    header
}

/// the header and the rows, in place of the grid
pub fn list(s: &State, scale: f32) -> El {
    let rows = col()
        .key("list")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows(
            s.hits.len(),
            theme::LIST_ROW_H,
            |_: &State, i| grid::place(i).into(),
            move |s: &State, i| el().w_full().child(item(s, i, scale)),
        )
        .virtual_rows_append_only()
        .virtual_rows_version(0);
    let viewport = col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(theme::GAP_WIDE)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(rows);
    col()
        .key("list-view")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(header(s))
        .child(hline())
        .child(scrollbar::main_view(&s.views.bar, "grid-scroll", viewport))
}

// the picture, or a dot in the colour of the kind: the format's name does not fit
pub fn small_thumbnail(s: &State, file: &Arc<File>, side: f32, scale: f32) -> El {
    let px = side * scale;
    let ready = !file.missing
        && s.thumbs
            .as_ref()
            .is_some_and(|t| t.get(file, px.ceil() as u32).picture.is_some());
    let well = if ready {
        thumbnail(s, file, px, false)
    } else {
        col()
            .radius(theme::RADIUS)
            .center()
            .fill(theme::well())
            .child(
                el().size(theme::DOT, theme::DOT)
                    .radius(theme::DOT / 2.0)
                    .fill(theme::kind_color(file.kind)),
            )
    };
    let well = well.size(side, side).shrink_by(0.0);
    if file.missing {
        well.opacity(theme::FADED)
    } else {
        well
    }
}

fn item(s: &State, i: usize, scale: f32) -> El {
    let file = &s.hits[i];
    let on = s.selection.contains(&file.path);
    let words = |words: String, color: Color| {
        text(words)
            .shrink()
            .min_w(0.0)
            .truncate_middle()
            .font(theme::LABEL)
            .color(color)
    };
    let dim = theme::text_dim();
    let mut line = row()
        .w_full()
        .h(theme::LIST_ROW_H)
        .px(theme::GAP)
        .gap(theme::GAP)
        .center_y()
        .radius(theme::RADIUS)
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
        .child(crate::hover::over(
            s,
            file,
            small_thumbnail(s, file, theme::LIST_THUMB, scale),
            theme::LIST_THUMB * scale,
            scale,
        ));
    if on {
        line = line.child(
            el().pin(Some(0.0), Some(0.0), None, Some(0.0))
                .w(theme::MARK_W)
                .fill(theme::accent())
                .a11y_hidden(),
        );
    }
    for column in shown(s) {
        let content = match column.title {
            "Name" => words(file.name().to_owned(), theme::text())
                .help_when_truncated(file.name().to_owned()),
            "Type" => words(file.kind.label().into(), dim),
            "Extension" => words(
                file.extension().to_uppercase(),
                theme::kind_color(file.kind),
            ),
            "Size" if file.missing => {
                let missing = cell(column)
                    .child(icon(&WARNING, theme::ICON_SMALL).color(theme::danger()))
                    .child(words("Missing".into(), theme::danger()));
                line = line.child(missing);
                continue;
            }
            "Size" => words(size_label(file.size), dim),
            "Rating" => match s.lists.marks.get(&file.path) {
                Some(mark) => marking::shown(*mark),
                None => words(String::new(), dim),
            },
            "Modified" if file.missing => words(String::new(), dim),
            "Modified" => words(date_label(file.modified), dim),
            _ => {
                let folder = parent_folder(&file.path).unwrap_or_default();
                words(folder.clone(), dim).help_when_truncated(folder)
            }
        };
        let badge = (column.title == "Name").then(|| stacking::badge(s, file));
        line = line.child(cell(column).child(content).children(badge.flatten()));
    }
    grid::file_item(s, line, file, scale)
}

static GRID: Icon = Icon {
    name: "yoink-grid",
    view: 14.0,
    body: r#"<path d="M1 1h5v5H1zM8 1h5v5H8zM1 8h5v5H1zM8 8h5v5H8z" fill="currentColor"/>"#,
};
static LIST: Icon = Icon {
    name: "yoink-list",
    view: 14.0,
    body: r#"<path d="M1 2h12v2H1zM1 6h12v2H1zM1 10h12v2H1z" fill="currentColor"/>"#,
};

/// the two buttons in the path bar
pub fn switch(s: &State) -> El {
    let mut group = row()
        .key("views")
        .role("radiogroup")
        .label("View")
        .shrink_by(0.0)
        .radius(theme::RADIUS)
        .fill(theme::control())
        .focus_group();
    for (list, name, glyph) in [(false, "Grid view", &GRID), (true, "List view", &LIST)] {
        let on = s.settings.list == list;
        let choice = button(name, name)
            .role("radio")
            .checked(on)
            .w(theme::BUTTON_H)
            .px(0.0)
            .help(name)
            .fill(if on {
                theme::hover()
            } else {
                Color::TRANSPARENT
            })
            .child(icon(glyph, theme::ICON).color(if on {
                theme::text()
            } else {
                theme::text_dim()
            }))
            .on_press(move |s: &mut State, tx: &mut Tx| s.set_list(list, tx));
        group = group.child(choice);
    }
    group
}

impl State {
    /// switches and keeps the selected file in view, or else the first one that was
    pub fn set_list(&mut self, list: bool, tx: &mut Tx) {
        if self.settings.list == list {
            return;
        }
        let (columns, pitch) = grid::rows(self);
        let first = (self.views.bar.offset() / pitch) as usize * columns;
        let count = (self.views.bar.height() / pitch) as usize * columns;
        let selected = self
            .cursor
            .as_ref()
            .filter(|path| self.selection.contains(path))
            .and_then(|path| index_of(&self.hits, self.browse.cursor_at, path));
        let keep = selected
            .filter(|i| (first..first + count).contains(i))
            .unwrap_or(first);
        self.settings.list = list;
        self.save_settings();
        let (columns, pitch) = grid::rows(self);
        tx.scroll_to_instant("grid-scroll", 0.0, (keep / columns) as f32 * pitch);
    }
}
