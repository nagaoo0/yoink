//! two pictures or two models next to each other or behind a slider, moving as one

use std::path::PathBuf;
use std::sync::Arc;

use rune::{
    Cursor, Drag, El, Key, KeyEvent, Phase, PointerButton, SurfaceFit, Tx, WheelEvent, col, el,
    row, spacer, text,
};
use yoink::library::File;
use yoink::viewer::{self, Viewer};

use crate::format::{date_label, grouped, size_label};
use crate::grid::extension;
use crate::preview::{self, Full, KEY_STEP, Loader, MAX_ZOOM, Media, WHEEL_STEP};
use crate::state::State;
use crate::theme;
use crate::widgets::{filled_button, radios};

const MODES: [&str; 4] = ["Textured", "Clay", "Checker", "Wireframe"];

pub struct Compare {
    pub(crate) files: [Arc<File>; 2],
    pub(crate) sides: [Side; 2],
    slider: bool,
    /// where the slider's divider is, as a fraction of the stage
    pub(crate) split: f32,
    /// an index into `MODES`
    mode: usize,
    /// size of one stage in points, and device pixels per point
    stage: [f32; 2],
    scale: f32,
    pub(crate) view: View,
    // how much of the running drag has been passed on
    dragged: [f32; 2],
}

pub(crate) enum Side {
    Picture {
        loader: Loader,
        /// none while it is on its way
        full: Option<Result<Full, String>>,
    },
    Model(Viewer),
}

/// how both pictures are looked at
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct View {
    /// times the size that fits the stage
    pub zoom: f32,
    /// from the middle, as a fraction of the picture's shown size
    pub pan: [f32; 2],
}

const FITTED: View = View {
    zoom: 1.0,
    pan: [0.0; 2],
};

/// the size in points a picture is shown at. small ones are enlarged, so that a 1k and
/// a 4k version of the same picture line up
pub(crate) fn shown(stage: [f32; 2], size: [u32; 2], zoom: f32) -> [f32; 2] {
    let [w, h] = size.map(|v| v as f32);
    let fit = (stage[0] / w).min(stage[1] / h);
    [w * fit * zoom, h * fit * zoom]
}

/// device pixels per pixel of the file
fn per_pixel(stage: [f32; 2], scale: f32, size: [u32; 2], zoom: f32) -> f32 {
    shown(stage, size, zoom)[0] * scale / size[0] as f32
}

/// `view` at another zoom, with what is `at` (from the middle) staying there. `size` is what
/// the picture there is shown at before
pub(crate) fn zoomed(view: View, zoom: f32, at: [f32; 2], size: [f32; 2]) -> View {
    if zoom <= 1.0 + 1e-4 {
        return FITTED;
    }
    let by = zoom / view.zoom;
    let pan = std::array::from_fn(|i| view.pan[i] * size[i]);
    let pan = preview::zoomed_about(at, pan, by);
    View {
        zoom,
        pan: std::array::from_fn(|i| pan[i] / (size[i] * by)),
    }
}

/// the offset as far as the picture that can go furthest
pub(crate) fn bounded(view: View, stage: [f32; 2], sizes: &[[u32; 2]]) -> View {
    let mut reach = [0.0f32; 2];
    for &size in sizes {
        let shown = shown(stage, size, view.zoom);
        let far = preview::held(shown, stage, [f32::INFINITY; 2]);
        reach = std::array::from_fn(|i| reach[i].max(far[i] / shown[i]));
    }
    View {
        pan: std::array::from_fn(|i| view.pan[i].clamp(-reach[i], reach[i])),
        ..view
    }
}

impl Compare {
    fn new(files: [Arc<File>; 2], exe: PathBuf, wake: rune::Waker) -> Compare {
        let model = preview::media(&files[0]) == Media::Model;
        let sides = files.each_ref().map(|file| {
            if model {
                let viewer = Viewer::new(exe.clone(), wake.clone());
                viewer.open(file.path.as_ref());
                Side::Model(viewer)
            } else {
                // one each, so that both are decoded at once
                let mut loader = Loader::start(exe.clone(), wake.clone());
                loader.ask(&file.path);
                Side::Picture { loader, full: None }
            }
        });
        Compare {
            files,
            sides,
            slider: false,
            split: 0.5,
            mode: 0,
            stage: [0.0; 2],
            scale: 1.0,
            view: FITTED,
            dragged: [0.0; 2],
        }
    }

