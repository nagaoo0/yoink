//! small pieces several parts of the window are made of

use std::sync::{Arc, OnceLock};

use rune::{
    Color, Cursor, Drag, El, Icon, ImageFilter, Phase, Pixels, SurfaceFit, col, el, icon, row, text,
};
use yoink::library::File;

use crate::grid::extension;
use crate::state::State;
use crate::theme;

pub fn hline() -> El {
    el().w_full()
        .h(theme::LINE_W)
        .shrink_by(0.0)
        .fill(theme::line())
}

/// a flat clickable box with a focus ring
pub fn button(key: impl Into<String>, name: &str) -> El {
    row()
        .key(key.into())
        .role("button")
        .label(name.to_owned())
        .h(theme::BUTTON_H)
        .shrink_by(0.0)
        .px(theme::GAP)
        .gap(theme::CHIP_GAP)
        .radius(theme::RADIUS)
        .center()
        .hover_fill(theme::hover())
        .focusable(true)
        .press_on_return()
        .focus_ring(theme::MARK_W, theme::MARK_W, theme::focus())
}

pub fn filled_button(key: impl Into<String>, label: &str) -> El {
    button(key, label).fill(theme::control()).child(
        text(label.to_owned())
            .font(theme::LABEL)
            .color(theme::text()),
    )
}

/// the one thing to do here, in the highlight colour
pub fn accent_button(key: &'static str, name: &str) -> El {
    button(key, name)
        .h(theme::EXPORT_H)
        .fill(theme::accent())
        .hover_fill(theme::accent_hover())
        .press_fill(theme::accent_press())
}

pub fn icon_button(key: &'static str, name: &str, glyph: &'static Icon, turn: f32) -> El {
    button(key, name)
        .w(theme::BUTTON_H)
        .px(0.0)
        .help(name.to_owned())
        .child(
            icon(glyph, theme::ICON)
                .color(theme::text_dim())
                .icon_rotation(turn),
        )
}

pub fn note(title: String, detail: &str) -> El {
    let mut note = col()
        .w_full()
        .grow(1.0)
        .padding(theme::GAP_WIDE)
        .center()
        .gap(theme::GAP)
        .child(
            text(title)
                .max_w_full()
                .wrap()
                .font(theme::TITLE)
                .color(theme::text()),
        );
    if !detail.is_empty() {
        note = note.child(
            text(detail.to_owned())
                .max_w_full()
                .wrap()
                .font(theme::BODY)
                .color(theme::text_dim()),
        );
    }
    note
}

/// the strip beside a panel; `sign` is 1 when the panel is left of it, -1 when right
pub fn handle(
    key: &'static str,
    width: fn(&mut State) -> &mut f32,
    sign: f32,
    (min, max): (f32, f32),
) -> El {
    el().key(key)
        .w(theme::HANDLE_W)
        .h_full()
        .shrink_by(0.0)
        .fill(Color::TRANSPARENT)
        .hover_fill(theme::line())
        .hit()
        .cursor(Cursor::ResizeEw)
        .on_drag(move |s: &mut State, drag: &mut Drag, _| {
            let width = width(s);
            if drag.phase == Phase::Down {
                drag.data = *width;
            }
            *width = (drag.data + sign * drag.dx).clamp(min, max);
        })
}

/// the horizontal edge between the preview and the facts below it
pub fn vhandle(
    key: &'static str,
    height: fn(&mut State) -> &mut f32,
    sign: f32,
    (min, max): (f32, f32),
) -> El {
    el().key(key)
        .w_full()
        .h(theme::HANDLE_W)
        .shrink_by(0.0)
        .fill(Color::TRANSPARENT)
        .hover_fill(theme::line())
        .hit()
        .cursor(Cursor::ResizeNs)
        .on_drag(move |s: &mut State, drag: &mut Drag, _| {
            let height = height(s);
            if drag.phase == Phase::Down {
                drag.data = *height;
            }
            *height = (drag.data + sign * drag.dy).clamp(min, max);
        })
}

/// one choice of a few in a row, `set` takes the index of the picked one
pub fn radios(
    key: &'static str,
    label: &str,
    names: &[&str],
    on: usize,
    set: fn(&mut State, usize),
) -> El {
    let mut group = row()
        .key(key)
        .role("radiogroup")
        .label(label.to_owned())
        .radius(theme::RADIUS)
        .fill(theme::control())
        .focus_group();
    for (i, &name) in names.iter().enumerate() {
        let on = on == i;
        let choice = button(name, name)
            .role("radio")
            .checked(on)
            .child(text(name).font(theme::LABEL).color(if on {
                theme::window()
            } else {
                theme::text()
            }))
            .on_press(move |s: &mut State| set(s, i));
        // white when on, as the filter chips are
        group = group.child(if on {
            choice.fill(theme::text()).hover_fill(theme::text())
        } else {
            choice
        });
    }
    group
}

// two squares by two, drawn large behind see-through pictures
pub fn checker() -> &'static Pixels {
    static CHECKER: OnceLock<Pixels> = OnceLock::new();
    CHECKER.get_or_init(|| {
        let (a, b) = ([0x2c, 0x2c, 0x2c, 255], [0x24, 0x24, 0x24, 255]);
        Pixels::from_rgba(2, 2, [a, b, b, a].concat())
    })
}

/// the picture of a file on the well, or its format while there is none. `px` is the
/// side it is shown at in device pixels, `reason` says why it has none
pub fn thumbnail(s: &State, file: &Arc<File>, px: f32, reason: bool) -> El {
    let thumb = s
        .thumbs
        .as_ref()
        // nothing to read for a missing file
        .filter(|_| !file.missing)
        .map(|t| t.get(file, px.ceil() as u32))
        .unwrap_or_default();
    let mut well = col().radius(theme::RADIUS).center().fill(theme::well());
    let Some((pixels, see_through)) = thumb.picture else {
        well = well.child(
            text(extension(file.name()))
                .font(theme::FORMAT)
                .color(theme::kind_color(file.kind)),
        );
        if let Some(why) = thumb.failed.filter(|_| reason) {
            well = well.child(
                text(why.clone())
                    .max_w_full()
                    .px(theme::GAP_TIGHT)
                    .truncate_middle()
                    .help_when_truncated(why)
                    .font(theme::CAPTION)
                    .color(theme::text_dim()),
            );
        }
        return well;
    };
    if see_through {
        // squares of 8 points
        well = well
            .pixels_tile(checker(), [16.0, 16.0])
            .image_filter(ImageFilter::Nearest);
    }
    well.child(
        el().key(format!("picture-{}", file.path))
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .radius(theme::RADIUS)
            .pixels_fit(&pixels, SurfaceFit::Fit),
    )
}
