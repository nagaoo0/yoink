use std::f32::consts::FRAC_PI_2;

use rune::{Cx, El, Key, KeyEvent, Tx, col, icon, row, spacer, text};
use rune_kit::glyphs::{CHEVRON_LEFT, CHEVRON_RIGHT, WARNING};
use rune_kit::{Kit, Slider};

use crate::format::grouped;
use crate::state::{Place, State};
use crate::widgets::{button, filled_button, handle, hline, icon_button};
use crate::{
    about, context, details, exporting, grid, intro, list, looking, material_view, preview,
    sidebar, sources, tag_settings, theme, toolbar, tray, undo, update,
};

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let kit = theme::kit();
    // open menus
    let mut layer = Vec::new();
    let main = col()
        .key("main")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .on_layout(|s: &mut State, [_, _, w, _]| s.grid_w = w)
        .child(path_bar(s, &kit, &mut layer))
        .child(toolbar::filters(s, &kit, &mut layer))
        .child(grid::grid(s, cx.env().scale));
    context::menu(s, &kit, &mut layer);
    let mut body = row()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(sidebar::sidebar(s, &kit))
        .child(handle(
            "handle",
            |s| &mut s.sidebar_w,
            1.0,
            (theme::SIDEBAR_MIN, theme::SIDEBAR_MAX),
        ))
        .child(main);
    if s.details_shown() {
        body = body
            .child(handle(
                "details-handle",
                |s| &mut s.details_w,
                -1.0,
                (theme::DETAILS_MIN, theme::DETAILS_MAX),
            ))
            .child(details::details(s, &kit));
    }
    let mut root = col()
        .w_full()
        .h_full()
        .on_layout(|s: &mut State, [_, _, w, _]| {
            s.details_open.get_or_insert(w >= theme::DETAILS_AUTO_W);
        })
        .fill(theme::window())
        .on_key_preview(preview::on_tile_space)
        .on_drop_files(|s: &mut State, paths, _| s.drop_folders(paths))
        .child(toolbar::top_bar(s, &kit))
        .child(hline())
        .child(body)
        .child(hline())
        .child(status_bar(s));
    if let Some(c) = s.confirm_delete.and_then(|id| s.collection(id)) {
        root = root.child(confirm_delete(&c.name));
    }
    root = root
        .children(sources::menu(s, &kit, &mut layer))
        .children(sources::confirm(s));
    root.children(layer)
        .children(preview::large(s))
        .children(crate::queued::overlay(s))
        .children(crate::duplicates_view::overlay(s, cx.env().scale))
        .children(crate::health_view::overlay(s, cx.env().scale))
        .children(material_view::overlay(s))
        .children(exporting::overlay(s))
        .children(tag_settings::overlay(s))
        .children(about::overlay(s))
        .children(intro::overlay(s, cx))
}

fn dialog_open(s: &State) -> bool {
    s.views.menu.is_some()
        || s.confirm_delete.is_some()
        || s.sources.remove.is_some()
        || s.queued_open
        || s.duplicates.open
        || s.health.open
        || s.materials.window.is_some()
        || s.exporting.dialog.is_some()
        || s.tag_settings.is_some()
        || s.about.is_some()
}

pub fn on_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    match &ev.key {
        // the large preview has the keys to itself
        _ if preview::is_open(s) => return false,
        // and so does a menu or a dialog, whatever lies behind it
        _ if dialog_open(s) && ev.key != Key::Escape => return false,
        Key::Text(t) if t == " " => return preview::open_current(s, tx),
        _ if ev.is_command('f') => tx.focus("search", true),
        Key::Text(t) if t == "/" => tx.focus("search", true),
        _ if ev.is_command('a') => s.select_all(),
        _ if ev.is_command('i') => s.toggle_details(),
        _ if ev.is_command('e') => s.export_last(tx),
        // a text field has its own undo
        _ if ev.is_command('z') && !ev.mods.shift && !tx.text_focused() => s.take_back(),
        Key::Left
        | Key::Right
        | Key::Up
        | Key::Down
        | Key::Home
        | Key::End
        | Key::PageUp
        | Key::PageDown => {
            let columns = grid::columns(s);
            s.arrow(&ev.key, ev.mods.shift, columns, tx);
        }
        Key::Escape => s.escape(),
        Key::Enter if s.selection.single().is_some() => s.reveal_selected(tx),
        Key::Text(t) if !ev.mods.cmd && !ev.mods.alt => s.type_to(t, tx),
        _ => return false,
    }
    true
}