    /// takes in what the workers have done
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        for side in &mut self.sides {
            match side {
                Side::Picture { loader, full } => {
                    if let Some(answer) = loader.take() {
                        *full = Some(answer);
                        changed = true;
                    }
                }
                Side::Model(viewer) => changed |= viewer.take_changed(),
            }
        }
        changed
    }

    fn viewers(&self) -> impl Iterator<Item = &Viewer> {
        self.sides.iter().filter_map(|side| match side {
            Side::Model(viewer) => Some(viewer),
            Side::Picture { .. } => None,
        })
    }

    fn is_model(&self) -> bool {
        self.viewers().next().is_some()
    }

    fn size(&self, side: usize) -> Option<[u32; 2]> {
        match &self.sides[side] {
            Side::Picture {
                full: Some(Ok(full)),
                ..
            } => Some(full.size),
            _ => None,
        }
    }

    fn sizes(&self) -> Vec<[u32; 2]> {
        (0..2).filter_map(|i| self.size(i)).collect()
    }

    // of the picture on `side`, or of the other one while that has none
    fn shown_on(&self, side: usize) -> Option<[f32; 2]> {
        let size = self.size(side).or_else(|| self.size(1 - side))?;
        // nothing to measure against before the first layout
        (self.stage[0] > 0.0 && self.stage[1] > 0.0)
            .then(|| shown(self.stage, size, self.view.zoom))
    }

    fn larger(&self) -> Option<[u32; 2]> {
        let area = |s: &[u32; 2]| u64::from(s[0]) * u64::from(s[1]);
        self.sizes().into_iter().max_by_key(area)
    }

    fn zoom_to(&mut self, side: usize, zoom: f32, at: [f32; 2]) {
        let (Some(shown), Some(larger)) = (self.shown_on(side), self.larger()) else {
            return;
        };
        let most = MAX_ZOOM / per_pixel(self.stage, self.scale, larger, 1.0);
        let view = zoomed(self.view, zoom.clamp(1.0, most.max(1.0)), at, shown);
        self.view = bounded(view, self.stage, &self.sizes());
    }

    // 100% of the larger picture
    fn actual_size(&mut self, side: usize, at: [f32; 2]) {
        if let Some(larger) = self.larger() {
            let zoom = 1.0 / per_pixel(self.stage, self.scale, larger, 1.0);
            self.zoom_to(side, zoom, at);
        }
    }

    fn zoom_steps(&mut self, side: usize, steps: f32, at: [f32; 2]) {
        for viewer in self.viewers() {
            viewer.zoom(steps);
        }
        self.zoom_to(side, self.view.zoom * WHEEL_STEP.powf(steps), at);
    }

    /// pointer movement in points. `pan` moves a model where it would turn it
    fn move_by(&mut self, side: usize, [dx, dy]: [f32; 2], pan: bool) {
        for viewer in self.viewers() {
            if pan {
                viewer.pan(dx, dy);
            } else {
                viewer.orbit(dx, dy);
            }
        }
        if let Some([w, h]) = self.shown_on(side) {
            let [x, y] = self.view.pan;
            let view = View {
                pan: [x + dx / w, y + dy / h],
                ..self.view
            };
            self.view = bounded(view, self.stage, &self.sizes());
        }
    }

    fn reset(&mut self) {
        self.view = FITTED;
        for viewer in self.viewers() {
            viewer.reset();
        }
    }

    fn set_mode(&mut self, mode: usize) {
        self.mode = mode;
        for viewer in self.viewers() {
            // the wire goes on clay
            viewer.set_wire(mode == 3);
            viewer.set_mode(if mode == 3 { 1 } else { mode as u8 });
        }
    }

    // the side a point of the stage belongs to
    fn side_at(&self, stage: Option<usize>, x: f32) -> usize {
        stage.unwrap_or(usize::from(x > self.split * self.stage[0]))
    }

    fn set_split(&mut self, split: f32) {
        self.split = split.clamp(0.0, 1.0);
    }
}

/// the two files of the selection, when it can be compared
pub fn offered(s: &State) -> Option<[Arc<File>; 2]> {
    if s.selection.len() != 2 {
        return None;
    }
    let files = s.selection.sample(2);
    let [a, b] = [files[0].clone(), files[1].clone()];
    let media = preview::media(&a);
    (!a.missing
        && !b.missing
        && matches!(media, Media::Picture | Media::Model)
        && preview::media(&b) == media)
        .then_some([a, b])
}

