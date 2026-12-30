//! the 3d preview. a child process (`--view-worker`) loads and draws, so that a bad file can
//! neither crash nor stall the app. a thread here keeps the camera and talks to it: one request
//! at a time, so whatever piles up while a frame is drawn collapses into the newest view.
//!
//! to the child, a line each: `load <path>`, `material <json>`, `draw <w> <h> <json>`,
//! `sky <path>` (or `sky` for none), `unload`. back from it: a kind byte, a u32 length and that
//! many bytes

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{self, BufRead, Read, Write};
use std::os::windows::io::{AsHandle, AsRawHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use rune::{Pixels, Waker};
use serde::{Deserialize, Serialize};
use windows_sys::Win32::System::Diagnostics::Debug::{
    SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SetErrorMode,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::materials::Material;
use crate::packed;
use crate::thumbs::sky::Sky;
use crate::thumbs::{extras, mesh, render, surface};

const MEMORY: usize = 6 << 30;
const LOAD_LIMIT: Duration = Duration::from_secs(120);
/// how long the child is kept after `close`
const KEEP: Duration = Duration::from_secs(60);
/// without movement this long, a clean frame is drawn
const STILL: Duration = Duration::from_millis(150);
/// a moving frame that takes longer than this gets fewer pixels
const SLOW: f32 = 33.0;
pub const DEGREES_PER_PX: f32 = 0.4;
const ZOOM_STEP: f32 = 1.2;
const ZOOM: (f32, f32) = (0.2, 25.0);
/// between two frames of a playing clip, 60 a second
const TICK: Duration = Duration::from_micros(16_667);
/// how often the app hears where a playing clip is
const REPORT: Duration = Duration::from_millis(100);
const CRASHED: &str = "the preview crashed or ran out of memory";

const READY: u8 = 0;
const FAILED: u8 = 1;
const FRAME: u8 = 2;
const LIT: u8 = 3;
/// the material asked for has no uvs to show
const BARE: u8 = 4;

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// nothing is open
    Closed,
    Loading,
    Ready,
    Failed(String),
}

/// the sky that lights the model
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Light {
    /// the built in one
    #[default]
    Off,
    Loading,
    Ready,
    Failed(String),
}

/// what the child says about a model besides its counts
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Info {
    /// name and seconds
    pub clips: Vec<(String, f32)>,
    /// metres to a unit of the file, when it says
    pub unit: Option<f32>,
    /// width, height and depth in units
    pub size: [f32; 3],
    /// the materials that have uvs
    pub uvs: Vec<u32>,
}

#[derive(Clone)]
pub struct Status {
    /// empty when nothing is open, the first map for a material
    pub path: PathBuf,
    pub state: State,
    /// always the same handle. new frames repaint it without the view running again
    pub picture: Pixels,
    /// what the model holds: triangles, vertices, materials and textures
    pub stats: Vec<(String, u32)>,
    pub info: Arc<Info>,
    pub light: Light,
    /// the chosen clip, where in it and how long it is, in seconds
    pub clip: usize,
    pub time: f32,
    pub length: f32,
    pub playing: bool,
    /// the uv sheet asked for turned out empty
    pub bare: bool,
}

struct Shared {
    status: Status,
    /// counts `open` and `close`, so that late answers about an earlier model are dropped
    model: u64,
    changed: bool,
}

enum Message {
    /// the line for the child, none when a name in it cannot be written
    Open {
        model: u64,
        line: Option<String>,
        /// the camera stays where it is
        keep: bool,
    },
    Close(u64),
    Resize(u32, u32, f32),
    Orbit(f32, f32),
    Pan(f32, f32),
    Zoom(f32),
    Reset,
    Preset(f32, f32),
    Mode(u8),
    Grid(bool),
    Wire(bool),
    Sky(Option<PathBuf>),
    Spin(f32),
    Backdrop(bool),
    Person(Option<f32>),
    Uvs(Option<u32>),
    Play,
    Pause,
    Seek(f32),
    Clip(usize),
    /// from the child with this number
    Reply(u32, Reply),
    Gone(u32),
    Quit,
}

enum Reply {
    Ready(Vec<(String, u32)>, Info),
    Failed(String),
    Frame(u32, u32, Vec<u8>),
    Lit(String),
    Bare,
}

pub struct Viewer {
    shared: Arc<Mutex<Shared>>,
    messages: Sender<Message>,
}

impl Viewer {
    pub fn new(exe: PathBuf, wake: Waker) -> Viewer {
        let shared = Arc::new(Mutex::new(Shared {
            status: Status {
                path: PathBuf::new(),
                state: State::Closed,
                picture: Pixels::new(),
                stats: Vec::new(),
                info: Arc::default(),
                light: Light::Off,
                clip: 0,
                time: 0.0,
                length: 0.0,
                playing: false,
                bare: false,
            },
            model: 0,
            changed: false,
        }));
        let (messages, inbox) = mpsc::channel();
        let manager = Manager {
            exe,
            wake,
            shared: shared.clone(),
            messages: messages.clone(),
            child: None,
            children: 0,
            model: 0,
            work: Work::Nothing,
            camera: Camera::default(),
            size: (0, 0, 1.0),
            moved: Instant::now(),
            dirty: false,
            rough: false,
            quality: 1.0,
            mode: 0,
            grid: false,
            wire: false,
            closed: None,
            sheet: flat(),
            sky: None,
            lighting: 0,
            relight: false,
            spin: 0.0,
            backdrop: false,
            person: None,
            uvs: None,
            info: Arc::default(),
            clip: 0,
            playing: false,
            posed: false,
            from: 0.0,
            since: Instant::now(),
            asked: Instant::now(),
            told: Instant::now(),
        };
        thread::spawn(move || manager.run(inbox));
        Viewer { shared, messages }
    }

    /// loads another model, any earlier one is dropped at once
    pub fn open(&self, path: &Path) {
        let line = path.to_str().map(|path| format!("load {path}"));
        let model = self.switch(path.into(), State::Loading);
        self.send(Message::Open {
            model,
            line,
            keep: false,
        });
    }

    /// like `open`, for a sphere that wears the maps
    pub fn open_material(&self, material: &Material) {
        self.wear(material, false);
    }

    /// other maps on the sphere that is open, seen from where it was
    pub fn change_material(&self, material: &Material) {
        self.wear(material, true);
    }

    fn wear(&self, material: &Material, keep: bool) {
        let json = serde_json::to_string(material).ok();
        let line = json.map(|json| format!("material {json}"));
        let first = material.maps.first().map(|map| map.path.clone());
        let model = self.switch(first.unwrap_or_default(), State::Loading);
        self.send(Message::Open { model, line, keep });
    }

    pub fn close(&self) {
        let model = self.switch(PathBuf::new(), State::Closed);
        self.send(Message::Close(model));
    }

    /// size in device pixels, and device pixels per logical one
    pub fn resize(&self, w: u32, h: u32, scale: f32) {
        self.send(Message::Resize(w.min(4096), h.min(4096), scale));
    }

    /// pointer movement in logical px
    pub fn orbit(&self, dx: f32, dy: f32) {
        self.send(Message::Orbit(dx, dy));
    }

    /// pointer movement in logical px
    pub fn pan(&self, dx: f32, dy: f32) {
        self.send(Message::Pan(dx, dy));
    }

    /// wheel notches, positive comes closer
    pub fn zoom(&self, steps: f32) {
        self.send(Message::Zoom(steps));
    }

    pub fn reset(&self) {
        self.send(Message::Reset);
    }

    pub fn preset(&self, yaw: f32, pitch: f32) {
        self.send(Message::Preset(yaw, pitch));
    }

    pub fn set_mode(&self, mode: u8) {
        self.send(Message::Mode(mode));
    }

    pub fn set_grid(&self, on: bool) {
        self.send(Message::Grid(on));
    }

    /// the edges of the polygons on top
    pub fn set_wire(&self, on: bool) {
        self.send(Message::Wire(on));
    }

    /// lights models with an hdr picture, or with the built in light again. kept across models
    pub fn set_sky(&self, path: Option<&Path>) {
        self.send(Message::Sky(path.map(Path::to_path_buf)));
    }

    /// degrees the sky is turned round the model
    pub fn set_spin(&self, degrees: f32) {
        self.send(Message::Spin(degrees));
    }

    /// the sky behind the model too
    pub fn set_backdrop(&self, on: bool) {
        self.send(Message::Backdrop(on));
    }

    /// a person beside the model, which has this many metres to a unit
    pub fn set_person(&self, unit: Option<f32>) {
        self.send(Message::Person(unit));
    }

    /// the uv sheet of a material instead of the model
    pub fn set_uvs(&self, material: Option<u32>) {
        self.send(Message::Uvs(material));
    }

    pub fn play(&self) {
        self.send(Message::Play);
    }

    pub fn pause(&self) {
        self.send(Message::Pause);
    }

    pub fn seek(&self, seconds: f32) {
        self.send(Message::Seek(seconds));
    }

    pub fn set_clip(&self, clip: usize) {
        self.send(Message::Clip(clip));
    }

    pub fn status(&self) -> Status {
        lock(&self.shared).status.clone()
    }

    /// whether the state changed since the last call, for the app's poll
    pub fn take_changed(&self) -> bool {
        std::mem::take(&mut lock(&self.shared).changed)
    }

    fn switch(&self, path: PathBuf, state: State) -> u64 {
        let mut shared = lock(&self.shared);
        shared.model += 1;
        shared.status.path = path;
        shared.status.state = state;
        shared.status.picture.set(0, 0, Vec::new());
        shared.status.info = Arc::default();
        shared.status.clip = 0;
        shared.status.time = 0.0;
        shared.status.length = 0.0;
        shared.status.playing = false;
        shared.status.bare = false;
        shared.changed = true;
        shared.model
    }

    fn send(&self, message: Message) {
        let _ = self.messages.send(message);
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.send(Message::Quit);
    }
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone, Copy)]
struct Camera {
    yaw: f32,
    pitch: f32,
    zoom: f32,
    pan: [f32; 2],
}

