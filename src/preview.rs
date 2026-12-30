//! the preview in the details panel and the large one over the window

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use rune::{
    Drag, El, ImageFilter, Key, KeyEvent, Mods, Phase, Pixels, PointerButton, SurfaceFit, Tx,
    Waker, WheelEvent, col, el, icon, row, spacer, text,
};
use rune_kit::glyphs::CLOSE;
use yoink::library::File;
use yoink::player::{self, Player};
use yoink::thumbs::worker::{Answer, Worker};
use yoink::thumbs::{SIDE, TIMEOUT};
use yoink::viewer::{self, Viewer};

use crate::format::{date_label, size_label};
use crate::grid::extension;
use crate::hover::Hover;
use crate::model_tools::{self, Tools};
use crate::state::State;
use crate::theme;
use crate::video_view::{self, Clip};
use crate::widgets::{button, checker, filled_button, thumbnail};

/// the longest side of the picture in the large preview
const PICTURE_SIDE: u32 = 8192;
/// how long the selection rests before its model, sound or video is loaded, seconds
const REST: f64 = 0.3;
pub(crate) const WHEEL_STEP: f32 = 1.2;
pub(crate) const MAX_ZOOM: f32 = 32.0;
/// pointer travel one press of an arrow key stands for
pub(crate) const KEY_STEP: f32 = 20.0;
pub(crate) const SEEK_STEP: f32 = 0.05;
/// where the waveform begins and ends in its thumbnail, as fractions of the width
pub(crate) const WAVE: (f32, f32) = (24.0 / 512.0, 488.0 / 512.0);

pub struct Previews {
    pub(crate) viewer: Viewer,
    player: Player,
    /// of the thumbnail under the pointer
    pub(crate) hover: Hover,
    loader: Loader,
    /// the file shown large
    pub(crate) large: Option<Arc<File>>,
    /// the file the viewer, the player, the clip and the picture are about
    pub(crate) subject: Option<Arc<File>>,
    /// when the subject's model, sound or video is to be loaded
    pub(crate) due: Option<f64>,
    /// the details show the live 3d view instead of the thumbnail
    live: bool,
    sound: player::Status,
    /// the subject's sound or video was started and not paused since, even if it has ended
    pub(crate) sounding: bool,
    /// the subject's video
    pub(crate) clip: Option<Clip>,
    /// videos play without sound, for the rest of the session
    pub(crate) muted: bool,
    pub(crate) wake: Waker,
    /// the large picture, or why there is none. none while it is on its way
    picture: Option<Result<Full, String>>,
    asked: bool,
    /// size of the 3d view in the details, to hand back when the large one closes
    small: (u32, u32, f32),
    /// size of the large picture's stage in points, and device pixels per point
    stage: [f32; 2],
    scale: f32,
    /// zoom (device pixels per pixel of the file) and offset from the middle, none while it fits
    zoomed: Option<(f32, [f32; 2])>,
    dragged: [f32; 2],
    /// the arrows moved on, so focus belongs on another tile than the one it came from
    moved: bool,
    pub(crate) tools: Tools,
    /// how saving a screenshot went, until another file is shown
    pub(crate) said: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Media {
    Model,
    Sound,
    Video,
    Picture,
    Other,
}

pub(crate) fn media(file: &File) -> Media {
    if yoink::lfs::stand_in(Path::new(&file.path), file.size).is_some() {
        return Media::Other;
    }
    match extension(file.name()).as_str() {
        "FBX" | "OBJ" | "GLTF" | "GLB" | "STL" | "PLY" | "DAE" => Media::Model,
        "WAV" | "MP3" | "OGG" | "AIF" | "AIFF" | "FLAC" | "M4A" | "AAC" => Media::Sound,
        "MP4" | "MOV" | "AVI" | "MKV" | "WEBM" | "WMV" | "M4V" => Media::Video,
        "PNG" | "JPG" | "JPEG" | "TGA" | "TIF" | "TIFF" | "EXR" | "HDR" | "PSD" | "PSB" | "SVG"
        | "BMP" | "GIF" | "WEBP" | "DDS" => Media::Picture,
        _ => Media::Other,
    }
}

// what has the focus in the large preview. each kind has a key of its own, so that
// its size is taken when the arrows lead from one kind to another
pub(crate) fn stage(media: Media) -> &'static str {
    match media {
        Media::Model => "stage-3d",
        Media::Sound => "stage-wave",
        Media::Video => "stage-video",
        Media::Picture => "stage-picture",
        Media::Other => "preview-close",
    }
}

fn same(a: &Option<Arc<File>>, b: &Option<Arc<File>>) -> bool {
    let id = |f: &Option<Arc<File>>| f.as_ref().map(|f| (f.path.clone(), f.size, f.modified));
    id(a) == id(b)
}

impl Previews {
    pub fn new(exe: PathBuf, wake: Waker) -> Previews {
        Previews::with(exe, Player::new, wake)
    }

    /// without an audio device
    #[cfg(test)]
    pub fn silent(exe: PathBuf, wake: Waker) -> Previews {
        Previews::with(exe, Player::silent, wake)
    }

