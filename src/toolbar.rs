//! the search bar, the breadcrumbs and the filter chips

use std::sync::OnceLock;

use rune::{
    Color, El, Key, KeyEvent, Pixels, SurfaceFit, SvgRasterOptions, Tx, el, icon, row, spacer, text,
};
use rune_kit::glyphs::{CHECK, CHEVRON_DOWN, CLOSE, STAR, STAR_FILLED};
use rune_kit::{Kit, Menu, MenuItem, TextInput};
use yoink::library::{Kind, Sort};

use crate::browse::SORTS;
use crate::format::grouped;
use crate::state::{CHIPS, Place, State, folder_name, parent_folder};
use crate::theme::HIGHLIGHTS;
use crate::widgets::{button, filled_button};
use crate::{extensions, grid, looking, marking, origin_view, theme};

fn mark() -> &'static Pixels {
    static MARK: OnceLock<Pixels> = OnceLock::new();
    MARK.get_or_init(|| {
        let svg = include_bytes!("../assets/mark-small-on-dark.svg");
        // sharp up to a display scale of 4
        let drawn =
            rune::svg_rgba_with_options(svg, &SvgRasterOptions::new(theme::MARK as u32 * 4));
        let (w, h, rgba) = drawn.unwrap_or((1, 1, vec![0; 4]));
        Pixels::from_rgba(w, h, rgba)
    })
}

pub fn top_bar(s: &State, kit: &Kit) -> El {
    let mut search = TextInput::new(&s.query)
        .placeholder(if matches!(s.looking.mode, looking::Mode::Words) {
            "Describe what it looks like"
        } else {
            "Search files"
        })
        .label("Search")
        .width(None)
        .on_edit(|s: &mut State| &mut s.query)
        .on_change(|s: &mut State, _| s.query_changed())
        .on_action(|s: &mut State, tx| {
            s.clear_query();
            tx.focus("search", false);
        })
        .on_submit(State::open_selected)
        .on_key_preview(|s: &mut State, ev: &KeyEvent, tx| match ev.key {
            Key::Escape => {
                s.escape();
                true
            }
            Key::Down => {
                s.cursor = None;
                let columns = grid::columns(s);
                s.arrow(&ev.key, false, columns, tx);
                true
            }
            _ => false,
        });
    if !s.query.text.is_empty() {
        search = search.clear_button();
    }
    let search = search
        .build(kit)
        .key("search")
        .h(theme::SEARCH_H)
        .on_mount(|_: &mut State, tx: &mut Tx| tx.focus("search", false));
    row()
        .w_full()
        .h(theme::TOPBAR_H)
        .shrink_by(0.0)
        .px(theme::GAP_WIDE)
        .gap(theme::GAP_WIDE)
        .center_y()
        .fill(theme::panel())
        .child(
            button("about", "About Yoink")
                .px(0.0)
                .help("About Yoink")
                .child(
                    el().size(theme::MARK, theme::MARK)
                        .pixels_fit(mark(), SurfaceFit::Fit),
                )
                .on_press(|s: &mut State| s.about = Some(crate::about::Page::About)),
        )
        .child(
            row()
                .w(0.0)
                .grow(1.0)
                .max_w(theme::SEARCH_MAX_W)
                .child(search),
        )
        .child(looking::button(s))
        .child(spacer())
        .child(highlights(s))
        .child(
            filled_button("open-commands", "Commands")
                .h(theme::SEARCH_H)
                .px(theme::GAP_WIDE)
                .help("Commands (Ctrl+K)")
                .on_press(State::open_commands),
        )
        .child(
            filled_button("open-settings", "Settings")
                .h(theme::SEARCH_H)
                .px(theme::GAP_WIDE)
                .on_press(|s: &mut State| s.open_tag_settings()),
        )
        .child(grid::add_folder_button("add-folder"))
}

// red, green or blue as the colour of what is selected
fn highlights(s: &State) -> El {
    let now = s.settings.highlight;
    let mut group = row()
        .key("highlights")
        .role("radiogroup")
        .label("Highlight colour")
        .shrink_by(0.0)
        .radius(theme::RADIUS)
        .fill(theme::control())
        .focus_group();
    for highlight in HIGHLIGHTS {
        let on = highlight == now;
        let dot = el()
            .size(theme::PICK_DOT, theme::PICK_DOT)
            .radius(theme::PICK_DOT / 2.0)
            .fill(highlight.color());
        let ring = theme::PICK_DOT + 2.0 * (theme::PICK_RING_GAP + theme::PICK_RING_W);
        let line = if on {
            theme::text()
        } else {
            Color::TRANSPARENT
        };
        let button = button(highlight.label(), highlight.label())
            .role("radio")
            .checked(on)
            .w(theme::BUTTON_H)
            .px(0.0)
            .help(highlight.label())
            .child(
                row()
                    .size(ring, ring)
                    .center()
                    .radius(ring / 2.0)
                    .border(theme::PICK_RING_W, line)
                    .child(dot),
            )
            .on_press(move |s: &mut State| s.set_highlight(highlight));
        group = group.child(button);
    }
    group
}

