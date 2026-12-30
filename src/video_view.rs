//! the video in the preview: the clip, its picture, scrub bar and controls

use std::fs;
use std::io;
use std::os::windows::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use rune::{
    ByteStream, Drag, El, Key, KeyEvent, MediaStream, Phase, Player, PlayerState, SurfaceFit, Tx,
    Waker, col, el, row, text,
};
use yoink::library::File;
use yoink::packed;

use crate::preview::{Media, Previews, SEEK_STEP, along_bottom, open, pill, stage, thumb, time};
use crate::state::State;
use crate::theme;
use crate::widgets::filled_button;

const TICK: Duration = Duration::from_millis(33);

pub struct Clip {
    player: Player,
    path: PathBuf,
    scrub: Option<Scrub>,
    /// played or moved by the user. the thumbnail stays until then, as many clips start black
    touched: bool,
    /// where the play head was last seen or sent, seconds
    head: f64,
    /// stands on a last picture that lies past the length
    past_end: bool,
    /// what the view was last built from
    shown: Option<(f64, bool, PlayerState, bool)>,
}

#[derive(Clone, Copy)]
struct Scrub {
    /// seconds
    to: f64,
    sent: bool,
    resume: bool,
}

// opened on the player's first read, so the ui thread does not touch the disk. unlike
// a player given the path, it leaves the file free to be renamed and deleted
struct Source {
    path: PathBuf,
    ext: String,
    // the handle first: it has to close before the copy of a packed clip is removed
    file: OnceLock<Option<(fs::File, packed::Real)>>,
}

impl Source {
    fn file(&self) -> Option<&fs::File> {
        let open = || {
            let real = packed::open(&self.path).ok()?;
            Some((fs::File::open(real.path()).ok()?, real))
        };
        self.file.get_or_init(open).as_ref().map(|(file, _)| file)
    }
}

impl ByteStream for Source {
    fn len(&self) -> u64 {
        let size = self.file().and_then(|f| f.metadata().ok());
        size.map_or(0, |m| m.len())
    }

    fn mime(&self) -> &str {
        "video/mp4"
    }

    fn ext(&self) -> &str {
        &self.ext
    }

    fn read_at(&self, offset: u64, dst: &mut [u8]) -> io::Result<usize> {
        let file = self.file().ok_or(io::ErrorKind::NotFound)?;
        file.seek_read(dst, offset)
    }
}

impl Clip {
    pub fn new(path: &str, wake: &Waker) -> Clip {
        let path = PathBuf::from(path);
        let ext = path.extension().unwrap_or_default();
        let source = Source {
            ext: ext.to_string_lossy().to_lowercase(),
            path: path.clone(),
            file: OnceLock::new(),
        };
        let player = Player::stream(MediaStream::new(Arc::new(source)));
        player.set_waker(wake.clone());
        Clip {
            player,
            path,
            scrub: None,
            touched: false,
            head: 0.0,
            past_end: false,
            shown: None,
        }
    }

    pub fn pause(&self) {
        self.player.pause();
    }

    pub fn mute(&self) {
        self.player.set_muted(true);
    }

    pub fn is_playing(&self) -> bool {
        self.player.is_playing()
    }

    #[cfg(test)]
    pub fn player(&self) -> Player {
        self.player.clone()
    }

    /// the element the pictures are drawn in
    pub fn screen(&self) -> El {
        el().key("screen")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .video(&self.player, SurfaceFit::Fit)
    }

    /// whether there is a picture to show in place of the thumbnail
    pub fn pictured(&self) -> bool {
        self.touched && self.player.presented_time().is_some()
    }

    /// how far along the play head is, 0 to 1, once the length is known
    pub fn played(&self) -> Option<f32> {
        let length = self.player.duration().filter(|length| *length > 0.0)?;
        Some((self.at() / length).clamp(0.0, 1.0) as f32)
    }