    fn with(exe: PathBuf, player: fn(Waker) -> Player, wake: Waker) -> Previews {
        Previews {
            viewer: Viewer::new(exe.clone(), wake.clone()),
            player: player(wake.clone()),
            hover: Hover::new(exe.clone(), player(wake.clone()), wake.clone()),
            loader: Loader::start(exe, wake.clone()),
            large: None,
            subject: None,
            due: None,
            live: false,
            sound: player::Status::default(),
            sounding: false,
            clip: None,
            muted: false,
            wake,
            picture: None,
            asked: false,
            small: (0, 0, 1.0),
            stage: [0.0; 2],
            scale: 1.0,
            zoomed: None,
            dragged: [0.0; 2],
            moved: false,
            tools: Tools::default(),
            said: None,
        }
    }

    pub fn save_screenshot(&self, data_dir: Option<&Path>, file: &File) -> Result<String, String> {
        let status = self.viewer.status();
        if status.picture.size() == (0, 0) {
            return Err("No picture to save yet".into());
        }
        let dir = data_dir
            .unwrap_or(&std::env::temp_dir())
            .join("screenshots");
        std::fs::create_dir_all(&dir).map_err(|e| format!("Cannot make {}: {e}", dir.display()))?;
        let stem = file.name().rsplit_once('.').map_or(file.name(), |n| n.0);
        let mut out = dir.join(format!("{stem}.png"));
        for n in 2..1000 {
            if !out.exists() {
                break;
            }
            out = dir.join(format!("{stem}-{n}.png"));
        }
        let pixels = status.picture.rgba();
        let (w, h) = status.picture.size();
        image::save_buffer(&out, &pixels, w, h, image::ColorType::Rgba8)
            .map_err(|e| format!("Cannot write {}: {e}", out.display()))?;
        Ok(out.display().to_string())
    }

    // lets go of everything about the old file
    fn switch(&mut self, subject: Option<Arc<File>>, now: f64) {
        self.player.close();
        self.sounding = false;
        self.clip = None;
        if self.viewer.status().state != viewer::State::Closed {
            self.viewer.close();
        }
        self.drop_picture();
        self.live = false;
        self.zoomed = None;
        self.said = None;
        self.tools
            .forget(subject.as_ref().is_some_and(|f| media(f) == Media::Model));
        let rest = if self.large.is_some() { 0.0 } else { REST };
        self.due = subject
            .as_ref()
            .filter(|f| matches!(media(f), Media::Model | Media::Sound | Media::Video))
            .map(|_| now + rest);
        self.subject = subject;
    }

    /// the triangle count of a model that has been loaded for a preview
    pub fn triangles(&self, path: &str) -> Option<u32> {
        let status = self.viewer.status();
        let mine = status.path == Path::new(path);
        let stat = status.stats.iter().find(|(name, _)| name == "triangles");
        stat.filter(|_| mine).map(|(_, count)| *count)
    }

    /// lets go of the model, the sound, the video and the pictures; the next poll loads them again
    pub fn rest(&mut self) {
        self.hover.stop();
        self.switch(None, 0.0);
    }

    pub(crate) fn start_hover(&mut self, file: &Arc<File>, side: u32, scale: f32) {
        let listening = self.player.status().state == player::State::Playing
            || self.clip.as_ref().is_some_and(Clip::is_playing);
        self.hover.start(file, side, scale, &self.wake, listening);
    }

    fn drop_picture(&mut self) {
        self.picture = None;
        if std::mem::take(&mut self.asked) {
            self.loader.ask("");
        }
    }

    fn load(&mut self) {
        self.due = None;
        let Some(file) = &self.subject else { return };
        let path = Path::new(&file.path);
        match media(file) {
            Media::Model if self.viewer.status().path != path => self.viewer.open(path),
            Media::Sound if self.player.status().path != path => self.player.load(path),
            Media::Video if self.clip.is_none() => {
                self.clip = Some(Clip::new(&file.path, &self.wake));
            }
            _ => {}
        }
    }

    /// the first touch turns the thumbnail into the live view
    fn wake_viewer(&mut self) -> Option<&Viewer> {
        let file = self.subject.as_ref()?;
        self.live = true;
        if self.viewer.status().path != Path::new(&file.path) {
            self.viewer.open(Path::new(&file.path));
            self.viewer.set_mode(self.tools.mode);
            self.viewer.set_wire(self.tools.wire);
            self.viewer.set_grid(self.tools.grid);
            self.due = None;
        }
        Some(&self.viewer)
    }

    fn toggle(&mut self) {
        match self.subject.as_deref().map(media) {
            Some(Media::Video) => self.toggle_video(),
            Some(Media::Sound) => self.toggle_sound(),
            _ => {}
        }
    }

    fn toggle_sound(&mut self) {
        let Some(file) = &self.subject else { return };
        let path = Path::new(&file.path);
        let status = self.player.status();
        self.sounding = status.state != player::State::Playing;
        match status.state {
            player::State::Playing => self.player.pause(),
            player::State::Paused | player::State::Stopped if status.path == path => {
                self.player.resume()
            }
            _ => self.player.play(path),
        }
        self.due = None;
    }

