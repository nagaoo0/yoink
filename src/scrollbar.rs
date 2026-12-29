//! the scroll bars. the main view has its own, where a click on the track jumps there
//! (the kit's pages toward it); sidebar and details use the kit's, kept visible

use rune::{Color, Drag, El, Live, Phase, Tx, col, el};
use rune_kit::{Kit, ScrollBarStyle};

use crate::state::State;
use crate::theme;

pub fn kit_style(kit: &Kit) -> ScrollBarStyle {
    ScrollBarStyle::from_kit(kit).always_visible().gutter()
}

/// where the main view is scrolled to. live values, so that scrolling rebuilds nothing
#[derive(Clone)]
pub struct MainBar {
    // offset, furthest offset, height of the viewport
    pos: Live<[f32; 4]>,
    thumb: Live<[f32; 4]>,
}

impl Default for MainBar {
    fn default() -> Self {
        MainBar {
            pos: Live::new([0.0; 4]),
            thumb: Live::new([0.0; 4]),
        }
    }
}

impl MainBar {
    pub fn offset(&self) -> f32 {
        self.pos.get()[0]
    }

    /// how much of the content shows at once
    pub fn height(&self) -> f32 {
        self.pos.get()[2]
    }
}

// top and length of the thumb on a track as tall as the viewport, none if all fits
fn thumb([offset, max, height, _]: [f32; 4]) -> (f32, f32) {
    if max <= 0.0 || height <= 0.0 {
        return (0.0, 0.0);
    }
    let len = (height * height / (height + max))
        .max(theme::SCROLL_MIN_THUMB)
        .min(height);
    ((height - len) * (offset / max).clamp(0.0, 1.0), len)
}

/// `viewport`, keyed `key`, with the bar over its right padding
pub fn main_view(bar: &MainBar, key: &'static str, viewport: El) -> El {
    let (pos, drawn) = (bar.pos.clone(), bar.thumb.clone());
    let viewport = viewport
        .key(key)
        .on_pointer_move_local(|s: &mut State, _, tx| {
            s.browse.pointed = Some(tx.clock());
            tx.live_only();
        })
        .on_scroll_offset_state(move |s: &mut State, at, tx| {
            s.hold_thumbs();
            // nothing in the view depends on it
            tx.live_only();
            let now = [at.offset[1], at.max[1], at.viewport[1], 0.0];
            pos.set(now);
            let (top, len) = thumb(now);
            let inset = (theme::SCROLL_W - theme::SCROLL_THUMB) / 2.0;
            drawn.set([inset, top, theme::SCROLL_THUMB, len]);
        });
    let pos = bar.pos.clone();
    let track = el()
        .key("main-bar")
        .pin(None, Some(0.0), Some(0.0), Some(0.0))
        .w(theme::SCROLL_W)
        .fill(Color::TRANSPARENT)
        .hover_fill(theme::panel())
        .hit()
        .a11y_hidden()
        .wheel_scrolls(key)
        .on_drag_any(move |drag: &mut Drag, tx: &mut Tx| {
            tx.live_only();
            let now = pos.get();
            let [_, max, height, _] = now;
            let (top, len) = thumb(now);
            if drag.phase == Phase::Up || len <= 0.0 || height <= len {
                return;
            }
            if drag.phase == Phase::Down {
                // the thumb is held where it was caught, the track brings it to the pointer
                let caught = (top..top + len).contains(&drag.y);
                drag.data = if caught { drag.y - top } else { len / 2.0 };
            }
            let to = ((drag.y - drag.data) / (height - len)).clamp(0.0, 1.0) * max;
            tx.scroll_to_instant(key, 0.0, to);
        })
        .child(
            el().absolute(0.0, 0.0)
                .live_rect(&bar.thumb)
                .radius(theme::SCROLL_THUMB / 2.0)
                .fill(theme::line_strong()),
        );
    col()
        .key("scroll-wrap")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(viewport)
        .child(track)
}
