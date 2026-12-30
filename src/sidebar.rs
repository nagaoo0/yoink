use rune::{Color, El, ScrollSpec, Tx, col, el, icon, row, spacer, text};
use rune_kit::glyphs::{CHEVRON_DOWN, FOLDER, PLUS, STAR, STAR_FILLED, WARNING};
use rune_kit::{Kit, ScrollBar, TextInput, Tree, TreeItem, TreeModel, TreeStyle};
use std::f32::consts::FRAC_PI_2;

use yoink::library::Library;

use crate::format::grouped;
use crate::scrollbar::kit_style;
use crate::sources;
use crate::state::{Place, SECTIONS, State, folder_name};
use crate::team_view;
use crate::theme;
use crate::widgets::button;

// a clickable line with the look of a tree row
fn item(key: String, label: &str, on: bool) -> El {
    let mut item = button(key, label)
        .w_full()
        .h(theme::ROW_H)
        .justify_start()
        .fill(if on {
            theme::selected()
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(if on {
            theme::selected()
        } else {
            theme::hover()
        });
    if on {
        item = item.child(current_bar());
    }
    item.child(
        text(label.to_owned())
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .truncate_middle()
            .help_when_truncated(label.to_owned())
            .font(theme::LABEL)
            .color(theme::text()),
    )
}

// marks the current row on its left edge
fn current_bar() -> El {
    el().pin(Some(0.0), Some(0.0), None, Some(0.0))
        .w(theme::MARK_W)
        .fill(theme::accent())
        .a11y_hidden()
}

fn heading(s: &State, i: usize) -> El {
    let closed = s.collapsed[i];
    button(format!("section-{i}"), SECTIONS[i])
        .h(theme::SECTION_H)
        .px(theme::GAP_TIGHT)
        .child(
            icon(&CHEVRON_DOWN, theme::ICON_SMALL)
                .color(theme::text_dim())
                .icon_rotation(if closed { -FRAC_PI_2 } else { 0.0 }),
        )
        .child(
            text(SECTIONS[i])
                .font(theme::SECTION)
                .color(theme::text_dim()),
        )
        .on_press(move |s: &mut State| s.collapsed[i] = !s.collapsed[i])
}

// a list that scrolls once it is taller than its share
fn scrolling(kit: &Kit, key: &'static str, rows: Vec<El>) -> El {
    col()
        .key(key)
        .w_full()
        .max_h(theme::LIST_MAX_H)
        .shrink()
        .min_h(theme::ROW_H)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(col().w_full().children(rows))
        .scroll_bar_styled(kit_style(kit))
}

pub fn sidebar(s: &State, kit: &Kit) -> El {
    let mut side = col()
        .key("sidebar")
        .w(s.sidebar_w)
        .shrink_by(0.0)
        .h_full()
        .padding(theme::GAP)
        .gap(theme::GAP_TIGHT)
        .fill(theme::panel())
        .child(
            item("all-files".into(), "All folders", s.place == Place::All)
                .on_press(|s: &mut State| s.set_place(Place::All)),
        )
        .child(row().child(heading(s, 0)));
    if !s.collapsed[0] {
        side = side.child(favourites(s, kit));
    }
    side = side.child(
        row()
            .w_full()
            .center_y()
            .child(heading(s, 1))
            .child(spacer())
            .child(
                button("add-source", "Add folder")
                    .w(theme::BUTTON_H)
                    .px(0.0)
                    .help("Add folder")
                    .child(icon(&PLUS, theme::ICON).color(theme::text_dim()))
                    .on_press(|_: &mut State, tx: &mut Tx| sources::pick_folders(tx)),
            ),
    );
    side = if s.collapsed[1] {
        side.child(spacer())
    } else {
        side.child(folders(s, kit))
    };
    if let Place::Folder(root) = &s.place
        && s.lib.roots.contains(root)
    {
        let root = root.clone();
        side = side.child(
            item("remove-folder".into(), "Remove from Yoink", false)
                .help("Files stay on disk.")
                .fill(theme::control())
                .on_press(move |s: &mut State| s.ask_remove(&root)),
        );
    }
    side = side.child(
        row()
            .w_full()
            .center_y()
            .child(heading(s, 2))
            .child(spacer())
            .child(
                button("new-collection", "New empty collection")
                    .w(theme::BUTTON_H)
                    .px(0.0)
                    .help("New empty collection")
                    .child(icon(&PLUS, theme::ICON).color(theme::text_dim()))
                    .on_press(|s: &mut State| s.new_collection(Vec::new())),
            ),
    );
    if !s.collapsed[2] {
        side = side.child(scrolling(kit, "collections", collections(s, kit)));
    }
    if !s.lists.tags.is_empty() {
        side = side.child(row().child(heading(s, 3)));
        if !s.collapsed[3] {
            side = side.child(scrolling(kit, "tags", tags(s)));
        }
    }
    if let Some(section) = crate::git::sidebar(s) {
        side = side.child(section);
    }
    side = side.child(crate::duplicates_view::sidebar(s));
    side = side.child(crate::health_view::sidebar(s));
    side = side.child(crate::inbox_view::sidebar(s));
    if let Some(section) = crate::queued::sidebar(s) {
        side = side.child(section);
    }
    side
}

fn favourites(s: &State, kit: &Kit) -> El {
    let rows = s
        .lists
        .favourites
        .iter()
        // one whose folder is not indexed right now comes back with it
        .filter(|f| s.lib.dirs.binary_search(f).is_ok())
        .map(|folder| {
            let on = s.place == Place::Folder(folder.clone());
            let (target, behind) = (folder.clone(), folder.clone());
            item(format!("favourite-{folder}"), folder_name(folder), on)
                .on_press(move |s: &mut State| s.set_place(Place::Folder(target.clone())))
                .on_middle_press(move |s: &mut State, tx: &mut Tx| {
                    tx.instant();
                    s.open_in_tab(Place::Folder(behind.clone()));
                })
        })
        .collect::<Vec<_>>();
    if rows.is_empty() {
        return text("Star a folder to keep it here.")
            .w_full()
            .wrap()
            .px(theme::GAP)
            .font(theme::LABEL)
            .color(theme::text_dim());
    }
    scrolling(kit, "favourites", rows)
}

/// a long name keeps its first 6 letters and its end, where sibling folders differ
pub fn cut(name: &str, room: usize) -> String {
    let n = name.chars().count();
    if n <= room {
        return name.to_owned();
    }
    let head: String = name.chars().take(6).collect();
    let tail: String = name.chars().skip(n - room.saturating_sub(7)).collect();
    format!("{head}…{tail}")
}

fn folders(s: &State, kit: &Kit) -> El {
    let style = {
        let mut style = TreeStyle::from_kit(kit).label(theme::LABEL, theme::text(), theme::text());
        style.row_height = theme::ROW_H;
        style.indent = theme::TREE_INDENT;
        style.selected = theme::selected();
        style.hover(theme::hover()).radius(theme::RADIUS)
    };
    let (lib, offline, show_code) = (s.lib.clone(), s.lib.clone(), s.show_code);
    let favourites = s.lists.clone();
    let (team, me) = (s.lists.clone(), s.team.name.clone());
    // what a row has left for letters after its chevron, icon and count
    let room = s.sidebar_w - 2.0 * theme::GAP - theme::TREE_COUNT_W - 3.0 * theme::ICON - 20.0;
    Tree::new(
        |s: &State| &s.tree,
        |s: &mut State| -> &mut TreeModel<String> { &mut s.tree },
        String::as_str,
    )
    .style(style)
    .row(move |name: &String, r| {
        let room = room - r.depth as f32 * theme::TREE_INDENT;
        let room = (room / theme::TREE_LETTER_W).max(12.0) as usize;
        let starred = favourites.favourites.iter().any(|f| f == r.id);
        let mut end = count_or_star(r.id, name, &lib, show_code, starred);
        let mut room = room;
        if let Some(status) = team_view::status(&team, &me, r.id) {
            room = room.saturating_sub(2);
            end = row()
                .h_full()
                .shrink_by(0.0)
                .center_y()
                .child(team_view::mark(status))
                .child(end);
        }
        let item = TreeItem::new(cut(name, room)).trailing(end);
        if lib.offline.iter().any(|root| root == r.id) {
            item.icon(&WARNING).icon_color(theme::danger())
        } else {
            item.icon(&FOLDER)
        }
    })
    .row_el(move |s: &State, name, r, e| {
        let source = offline.roots.iter().any(|root| root == r.id);
        let help = if offline.offline.iter().any(|root| root == r.id) {
            let root = r.id;
            format!("{root} is not available. Connect the drive or remove the folder.")
        } else if source {
            r.id.to_owned()
        } else {
            name.clone()
        };
        let behind = Place::Folder(r.id.to_owned());
        let mut e =
            e.hover_group()
                .help(help)
                .on_middle_press(move |s: &mut State, tx: &mut Tx| {
                    tx.instant();
                    s.open_in_tab(behind.clone());
                });
        if source || team_view::joined(&s.lists, r.id) {
            let root = r.id.to_owned();
            e = e.on_secondary_press(move |s: &mut State, press, _| {
                s.open_source_menu(&root, press);
            });
        }
        if s.place == Place::Folder(r.id.to_owned()) {
            e = e.child(current_bar());
        }
        e
    })
    .on_select(|s: &mut State, id, _| s.set_place(Place::Folder(id.to_owned())))
    .name("Folders")
    .scroll_bar_styled(kit_style(kit))
    .build(s, kit)
    .w_full()
    .grow(1.0)
    .min_h(theme::TREE_MIN_H)
}

// the file count, which a star replaces under the pointer
fn count_or_star(folder: &str, name: &str, lib: &Library, show_code: bool, starred: bool) -> El {
    let count = lib.counts.get(folder).map_or(0, |c| c.shown(show_code));
    let id = folder.to_owned();
    let label = format!("Favourite {name}");
    row()
        .w(theme::TREE_COUNT_W)
        .h_full()
        .shrink_by(0.0)
        .justify_end()
        .center_y()
        .child(
            text(grouped(count as usize))
                .font(theme::CAPTION)
                .color(theme::text_dim())
                .group_opacity(1.0, 0.0),
        )
        .child(
            row()
                .key("star-row")
                .role("button")
                .label(label)
                .pin(None, Some(0.0), Some(0.0), Some(0.0))
                .w(theme::BUTTON_H)
                .center()
                .checked(starred)
                .group_opacity(0.0, 1.0)
                .child(
                    icon(if starred { &STAR_FILLED } else { &STAR }, theme::ICON).color(
                        if starred {
                            theme::text()
                        } else {
                            theme::text_dim()
                        },
                    ),
                )
                .on_press(move |s: &mut State| s.toggle_favourite(&id)),
        )
}

fn collections(s: &State, kit: &Kit) -> Vec<El> {
    let mut rows = Vec::new();
    for c in &s.lists.collections {
        let id = c.id;
        let open = s.place == Place::Collection(id);
        if let Some(rename) = s.rename.as_ref().filter(|r| r.id == id) {
            let field = TextInput::new(&rename.name)
                .label("Collection name")
                .width(None)
                .on_edit_opt(|s: &mut State| s.rename.as_mut().map(|r| &mut r.name))
                .on_submit(|s: &mut State, _| s.finish_rename())
                .on_key(|s: &mut State, ev, _| {
                    let escape = ev.key == rune::Key::Escape;
                    if escape {
                        s.rename = None;
                    }
                    escape
                })
                .build(kit)
                .key("rename")
                .on_mount(|_: &mut State, tx: &mut Tx| tx.focus("rename", true));
            rows.push(field);
            continue;
        }
        let over = s.browse.drop_over == Some(id);
        rows.push(
            item(format!("collection-{id}"), &c.name, open)
                .border(
                    theme::LINE_W,
                    if over {
                        theme::accent()
                    } else {
                        Color::TRANSPARENT
                    },
                )
                .on_drop_files(move |s: &mut State, paths, _| s.collect(id, paths))
                .on_drop_hover(move |s: &mut State, over, _| {
                    // the row left may hear of it after the row entered
                    if over {
                        s.browse.drop_over = Some(id);
                    } else if s.browse.drop_over == Some(id) {
                        s.browse.drop_over = None;
                    }
                })
                .children(
                    c.shared
                        .then(|| team_view::mark("Shared with your team".into())),
                )
                .child(
                    text(if c.query.is_some() {
                        "live".to_owned()
                    } else {
                        grouped(c.files.len())
                    })
                    .font(theme::CAPTION)
                    .color(theme::text_dim()),
                )
                .on_press(move |s: &mut State| s.set_place(Place::Collection(id)))
                .on_middle_press(move |s: &mut State, tx: &mut Tx| {
                    tx.instant();
                    s.open_in_tab(Place::Collection(id));
                })
                .on_double_press(move |s: &mut State, _: &mut Tx| s.start_rename(id)),
        );
        if open {
            let action = |key: &'static str, label: &'static str| {
                button(key, label).child(text(label).font(theme::LABEL).color(theme::text_dim()))
            };
            let share = team_view::can_share(s, c).then(|| {
                action("share-collection", "Share with team")
                    .on_press(move |s: &mut State| team_view::share_collection(s, id))
            });
            rows.push(
                row()
                    .w_full()
                    .shrink_by(0.0)
                    .flex_wrap()
                    .child(
                        action("rename-collection", "Rename")
                            .on_press(move |s: &mut State| s.start_rename(id)),
                    )
                    .child(
                        action("delete-collection", "Delete")
                            .on_press(move |s: &mut State| s.confirm_delete = Some(id)),
                    )
                    .children(share),
            );
        }
    }
    rows
}

fn tags(s: &State) -> Vec<El> {
    let rows = s.lists.tags.iter().map(|tag| {
        let name = tag.name.clone();
        let on = s.tagged.contains(&name);
        item(format!("tag-{name}"), &name, on)
            .a11y_selected(on)
            .child(
                text(grouped(tag.files.len()))
                    .font(theme::CAPTION)
                    .color(theme::text_dim()),
            )
            .on_press(move |s: &mut State| s.toggle_tag(&name))
    });
    rows.collect()
}
