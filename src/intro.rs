//! the video shown once at each launch, over the app while it loads, and the switch
//! in the About panel that turns it off

use std::f32::consts::{FRAC_PI_2, PI};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rune::{
    Cx, El, Key, KeyEvent, MediaStream, Player, PlayerState, SurfaceFit, TextEdit, Tx, Waker, col,
    el, icon, text,
};
use rune_kit::glyphs::CHECK;

use crate::state::State;
use crate::theme;
use crate::widgets::button;

const VIDEO: &[u8] = include_bytes!("../assets/yoink-intro.mp4");
const VIDEO_SIZE: (f32, f32) = (1920.0, 1080.0);
// from here on the picture stands still, in seconds
const STILL: f64 = 2.4;
const FIRST_FRAME: Duration = Duration::from_secs(1);
const LONGEST: Duration = Duration::from_secs(5);
const FADE: Duration = Duration::from_millis(200);
const TICK: Duration = Duration::from_millis(16);

#[derive(Clone, Copy, Default, PartialEq)]
pub enum Phase {
    #[default]
    Off,
    /// `from` is when the window first showed it, `seen` whether a picture has come
    Playing {
        from: Option<Instant>,
        seen: bool,
    },
    Fading(Instant),
}

#[derive(Default)]
pub struct Intro {
    pub phase: Phase,
    // none until the window has drawn, when it is over, and in tests, which play nothing
    player: Option<Player>,
    waker: Option<Waker>,
}

impl Intro {
    pub fn start(&mut self, waker: Waker) {
        self.waker = Some(waker);
        self.wait();
    }

    /// up, but not yet on screen
    pub fn wait(&mut self) {
        self.phase = Phase::Playing {
            from: None,
            seen: false,
        };
    }

    pub fn on(&self) -> bool {
        self.phase != Phase::Off
    }

    /// whether it still has the keyboard, which the app has back once it fades
    pub fn playing(&self) -> bool {
        matches!(self.phase, Phase::Playing { .. })
    }

    /// the window is on screen, and the time for a first picture runs. the video opens
    /// only now: any earlier it holds up the window, which stays white until it draws
    pub fn begin(&mut self, now: Instant) {
        let Phase::Playing { from, .. } = &mut self.phase else {
            return;
        };
        *from = Some(now);
        if let Some(waker) = self.waker.take() {
            let video = MediaStream::from_bytes(Arc::from(VIDEO), "video/mp4", "mp4");
            let player = Player::video_only(video);
            player.set_waker(waker);
            player.play();
            self.player = Some(player);
        }
    }

    /// gone for good, and the player with it
    pub fn end(&mut self) {
        self.phase = Phase::Off;
        self.player = None;
    }

    /// moves on by what the player says: `at` is the time of the picture shown, if any
    pub fn step(&mut self, now: Instant, at: Option<f64>, ended: bool, failed: bool) {
        match self.phase {
            Phase::Playing {
                from: Some(from),
                seen,
            } => {
                let seen = seen || at.is_some();
                let time = now.duration_since(from);
                if failed || (!seen && time > FIRST_FRAME) {
                    self.end();
                } else if ended || at.is_some_and(|at| at >= STILL) || time >= LONGEST - FADE {
                    self.phase = Phase::Fading(now);
                } else {
                    self.phase = Phase::Playing {
                        from: Some(from),
                        seen,
                    };
                }
            }
            Phase::Fading(from) if now.duration_since(from) >= FADE => self.end(),
            _ => {}
        }
    }

    fn alpha(&self, now: Instant) -> f32 {
        match self.phase {
            Phase::Fading(from) => {
                1.0 - (now.duration_since(from).as_secs_f32() / FADE.as_secs_f32()).min(1.0)
            }
            _ => 1.0,
        }
    }
}

impl State {
    pub fn start_intro(&mut self, waker: Waker) {
        if !self.settings.intro_off && !self.settings.no_animations {
            self.intro.start(waker);
        }
    }

    pub fn poll_intro(&mut self, tx: &mut Tx) -> bool {
        if !self.intro.on() {
            return false;
        }
        let was_playing = self.intro.playing();
        let player = self.intro.player.as_ref();
        let at = player.and_then(Player::presented_time);
        let state = player.map(Player::state);
        self.intro.step(
            Instant::now(),
            at,
            matches!(state, Some(PlayerState::Ended)),
            matches!(state, Some(PlayerState::Failed(_))),
        );
        if was_playing && !self.intro.playing() {
            tx.focus("search", false);
        }
        if self.intro.on() {
            tx.wake_after(TICK);
        }
        // a redraw for each step of the fade and for its end
        !self.intro.playing()
    }

