//! filtering by file extension: the button beside the type chips and its list

use std::borrow::Cow;
use std::rc::Rc;

use rune::{
    El, GrowthSpec, Key, KeyEvent, ScrollSpec, TextEdit, Tx, col, el, icon, row, spacer, text,
};
use rune_kit::glyphs::{CHECK, CHEVRON_DOWN};
use rune_kit::{Kit, Placement, Popover, ScrollBar, TextInput};

use crate::format::grouped;
use crate::scrollbar::kit_style;
use crate::state::State;
use crate::theme;
use crate::widgets::{button, filled_button};

#[derive(Default)]
pub struct Extensions {
    // lowercase without the dot; empty means all
    pub on: Vec<String>,
    // of the search shown, sorted by name (Hits::extensions)
    pub counts: Vec<(String, usize)>,
    pub open: bool,
    find: TextEdit,
}

impl Extensions {
    /// what the menu lists: those present and those checked, narrowed by its search box
    pub fn listed(&self) -> Vec<(String, usize)> {
        let typed = self.find.text.trim().to_lowercase();
        let typed = typed.trim_start_matches('.');
        let mut all = self.counts.clone();
        for on in &self.on {
            if !all.iter().any(|(e, _)| e == on) {
                all.push((on.clone(), 0));
            }
        }
        // most common first, then by name
        all.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        all.retain(|(e, _)| e.contains(typed));
        all
    }

    fn label(&self) -> String {
        match self.on.as_slice() {
            [] => "Extension".into(),
            [one] => format!(".{one}"),
            [a, b] => format!(".{a}, .{b}"),
            on => format!("{} extensions", on.len()),
        }
    }
}

impl State {
    pub fn toggle_extension(&mut self, extension: &str) {
        let on = &mut self.views.extensions.on;
        match on.iter().position(|e| e == extension) {
            Some(i) => {
                on.remove(i);
            }
            None => on.push(extension.to_owned()),
        }
        self.query_changed();
    }

    fn close_extensions(&mut self) {
        self.views.extensions.open = false;
        self.views.extensions.find.clear();
    }
}

/// the button, and the menu in `layer` while it is open
pub fn filter(s: &State, kit: &Kit, layer: &mut Vec<El>) -> El {
    let state = &s.views.extensions;
    let on = !state.on.is_empty();
    let label = state.label();
    let ink = if on { theme::window() } else { theme::text() };
    let name = if on {
        format!("Extension filter: {label}")
    } else {
        "Filter by extension".into()
    };
    let trigger = button("extensions", &name)
        .h(theme::CHIP_H)
        .px(theme::CHIP_PAD)
        .fill(if on { theme::text() } else { theme::control() })
        .hover_fill(if on { theme::text() } else { theme::hover() })
        .child(
            text(label)
                .max_w(theme::TAG_CHIP_MAX_W)
                .truncate_middle()
                .font(theme::LABEL)
                .color(ink),
        )
        .child(icon(&CHEVRON_DOWN, theme::ICON_SMALL).color(ink))
        .on_press(|s: &mut State| {
            if s.views.extensions.open {
                s.close_extensions();
            } else {
                s.views.extensions.open = true;
            }
        });
    let mut popover = Popover::new("extension-menu")
        .label("Extensions")
        .trigger(trigger)
        .open(state.open)
        .placement(Placement::BottomStart)
        .width(theme::MENU_W)
        .padding(theme::GAP_TIGHT)
        .on_close(State::close_extensions)
        .close_on_escape(true)
        // the arrows must not move the selection behind the menu
        .on_key(|_: &mut State, ev: &KeyEvent, _| matches!(ev.key, Key::Up | Key::Down));
    if state.open {
        popover = popover.child(panel(s, kit));
    }
    popover.build(kit, layer)
}

fn panel(s: &State, kit: &Kit) -> El {
    let state = &s.views.extensions;
    let find = TextInput::new(&state.find)
        .label("Find an extension")
        .placeholder("Find an extension")
        .width(None)
        .on_edit(|s: &mut State| &mut s.views.extensions.find)
        // enter checks the first one found
        .on_submit(|s: &mut State, _| {
            if let Some((first, _)) = s.views.extensions.listed().first() {
                s.toggle_extension(&first.clone());
            }
        })
        .build(kit)
        .key("extension-find")
        .on_mount(|_: &mut State, tx: &mut Tx| tx.focus("extension-find", true));
    let rows = Rc::new(state.listed());
    let mut panel = col().w_full().gap(theme::GAP_TIGHT).child(find);
    if rows.is_empty() {
        panel = panel.child(
            text("No extensions here")
                .w_full()
                .px(theme::GAP)
                .font(theme::LABEL)
                .color(theme::text_dim()),
        );
    } else {
        let height = (rows.len() as f32 * theme::ROW_H).min(theme::EXTENSIONS_MAX_H);
        let keys = rows.clone();
        let list = col()
            .key("extension-rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                rows.len(),
                theme::ROW_H,
                move |_: &State, i| Cow::Owned(format!("extension-{}", keys[i].0)),
                move |s: &State, i| check(s, &rows[i].0, rows[i].1),
            );
        panel = panel.child(
            col()
                .key("extension-scroll")
                .w_full()
                .h(height)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(list)
                .scroll_bar_styled(kit_style(kit)),
        );
    }
    if !state.on.is_empty() {
        panel = panel.child(
            filled_button("clear-extensions", "Clear extensions").on_press(|s: &mut State| {
                s.views.extensions.on.clear();
                s.query_changed();
            }),
        );
    }
    panel
}

fn check(s: &State, extension: &str, count: usize) -> El {
    let on = s.views.extensions.on.iter().any(|e| e == extension);
    let mark = if on {
        icon(&CHECK, theme::ICON_SMALL).color(theme::text())
    } else {
        el().size(theme::ICON_SMALL, theme::ICON_SMALL)
    };
    let extension = extension.to_owned();
    let name = format!(".{extension}");
    button(format!("extension-{extension}"), &name)
        .role("checkbox")
        .checked(on)
        .w_full()
        .h(theme::ROW_H)
        .justify_start()
        // room for the scroll bar
        .px(theme::GAP)
        .child(mark)
        .child(
            row().shrink().min_w(0.0).child(
                text(name)
                    .shrink()
                    .min_w(0.0)
                    .truncate_middle()
                    .font(theme::LABEL)
                    .color(theme::text()),
            ),
        )
        .child(spacer())
        .child(
            text(grouped(count))
                .font(theme::CAPTION)
                .color(theme::text_dim()),
        )
        .child(el().w(theme::GAP).shrink_by(0.0))
        .on_press(move |s: &mut State| s.toggle_extension(&extension))
}