pub fn star(s: &State, folder: String) -> El {
    let on = s.is_favourite(&folder);
    let label = if on {
        "Remove from Favourites"
    } else {
        "Add to Favourites"
    };
    button("star", label)
        .w(theme::BUTTON_H)
        .px(0.0)
        .help(label)
        .child(
            icon(if on { &STAR_FILLED } else { &STAR }, theme::ICON).color(if on {
                theme::text()
            } else {
                theme::text_dim()
            }),
        )
        .on_press(move |s: &mut State| s.toggle_favourite(&folder))
}

// (label, where it leads), from the root down to the current folder
fn trail(s: &State) -> Vec<(String, Place)> {
    match &s.place {
        Place::All => vec![("All files".into(), Place::All)],
        Place::Collection(id) => {
            let name = s
                .collection(*id)
                .map_or_else(String::new, |c| c.name.clone());
            vec![(name, s.place.clone())]
        }
        Place::Folder(folder) => {
            let mut parts = Vec::new();
            let mut at = Some(folder.clone());
            while let Some(path) = at {
                at = if s.lib.roots.contains(&path) {
                    None
                } else {
                    parent_folder(&path)
                };
                parts.push((folder_name(&path).to_owned(), Place::Folder(path)));
            }
            parts.push(("All files".into(), Place::All));
            parts.reverse();
            parts
        }
    }
}

pub fn breadcrumbs(s: &State) -> El {
    let mut bar = row()
        .shrink()
        .min_w(0.0)
        .gap(theme::GAP_TIGHT)
        .center_y()
        .clip_rounded(0.0);
    let divider = || text("/").font(theme::BODY).color(theme::text_off());
    if matches!(s.place, Place::Collection(_)) {
        bar = bar
            .child(
                text("Collections")
                    .font(theme::BODY)
                    .color(theme::text_dim()),
            )
            .child(divider());
    }
    let parts = trail(s);
    let last = parts.len() - 1;
    // a deep path keeps the start and the last two folders, a narrow column only the last one
    let narrow = s.grid_w > 0.0 && s.grid_w < theme::CRUMBS_NARROW_W;
    let hidden = if narrow {
        0..last
    } else if last > 3 {
        1..last - 1
    } else {
        0..0
    };
    // the dots lead to the deepest folder they stand for
    let above = hidden
        .end
        .checked_sub(1)
        .and_then(|i| parts.get(i))
        .map_or(Place::All, |(_, place)| place.clone());
    for (i, (name, place)) in parts.into_iter().enumerate() {
        if hidden.contains(&i) && i != hidden.start {
            continue;
        }
        if i > 0 {
            bar = bar.child(divider());
        }
        let (name, place) = if hidden.contains(&i) {
            ("…".to_owned(), above.clone())
        } else {
            (name, place)
        };
        let color = if i == last {
            theme::text()
        } else {
            theme::text_dim()
        };
        bar = bar.child(
            button(format!("crumb-{i}"), &name)
                .shrink_by(1.0)
                .min_w(if i == last { 0.0 } else { theme::CRUMB_MIN_W })
                .px(theme::GAP_TIGHT)
                .child(
                    text(name.clone())
                        .shrink()
                        .min_w(0.0)
                        .truncate_middle()
                        .help_when_truncated(name)
                        .font(if i == last {
                            theme::SECTION
                        } else {
                            theme::LABEL
                        })
                        .color(color),
                )
                .on_press(move |s: &mut State| s.set_place(place.clone())),
        );
    }
    bar
}

// the order of the grid; `layer` takes the open menu
pub fn sort_menu(s: &State, kit: &Kit, layer: &mut Vec<El>) -> El {
    let sort = s.sort();
    let current = SORTS
        .iter()
        .find(|(by, _)| *by == sort.by)
        .map_or("", |(_, label)| label);
    let narrow = s.grid_w > 0.0 && s.grid_w < theme::CRUMBS_NARROW_W;
    let way = if sort.descending {
        "descending"
    } else {
        "ascending"
    };
    let name = format!("Sort: {current}, {way}");
    let trigger = button("sort", &name)
        .fill(theme::control())
        .help(name.clone())
        .child(
            text(if narrow { "Sort" } else { current })
                .font(theme::LABEL)
                .color(theme::text()),
        )
        .child(icon(&CHEVRON_DOWN, theme::ICON_SMALL).color(theme::text_dim()))
        .on_press(|s: &mut State| s.browse.sort_open = !s.browse.sort_open);
    let mut menu = Menu::new("sort-menu")
        .label("Sort")
        .trigger(trigger)
        .open(s.browse.sort_open)
        .on_close(|s: &mut State| s.browse.sort_open = false);
    for &(by, label) in SORTS {
        let item = MenuItem::new(label).radio(sort.by == by);
        menu = menu.item(item.on_select(move |s: &mut State| {
            s.browse.sort_open = false;
            s.sort_by(by);
        }));
    }
    menu = menu.separator();
    for (descending, label) in [(false, "Ascending"), (true, "Descending")] {
        let item = MenuItem::new(label).radio(sort.descending == descending);
        menu = menu.item(item.on_select(move |s: &mut State| {
            s.browse.sort_open = false;
            let by = s.sort().by;
            s.set_sort(Sort { by, descending });
        }));
    }
    menu.build(kit, layer)
}

