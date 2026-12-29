//! the 3d preview. a child process (`--view-worker`) loads and draws, so that a bad file can
//! neither crash nor stall the app. a thread here keeps the camera and talks to it: one request
//! at a time, so whatever piles up while a frame is drawn collapses into the newest view.
//!
//! to the child, a line each: `load <path>`, `material <json>`,
//! `draw w h samples yaw pitch zoom panx pany`, `unload`. back from it: a kind byte, a u32 length and that many bytes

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
use crate::thumbs::{mesh, render, surface};

const MEMORY: usize = 6 << 30;
const LOAD_LIMIT: Duration = Duration::from_secs(120);
/// how long the child is kept after `close`
const KEEP: Duration = Duration::from_secs(60);
/// without movement this long, a clean frame is drawn
const STILL: Duration = Duration::from_millis(150);
/// a moving frame that takes longer than this gets fewer pixels
const SLOW: f32 = 33.0;
const DEGREES_PER_PX: f32 = 0.4;
const ZOOM_STEP: f32 = 1.2;
const ZOOM: (f32, f32) = (0.2, 25.0);

const READY: u8 = 0;
const FAILED: u8 = 1;
const FRAME: u8 = 2;

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// nothing is open
    Closed,
    Loading,
    Ready,
    Failed(String),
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
    /// from the child with this number
    Reply(u32, Reply),
    Gone(u32),
    Quit,
}