impl Default for Camera {
    fn default() -> Camera {
        let view = render::View::default();
        Camera {
            yaw: view.yaw,
            pitch: view.pitch,
            zoom: view.zoom,
            pan: view.pan,
        }
    }
}

impl Camera {
    /// the model follows the pointer
    fn orbit(&mut self, dx: f32, dy: f32) {
        self.yaw = (self.yaw - dx * DEGREES_PER_PX).rem_euclid(360.0);
        self.pitch = (self.pitch + dy * DEGREES_PER_PX).clamp(-89.0, 89.0);
    }

    /// `dx`, `dy` as fractions of the picture
    fn pan(&mut self, dx: f32, dy: f32) {
        let reach = self.zoom.max(1.0);
        self.pan[0] = (self.pan[0] + dx).clamp(-reach, reach);
        self.pan[1] = (self.pan[1] + dy).clamp(-reach, reach);
    }

    /// what is in the middle of the picture stays there
    fn zoom(&mut self, steps: f32) {
        let zoom = (self.zoom * ZOOM_STEP.powf(steps)).clamp(ZOOM.0, ZOOM.1);
        self.pan = self.pan.map(|v| v * zoom / self.zoom);
        self.zoom = zoom;
    }
}

/// the camera of a uv sheet, which is only panned and zoomed
fn flat() -> Camera {
    Camera {
        yaw: 0.0,
        pitch: 0.0,
        ..Camera::default()
    }
}