    fn seek(&mut self, fraction: f32) {
        let Some(file) = &self.subject else { return };
        if self.player.status().path != Path::new(&file.path) {
            self.player.load(Path::new(&file.path));
            self.due = None;
        }
        // seeking does not start a sound, so after the end it is a stopped one
        if self.player.status().state != player::State::Playing {
            self.sounding = false;
        }
        self.player.seek(fraction.clamp(0.0, 1.0));
    }

    // zoom that shows all of a picture, never enlarged
    fn fit(&self, [w, h]: [u32; 2]) -> f32 {
        let [sw, sh] = self.stage.map(|v| v * self.scale);
        (sw / w as f32).min(sh / h as f32).min(1.0)
    }

    fn placed(&self, size: [u32; 2]) -> (f32, [f32; 2]) {
        match self.zoomed {
            // the stage may have changed size since
            Some((zoom, pan)) => (zoom, self.held(size, zoom, pan)),
            None => (self.fit(size), [0.0; 2]),
        }
    }

    #[cfg(test)]
    pub fn sound(&self) -> player::Status {
        self.sound.clone()
    }

    /// zoom of the large picture once it is there
    #[cfg(test)]
    pub fn shown_zoom(&self) -> Option<f32> {
        self.picture_size().map(|size| self.placed(size).0)
    }

    /// whether the live view is showing, and whether a model is ready for it
    #[cfg(test)]
    pub fn live_view(&self) -> (bool, bool) {
        (
            self.live,
            self.viewer.status().state == viewer::State::Ready,
        )
    }

    fn picture_size(&self) -> Option<[u32; 2]> {
        match &self.picture {
            Some(Ok(full)) => Some(full.size),
            _ => None,
        }
    }

    /// keeps what is `at` (from the middle of the stage) where it is
    fn zoom_to(&mut self, zoom: f32, at: [f32; 2]) {
        let Some(size) = self.picture_size() else {
            return;
        };
        let (fit, (old, pan)) = (self.fit(size), self.placed(size));
        let zoom = zoom.clamp(fit, MAX_ZOOM);
        if (zoom - fit).abs() < 1e-4 {
            self.zoomed = None;
            return;
        }
        let pan = zoomed_about(at, pan, zoom / old);
        self.zoomed = Some((zoom, self.held(size, zoom, pan)));
    }

    fn held(&self, size: [u32; 2], zoom: f32, pan: [f32; 2]) -> [f32; 2] {
        held(size.map(|v| v as f32 * zoom / self.scale), self.stage, pan)
    }

    fn zoom_steps(&mut self, steps: f32, at: [f32; 2]) {
        if let Some(size) = self.picture_size() {
            let zoom = self.placed(size).0 * WHEEL_STEP.powf(steps);
            self.zoom_to(zoom, at);
        }
    }
}

/// the offset of a picture that keeps what is `at` in place when its size changes `by` times
pub(crate) fn zoomed_about(at: [f32; 2], pan: [f32; 2], by: f32) -> [f32; 2] {
    std::array::from_fn(|i| at[i] - (at[i] - pan[i]) * by)
}

// the picture's edges do not come further in than the stage's
pub(crate) fn held(shown: [f32; 2], stage: [f32; 2], pan: [f32; 2]) -> [f32; 2] {
    std::array::from_fn(|i| {
        let reach = ((shown[i] - stage[i]) / 2.0).max(0.0);
        pan[i].clamp(-reach, reach)
    })
}

/// takes in what has happened since the last time, after every handler and wake
pub fn poll(s: &mut State, tx: &mut Tx) -> bool {
    let shown = s.details_shown();
    let selected = s.selection.single().filter(|_| shown).cloned();
    let no_hover = s.browse.dragging.is_some() || s.settings.hover_off;
    let Some(p) = &mut s.previews else {
        return false;
    };
    let subject = p.large.clone().or(selected);
    let mut changed = false;
    if !same(&subject, &p.subject) {
        p.switch(subject, tx.clock());
        changed = true;
    }
    if let Some(due) = p.due {
        if tx.clock() >= due {
            p.load();
            changed = true;
        } else {
            tx.wake_after(Duration::from_secs_f64(due - tx.clock()));
        }
    }
    match p.large.as_ref().filter(|f| media(f) == Media::Picture) {
        Some(file) if !p.asked => {
            p.loader.ask(&file.path);
            p.asked = true;
        }
        None => p.drop_picture(),
        _ => {}
    }
    if let Some(answer) = p.loader.take() {
        p.picture = Some(answer);
        changed = true;
    }
    changed |= p.sync_tools(&s.settings);
    changed |= p.viewer.take_changed();
    let sound = p.player.status();
    if sound != p.sound {
        p.sound = sound;
        changed = true;
    }
    if let Some(clip) = &mut p.clip {
        changed |= clip.poll(tx);
    }
    changed |= if no_hover {
        p.hover.stop()
    } else {
        p.hover.poll(tx)
    };
    changed
}

// --- opening, closing and moving on

pub fn is_open(s: &State) -> bool {
    s.previews.as_ref().is_some_and(|p| p.large.is_some())
}

fn is_space(ev: &KeyEvent) -> bool {
    matches!(&ev.key, Key::Text(t) if t == " ") && !ev.mods.cmd && !ev.mods.shift
}