    pub fn skip_intro(&mut self, tx: &mut Tx) {
        self.intro.end();
        tx.focus("search", false);
    }

    /// any key skips; a typed character also starts the search. false if nothing played
    pub fn intro_key(&mut self, key: &Key, tx: &mut Tx) -> bool {
        if !self.intro.playing() {
            return false;
        }
        self.skip_intro(tx);
        // "/" only goes to the search, as it does in the app
        if let Key::Text(typed) = key
            && !typed.trim().is_empty()
            && typed != "/"
        {
            self.query = TextEdit::new(typed.clone());
            self.query.set_selection(typed.len(), typed.len());
            self.query_changed();
        }
        true
    }

    fn toggle_intro_setting(&mut self) {
        self.settings.intro_off = !self.settings.intro_off;
        self.save_settings();
    }
}

/// covers the whole window, keeps the app under it out of reach and takes every press
pub fn overlay(s: &State, cx: &mut Cx<State>) -> Option<El> {
    if !s.intro.on() {
        return None;
    }
    // windows asks for no animation
    if cx.system_reduced_motion() {
        let end = el()
            .key("no-intro")
            .on_mount(|s: &mut State, _: &mut Tx| s.intro.end());
        return Some(end);
    }
    let (w, h) = cx.window_size();
    let scale = (w / VIDEO_SIZE.0).min(h / VIDEO_SIZE.1);
    let (vw, vh) = (VIDEO_SIZE.0 * scale, VIDEO_SIZE.1 * scale);
    let (x, y) = ((w - vw) / 2.0, (h - vh) / 2.0);

    let mut video = el().key("intro-video").size(vw, vh).a11y_hidden();
    if let Some(player) = &s.intro.player {
        video = video.video(player, SurfaceFit::Fit);
    }
    let mut cover = col()
        .key("intro")
        .role("button")
        .label("Skip intro")
        .focusable(true)
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(theme::window())
        .layer_opacity(s.intro.alpha(Instant::now()))
        .child(video.absolute(x, y))
        .on_mount(|_: &mut State, tx: &mut Tx| {
            tx.focus("intro", false);
            tx.after_presented(|s: &mut State, _, tx| {
                s.intro.begin(Instant::now());
                tx.wake_after(TICK);
            });
        })
        // ahead of everything, or the modal keeps escape and tab to itself
        .on_key_preview(|s: &mut State, ev: &KeyEvent, tx| s.intro_key(&ev.key, tx))
        .on_press(State::skip_intro)
        .on_secondary_press(|s: &mut State, _, tx| s.skip_intro(tx))
        .on_middle_press(State::skip_intro);
    if s.intro.playing() {
        cover = cover.modal_trap();
    }

    // the first pictures run to the video's own edges, which would show beside the page
    let (bg, clear) = (theme::window(), theme::window().alpha(0.0));
    let fade = |key: &'static str, angle: f32, [x, y, w, h]: [f32; 4]| {
        el().key(key)
            .size(w, h)
            .absolute(x, y)
            .linear_gradient(angle, [(0.0, bg), (1.0, clear)])
    };
    // a point over the edge, so that rounding leaves no line of the video
    if x >= 0.5 {
        let strip = vw * theme::INTRO_EDGE;
        cover = cover
            .child(fade("fade-left", FRAC_PI_2, [x - 1.0, y, strip, vh]))
            .child(fade(
                "fade-right",
                -FRAC_PI_2,
                [x + vw - strip + 1.0, y, strip, vh],
            ));
    }
    if y >= 0.5 {
        let strip = vh * theme::INTRO_EDGE;
        cover = cover
            .child(fade("fade-top", PI, [x, y - 1.0, vw, strip]))
            .child(fade(
                "fade-bottom",
                0.0,
                [x, y + vh - strip + 1.0, vw, strip],
            ));
    }
    Some(cover)
}

/// the switch in the About panel
pub fn toggle(s: &State) -> El {
    let on = !s.settings.intro_off;
    let mut mark = col().size(theme::ICON, theme::ICON).center();
    if on {
        mark = mark.child(icon(&CHECK, theme::ICON_SMALL).color(theme::text()));
    }
    button("play-intro", "Play intro at start")
        .role("checkbox")
        .checked(on)
        .fill(theme::control())
        .child(mark)
        .child(
            text("Play intro at start")
                .font(theme::LABEL)
                .color(theme::text()),
        )
        .on_press(State::toggle_intro_setting)
}