/// where a playing clip is after running past its end
fn looped(at: f32, length: f32) -> f32 {
    if !(length > 0.0 && at.is_finite()) {
        0.0
    } else if at <= length {
        at.max(0.0)
    } else {
        at % length
    }
}

/// where a seek lands
fn sought(to: f32, length: f32) -> f32 {
    if to.is_finite() {
        to.clamp(0.0, length.max(0.0))
    } else {
        0.0
    }
}

/// what one frame is to show, sent after its size
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Draw {
    view: render::View,
    /// clip and seconds, none as the file has it
    pose: Option<(usize, f32)>,
    /// metres to a unit, for the person
    person: Option<f32>,
    /// the material whose uv sheet is shown
    uvs: Option<u32>,
}

/// what the child is doing
enum Work {
    /// no model: closed or failed
    Nothing,
    Loading(Instant),
    /// loaded and waiting
    Idle,
    Drawing {
        since: Instant,
        moving: bool,
    },
}

struct Running {
    number: u32,
    process: Child,
    stdin: ChildStdin,
}

struct Manager {
    exe: PathBuf,
    wake: Waker,
    shared: Arc<Mutex<Shared>>,
    messages: Sender<Message>,
    child: Option<Running>,
    children: u32,
    model: u64,
    work: Work,
    camera: Camera,
    size: (u32, u32, f32),
    moved: Instant,
    /// the view changed since the last request
    dirty: bool,
    /// the last request was not a clean one
    rough: bool,
    /// of the full size, for moving frames
    quality: f32,
    closed: Option<Instant>,
    mode: u8,
    grid: bool,
    wire: bool,
    /// the camera of the uv sheet, the other one waits meanwhile
    sheet: Camera,
    sky: Option<PathBuf>,
    /// sky lines the child has not answered
    lighting: u32,
    /// a new child has yet to be given the sky, after its first frame
    relight: bool,
    spin: f32,
    backdrop: bool,
    person: Option<f32>,
    uvs: Option<u32>,
    info: Arc<Info>,
    clip: usize,
    playing: bool,
    /// played or moved, until then the model is as the file has it
    posed: bool,
    /// seconds into the clip at `since`
    from: f32,
    since: Instant,
    /// when the last frame was asked for, and the app was told the time
    asked: Instant,
    told: Instant,
}