impl State {
    pub fn open_compare(&mut self) {
        let Some(files) = offered(self) else { return };
        let exe = self.compare_exe.clone();
        let exe = exe.or_else(|| std::env::current_exe().ok());
        let wake = self.waker.clone().unwrap_or_else(|| Arc::new(|| {}));
        self.compare = Some(Compare::new(files, exe.unwrap_or_default(), wake));
    }

    pub fn close_compare(&mut self) {
        self.compare = None;
    }
}

/// in the details, when two files can be compared
pub fn button(s: &State) -> Option<El> {
    offered(s)?;
    Some(
        filled_button("compare", "Compare")
            .w_full()
            .on_press(State::open_compare),
    )
}

// what one file looks like on a stage of the size in `compare`
fn layer(s: &State, compare: &Compare, i: usize) -> El {
    let file = &compare.files[i];
    let layer = col()
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .child(preview::thumb(s, file));
    match &compare.sides[i] {
        Side::Model(viewer) => {
            let status = viewer.status();
            if status.state != viewer::State::Ready {
                return layer;
            }
            col()
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .pixels_fit(&status.picture, SurfaceFit::Fit)
        }
        Side::Picture {
            full: Some(Ok(full)),
            ..
        } => {
            let size = shown(compare.stage, full.size, compare.view.zoom);
            let pan = std::array::from_fn(|i| compare.view.pan[i] * size[i]);
            let pan = preview::held(size, compare.stage, pan);
            let at = std::array::from_fn(|i| (compare.stage[i] - size[i]) / 2.0 + pan[i]);
            let zoom = per_pixel(compare.stage, compare.scale, full.size, compare.view.zoom);
            let picture = preview::full_picture(full, at, size, zoom);
            col()
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .child(picture.key(format!("compare-picture-{i}")))
        }
        Side::Picture { .. } => layer,
    }
}

// loading, or why there is nothing to see
fn note(compare: &Compare, i: usize) -> Option<El> {
    let words = match &compare.sides[i] {
        Side::Model(viewer) => match viewer.status().state {
            viewer::State::Loading => "Loading".to_owned(),
            viewer::State::Failed(reason) => reason,
            _ => return None,
        },
        Side::Picture { full, .. } => match full {
            None => "Loading".to_owned(),
            Some(Err(reason)) => reason.clone(),
            Some(Ok(_)) => return None,
        },
    };
    let pill = preview::pill(words).truncate_middle();
    Some(pill.key(format!("compare-note-{i}")))
}

// takes the pointer and the keys. `side` is the file it shows, none for the slider's
fn stage(compare: &Compare, side: Option<usize>) -> El {
    let (key, label) = match side {
        Some(i) => (
            format!("compare-stage-{i}"),
            format!("View of {}", compare.files[i].name()),
        ),
        None => ("compare-stage".into(), "View of both files".into()),
    };
    let mut stage = col()
        .key(key)
        .role("group")
        .label(label)
        .w(0.0)
        .grow(1.0)
        .h_full()
        .radius(theme::RADIUS)
        .clip_rounded(theme::RADIUS)
        .fill(theme::well())
        .focusable(true)
        .focus_ring(theme::MARK_W, -theme::MARK_W, theme::focus())
        .on_layout_tx(move |s: &mut State, [_, _, w, h], tx: &mut Tx| {
            let Some(compare) = &mut s.compare else {
                return;
            };
            compare.stage = [w, h];
            compare.scale = tx.scale();
            let size = [w, h].map(|v| (v * compare.scale) as u32);
            for (i, shown) in compare.sides.iter().enumerate() {
                if let Side::Model(viewer) = shown
                    && side.is_none_or(|side| side == i)
                {
                    viewer.resize(size[0], size[1], compare.scale);
                }
            }
        })
        .pointer_buttons([PointerButton::Middle])
        .on_drag(move |s: &mut State, drag: &mut Drag, tx: &mut Tx| {
            let Some(compare) = &mut s.compare else {
                return;
            };
            if drag.phase == Phase::Down {
                compare.dragged = [0.0; 2];
            }
            let by = [drag.dx - compare.dragged[0], drag.dy - compare.dragged[1]];
            compare.dragged = [drag.dx, drag.dy];
            if by != [0.0; 2] {
                let pan = drag.press_mods.shift || tx.button() == PointerButton::Middle;
                compare.move_by(compare.side_at(side, drag.start_x), by, pan);
            }
        })
        .on_wheel(move |s: &mut State, wheel: WheelEvent, _: &mut Tx| {
            if let Some(compare) = &mut s.compare {
                let [w, h] = compare.stage;
                let at = [wheel.x - w / 2.0, wheel.y - h / 2.0];
                // a notch where there are notches, 100 points of trackpad as one
                let steps = wheel.ticks.unwrap_or(wheel.dy / 100.0);
                compare.zoom_steps(compare.side_at(side, wheel.x), steps, at);
            }
            true
        })
        .on_double_press(move |s: &mut State, tx: &mut Tx| {
            let (Some(compare), Some(point)) = (&mut s.compare, tx.press_point()) else {
                return;
            };
            if compare.is_model() || compare.view != FITTED {
                return compare.reset();
            }
            let [w, h] = compare.stage;
            let at = [point.x - w / 2.0, point.y - h / 2.0];
            compare.actual_size(compare.side_at(side, point.x), at);
        })
        .on_key(move |s: &mut State, ev: &KeyEvent, _: &mut Tx| {
            let Some(compare) = &mut s.compare else {
                return false;
            };
            let i = side.unwrap_or(0);
            let by = match &ev.key {
                Key::Left => [-KEY_STEP, 0.0],
                Key::Right => [KEY_STEP, 0.0],
                Key::Up => [0.0, -KEY_STEP],
                Key::Down => [0.0, KEY_STEP],
                Key::Text(t) => {
                    match t.as_str() {
                        "+" | "=" => compare.zoom_steps(i, 1.0, [0.0; 2]),
                        "-" => compare.zoom_steps(i, -1.0, [0.0; 2]),
                        "0" => compare.reset(),
                        "1" => compare.actual_size(i, [0.0; 2]),
                        _ => return false,
                    }
                    return true;
                }
                _ => return false,
            };
            compare.move_by(i, by, ev.mods.shift);
            true
        });
    if side != Some(1) {
        stage = stage.autofocus();
    }
    stage
}