/// space on a tile, before the tile takes it as a press
pub fn on_tile_space(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    is_space(ev)
        && tx
            .focused()
            .is_some_and(|key| s.hits.iter().any(|f| f.path == key))
        && open_current(s, tx)
}

/// shows the selected file large, or else the one the arrow keys are on
pub fn open_current(s: &mut State, tx: &mut Tx) -> bool {
    if tx.text_focused() {
        return false;
    }
    let cursor = || {
        let path = s.cursor.as_ref()?;
        s.hits.iter().find(|f| &f.path == path)
    };
    let Some(file) = s.selection.single().or_else(cursor).cloned() else {
        return false;
    };
    open(s, file)
}

pub(crate) fn open(s: &mut State, file: Arc<File>) -> bool {
    let Some(p) = &mut s.previews else {
        return false;
    };
    // no resting once it is asked for
    if p.due.is_some() {
        p.due = Some(0.0);
    }
    p.large = Some(file);
    p.zoomed = None;
    p.moved = false;
    true
}

fn close(s: &mut State, tx: &mut Tx) {
    let Some(p) = &mut s.previews else { return };
    let Some(file) = p.large.take() else { return };
    p.player.pause();
    if let Some(clip) = &p.clip {
        clip.pause();
    }
    p.sounding = false;
    p.viewer.pause();
    p.tools.sheet = None;
    p.tools.lights = None;
    let (w, h, scale) = p.small;
    p.viewer.resize(w, h, scale);
    // focus goes back by itself, unless the arrows have moved on
    if p.moved && s.hits.iter().any(|f| f.path == file.path) {
        s.scroll_to(&file.path, tx);
        tx.focus_when_shown(file.path.as_str(), tx.focus_visible());
    }
}

/// the shown file before (-1) or after (1) the large one
fn step(s: &mut State, by: isize, tx: &mut Tx) {
    let Some(p) = &mut s.previews else { return };
    let Some(now) = &p.large else { return };
    let next = s
        .hits
        .iter()
        .position(|f| f.path == now.path)
        .and_then(|i| i.checked_add_signed(by))
        .and_then(|i| s.hits.get(i))
        .cloned();
    let Some(next) = next else { return };
    let sounding = p.sounding;
    p.large = Some(next.clone());
    p.moved = true;
    // at once rather than at the next poll, so that listening can carry on
    p.switch(Some(next.clone()), tx.clock());
    if sounding && matches!(media(&next), Media::Sound | Media::Video) {
        p.toggle();
    }
    tx.focus_when_shown(stage(media(&next)), tx.focus_visible());
    // a selection of several stays as it is
    if s.selection.single().is_some() {
        s.click(&next.path, Mods::NONE);
    } else {
        s.cursor = Some(next.path.clone());
    }
    s.scroll_to(&next.path, tx);
}

// --- views

pub(crate) fn thumb(s: &State, file: &Arc<File>) -> El {
    thumbnail(s, file, SIDE as f32, true).w_full().h_full()
}

/// the preview of the one selected file in the details
pub fn inline(s: &State, file: &Arc<File>) -> El {
    let frame = col().w(0.0).grow(1.0).h_full();
    let Some(p) = &s.previews else {
        return frame.child(thumb(s, file));
    };
    frame.child(match media(file) {
        Media::Model => model(s, p, file, false),
        Media::Sound => sound(s, p, file, false),
        Media::Video => video_view::view(s, p, file, false),
        Media::Picture => {
            let file = file.clone();
            button("open-large", "Open large preview")
                .w_full()
                .h_full()
                .px(0.0)
                .child(thumb(s, &file))
                .on_press(move |s: &mut State| {
                    open(s, file.clone());
                })
        }
        Media::Other => thumb(s, file),
    })
}

// a few words on top of a preview, along its lower edge
pub(crate) fn pill(words: String) -> El {
    text(words)
        .max_w_full()
        .px(theme::GAP)
        .radius(theme::RADIUS)
        .fill(theme::control())
        .font(theme::CAPTION)
        .color(theme::text())
}

pub(crate) fn along_bottom(child: El) -> El {
    row()
        .pin(Some(theme::GAP), None, Some(theme::GAP), Some(theme::GAP))
        .center()
        .child(child)
}