impl Manager {
    fn run(mut self, inbox: Receiver<Message>) {
        'run: loop {
            let first = inbox.recv_timeout(self.wait()).ok();
            for message in first.into_iter().chain(inbox.try_iter()) {
                if matches!(message, Message::Quit) {
                    break 'run;
                }
                self.handle(message);
            }
            self.expire();
            self.draw();
        }
        self.stop();
    }

    /// until something has to happen on its own
    fn wait(&self) -> Duration {
        let drawable = self.size.0 > 0 && self.size.1 > 0;
        let due = match self.work {
            Work::Loading(since) | Work::Drawing { since, .. } => Some(since + LOAD_LIMIT),
            Work::Idle if self.playing && drawable => Some(self.asked + TICK),
            Work::Idle if self.rough => Some(self.moved + STILL),
            Work::Idle => None,
            Work::Nothing => self.closed.map(|at| at + KEEP),
        };
        due.map_or(Duration::from_secs(3600), |due| {
            due.saturating_duration_since(Instant::now())
        })
    }

    fn handle(&mut self, message: Message) {
        match message {
            Message::Open { model, line, keep } => self.load(model, line, keep),
            Message::Close(model) => {
                self.model = model;
                // a load cannot be interrupted, so the child goes
                if matches!(self.work, Work::Loading(_)) || !self.tell("unload") {
                    self.stop();
                }
                self.work = Work::Nothing;
                self.closed = Some(Instant::now());
            }
            Message::Resize(w, h, scale) => {
                if self.size != (w, h, scale) {
                    self.size = (w, h, scale);
                    self.touch();
                }
            }
            Message::Orbit(dx, dy) => {
                if self.uvs.is_none() {
                    self.camera.orbit(dx, dy);
                    self.touch();
                }
            }
            Message::Pan(dx, dy) => {
                let (w, h, scale) = self.size;
                if w > 0 && h > 0 {
                    self.camera_now()
                        .pan(dx * scale / w as f32, dy * scale / h as f32);
                    self.touch();
                }
            }
            Message::Zoom(steps) => {
                self.camera_now().zoom(steps);
                self.touch();
            }
            Message::Reset => {
                if self.uvs.is_some() {
                    self.sheet = flat();
                } else {
                    self.camera = Camera::default();
                }
                self.touch();
            }
            Message::Preset(yaw, pitch) => {
                if self.uvs.is_none() {
                    self.camera.yaw = yaw;
                    self.camera.pitch = pitch;
                    self.touch();
                }
            }
            Message::Mode(mode) => {
                self.mode = mode;
                self.touch();
            }
            Message::Grid(on) => {
                self.grid = on;
                self.touch();
            }
            Message::Wire(on) => {
                if self.wire != on {
                    self.wire = on;
                    self.touch();
                }
            }
            Message::Sky(path) => self.set_sky(path),
            Message::Spin(degrees) => {
                if degrees.is_finite() && self.spin != degrees {
                    self.spin = degrees;
                    self.touch();
                }
            }
            Message::Backdrop(on) => {
                if self.backdrop != on {
                    self.backdrop = on;
                    self.touch();
                }
            }
            Message::Person(unit) => {
                let unit = unit.filter(|u| u.is_finite() && *u > 0.0);
                if self.person != unit {
                    self.person = unit;
                    self.touch();
                }
            }
            Message::Uvs(material) => {
                if self.uvs != material {
                    self.uvs = material;
                    self.touch();
                }
            }
            Message::Play => {
                if !self.playing && !self.info.clips.is_empty() {
                    (self.playing, self.posed) = (true, true);
                    self.since = Instant::now();
                    self.report();
                }
            }
            Message::Pause => {
                if self.playing {
                    self.from = self.now();
                    self.playing = false;
                    // a clean frame at once
                    self.rough = true;
                    self.moved = Instant::now() - STILL;
                    self.report();
                }
            }
            Message::Seek(to) => {
                if !self.info.clips.is_empty() {
                    self.from = sought(to, self.length());
                    self.since = Instant::now();
                    self.posed = true;
                    self.touch();
                    self.report();
                }
            }
            Message::Clip(clip) => {
                if clip < self.info.clips.len() {
                    (self.clip, self.from, self.posed) = (clip, 0.0, true);
                    self.since = Instant::now();
                    self.touch();
                    self.report();
                }
            }
            Message::Reply(number, reply) => {
                if self.child.as_ref().is_some_and(|c| c.number == number) {
                    self.reply(reply);
                }
            }
            Message::Gone(number) => {
                if self.child.as_ref().is_some_and(|c| c.number == number) {
                    // most likely the sky's doing, so the next child goes without
                    if self.lighting > 0 {
                        self.sky = None;
                        self.light(Light::Failed(CRASHED.into()));
                    }
                    self.stop();
                    if !matches!(self.work, Work::Nothing) {
                        self.fail(CRASHED);
                    }
                }
            }
            Message::Quit => {}
        }
    }

    fn touch(&mut self) {
        self.dirty = true;
        self.moved = Instant::now();
    }

    fn camera_now(&mut self) -> &mut Camera {
        if self.uvs.is_some() {
            &mut self.sheet
        } else {
            &mut self.camera
        }
    }

    /// seconds of the chosen clip
    fn length(&self) -> f32 {
        self.info.clips.get(self.clip).map_or(0.0, |c| c.1)
    }

    /// where the clip is, by the clock
    fn now(&self) -> f32 {
        if self.playing {
            looped(
                self.from + self.since.elapsed().as_secs_f32(),
                self.length(),
            )
        } else {
            self.from
        }
    }

    /// tells the app where the clip is
    fn report(&mut self) {
        self.told = Instant::now();
        let (time, length) = (self.now(), self.length());
        let mut shared = lock(&self.shared);
        if shared.model != self.model {
            return;
        }
        let status = &mut shared.status;
        (status.time, status.length) = (time, length);
        (status.clip, status.playing) = (self.clip, self.playing);
        shared.changed = true;
        drop(shared);
        (self.wake)();
    }

    fn light(&mut self, light: Light) {
        let mut shared = lock(&self.shared);
        shared.status.light = light;
        shared.changed = true;
        drop(shared);
        (self.wake)();
    }

    fn set_sky(&mut self, path: Option<PathBuf>) {
        if path.as_ref().is_some_and(|p| p.to_str().is_none()) {
            self.sky = None;
            self.send_sky();
            return self.light(Light::Failed("the file name cannot be read".into()));
        }
        self.sky = path;
        self.light(match self.sky {
            Some(_) => Light::Loading,
            None => Light::Off,
        });
        self.send_sky();
    }

    /// hands the child the sky, if there is a child
    fn send_sky(&mut self) {
        self.relight = false;
        let line = match self.sky.as_ref().and_then(|p| p.to_str()) {
            Some(path) => format!("sky {path}"),
            None => "sky".into(),
        };
        if self.tell(&line) {
            self.lighting += 1;
        }
    }

    fn load(&mut self, model: u64, line: Option<String>, keep: bool) {
        self.model = model;
        self.closed = None;
        if !keep {
            self.camera = Camera::default();
            self.sheet = flat();
            (self.clip, self.from) = (0, 0.0);
            (self.playing, self.posed) = (false, false);
            (self.person, self.uvs) = (None, None);
            self.info = Arc::default();
        }
        self.quality = 1.0;
        if matches!(self.work, Work::Loading(_)) {
            self.stop();
        }
        let Some(line) = line else {
            return self.fail("the file name cannot be read");
        };
        // twice: the kept child may have died while idle
        for _ in 0..2 {
            if self.child.is_none() {
                self.children += 1;
                self.child = spawn(&self.exe, self.children, self.messages.clone()).ok();
                // the model shows before the sky is read
                self.relight = self.sky.is_some();
            }
            if self.tell(&line) {
                self.work = Work::Loading(Instant::now());
                return;
            }
            self.stop();
        }
        self.fail("could not start the preview process");
    }

    fn reply(&mut self, reply: Reply) {
        match (reply, &self.work) {
            (Reply::Ready(stats, info), Work::Loading(_)) => {
                self.info = Arc::new(info);
                let mut shared = lock(&self.shared);
                if shared.model == self.model {
                    shared.status.stats = stats;
                    shared.status.info = self.info.clone();
                    shared.status.length = self.length();
                }
                drop(shared);
                self.work = Work::Idle;
                self.dirty = false;
                self.rough = true;
                self.moved = Instant::now() - STILL;
                // without a size there is no first frame to wait for
                if self.size.0 == 0 || self.size.1 == 0 {
                    self.publish(None);
                    if self.relight {
                        self.send_sky();
                    }
                }
            }
            (Reply::Failed(reason), Work::Loading(_)) => self.fail(&reason),
            (Reply::Frame(w, h, pixels), &Work::Drawing { since, moving }) => {
                self.work = Work::Idle;
                if moving {
                    let took = since.elapsed().as_secs_f32() * 1000.0;
                    if !(SLOW * 0.75..=SLOW).contains(&took) {
                        let aim = (SLOW * 0.8 / took).sqrt();
                        self.quality = (self.quality * aim).clamp(0.5, 1.0);
                    }
                }
                lock(&self.shared).status.bare = false;
                self.publish(Some((w, h, pixels)));
                if self.relight {
                    self.send_sky();
                }
            }
            (Reply::Bare, Work::Drawing { .. }) => {
                self.work = Work::Idle;
                self.rough = false;
                self.publish(Some((0, 0, Vec::new())));
                let mut shared = lock(&self.shared);
                shared.status.bare = true;
                shared.changed = true;
                drop(shared);
                (self.wake)();
            }
            (Reply::Lit(reason), _) => {
                self.lighting = self.lighting.saturating_sub(1);
                // the time the sky took says nothing about drawing
                if let Work::Drawing { since, .. } = &mut self.work {
                    *since = Instant::now();
                }
                self.quality = 1.0;
                self.touch();
                if self.lighting == 0 && self.sky.is_some() {
                    self.light(if reason.is_empty() {
                        Light::Ready
                    } else {
                        Light::Failed(reason)
                    });
                }
            }
            // a frame of the model before this one
            _ => {}
        }
    }

    fn expire(&mut self) {
        match self.work {
            Work::Loading(since) if since.elapsed() >= LOAD_LIMIT => {
                self.stop();
                self.fail("took too long to load");
            }
            Work::Drawing { since, .. } if since.elapsed() >= LOAD_LIMIT => {
                self.stop();
                self.fail("took too long to draw");
            }
            Work::Nothing if self.closed.is_some_and(|at| at.elapsed() >= KEEP) => {
                self.stop();
                self.closed = None;
            }
            _ => {}
        }
    }

    /// asks for a frame if one is wanted and the child is free
    fn draw(&mut self) {
        let (w, h, _) = self.size;
        if !matches!(self.work, Work::Idle) || w == 0 || h == 0 {
            return;
        }
        // a playing clip sets the pace, whatever else moves
        let moving = if self.playing {
            self.asked.elapsed() >= TICK
        } else {
            self.dirty
        };
        if !moving && (self.playing || !(self.rough && self.moved.elapsed() >= STILL)) {
            return;
        }
        if self.playing && self.told.elapsed() >= REPORT {
            self.report();
        }
        let (quality, samples) = if moving { (self.quality, 1) } else { (1.0, 2) };
        let [w, h] = [w, h].map(|v| ((v as f32 * quality).round() as u32).max(1));
        let Camera {
            yaw,
            pitch,
            zoom,
            pan,
        } = *self.camera_now();
        let ask = Draw {
            view: render::View {
                yaw,
                pitch,
                zoom,
                pan,
                samples,
                steady: true,
                mode: self.mode.into(),
                wire: self.wire,
                grid: self.grid,
                spin: self.spin,
                backdrop: self.backdrop,
            },
            pose: (self.posed && !self.info.clips.is_empty()).then(|| (self.clip, self.now())),
            person: self.person,
            uvs: self.uvs,
        };
        let sent = serde_json::to_string(&ask)
            .is_ok_and(|json| self.tell(&format!("draw {w} {h} {json}")));
        if sent {
            self.asked = Instant::now();
            self.work = Work::Drawing {
                since: self.asked,
                moving,
            };
            self.dirty = false;
            self.rough = moving;
        } else {
            self.stop();
            self.fail(CRASHED);
        }
    }

    /// shows a frame, and that the model is ready, unless another one was asked for meanwhile
    fn publish(&mut self, frame: Option<(u32, u32, Vec<u8>)>) {
        let mut shared = lock(&self.shared);
        if shared.model != self.model {
            return;
        }
        if let Some((w, h, pixels)) = frame {
            shared.status.picture.set(w, h, pixels);
        }
        if shared.status.state == State::Loading {
            shared.status.state = State::Ready;
            shared.changed = true;
            drop(shared);
            (self.wake)();
        }
    }

    fn fail(&mut self, reason: &str) {
        self.work = Work::Nothing;
        self.playing = false;
        let mut shared = lock(&self.shared);
        if shared.model != self.model {
            return;
        }
        shared.status.state = State::Failed(reason.into());
        shared.status.playing = false;
        shared.status.picture.set(0, 0, Vec::new());
        shared.changed = true;
        drop(shared);
        (self.wake)();
    }

    fn tell(&mut self, line: &str) -> bool {
        self.child
            .as_mut()
            .is_some_and(|child| writeln!(child.stdin, "{line}").is_ok())
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.process.kill();
            let _ = child.process.wait();
        }
        self.lighting = 0;
    }
}