fn side_by_side(s: &State, compare: &Compare) -> El {
    let stages = [0, 1].map(|i| {
        stage(compare, Some(i))
            .child(layer(s, compare, i))
            .children(note(compare, i).map(preview::along_bottom))
    });
    row().gap(theme::GAP).children(stages)
}

fn slider(s: &State, compare: &Compare) -> El {
    let [w, h] = compare.stage;
    let at = compare.split * w;
    // the right one covers the left, from the divider on
    let right = el()
        .absolute(at, 0.0)
        .size(w - at, h)
        .clip_rounded(0.0)
        .child(
            col()
                .absolute(-at, 0.0)
                .size(w, h)
                .fill(theme::well())
                .child(layer(s, compare, 1)),
        );
    let divider = col()
        .key("compare-divider")
        .role("slider")
        .label("Divider")
        .a11y_value(format!("{:.0}%", compare.split * 100.0))
        .absolute(at - theme::COMPARE_GRIP_W / 2.0, 0.0)
        .size(theme::COMPARE_GRIP_W, h)
        .center()
        .hit()
        .cursor(Cursor::ResizeEw)
        .focusable(true)
        .focus_ring(theme::MARK_W, -theme::MARK_W, theme::focus())
        .child(el().w(theme::MARK_W).h_full().fill(theme::text()))
        .on_drag(|s: &mut State, drag: &mut Drag, _: &mut Tx| {
            let Some(compare) = &mut s.compare else {
                return;
            };
            if drag.phase == Phase::Down {
                drag.data = compare.split;
            }
            if compare.stage[0] > 0.0 {
                compare.set_split(drag.data + drag.dx / compare.stage[0]);
            }
        })
        .on_key(|s: &mut State, ev: &KeyEvent, _: &mut Tx| {
            let by = match ev.key {
                Key::Left => -preview::SEEK_STEP,
                Key::Right => preview::SEEK_STEP,
                _ => return false,
            };
            if let Some(compare) = &mut s.compare {
                compare.set_split(compare.split + by);
            }
            true
        });
    let notes = row()
        .pin(Some(theme::GAP), None, Some(theme::GAP), Some(theme::GAP))
        .gap(theme::GAP)
        .children(note(compare, 0))
        .child(spacer())
        .children(note(compare, 1));
    row().child(
        stage(compare, None)
            .child(layer(s, compare, 0))
            .child(right)
            .child(notes)
            .child(divider),
    )
}