fn model(s: &State, p: &Previews, file: &Arc<File>, large: bool) -> El {
    let status = p.viewer.status();
    let mine = status.path == Path::new(&file.path) && (large || p.live);
    let ready = mine && status.state == viewer::State::Ready;
    let sheet = large && p.tools.sheet.is_some();
    let mut surface = col()
        .key(if large { stage(Media::Model) } else { "view3d" })
        .role("group")
        .label(format!("3D view of {}", file.name()))
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .radius(theme::RADIUS)
        .focusable(true)
        .focus_ring(theme::MARK_W, -theme::MARK_W, theme::focus())
        .on_layout_tx(move |s: &mut State, [_, _, w, h], tx: &mut Tx| {
            let Some(p) = &mut s.previews else { return };
            let scale = tx.scale();
            let size = ((w * scale) as u32, (h * scale) as u32, scale);
            if !large {
                p.small = size;
            }
            // while the large one is open, the small one leaves the viewer alone
            if large || p.large.is_none() {
                p.viewer.resize(size.0, size.1, scale);
            }
        })
        .pointer_buttons([PointerButton::Middle])
        .on_drag(move |s: &mut State, drag: &mut Drag, tx: &mut Tx| {
            let Some(p) = &mut s.previews else { return };
            if drag.phase == Phase::Down {
                p.dragged = [0.0; 2];
            }
            let [dx, dy] = [drag.dx - p.dragged[0], drag.dy - p.dragged[1]];
            if [dx, dy] == [0.0; 2] {
                // saved when the drag ends, not at every step of it
                if drag.phase == Phase::Up && drag.press_mods.cmd && !sheet {
                    s.save_settings();
                }
                return;
            }
            p.dragged = [drag.dx, drag.dy];
            let pan = sheet || drag.press_mods.shift || tx.button() == PointerButton::Middle;
            // ctrl turns the light round the model instead
            if drag.press_mods.cmd && !pan && s.settings.light.is_some() {
                let turn = s.settings.light_turn - dx * viewer::DEGREES_PER_PX;
                s.settings.light_turn = turn.rem_euclid(360.0);
                if drag.phase == Phase::Up {
                    s.save_settings();
                }
                return;
            }
            if let Some(viewer) = p.wake_viewer() {
                if pan {
                    viewer.pan(dx, dy);
                } else {
                    viewer.orbit(dx, dy);
                }
            }
        })
        .on_wheel(|s: &mut State, wheel: WheelEvent, _: &mut Tx| {
            if let Some(viewer) = s.previews.as_mut().and_then(Previews::wake_viewer) {
                // a notch where there are notches, 100 points of trackpad as one
                viewer.zoom(wheel.ticks.unwrap_or(wheel.dy / 100.0));
            }
            true
        })
        .on_double_press(|s: &mut State| {
            if let Some(p) = &s.previews {
                p.viewer.reset();
            }
        })
        .on_key(move |s: &mut State, ev: &KeyEvent, _: &mut Tx| {
            let mut d = [0.0, 0.0];
            let mut zoom = 0.0;
            match &ev.key {
                Key::Left => d[0] = -KEY_STEP,
                Key::Right => d[0] = KEY_STEP,
                Key::Up => d[1] = -KEY_STEP,
                Key::Down => d[1] = KEY_STEP,
                Key::Text(t) if t == "+" || t == "=" => zoom = 1.0,
                Key::Text(t) if t == "-" => zoom = -1.0,
                Key::Text(t) if t == "0" => {}
                Key::Text(t) if matches!(t.as_str(), "1" | "2" | "3" | "4" | "5" | "6" | "7") => {
                    let (yaw, pitch): (f32, f32) = match t.as_str() {
                        "1" => (0.0, 0.0),
                        "2" => (180.0, 0.0),
                        "3" => (-90.0, 0.0),
                        "4" => (90.0, 0.0),
                        "5" => (0.0, 89.0),
                        "6" => (0.0, -89.0),
                        _ => (35.0, 24.0),
                    };
                    let Some(viewer) = s.previews.as_mut().and_then(Previews::wake_viewer) else {
                        return false;
                    };
                    viewer.preset(yaw, pitch);
                    return true;
                }
                _ => return false,
            }
            let Some(viewer) = s.previews.as_mut().and_then(Previews::wake_viewer) else {
                return false;
            };
            if zoom != 0.0 {
                viewer.zoom(zoom);
            } else if d == [0.0; 2] {
                viewer.reset();
            } else if ev.mods.shift || sheet {
                viewer.pan(d[0], d[1]);
            } else {
                viewer.orbit(d[0], d[1]);
            }
            true
        });
    if large {
        surface = surface.autofocus();
    }
    if mine && status.state == viewer::State::Ready {
        surface = surface.pixels_fit(&status.picture, SurfaceFit::Fit);
    }
    let mut view = col()
        .h_full()
        .hover_group()
        .child(thumb(s, file))
        .child(surface);
    let note = match &status.state {
        viewer::State::Loading if mine => Some("Loading".to_owned()),
        viewer::State::Failed(reason) if mine => Some(reason.clone()),
        _ if ready && sheet && status.bare => Some("No UVs to show".to_owned()),
        _ => p.said.clone(),
    };
    // what lies along the lower edge, one above the other
    let mut foot = col()
        .pin(Some(theme::GAP), None, Some(theme::GAP), Some(theme::GAP))
        .gap(theme::GAP_TIGHT);
    if ready && p.tools.stats {
        let words: String = status
            .stats
            .iter()
            // lines break only after a dot
            .map(|(name, value)| format!("{value}\u{a0}{name}"))
            .collect::<Vec<_>>()
            .join("\u{a0}\u{a0}·  ");
        if !words.is_empty() {
            foot = foot.child(row().key("stats").child(spacer()).child(pill(words).wrap()));
        }
    }
    if ready && large && !sheet && p.tools.real {
        foot = foot.child(model_tools::real_size(p, &status.info));
    }
    if let Some(note) = note {
        let key = if large { "note" } else { "small-note" };
        foot = foot.child(row().key(key).center().child(pill(note).truncate_middle()));
    } else if !large {
        view = view.child(along_bottom(
            pill("Drag to turn".into()).group_opacity(0.0, 1.0),
        ));
    }
    let bar = model_tools::bar(p, file, large, ready.then_some(&status));
    let view =
        view.child(foot)
            .child(bar.pin(Some(theme::GAP), Some(theme::GAP), Some(theme::GAP), None));
    if !large {
        return view.w_full();
    }
    let mut top = row()
        .w_full()
        .h(0.0)
        .grow(1.0)
        .gap(theme::GAP_WIDE)
        .child(view.w(0.0).grow(1.0));
    if mine && !sheet {
        top = top.children(model_tools::light_panel(s, p, &status));
    }
    let mut all = col().w_full().h_full().gap(theme::GAP).child(top);
    if ready && !sheet && !status.info.clips.is_empty() {
        all = all.children(model_tools::player(p, &status));
    }
    all
}