fn spawn(exe: &Path, number: u32, messages: Sender<Message>) -> io::Result<Running> {
    let mut process = Command::new(exe)
        .arg("--view-worker")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    // SAFETY: both handles are live
    unsafe { AssignProcessToJobObject(job() as _, process.as_raw_handle() as _) };
    let (Some(stdin), Some(mut stdout)) = (process.stdin.take(), process.stdout.take()) else {
        return Err(io::Error::other("no pipes"));
    };
    thread::spawn(move || {
        while let Ok(reply) = read(&mut stdout) {
            if messages.send(Message::Reply(number, reply)).is_err() {
                return;
            }
        }
        let _ = messages.send(Message::Gone(number));
    });
    Ok(Running {
        number,
        process,
        stdin,
    })
}

fn parse_stats(payload: &[u8]) -> Vec<(String, u32)> {
    String::from_utf8_lossy(payload)
        .split_whitespace()
        .filter_map(|pair| {
            let (name, value) = pair.split_once('=')?;
            Some((name.replace('_', " "), value.parse().ok()?))
        })
        .collect()
}

/// the stats line, then what `Info` holds
fn parse_ready(payload: &[u8]) -> (Vec<(String, u32)>, Info) {
    let end = payload.iter().position(|&b| b == b'\n');
    let (stats, info) = payload.split_at(end.unwrap_or(payload.len()));
    let info = serde_json::from_slice(info).unwrap_or_default();
    (parse_stats(stats), info)
}