pub(crate) fn chip(key: String, name: &str, on: bool) -> El {
    button(key, name)
        .checked(on)
        .h(theme::CHIP_H)
        .px(theme::CHIP_PAD)
        .radius(theme::RADIUS)
        .fill(if on { theme::text() } else { theme::control() })
        .hover_fill(if on { theme::text() } else { theme::hover() })
}

fn chip_label(label: &'static str, on: bool, empty: bool) -> El {
    text(label).font(theme::LABEL).color(if on {
        theme::window()
    } else if empty {
        theme::text_dim()
    } else {
        theme::text()
    })
}

/// whether the filter bar has the chip `i`
pub fn chip_there(s: &State, i: usize) -> bool {
    // nothing to filter in the whole library
    let there = |&k: &Kind| s.lib.present[k as usize] && (s.show_code || k != Kind::Code);
    CHIPS[i].1.iter().any(there) || s.chips[i]
}

pub fn filters(s: &State, kit: &Kit, layer: &mut Vec<El>) -> El {
    let any = s.filtered() || s.git_filter.is_some() || s.similar_to().is_some();
    let mut bar = row()
        .key("filters")
        .w_full()
        .min_h(theme::FILTERS_H)
        .shrink_by(0.0)
        .flex_wrap()
        .px(theme::GAP_WIDE)
        .py(theme::GAP_TIGHT)
        .gap(theme::GAP_TIGHT)
        .center_y()
        .child(
            chip("chip-all".into(), "All", !any)
                .child(chip_label("All", !any, false))
                .on_press(State::clear_chips),
        );
    for (i, (label, kinds)) in CHIPS.iter().enumerate() {
        if !chip_there(s, i) {
            continue;
        }
        let on = s.chips[i];
        let n: usize = kinds.iter().filter_map(|k| s.counts.get(k)).sum();
        let mark = if on {
            icon(&CHECK, theme::ICON_SMALL).color(theme::window())
        } else {
            el().size(theme::DOT, theme::DOT)
                .radius(theme::DOT / 2.0)
                .fill(theme::kind_color(kinds[0]))
        };
        bar = bar.child(
            chip(format!("chip-{i}"), label, on)
                .child(mark)
                .child(chip_label(label, on, n == 0))
                // a ranked list has nothing to count
                .children((!s.look_showing()).then(|| {
                    text(grouped(n)).font(theme::CAPTION).color(if on {
                        theme::chip_on_count()
                    } else {
                        theme::text_dim()
                    })
                }))
                .on_press(move |s: &mut State| s.toggle_chip(i)),
        );
    }
    bar = bar.child(extensions::filter(s, kit, layer));
    bar = marking::filters(s, bar);
    bar = bar.children(origin_view::filter(s, kit, layer));
    if !s.git.repos.is_empty() {
        for (change, key, label) in [
            (crate::git::Change::Modified, "git-changed", "Changed"),
            (crate::git::Change::New, "git-new", "New"),
            (
                crate::git::Change::Conflicted,
                "git-conflicted",
                "Conflicted",
            ),
        ] {
            let on = s.git_filter == Some(change);
            bar = bar.child(
                chip(key.into(), label, on)
                    .child(chip_label(label, on, false))
                    .on_press(move |s: &mut State| s.toggle_git_filter(change)),
            );
        }
    }
    for name in &s.tagged {
        let tag = name.clone();
        let remove = format!("Remove tag filter {name}");
        bar = bar.child(
            chip(format!("tagged-{name}"), &remove, true)
                .child(
                    text(name.clone())
                        .max_w(theme::TAG_CHIP_MAX_W)
                        .truncate_middle()
                        .help_when_truncated(name.clone())
                        .font(theme::LABEL)
                        .color(theme::window()),
                )
                .child(icon(&CLOSE, theme::ICON_SMALL).color(theme::window()))
                .on_press(move |s: &mut State| s.toggle_tag(&tag)),
        );
    }
    bar = bar.children(looking::chip(s));
    if any {
        bar = bar.child(
            filled_button("clear-chips", "Clear filters")
                .fill(Color::TRANSPARENT)
                .on_press(State::clear_chips),
        );
    }
    // saved, a description would turn into a search of names
    if !matches!(s.place, crate::state::Place::Collection(_)) && !s.look_showing() {
        bar = bar.child(
            filled_button("save-search", "Save search")
                .fill(Color::TRANSPARENT)
                .on_press(State::save_search),
        );
    }
    bar.child(spacer())
}