pub(crate) fn time(d: Duration) -> String {
    let secs = d.as_secs();
    format!("{}:{:02}", secs / 60, secs % 60)
}

fn sound(s: &State, p: &Previews, file: &Arc<File>, large: bool) -> El {
    let status = if p.sound.path == Path::new(&file.path) {
        p.sound.clone()
    } else {
        player::Status::default()
    };
    let at = status.fraction();
    let mut wave = col()
        .key(if large { stage(Media::Sound) } else { "wave" })
        .role("slider")
        .label("Position")
        .a11y_value(format!(
            "{} of {}",
            time(status.position),
            time(status.duration)
        ))
        .w_full()
        .h(0.0)
        .grow(1.0)
        .radius(theme::RADIUS)
        .fill(theme::well())
        .focusable(true)
        .focus_ring(theme::MARK_W, -theme::MARK_W, theme::focus())
        .on_drag(|s: &mut State, drag: &mut Drag, _: &mut Tx| {
            if let Some(p) = &mut s.previews
                && drag.phase != Phase::Up
                && drag.w > 0.0
            {
                p.seek((drag.x / drag.w - WAVE.0) / (WAVE.1 - WAVE.0));
            }
        })
        .on_key(move |s: &mut State, ev: &KeyEvent, _: &mut Tx| {
            let by = match ev.key {
                Key::Left => -SEEK_STEP,
                Key::Right => SEEK_STEP,
                _ => return false,
            };
            let Some(p) = &mut s.previews else {
                return false;
            };
            let now = p.player.status().fraction();
            p.seek(now + by);
            true
        });
    if large {
        wave = wave.autofocus();
    }
    let picture = s.thumbs.as_ref().and_then(|t| t.get(file, SIDE).picture);
    wave = match &picture {
        // stretched: a waveform may be any shape
        Some((pixels, _)) => wave.child(
            el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .radius(theme::RADIUS)
                .pixels(pixels),
        ),
        None => wave.center().child(
            text(extension(file.name()))
                .font(theme::FORMAT)
                .color(theme::kind_color(file.kind)),
        ),
    };
    if !status.duration.is_zero() {
        wave = wave.child(
            el().absolute_frac(WAVE.0 + at * (WAVE.1 - WAVE.0), 0.0)
                .w(theme::PLAYHEAD_W)
                .h_full()
                .fill(theme::text()),
        );
    }
    let playing = status.state == player::State::Playing;
    let words = match &status.state {
        player::State::Loading => "Loading".to_owned(),
        player::State::Failed(reason) => reason.clone(),
        _ if status.duration.is_zero() => String::new(),
        _ => format!("{} / {}", time(status.position), time(status.duration)),
    };
    let failed = matches!(status.state, player::State::Failed(_));
    let controls = row()
        .w_full()
        .shrink_by(0.0)
        .gap(theme::GAP)
        .center_y()
        .child(
            filled_button("play", if playing { "Pause" } else { "Play" })
                .w(theme::PLAY_W)
                .on_press(|s: &mut State| {
                    if let Some(p) = &mut s.previews {
                        p.toggle_sound();
                    }
                }),
        )
        .child(
            text(words)
                .w(0.0)
                .grow(1.0)
                .truncate_middle()
                .font(theme::CAPTION)
                .color(if failed {
                    theme::danger()
                } else {
                    theme::text_dim()
                }),
        );
    col()
        .w_full()
        .h_full()
        .gap(theme::GAP)
        .child(wave)
        .child(controls)
}