    /// scrubs to where the pointer is, without being let go
    pub fn follow(&mut self, fraction: f32) {
        let Some(length) = self.player.duration() else {
            return;
        };
        let to = f64::from(fraction.clamp(0.0, 1.0)) * length;
        if self.scrub.is_none_or(|scrub| scrub.to != to) {
            self.touched = true;
            self.drag(Phase::Move, fraction);
        }
    }

    /// where the play head is shown, seconds
    fn at(&self) -> f64 {
        match self.scrub {
            Some(scrub) => scrub.to,
            None if self.past_end => self.player.duration().unwrap_or_default(),
            None => self.player.time(),
        }
    }

    fn seek(&mut self, to: f64) {
        self.head = to;
        self.past_end = false;
        self.player.seek(to);
    }

    fn play(&mut self) {
        if self.past_end || self.player.state() == PlayerState::Ended {
            self.seek(0.0);
        }
        self.player.play();
    }

    // in many exports the last pictures lie past the length. the player's clock starts
    // over there and it misses the end
    fn stop_at_end(&mut self) {
        if let Some(length) = self.player.duration()
            && !self.player.is_seeking()
            && self.player.time() < self.head - length / 2.0
        {
            self.player.pause();
            self.past_end = true;
        }
        self.head = self.at();
    }

    // the player's own step takes a picture's time, cut to 100 ns, for the frame before
    fn step(&mut self, frames: i32) {
        let (Some(frame), Some(length)) = (self.player.frame_duration(), self.player.duration())
        else {
            return self.player.step(frames);
        };
        let index = (self.at() / frame + 0.01).floor() + f64::from(frames);
        self.player.pause();
        self.seek((index * frame).min(length - frame).max(0.0));
    }

    // one seek at a time, or a long drag would show nothing until it ends
    fn send_scrub(&mut self) {
        if let Some(scrub) = &mut self.scrub
            && !scrub.sent
            && !self.player.is_seeking()
        {
            scrub.sent = true;
            // not seek_fast: a short clip often has its only keyframe at the start
            let to = scrub.to;
            self.seek(to);
        }
    }

    fn drag(&mut self, phase: Phase, fraction: f32) {
        let Some(length) = self.player.duration() else {
            return;
        };
        let to = f64::from(fraction.clamp(0.0, 1.0)) * length;
        if phase == Phase::Up {
            let resume = self.scrub.take().is_some_and(|s| s.resume);
            self.seek(to);
            if resume {
                self.player.play();
            }
            return;
        }
        let resume = match self.scrub {
            Some(scrub) => scrub.resume,
            None => {
                let playing = self.player.is_playing();
                self.player.pause();
                playing
            }
        };
        self.scrub = Some(Scrub {
            to,
            sent: false,
            resume,
        });
        self.send_scrub();
    }

    /// whether the view is to be built again
    pub fn poll(&mut self, tx: &mut Tx) -> bool {
        self.send_scrub();
        self.stop_at_end();
        let seeking = self.player.is_seeking();
        if seeking || self.scrub.is_some() || self.player.is_playing() {
            tx.wake_after(TICK);
        }
        let pictured = self.player.presented_time().is_some();
        let now = Some((self.at(), pictured, self.player.state(), seeking));
        let changed = now != self.shown;
        self.shown = now;
        changed
    }

    /// size, frame rate and length, as far as they are known
    pub fn facts(&self) -> Vec<String> {
        let mut facts = Vec::new();
        if let Some((w, h)) = self.player.natural_size() {
            facts.push(format!("{w} × {h}"));
        }
        if let Some(frame) = self.player.frame_duration() {
            facts.push(format!("{} fps", (100.0 / frame).round() / 100.0));
        }
        if let Some(length) = self.player.duration() {
            facts.push(clock(length));
        }
        facts
    }
}

impl Previews {
    #[cfg(test)]
    pub fn video(&self) -> Option<Player> {
        self.clip.as_ref().map(|c| c.player.clone())
    }