// label and words of everything said about one file
fn facts(compare: &Compare, i: usize) -> Vec<(String, String)> {
    let file = &compare.files[i];
    let mut facts = vec![
        ("format".into(), extension(file.name())),
        ("size".into(), size_label(file.size)),
        ("modified".into(), date_label(file.modified)),
    ];
    if let Some([w, h]) = compare.size(i) {
        facts.push(("pixels".into(), format!("{w} × {h}")));
    }
    if let Side::Model(viewer) = &compare.sides[i] {
        let status = viewer.status();
        if status.state == viewer::State::Ready {
            facts.extend(status.stats.into_iter().map(|(name, count)| {
                let words = format!("{} {name}", grouped(count as usize));
                (name, words)
            }));
        }
    }
    facts
}

// name and facts under each side, the differences brighter than the rest
fn captions(compare: &Compare) -> El {
    let all = [facts(compare, 0), facts(compare, 1)];
    let blocks = [0, 1].map(|i| {
        let name = compare.files[i].name();
        let mut name = row().w_full().child(
            text(name.to_owned())
                .shrink()
                .min_w(0.0)
                .truncate_middle()
                .help_when_truncated(name.to_owned())
                .font(theme::LABEL)
                .color(theme::text()),
        );
        let words = all[i].iter().enumerate().map(|(n, fact)| {
            let color = if all[1 - i].contains(fact) {
                theme::text_dim()
            } else {
                theme::text()
            };
            text(fact.1.clone())
                .key(format!("compare-fact-{i}-{n}"))
                .font(theme::CAPTION)
                .color(color)
        });
        let mut line = row()
            .w_full()
            .flex_wrap()
            .gap(theme::GAP_WIDE)
            .children(words);
        if i == 1 {
            name = name.justify_end();
            line = line.justify_end();
        }
        col()
            .w(0.0)
            .grow(1.0)
            .gap(theme::GAP_TIGHT)
            .child(name)
            .child(line)
    });
    row()
        .w_full()
        .shrink_by(0.0)
        .items_start()
        .gap(theme::GAP_WIDE)
        .children(blocks)
}

pub fn overlay(s: &State) -> Option<El> {
    let compare = s.compare.as_ref()?;
    let mut header = row()
        .w_full()
        .shrink_by(0.0)
        .gap(theme::GAP)
        .center_y()
        .child(text("Compare").font(theme::TITLE).color(theme::text()))
        .child(spacer())
        .child(radios(
            "compare-layout",
            "Layout",
            &["Side by side", "Slider"],
            usize::from(compare.slider),
            |s, i| {
                if let Some(compare) = &mut s.compare {
                    compare.slider = i == 1;
                }
            },
        ));
    if compare.is_model() {
        header = header.child(radios(
            "compare-mode",
            "Shading",
            &MODES,
            compare.mode,
            |s, i| {
                if let Some(compare) = &mut s.compare {
                    compare.set_mode(i);
                }
            },
        ));
    }
    let header = header
        .child(
            filled_button("compare-reset", "Reset view").on_press(|s: &mut State| {
                if let Some(compare) = &mut s.compare {
                    compare.reset();
                }
            }),
        )
        .child(filled_button("compare-close", "Close").on_press(State::close_compare));
    let stages = if compare.slider {
        slider(s, compare)
    } else {
        side_by_side(s, compare)
    };
    let dialog = col()
        .key("compare-dialog")
        .role("dialog")
        .label("Compare")
        .modal(true, State::close_compare)
        .w_full()
        .h_full()
        .padding(theme::GAP_WIDE)
        .gap(theme::GAP_WIDE)
        .radius(theme::RADIUS_TILE)
        .fill(theme::panel())
        .border(theme::LINE_W, theme::line())
        .child(header)
        .child(stages.w_full().h(0.0).grow(1.0))
        .child(captions(compare));
    Some(
        col()
            .key("compare-scrim")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(theme::scrim())
            .padding(theme::COMPARE_MARGIN)
            .child(dialog),
    )
}

/// two of the demo pictures, side by side
pub fn scene(s: &mut State) {
    crate::demo::demo(s);
    let pictures: Vec<String> = s
        .hits
        .iter()
        .filter(|f| preview::media(f) == Media::Picture)
        .take(2)
        .map(|f| f.path.clone())
        .collect();
    for path in pictures {
        let ctrl = rune::Mods {
            cmd: true,
            ..rune::Mods::NONE
        };
        s.click(&path, ctrl);
    }
    s.open_compare();
}