enum Reply {
    Ready(Vec<(String, u32)>),
    Failed(String),
    Frame(u32, u32, Vec<u8>),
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
            closed: None,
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
        let due = match self.work {
            Work::Loading(since) | Work::Drawing { since, .. } => Some(since + LOAD_LIMIT),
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
                self.camera.orbit(dx, dy);
                self.touch();
            }
            Message::Pan(dx, dy) => {
                let (w, h, scale) = self.size;
                if w > 0 && h > 0 {
                    self.camera
                        .pan(dx * scale / w as f32, dy * scale / h as f32);
                    self.touch();
                }
            }
            Message::Zoom(steps) => {
                self.camera.zoom(steps);
                self.touch();
            }
            Message::Reset => {
                self.camera = Camera::default();
                self.touch();
            }
            Message::Preset(yaw, pitch) => {
                self.camera.yaw = yaw;
                self.camera.pitch = pitch;
                self.touch();
            }
            Message::Mode(mode) => {
                self.mode = mode;
                self.touch();
            }
            Message::Grid(on) => {
                self.grid = on;
                self.touch();
            }
            Message::Reply(number, reply) => {
                if self.child.as_ref().is_some_and(|c| c.number == number) {
                    self.reply(reply);
                }
            }
            Message::Gone(number) => {
                if self.child.as_ref().is_some_and(|c| c.number == number) {
                    self.stop();
                    if !matches!(self.work, Work::Nothing) {
                        self.fail("the preview crashed or ran out of memory");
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

    fn load(&mut self, model: u64, line: Option<String>, keep: bool) {
        self.model = model;
        self.closed = None;
        if !keep {
            self.camera = Camera::default();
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
            (Reply::Ready(stats), Work::Loading(_)) => {
                lock(&self.shared).status.stats = stats;
                self.work = Work::Idle;
                self.dirty = false;
                self.rough = true;
                self.moved = Instant::now() - STILL;
                // without a size there is no first frame to wait for
                if self.size.0 == 0 || self.size.1 == 0 {
                    self.publish(None);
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
                self.publish(Some((w, h, pixels)));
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
        let moving = self.dirty;
        if !moving && !(self.rough && self.moved.elapsed() >= STILL) {
            return;
        }
        let (quality, samples) = if moving { (self.quality, 1) } else { (1.0, 2) };
        let [w, h] = [w, h].map(|v| ((v as f32 * quality).round() as u32).max(1));
        let Camera {
            yaw,
            pitch,
            zoom,
            pan: [x, y],
        } = self.camera;
        if self.tell(&format!(
            "draw {w} {h} {samples} {yaw} {pitch} {zoom} {x} {y} {} {}",
            self.mode as u32, self.grid as u8
        )) {
            self.work = Work::Drawing {
                since: Instant::now(),
                moving,
            };
            self.dirty = false;
            self.rough = moving;
        } else {
            self.stop();
            self.fail("the preview crashed or ran out of memory");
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
        let mut shared = lock(&self.shared);
        if shared.model != self.model {
            return;
        }
        shared.status.state = State::Failed(reason.into());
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
        READY => Reply::Ready(parse_stats(&payload)),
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

fn answer(input: impl BufRead, mut out: impl Write) {
    let threads = thread::available_parallelism().map_or(1, |n| n.get() / 2);
    let mut model = None;
    for line in input.lines() {
        let Ok(line) = line else { break };
        let (command, rest) = line.split_once(' ').unwrap_or((&line, ""));
        let sent = match command {
            "load" | "material" => {
                // the old one goes first, they can be large
                drop(model.take());
                match open(command, rest) {
                    Ok((mesh, stats)) => {
                        model = Some(mesh);
                        send(&mut out, READY, &[stats.as_bytes()])
                    }
                    Err(reason) => send(&mut out, FAILED, &[reason.as_bytes()]),
                }
            }
            "draw" => match (&model, view(rest)) {
                (Some(mesh), Some((w, h, view))) => {
                    let picture = render::render_on(mesh, &view, w, h, threads);
                    let size = [w.to_le_bytes(), h.to_le_bytes()].concat();
                    send(&mut out, FRAME, &[&size, picture.as_raw()])
                }
                _ => send(&mut out, FAILED, &[b"nothing to draw"]),
            },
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

/// the model or material a line asks for, and its stats
fn open(command: &str, rest: &str) -> Result<(mesh::Mesh, String), String> {
    if command == "material" {
        let material: Material =
            serde_json::from_str(rest).map_err(|_| "the material cannot be read")?;
        let mesh = surface::sphere(&material)?;
        let surfaces = mesh.materials.iter().filter_map(|m| m.surface.as_ref());
        let stats = format!("maps={}", surfaces.map(|s| s.count()).sum::<usize>());
        return Ok((mesh, stats));
    }
    let mesh = mesh::load(Path::new(rest))?;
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
    Ok((mesh, stats))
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

fn view(numbers: &str) -> Option<(u32, u32, render::View)> {
    let mut numbers = numbers.split(' ').map(|n| n.parse::<f32>().ok());
    let mut next = || numbers.next().flatten();
    let (w, h) = (next()? as u32, next()? as u32);
    let view = render::View {
        samples: next()? as u32,
        yaw: next()?,
        pitch: next()?,
        zoom: next()?,
        pan: [next()?, next()?],
        steady: true,
        mode: next()? as u32,
        grid: next()? != 0.0,
    };
    Some((w, h, view))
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
        let input = format!("material {{}}\nmaterial {json}\ndraw 6 4 2 35 24 1 0 0 0 0\n");
        let mut out = Vec::new();
        answer(input.as_bytes(), &mut out);
        std::fs::remove_file(&file).unwrap();

        let replies = replies(&out);
        let kinds: Vec<u8> = replies.iter().map(|r| r.0).collect();
        assert_eq!(kinds, [FAILED, READY, FRAME]);
        assert_eq!(parse_stats(replies[1].1), [("maps".to_owned(), 1)]);
        assert_eq!(replies[2].1.len(), 8 + 6 * 4 * 4);
    }

    #[test]
    fn child_answers() {
        let file = std::env::temp_dir().join(format!("yoink-view-{}.obj", std::process::id()));
        std::fs::write(&file, "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n").unwrap();
        let input = format!(
            "draw 4 4 1 0 0 1 0 0 0 0\nload no such.obj\nload {}\ndraw 6 4 2 35 24 1 0 0 0 0\nunload\n",
            file.display()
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