    /// the subject's clip, made now if it has not been
    fn clip_now(&mut self) -> Option<&mut Clip> {
        let file = self.subject.as_ref()?;
        if self.clip.is_none() {
            self.clip = Some(Clip::new(&file.path, &self.wake));
        }
        self.due = None;
        let clip = self.clip.as_mut()?;
        clip.touched = true;
        Some(clip)
    }

    pub(crate) fn toggle_video(&mut self) {
        let muted = self.muted;
        let Some(clip) = self.clip_now() else { return };
        let play = !clip.player.is_playing();
        if play {
            clip.player.set_muted(muted);
            clip.play();
        } else {
            clip.player.pause();
        }
        self.sounding = play;
    }

    fn toggle_mute(&mut self) {
        self.muted = !self.muted;
        if let Some(clip) = &self.clip {
            clip.player.set_muted(self.muted);
        }
    }

    fn drag_video(&mut self, phase: Phase, fraction: f32) {
        let Some(clip) = self.clip_now() else { return };
        clip.drag(phase, fraction);
        let playing = clip.player.is_playing() || clip.scrub.is_some_and(|s| s.resume);
        self.sounding &= playing;
    }

    fn video_key(&mut self, key: &Key) -> bool {
        let (by, frames) = match key {
            Key::Left => (-SEEK_STEP, 0),
            Key::Right => (SEEK_STEP, 0),
            Key::Text(t) if t == "," => (0.0, -1),
            // "." needs shift on a French keyboard, ";" is the same key without it
            Key::Text(t) if t == "." || t == ";" => (0.0, 1),
            _ => return false,
        };
        let Some(clip) = self.clip_now() else {
            return false;
        };
        if frames != 0 {
            clip.step(frames);
        } else if let Some(length) = clip.player.duration() {
            clip.seek((clip.at() + f64::from(by) * length).clamp(0.0, length));
        }
        let playing = clip.player.is_playing();
        self.sounding &= playing;
        true
    }
}

