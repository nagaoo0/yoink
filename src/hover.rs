//! the preview of the thumbnail the pointer rests on: models spin, videos follow it, sounds play

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rune::{El, PointerEvent, SurfaceFit, Tx, Waker, col, el, row};
use yoink::library::File;
use yoink::player::{self, Player};
use yoink::viewer::{self, Viewer};

use crate::preview::{Media, WAVE, media};
use crate::state::State;
use crate::theme;
use crate::video_view::Clip;
use crate::widgets::thumbnail;

const REST: Duration = Duration::from_millis(300);
/// larger models and sounds wait for a click, bytes
const MAX_SIZE: u64 = 200 * 1024 * 1024;
const TURN: Duration = Duration::from_millis(33);
/// pointer points a second for the viewer, 0.4 degrees each, so 60 degrees a second
const SPIN: f64 = 150.0;

pub struct Hover {
    viewer: Viewer,
    player: Player,
    clip: Option<Clip>,
    /// the file the rest is about
    file: Option<Arc<File>>,
    /// where the pointer is across the picture, 0 to 1
    at: f32,
    /// when the model was last turned
    turned: Option<f64>,
    sound: player::Status,
}

impl Hover {
    pub fn new(exe: PathBuf, player: Player, wake: Waker) -> Hover {
        Hover {
            viewer: Viewer::new(exe, wake),
            player,
            clip: None,
            file: None,
            at: 0.0,
            turned: None,
            sound: player::Status::default(),
        }
    }

    /// `side` of the thumbnail in device pixels. no sounds while `listening` to another one
    pub fn start(
        &mut self,
        file: &Arc<File>,
        side: u32,
        scale: f32,
        wake: &Waker,
        listening: bool,
    ) {
        self.stop();
        if file.missing {
            return;
        }
        let path = Path::new(&file.path);
        match media(file) {
            Media::Model if file.size <= MAX_SIZE => {
                self.viewer.open(path);
                // twice the size, as a turning model is drawn without smooth edges
                self.viewer.resize(side * 2, side * 2, scale);
            }
            Media::Sound if file.size <= MAX_SIZE && !listening => self.player.play(path),
            Media::Video => {
                let clip = Clip::new(&file.path, wake);
                clip.mute();
                self.clip = Some(clip);
            }
            _ => return,
        }
        self.file = Some(file.clone());
    }

    /// whether there was something to stop
    pub fn stop(&mut self) -> bool {
        if self.file.take().is_none() {
            return false;
        }
        if self.viewer.status().state != viewer::State::Closed {
            self.viewer.close();
        }
        if !self.player.status().path.as_os_str().is_empty() {
            self.player.close();
        }
        self.clip = None;
        self.turned = None;
        self.sound = player::Status::default();
        true
    }

    fn is_about(&self, file: &File) -> bool {
        self.file.as_ref().is_some_and(|f| f.path == file.path)
    }

    /// whether the view is to be built again
    pub fn poll(&mut self, tx: &mut Tx) -> bool {
        if self.file.is_none() {
            return false;
        }
        let mut changed = self.viewer.take_changed();
        if self.viewer.status().state == viewer::State::Ready {
            let now = tx.clock();
            let since = now - self.turned.replace(now).unwrap_or(now);
            self.viewer.orbit((since * SPIN) as f32, 0.0);
            tx.wake_after(TURN);
        }
        let sound = self.player.status();
        if sound != self.sound {
            self.sound = sound;
            changed = true;
        }
        if let Some(clip) = &mut self.clip {
            clip.follow(self.at);
            changed |= clip.poll(tx);
        }
        changed
    }

    #[cfg(test)]
    pub fn sound(&self) -> player::Status {
        self.player.status()
    }

    #[cfg(test)]
    pub fn model(&self) -> viewer::Status {
        self.viewer.status()
    }

    #[cfg(test)]
    pub fn video(&self) -> Option<rune::Player> {
        self.clip.as_ref().map(Clip::player)
    }

    // what is drawn over the thumbnail
    fn draw(&self, s: &State, file: &Arc<File>, mut thumb: El, px: f32) -> El {
        let fill = || el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0));
        match media(file) {
            Media::Model => {
                let status = self.viewer.status();
                if status.state == viewer::State::Ready && status.path == Path::new(&file.path) {
                    let model = fill()
                        .radius(theme::RADIUS)
                        .pixels_fit(&status.picture, SurfaceFit::Fit);
                    thumb = thumb.child(model);
                }
            }
            Media::Video => {
                let Some(clip) = &self.clip else { return thumb };
                let mut screen = col()
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .radius(theme::RADIUS)
                    .clip_rounded(theme::RADIUS)
                    .fill(theme::well())
                    .child(clip.screen());
                if !clip.pictured() {
                    // over the video, which only opens once it is drawn
                    let cover = thumbnail(s, file, px, false).pin(
                        Some(0.0),
                        Some(0.0),
                        Some(0.0),
                        Some(0.0),
                    );
                    screen = screen.child(cover);
                }
                thumb = thumb.child(screen);
                if let Some(played) = clip.played() {
                    let bar = row()
                        .pin(Some(0.0), None, Some(0.0), Some(0.0))
                        .h(theme::TRACK_H)
                        .fill(theme::line_strong())
                        .child(el().w(0.0).grow(played).h_full().fill(theme::accent()))
                        .child(el().w(0.0).grow(1.0 - played).h_full());
                    thumb = thumb.child(bar);
                }
            }
            Media::Sound => {
                let sound = &self.sound;
                if sound.path == Path::new(&file.path) && !sound.duration.is_zero() {
                    let at = WAVE.0 + sound.fraction() * (WAVE.1 - WAVE.0);
                    let head = el()
                        .absolute_frac(at, 0.0)
                        .w(theme::PLAYHEAD_W)
                        .h_full()
                        .fill(theme::text());
                    thumb = thumb.child(head);
                }
            }
            _ => {}
        }
        thumb
    }
}

/// wraps a thumbnail of the grid or the list. `px` is its side in device pixels
pub fn over(s: &State, file: &Arc<File>, thumb: El, px: f32, scale: f32) -> El {
    let Some(p) = &s.previews else { return thumb };
    if s.settings.hover_off {
        return thumb;
    }
    // missing files keep the handlers, so that one deleted while it plays is still let go
    let (on, off) = (file.clone(), file.clone());
    let thumb = thumb
        .key(format!("hover-{}", file.path))
        .on_hover_change(move |s: &mut State, inside, _: &mut Tx| {
            let Some(p) = &mut s.previews else { return };
            if inside {
                p.start_hover(&on, px.ceil() as u32, scale);
            } else if p.hover.is_about(&off) {
                p.hover.stop();
            }
        })
        .hover_delays(REST, Duration::ZERO)
        .on_pointer_move_local(|s: &mut State, at: PointerEvent, tx: &mut Tx| {
            if let Some(p) = &mut s.previews
                && at.w > 0.0
            {
                p.hover.at = (at.x / at.w).clamp(0.0, 1.0);
            }
            tx.live_only();
        });
    if p.hover.is_about(file) {
        p.hover.draw(s, file, thumb, px)
    } else {
        thumb
    }
}