fn read(from: &mut ChildStdout) -> io::Result<Reply> {
    let mut head = [0; 5];
    from.read_exact(&mut head)?;
    let [kind, length @ ..] = head;
    let mut length = u32::from_le_bytes(length) as usize;
    let mut size = [0; 8];
    if kind == FRAME {
        from.read_exact(&mut size)?;
        length = length.saturating_sub(size.len());
    }
    let mut payload = vec![0; length];
    from.read_exact(&mut payload)?;
    let [w @ .., a, b, c, d] = size;
    Ok(match kind {
        READY => {
            let (stats, info) = parse_ready(&payload);
            Reply::Ready(stats, info)
        }
        LIT => Reply::Lit(String::from_utf8_lossy(&payload).into_owned()),
        BARE => Reply::Bare,
        FRAME => Reply::Frame(
            u32::from_le_bytes(w),
            u32::from_le_bytes([a, b, c, d]),
            payload,
        ),
        _ => Reply::Failed(String::from_utf8_lossy(&payload).into_owned()),
    })
}

// one job for the children: windows ends them when this process does, however it does
fn job() -> usize {
    static JOB: OnceLock<usize> = OnceLock::new();
    // SAFETY: the info is a live value of the size passed
    *JOB.get_or_init(|| unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_PROCESS_MEMORY;
        limits.ProcessMemoryLimit = MEMORY;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        );
        job as usize
    })
}

/// the child end, run by `--view-worker`
pub fn serve() {
    // a crash should end the process, not wait behind a dialog
    // SAFETY: only sets a flag of this process
    unsafe { SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX) };
    // the bare handle: std's stdout searches everything written for line ends
    if let Ok(out) = io::stdout().as_handle().try_clone_to_owned() {
        answer(io::stdin().lock(), File::from(out));
    }
}

/// the model the child holds, and what has been done to it
struct Shown {
    mesh: mesh::Mesh,
    /// the file it came from, when it was opened without the maps a sky needs
    mapless: Option<String>,
    pose: Option<(usize, f32)>,
    person: Option<f32>,
    /// the material last laid flat, and the sheet
    sheet: Option<(u32, Option<mesh::Mesh>)>,
}

impl Shown {
    fn new(mesh: mesh::Mesh, mapless: Option<String>) -> Shown {
        Shown {
            mesh,
            mapless,
            pose: None,
            person: None,
            sheet: None,
        }
    }

    /// none when the uv sheet asked for has nothing on it
    fn frame(
        &mut self,
        ask: Draw,
        sky: Option<&Sky>,
        (w, h): (u32, u32),
        threads: usize,
    ) -> Option<image::RgbaImage> {
        if ask.pose != self.pose {
            // a person stands by the frame of one clip
            if ask.pose.map(|p| p.0) != self.pose.map(|p| p.0) && self.person.is_some() {
                self.mesh.stand_beside(None);
                self.person = None;
            }
            self.mesh.pose(ask.pose);
            self.pose = ask.pose;
        }
        if ask.person != self.person {
            self.mesh.stand_beside(ask.person);
            self.person = ask.person;
        }
        let Some(material) = ask.uvs else {
            return Some(render::render_on(&self.mesh, &ask.view, sky, w, h, threads));
        };
        if self.sheet.as_ref().is_none_or(|s| s.0 != material) {
            self.sheet = Some((material, extras::unwrapped(&self.mesh, material)));
        }
        let flat = self.sheet.as_ref()?.1.as_ref()?;
        let view = render::View {
            yaw: 0.0,
            pitch: 0.0,
            mode: 3,
            wire: true,
            grid: false,
            backdrop: false,
            ..ask.view
        };
        Some(render::render_on(flat, &view, None, w, h, threads))
    }
}