fn picture(s: &State, p: &Previews, file: &Arc<File>) -> El {
    let mut stage = col()
        .key(stage(Media::Picture))
        .role("group")
        .label("Picture")
        .w_full()
        .h_full()
        .radius(theme::RADIUS)
        .clip_rounded(theme::RADIUS)
        .fill(theme::well())
        .focusable(true)
        .autofocus()
        .focus_ring(theme::MARK_W, -theme::MARK_W, theme::focus())
        .on_layout_tx(|s: &mut State, [_, _, w, h], tx: &mut Tx| {
            if let Some(p) = &mut s.previews {
                p.stage = [w, h];
                p.scale = tx.scale();
            }
        })
        .on_wheel(|s: &mut State, wheel: WheelEvent, _: &mut Tx| {
            if let Some(p) = &mut s.previews {
                let at = [wheel.x - p.stage[0] / 2.0, wheel.y - p.stage[1] / 2.0];
                let steps = wheel.ticks.unwrap_or(wheel.dy / 100.0);
                p.zoom_steps(steps, at);
            }
            true
        })
        .on_double_press(|s: &mut State, tx: &mut Tx| {
            let (Some(p), Some(at)) = (&mut s.previews, tx.press_point()) else {
                return;
            };
            let Some(size) = p.picture_size() else { return };
            let at = [at.x - p.stage[0] / 2.0, at.y - p.stage[1] / 2.0];
            let fitted = p.zoomed.is_none();
            p.zoom_to(if fitted { 1.0 } else { p.fit(size) }, at);
        })
        .on_drag(|s: &mut State, drag: &mut Drag, _: &mut Tx| {
            let Some(p) = &mut s.previews else { return };
            let Some(size) = p.picture_size() else { return };
            if drag.phase == Phase::Down {
                p.dragged = [0.0; 2];
                return;
            }
            if let Some((zoom, pan)) = p.zoomed {
                let moved = [
                    pan[0] + drag.dx - p.dragged[0],
                    pan[1] + drag.dy - p.dragged[1],
                ];
                p.zoomed = Some((zoom, p.held(size, zoom, moved)));
            }
            p.dragged = [drag.dx, drag.dy];
        })
        .on_key(|s: &mut State, ev: &KeyEvent, _: &mut Tx| {
            let Some(p) = &mut s.previews else {
                return false;
            };
            match &ev.key {
                Key::Text(t) if t == "+" || t == "=" => p.zoom_steps(1.0, [0.0; 2]),
                Key::Text(t) if t == "-" => p.zoom_steps(-1.0, [0.0; 2]),
                Key::Text(t) if t == "0" => p.zoomed = None,
                Key::Text(t) if t == "1" => p.zoom_to(1.0, [0.0; 2]),
                _ => return false,
            }
            true
        });
    match &p.picture {
        Some(Ok(full)) => {
            let (zoom, pan) = p.placed(full.size);
            let [w, h] = full.size.map(|v| v as f32 * zoom / p.scale);
            let at = [
                (p.stage[0] - w) / 2.0 + pan[0],
                (p.stage[1] - h) / 2.0 + pan[1],
            ];
            stage.child(full_picture(full, at, [w, h], zoom))
        }
        other => {
            let why = match other {
                Some(Err(reason)) => reason.clone(),
                _ => "Loading".into(),
            };
            stage = stage.child(thumb(s, file));
            stage.child(along_bottom(pill(why).truncate_middle()))
        }
    }
}

/// the decoded picture placed on its stage. `zoom` is in device pixels per pixel of the file
pub(crate) fn full_picture(full: &Full, [x, y]: [f32; 2], [w, h]: [f32; 2], zoom: f32) -> El {
    let mut image = el().absolute(x, y).size(w, h);
    if full.see_through {
        image = image
            .pixels_tile(checker(), [16.0, 16.0])
            .image_filter(ImageFilter::Nearest);
    }
    let mut pixels = el()
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .pixels(&full.pixels);
    // far in, every pixel of the file is a square
    if zoom >= 2.0 {
        pixels = pixels.image_filter(ImageFilter::Nearest);
    }
    image.child(pixels)
}

// what the header of the large preview says about the file
fn facts(p: &Previews, file: &File) -> String {
    let mut facts = vec![
        file.kind.label().to_owned(),
        size_label(file.size),
        date_label(file.modified),
    ];
    if let Some(Ok(full)) = &p.picture {
        let [w, h] = full.size;
        facts.push(format!("{w} × {h}"));
        facts.push(format!("{:.0}%", p.placed(full.size).0 * 100.0));
    }
    if p.sound.path == Path::new(&file.path) && !p.sound.duration.is_zero() {
        facts.push(time(p.sound.duration));
    }
    if media(file) == Media::Video
        && let Some(clip) = &p.clip
    {
        facts.extend(clip.facts());
    }
    facts.join(" · ")
}

/// the large preview, over everything below the top bar
pub fn large(s: &State) -> Option<El> {
    let p = s.previews.as_ref()?;
    let file = p.large.as_ref()?;
    let header = row()
        .w_full()
        .shrink_by(0.0)
        .gap(theme::GAP_WIDE)
        .center_y()
        .child(
            text(file.name().to_owned())
                .shrink()
                .min_w(0.0)
                .truncate_middle()
                .help_when_truncated(file.name().to_owned())
                .font(theme::TITLE)
                .color(theme::text()),
        )
        .child(
            text(facts(p, file))
                .w(0.0)
                .grow(1.0)
                .truncate_middle()
                .font(theme::CAPTION)
                .color(theme::text_dim()),
        )
        .child(
            button("preview-close", "Close")
                .w(theme::BUTTON_H)
                .px(0.0)
                .help("Close (Esc)")
                .child(icon(&CLOSE, theme::ICON).color(theme::text_dim()))
                .on_press(close),
        );
    let stage = match media(file) {
        Media::Model => model(s, p, file, true),
        Media::Sound => sound(s, p, file, true),
        Media::Video => video_view::view(s, p, file, true),
        Media::Picture => picture(s, p, file),
        Media::Other => thumb(s, file),
    };
    let dialog = col()
        .key("preview")
        .role("dialog")
        .label(format!("Preview of {}", file.name()))
        .modal_tx(true, close)
        .w_full()
        .h_full()
        .padding(theme::GAP_WIDE)
        .gap(theme::GAP_WIDE)
        .radius(theme::RADIUS_TILE)
        .fill(theme::panel())
        .border(theme::LINE_W, theme::line())
        .on_key_preview(dialog_key)
        .child(header)
        .child(col().w_full().h(0.0).grow(1.0).child(stage));
    let scrim = col()
        .key("preview-scrim")
        .pin(Some(0.0), Some(theme::TOPBAR_H), Some(0.0), Some(0.0))
        .fill(theme::scrim())
        .padding(theme::GAP_WIDE)
        .child(dialog);
    Some(scrim)
}