fn path_bar(s: &State, kit: &Kit, layer: &mut Vec<El>) -> El {
    let nav = row()
        .shrink_by(0.0)
        .child(
            icon_button("back", "Back", &CHEVRON_LEFT, 0.0).on_press(|s: &mut State| s.travel(-1)),
        )
        .child(
            icon_button("forward", "Forward", &CHEVRON_RIGHT, 0.0)
                .on_press(|s: &mut State| s.travel(1)),
        )
        .child(icon_button("up", "Up", &CHEVRON_LEFT, FRAC_PI_2).on_press(State::up));
    let mut place = row()
        .w(0.0)
        .grow(1.0)
        .min_w(0.0)
        .gap(theme::GAP_TIGHT)
        .center_y()
        .child(toolbar::breadcrumbs(s));
    if let Place::Folder(folder) = &s.place {
        place = place.child(toolbar::star(s, folder.clone()));
    }
    let code = button("show-code", "Show code files")
        .checked(s.show_code)
        .fill(if s.show_code {
            theme::hover()
        } else {
            theme::control()
        })
        .child(text("Code files").font(theme::LABEL).color(theme::text()))
        .on_press(State::toggle_code);
    let size = Slider::new("tile-size", s.tile as f32)
        .range(0.0..=(theme::TILE_SIZES.len() - 1) as f32)
        .step(1.0)
        .label("Tile size")
        .hide_label()
        .width(theme::SLIDER_W)
        .on_change(|s: &mut State, v, _| s.tile = v.round() as usize)
        .build(kit);
    let mut bar = row()
        .w_full()
        .h(theme::PATHBAR_H)
        .shrink_by(0.0)
        .px(theme::GAP)
        .gap(theme::GAP)
        .center_y()
        .child(nav)
        .child(place)
        .child(code)
        .child(list::switch(s))
        .child(toolbar::sort_menu(s, kit, layer));
    // rows have one size
    if !s.settings.list {
        bar = bar.child(size);
    }
    bar
}

fn status_bar(s: &State) -> El {
    let line = |label: String| {
        text(label)
            .font(theme::CAPTION)
            .shrink()
            .min_w(0.0)
            .truncate_middle()
    };
    let n = s.hits.len();
    let mut count = format!("{} {}", grouped(n), if n == 1 { "file" } else { "files" });
    if !s.selection.is_empty() {
        count.push_str(&format!(", {} selected", grouped(s.selection.len())));
    }
    let mut bar = row()
        .w_full()
        .h(theme::STATUS_H)
        .shrink_by(0.0)
        .px(theme::GAP_WIDE)
        .gap(theme::GAP_WIDE)
        .center_y()
        .fill(theme::panel())
        .child(line(count).key("count").color(theme::text_dim()))
        .children(exporting::result(s))
        .children(undo::notice(s))
        .children(tray::notice(s))
        .children(update::notice(s))
        .child(spacer());
    if let Some((done, total)) = s.thumbs.as_ref().and_then(|t| t.progress()) {
        let progress = format!("Thumbnails {} of {}", grouped(done), grouped(total));
        bar = bar.child(line(progress).key("thumbnails").color(theme::text_dim()));
    }
    bar = bar.children(looking::status(s));
    if let Some(folder) = &s.scanning {
        let folder = crate::state::folder_name(folder);
        bar = bar.child(
            line(format!("Scanning {folder}"))
                .key("scanning")
                .color(theme::text_dim()),
        );
    }
    if let Some(error) = &s.error {
        bar = bar
            .child(icon(&WARNING, theme::ICON_SMALL).color(theme::danger()))
            .child(line(error.clone()).key("error").color(theme::danger()))
            .child(
                filled_button("dismiss", "Dismiss")
                    .h_full()
                    .on_press(|s: &mut State| s.error = None),
            );
    }
    bar
}

fn confirm_delete(name: &str) -> El {
    let dialog = col()
        .key("dialog")
        .role("dialog")
        .label("Delete collection")
        .modal(true, |s: &mut State| s.confirm_delete = None)
        .w(theme::DIALOG_W)
        .padding(theme::GAP_WIDE)
        .gap(theme::GAP_WIDE)
        .radius(theme::RADIUS_TILE)
        .fill(theme::panel())
        .border(theme::LINE_W, theme::line())
        .child(
            text(format!("Delete \"{name}\"?"))
                .w_full()
                .font(theme::TITLE)
                .color(theme::text())
                .truncate_middle(),
        )
        .child(
            text("Only the collection goes. Your files stay on disk.")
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
                    filled_button("cancel-delete", "Cancel")
                        .on_press(|s: &mut State| s.confirm_delete = None),
                )
                .child(filled_button("confirm-delete", "Delete").on_press(State::delete_confirmed)),
        );
    col()
        .key("scrim")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(theme::scrim())
        .center()
        .child(dialog)
}