fn answer(input: impl BufRead, mut out: impl Write) {
    let threads = thread::available_parallelism().map_or(1, |n| n.get() / 2);
    let mut model: Option<Shown> = None;
    let mut sky = None;
    for line in input.lines() {
        let Ok(line) = line else { break };
        let (command, rest) = line.split_once(' ').unwrap_or((&line, ""));
        let sent = match command {
            "load" | "material" => {
                // the old one goes first, they can be large
                drop(model.take());
                match open(command, rest, sky.is_some()) {
                    Ok((mesh, ready)) => {
                        let mapless = command == "load" && sky.is_none();
                        model = Some(Shown::new(mesh, mapless.then(|| rest.to_owned())));
                        send(&mut out, READY, &[ready.as_bytes()])
                    }
                    Err(reason) => send(&mut out, FAILED, &[reason.as_bytes()]),
                }
            }
            "draw" => match (&mut model, draw(rest)) {
                (Some(shown), Some((w, h, ask))) => {
                    match shown.frame(ask, sky.as_ref(), (w, h), threads) {
                        Some(picture) => {
                            let size = [w.to_le_bytes(), h.to_le_bytes()].concat();
                            send(&mut out, FRAME, &[&size, picture.as_raw()])
                        }
                        None => send(&mut out, BARE, &[]),
                    }
                }
                _ => send(&mut out, FAILED, &[b"nothing to draw"]),
            },
            "sky" => {
                // the old one goes first here too
                sky = None;
                let mut reason = String::new();
                if !rest.is_empty() {
                    let real = packed::open(Path::new(rest)).map_err(|e| e.to_string());
                    match real.and_then(|real| Sky::load(real.path())) {
                        Ok(loaded) => sky = Some(loaded),
                        Err(e) => reason = e,
                    }
                }
                // the maps take long to read, so not before there is a use for them
                if sky.is_some()
                    && let Some(file) = model.as_mut().and_then(|shown| shown.mapless.take())
                    && let Ok((mesh, _)) = open("load", &file, true)
                {
                    model = Some(Shown::new(mesh, None));
                }
                send(&mut out, LIT, &[reason.as_bytes()])
            }
            _ => {
                model = None;
                Ok(())
            }
        };
        if sent.is_err() {
            break;
        }
    }
}

/// the model or material a line asks for, and what READY says about it
fn open(command: &str, rest: &str, maps: bool) -> Result<(mesh::Mesh, String), String> {
    if command == "material" {
        let material: Material =
            serde_json::from_str(rest).map_err(|_| "the material cannot be read")?;
        let mesh = surface::sphere(&material)?;
        let surfaces = mesh.materials.iter().filter_map(|m| m.surface.as_ref());
        let stats = format!("maps={}", surfaces.map(|s| s.count()).sum::<usize>());
        return Ok((mesh, stats));
    }
    let real = packed::open(Path::new(rest)).map_err(|e| e.to_string())?;
    let mesh = mesh::load_whole(real.path(), maps)?;
    let textures = mesh
        .materials
        .iter()
        .filter(|m| m.texture.is_some())
        .count();
    let stats = format!(
        "triangles={} vertices={} materials={} textures={}",
        mesh.triangles.len(),
        mesh.positions.len(),
        mesh.materials.len().saturating_sub(1),
        textures
    );
    let finite = |v: f32| if v.is_finite() { v } else { 0.0 };
    let clips = mesh.clips().iter();
    let uvs: BTreeSet<u32> = mesh
        .triangles
        .iter()
        .filter(|t| t.uvs.iter().all(|&i| (i as usize) < mesh.uvs.len()))
        .map(|t| t.material)
        .collect();
    let info = Info {
        clips: clips.map(|c| (c.name.clone(), finite(c.seconds))).collect(),
        unit: mesh.unit.filter(|u| u.is_finite() && *u > 0.0),
        size: mesh.size().map(finite),
        uvs: uvs.into_iter().collect(),
    };
    let info = serde_json::to_string(&info).unwrap_or_default();
    Ok((mesh, format!("{stats}\n{info}")))
}

fn send(out: &mut impl Write, kind: u8, parts: &[&[u8]]) -> io::Result<()> {
    let length: usize = parts.iter().map(|p| p.len()).sum();
    out.write_all(&[kind])?;
    out.write_all(&(length as u32).to_le_bytes())?;
    for part in parts {
        out.write_all(part)?;
    }
    out.flush()
}