fn dialog_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let kind = s
        .previews
        .as_ref()
        .and_then(|p| p.large.as_deref())
        .map(media);
    let playable = matches!(kind, Some(Media::Sound | Media::Video));
    let animated = kind == Some(Media::Model)
        && matches!(tx.focused(), Some("stage-3d" | "anim-track"))
        && s.previews
            .as_ref()
            .is_some_and(|p| p.tools.sheet.is_none() && !p.viewer.status().info.clips.is_empty());
    match ev.key {
        // the panel goes first
        Key::Escape => {
            let Some(p) = &mut s.previews else {
                return false;
            };
            if p.tools.lights.take().is_none() {
                return false;
            }
            tx.focus(stage(Media::Model), tx.focus_visible());
        }
        // typing, and the arrows of a slider, are theirs
        _ if tx.text_focused() => return false,
        Key::Left | Key::Right if matches!(tx.focused(), Some("light-turn" | "anim-track")) => {
            return false;
        }
        _ if is_space(ev) => close(s, tx),
        Key::Left if !ev.mods.shift => step(s, -1, tx),
        Key::Right if !ev.mods.shift => step(s, 1, tx),
        Key::Enter if animated => {
            if let Some(p) = &mut s.previews {
                p.toggle_model();
            }
        }
        Key::Enter if playable && !matches!(tx.focused(), Some("preview-close" | "mute")) => {
            if let Some(p) = &mut s.previews {
                p.toggle();
            }
        }
        _ => return false,
    }
    true
}

// --- the large picture, decoded in a child process

pub(crate) struct Full {
    pixels: Pixels,
    /// of the file, which may be larger than the pixels
    pub(crate) size: [u32; 2],
    see_through: bool,
}

type Answered = Arc<Mutex<Option<(u64, Result<Full, String>)>>>;

pub(crate) struct Loader {
    requests: Sender<(u64, String)>,
    answer: Answered,
    number: u64,
}

impl Loader {
    pub(crate) fn start(exe: PathBuf, wake: Waker) -> Loader {
        let (requests, inbox) = mpsc::channel();
        let answer = Answered::default();
        let theirs = answer.clone();
        thread::spawn(move || decode(inbox, theirs, exe, wake));
        Loader {
            requests,
            answer,
            number: 0,
        }
    }

    /// an empty path asks for nothing and lets the child go
    pub(crate) fn ask(&mut self, path: &str) {
        self.number += 1;
        let _ = self.requests.send((self.number, path.to_owned()));
    }

    /// the answer to the newest request, once
    pub(crate) fn take(&mut self) -> Option<Result<Full, String>> {
        let mut answer = self.answer.lock().unwrap_or_else(PoisonError::into_inner);
        let (number, full) = answer.take()?;
        (number == self.number).then_some(full)
    }
}

fn decode(inbox: Receiver<(u64, String)>, answer: Answered, exe: PathBuf, wake: Waker) {
    let mut worker = None;
    while let Ok(mut request) = inbox.recv() {
        // the newest wins
        while let Ok(newer) = inbox.try_recv() {
            request = newer;
        }
        let (number, path) = request;
        if path.is_empty() {
            worker = None;
            continue;
        }
        let worker = worker.get_or_insert_with(|| Worker::new(exe.clone(), TIMEOUT));
        let full = match worker.picture(&path, PICTURE_SIDE) {
            Answer::Picture(bytes) => full(bytes).ok_or_else(|| "could not be read".into()),
            Answer::Failed(reason) | Answer::Unavailable(reason) => Err(reason),
        };
        *answer.lock().unwrap_or_else(PoisonError::into_inner) = Some((number, full));
        wake();
    }
}

// rgba, then width and height of it and of the file
fn full(mut bytes: Vec<u8>) -> Option<Full> {
    let at = bytes.len().checked_sub(16)?;
    let n: [u32; 4] = std::array::from_fn(|i| {
        let start = at + 4 * i;
        u32::from_le_bytes(bytes[start..start + 4].try_into().unwrap_or_default())
    });
    bytes.truncate(at);
    bytes.shrink_to_fit();
    let [w, h, width, height] = n;
    let see_through = bytes.as_chunks::<4>().0.iter().any(|p| p[3] < 255);
    let pixels = Pixels::from_rgba(w, h, bytes);
    (pixels.size() != (0, 0)).then_some(Full {
        pixels,
        size: [width, height],
        see_through,
    })
}