/// a scrub bar with its play head. the caller adds what dragging and the keys do
pub(crate) fn track(key: &str, length: f64, at: f64) -> El {
    let played = if length > 0.0 {
        (at / length).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    let line = (theme::SCRUB_H - theme::TRACK_H) / 2.0;
    let mut bar = col()
        .key(key.to_owned())
        .role("slider")
        .label("Position")
        .a11y_value(format!("{} of {}", clock(at), clock(length)))
        .w_full()
        .h(theme::SCRUB_H)
        .shrink_by(0.0)
        .radius(theme::RADIUS)
        .focusable(true)
        .focus_ring(theme::MARK_W, 0.0, theme::focus())
        .child(
            row()
                .pin(Some(0.0), Some(line), Some(0.0), Some(line))
                .radius(theme::TRACK_H / 2.0)
                .clip_rounded(theme::TRACK_H / 2.0)
                .fill(theme::line_strong())
                .child(el().w(0.0).grow(played).h_full().fill(theme::accent()))
                .child(el().w(0.0).grow(1.0 - played).h_full()),
        );
    if length > 0.0 {
        bar = bar.child(
            el().absolute_frac(played, 0.0)
                .w(theme::PLAYHEAD_W)
                .h_full()
                .fill(theme::text()),
        );
    }
    bar
}

/// the words after the buttons under a scrub bar
pub(crate) fn words(words: String) -> El {
    text(words)
        .key("clock")
        .w(0.0)
        .grow(1.0)
        .truncate_middle()
        .font(theme::CAPTION)
        .color(theme::text_dim())
}

// a damaged clip may give any number
pub(crate) fn clock(seconds: f64) -> String {
    time(Duration::try_from_secs_f64(seconds).unwrap_or_default())
}

pub fn view(s: &State, p: &Previews, file: &Arc<File>, large: bool) -> El {
    // one player is not drawn in two places
    if !large && p.large.is_some() {
        return thumb(s, file);
    }
    let clip = p.clip.as_ref().filter(|c| c.path == Path::new(&file.path));
    let state = clip.map(|c| c.player.state());
    let failed = match &state {
        Some(PlayerState::Failed(reason)) => Some(reason.clone()),
        _ => None,
    };

    let mut picture = col()
        .key("video")
        .role("group")
        .label("Video")
        .w_full()
        .h(0.0)
        .grow(1.0)
        .radius(theme::RADIUS)
        .clip_rounded(theme::RADIUS)
        .fill(theme::well())
        .on_press(|s: &mut State| {
            if let Some(p) = &mut s.previews {
                p.toggle_video();
            }
        });
    if let Some(clip) = clip.filter(|_| failed.is_none()) {
        picture = picture.child(clip.screen());
    }
    if !clip.is_some_and(Clip::pictured) {
        // over the video, which only opens once it is drawn
        let cover = col()
            .key("cover")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(theme::well())
            .child(thumb(s, file));
        picture = picture.child(cover);
    }
    if let Some(reason) = failed {
        let words = pill("Windows can't play this video".into())
            .truncate_middle()
            .help(reason);
        picture = picture.child(along_bottom(words).key("unplayable"));
    }
    if !large {
        let file = file.clone();
        picture = picture.child(
            row()
                .key("full-screen")
                .pin(Some(theme::GAP), Some(theme::GAP), Some(theme::GAP), None)
                .child(
                    filled_button("open-large", "Full screen")
                        .h(theme::CHIP_H)
                        .on_press(move |s: &mut State| {
                            open(s, file.clone());
                        }),
                ),
        );
    }

    let at = clip.map_or(0.0, Clip::at);
    let length = clip.and_then(|c| c.player.duration()).unwrap_or(0.0);
    let mut bar = track(
        if large { stage(Media::Video) } else { "scrub" },
        length,
        at,
    )
    .on_drag(|s: &mut State, drag: &mut Drag, _: &mut Tx| {
        if let Some(p) = &mut s.previews
            && drag.w > 0.0
        {
            p.drag_video(drag.phase, drag.x / drag.w);
        }
    })
    .on_key(|s: &mut State, ev: &KeyEvent, _: &mut Tx| {
        s.previews.as_mut().is_some_and(|p| p.video_key(&ev.key))
    });
    if large {
        bar = bar.autofocus();
    }

    let playing = clip.is_some_and(|c| c.player.is_playing());
    let mut controls = row()
        .w_full()
        .shrink_by(0.0)
        .gap(theme::GAP)
        .center_y()
        .child(
            filled_button("play", if playing { "Pause" } else { "Play" })
                .w(theme::PLAY_W)
                .on_press(|s: &mut State| {
                    if let Some(p) = &mut s.previews {
                        p.toggle_video();
                    }
                }),
        );
    if clip.and_then(|c| c.player.has_sound()) == Some(true) {
        controls = controls.child(
            filled_button("mute", if p.muted { "Unmute" } else { "Mute" })
                .w(theme::PLAY_W)
                .on_press(|s: &mut State| {
                    if let Some(p) = &mut s.previews {
                        p.toggle_mute();
                    }
                }),
        );
    }
    let words = match state {
        Some(PlayerState::Loading) => "Loading".to_owned(),
        _ if length > 0.0 => format!("{} / {}", clock(at), clock(length)),
        _ => String::new(),
    };
    controls = controls.child(self::words(words));

    col()
        .w_full()
        .h_full()
        .gap(theme::GAP)
        .child(picture)
        .child(bar)
        .child(controls)
}

#[cfg(test)]
mod tests {
    use super::clock;

    #[test]
    fn the_clock_takes_any_number() {
        assert_eq!(clock(75.9), "1:15");
        for odd in [-0.5, f64::NAN, f64::INFINITY, 1e300] {
            assert_eq!(clock(odd), "0:00");
        }
    }
}