/// width, height and the rest of a draw line
fn draw(rest: &str) -> Option<(u32, u32, Draw)> {
    let (w, rest) = rest.split_once(' ')?;
    let (h, json) = rest.split_once(' ')?;
    Some((
        w.parse().ok()?,
        h.parse().ok()?,
        serde_json::from_str(json).ok()?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_stays_in_range() {
        let mut camera = Camera::default();
        camera.orbit(0.0, 1000.0);
        assert_eq!(camera.pitch, 89.0);
        camera.orbit(1000.0, -10_000.0);
        assert_eq!(camera.pitch, -89.0);
        assert!((0.0..360.0).contains(&camera.yaw));
        camera.pan(0.25, 0.0);
        camera.zoom(2.0);
        // the middle of the picture shows the same spot
        assert!((camera.pan[0] / camera.zoom - 0.25).abs() < 1e-6);
        camera.zoom(100.0);
        assert_eq!(camera.zoom, ZOOM.1);
        camera.zoom(-100.0);
        assert_eq!(camera.zoom, ZOOM.0);
    }

    /// the kind and payload of each reply
    fn replies(mut out: &[u8]) -> Vec<(u8, &[u8])> {
        let mut replies = Vec::new();
        while let [kind, a, b, c, d, tail @ ..] = out {
            let (payload, after) = tail.split_at(u32::from_le_bytes([*a, *b, *c, *d]) as usize);
            replies.push((*kind, payload));
            out = after;
        }
        replies
    }

    fn line(w: u32, h: u32, ask: Draw) -> String {
        format!("draw {w} {h} {}", serde_json::to_string(&ask).unwrap())
    }

    #[test]
    fn a_draw_line_comes_back_as_it_was() {
        let ask = Draw {
            view: render::View {
                yaw: 12.5,
                pan: [0.25, -1.0],
                mode: 2,
                wire: true,
                spin: 270.0,
                backdrop: true,
                ..render::View::default()
            },
            pose: Some((1, 0.75)),
            person: Some(0.01),
            uvs: Some(3),
        };
        let line = line(640, 480, ask);
        let (w, h, back) = draw(line.strip_prefix("draw ").unwrap()).unwrap();
        assert_eq!((w, h), (640, 480));
        assert!(back.view.yaw == 12.5 && back.view.pan == [0.25, -1.0]);
        assert!(back.view.wire && back.view.backdrop && back.view.spin == 270.0);
        assert_eq!(
            (back.pose, back.person, back.uvs),
            (Some((1, 0.75)), Some(0.01), Some(3))
        );
        assert!(draw("640 480 {").is_none());
    }

    #[test]
    fn what_ready_says_about_a_model_is_read_back() {
        let (stats, info) = parse_ready(
            b"triangles=2 vertices=4\n{\"clips\":[[\"walk\",1.5]],\"unit\":0.01,\"size\":[1,2,3],\"uvs\":[0,2]}",
        );
        assert_eq!(stats.len(), 2);
        assert_eq!(info.clips, [("walk".to_owned(), 1.5)]);
        assert_eq!(
            (info.unit, info.size, info.uvs),
            (Some(0.01), [1.0, 2.0, 3.0], vec![0, 2])
        );
        let (stats, info) = parse_ready(b"maps=1");
        assert!(stats.len() == 1 && info.clips.is_empty() && info.unit.is_none());
    }

    #[test]
    fn a_clip_loops_and_a_seek_stays_inside_it() {
        assert_eq!(looped(0.5, 2.0), 0.5);
        assert_eq!(looped(2.0, 2.0), 2.0);
        assert_eq!(looped(4.5, 2.0), 0.5);
        assert_eq!(looped(1.0, 0.0), 0.0);
        assert_eq!(looped(f32::NAN, 2.0), 0.0);
        assert_eq!(sought(-1.0, 2.0), 0.0);
        assert_eq!(sought(9.0, 2.0), 2.0);
        assert_eq!(sought(f32::NAN, 2.0), 0.0);
        assert_eq!(sought(1.0, -1.0), 0.0);
    }

    #[test]
    fn a_sky_that_fails_is_answered_and_the_model_still_draws() {
        let file = std::env::temp_dir().join(format!("yoink-sky-{}.obj", std::process::id()));
        std::fs::write(&file, "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n").unwrap();
        let bare = Draw {
            uvs: Some(0),
            ..Draw::default()
        };
        let input = format!(
            "load {}\nsky no such.hdr\n{}\nsky\n{}\n",
            file.display(),
            line(6, 4, Draw::default()),
            line(6, 4, bare),
        );
        let mut out = Vec::new();
        answer(input.as_bytes(), &mut out);
        std::fs::remove_file(&file).unwrap();

        let replies = replies(&out);
        let kinds: Vec<u8> = replies.iter().map(|r| r.0).collect();
        assert_eq!(kinds, [READY, LIT, FRAME, LIT, BARE]);
        assert!(!replies[1].1.is_empty() && replies[3].1.is_empty());
        assert!(parse_ready(replies[0].1).1.uvs.is_empty());
    }

    #[test]
    fn child_shows_a_material() {
        let file = std::env::temp_dir().join(format!("yoink-view-{}.png", std::process::id()));
        image::RgbImage::from_pixel(2, 2, image::Rgb([200, 100, 50]))
            .save(&file)
            .unwrap();
        let material = Material {
            name: "a \"b\"\n c".into(),
            maps: vec![crate::materials::Map {
                role: crate::materials::Role::Color,
                path: file.clone(),
            }],
            directx: false,
        };
        let json = serde_json::to_string(&material).unwrap();
        let input = format!(
            "material {{}}\nmaterial {json}\n{}\n",
            line(6, 4, Draw::default())
        );
        let mut out = Vec::new();
        answer(input.as_bytes(), &mut out);
        std::fs::remove_file(&file).unwrap();

        let replies = replies(&out);
        let kinds: Vec<u8> = replies.iter().map(|r| r.0).collect();
        assert_eq!(kinds, [FAILED, READY, FRAME]);
        assert_eq!(parse_ready(replies[1].1).0, [("maps".to_owned(), 1)]);
        assert_eq!(replies[2].1.len(), 8 + 6 * 4 * 4);
    }

    #[test]
    fn child_answers() {
        let file = std::env::temp_dir().join(format!("yoink-view-{}.obj", std::process::id()));
        std::fs::write(&file, "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n").unwrap();
        let input = format!(
            "{}\nload no such.obj\nload {}\n{}\nunload\n",
            line(4, 4, Draw::default()),
            file.display(),
            line(6, 4, Draw::default())
        );
        let mut out = Vec::new();
        answer(input.as_bytes(), &mut out);
        std::fs::remove_file(&file).unwrap();

        let replies = replies(&out);
        let kinds: Vec<u8> = replies.iter().map(|r| r.0).collect();
        assert_eq!(kinds, [FAILED, FAILED, READY, FRAME]);
        let frame = replies[3].1;
        assert_eq!(frame[..8], [6, 0, 0, 0, 4, 0, 0, 0]);
        assert_eq!(frame.len(), 8 + 6 * 4 * 4);
    }
}
