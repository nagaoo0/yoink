//! thumbnails: the queue, the threads that work it and the pictures held for the window

pub mod audio;
mod bgeo;
mod blend;
pub mod blender;
pub mod cache;
mod dae;
pub mod extras;
mod houdini;
pub mod measure;
pub mod mesh;
pub mod motion;
pub(crate) mod picture;
pub mod render;
pub mod sky;
mod substance;
pub mod surface;
#[cfg(test)]
mod tests_parts;
mod video;
pub mod worker;

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use image::RgbaImage;
use rune::Pixels;

use crate::library::{File, Library, prefix};
use crate::{packed, unreal};
use blender::{Blender, Failure};
use cache::{Cache, Row};
use worker::{Answer, Worker};

/// the longest side of a thumbnail; smaller sources are not enlarged
pub const SIDE: u32 = 512;
/// bump when the makers get better, so that cached pictures are made again
pub const VERSION: u32 = 2;
/// bump when the makers can read more, so that only files without a picture are tried again
const ATTEMPT: u32 = 2;
/// how much processor time one file may take
pub const TIMEOUT: Duration = Duration::from_secs(30);

/// tiles scrolled past are forgotten beyond this many requests
const QUEUE: usize = 500;
/// decoded pictures kept in memory
const MEMORY: usize = 256 * 1024 * 1024;
const LOADERS: usize = 4;
static MAX_MAKERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// how many thumbnail makers run at once; 0 picks half the cores
pub fn set_max_makers(n: usize) {
    MAX_MAKERS.store(n, Ordering::Relaxed);
}
const STATUS_EVERY: Duration = Duration::from_millis(300);
/// how often a maker without work looks whether something can be let go
const IDLE: Duration = Duration::from_secs(20);
/// how long a blender that would not start is left alone
const BLENDER_RETRY: Duration = Duration::from_secs(600);
/// how long the makers keep still after the last scroll or key
const HOLD: Duration = Duration::from_millis(250);

fn extension(path: &str) -> String {
    let ext = Path::new(path).extension().unwrap_or_default();
    ext.to_string_lossy().to_ascii_lowercase()
}

type Maker = fn(&Path) -> Result<RgbaImage, String>;

fn maker_of(path: &str) -> Option<Maker> {
    if path.to_ascii_lowercase().ends_with(".bgeo.sc") {
        return Some(houdini_geo_thumbnail);
    }
    Some(match extension(path).as_str() {
        "png" | "jpg" | "jpeg" | "tga" | "tif" | "tiff" | "exr" | "hdr" | "psd" | "psb" | "svg"
        | "bmp" | "gif" | "webp" | "dds" => picture::thumbnail,
        "wav" | "mp3" | "ogg" | "aif" | "aiff" | "flac" | "m4a" | "aac" => audio::thumbnail,
        "mp4" | "mov" | "avi" | "mkv" | "webm" | "wmv" | "m4v" => video::thumbnail,
        "fbx" | "obj" | "gltf" | "glb" | "stl" | "ply" | "dae" => mesh::thumbnail,
        "blend" | "blend1" => blend::thumbnail,
        "uasset" | "umap" => unreal::preview,
        "hip" | "hiplc" | "hipnc" | "hda" | "hdalc" | "hdanc" | "otl" => houdini_thumbnail,
        "spsm" | "spmsk" | "sppr" | "spp" | "sbs" | "sbsar" => substance_thumbnail,
        "geo" | "bgeo" => houdini_geo_thumbnail,
        _ => return None,
    })
}

fn render_model(mesh: &mesh::Mesh) -> RgbaImage {
    render::render(mesh, &render::View::default(), SIDE, SIDE)
}

fn houdini_thumbnail(path: &Path) -> Result<RgbaImage, String> {
    houdini::thumbnail(path)?.ok_or_else(|| "no preview stored in the file".into())
}

fn houdini_geo_thumbnail(path: &Path) -> Result<RgbaImage, String> {
    Ok(render_model(&houdini::geo(path)?))
}

fn substance_thumbnail(path: &Path) -> Result<RgbaImage, String> {
    if let Some(picture) = substance::thumbnail(path)? {
        return Ok(picture);
    }
    // painter keeps no picture, but a project carries the model it was painted on
    if extension(&path.to_string_lossy()) == "spp" {
        return Ok(render_model(&substance::mesh(path)?));
    }
    Err("no preview stored in the file".into())
}

/// what a file says about itself, for the details panel
pub fn facts(path: &Path) -> Vec<(&'static str, String)> {
    if substance::type_name(path).is_some() {
        substance::facts(path).unwrap_or_default()
    } else if houdini::type_name(path).is_some() {
        houdini::facts(path).unwrap_or_default()
    } else if let Some([w, h]) = picture::original(path) {
        vec![("Dimensions", format!("{w} × {h}"))]
    } else {
        Vec::new()
    }
}

/// these go to the one maker that has blender: models it has to convert, and videos
/// that windows may not be able to read
fn needs_blender(path: &str) -> bool {
    matches!(
        extension(path).as_str(),
        "usd" | "usda" | "usdc" | "usdz" | "abc" | "mov"
    )
}

pub fn has_maker(path: &str) -> bool {
    maker_of(path).is_some() || needs_blender(path)
}

const NOT_DOWNLOADED: &str = "not downloaded from Git LFS yet";

fn is_stand_in(path: &Path) -> bool {
    let size = path.metadata().map_or(0, |m| m.len());
    crate::lfs::stand_in(path, size).is_some()
}

/// makes a thumbnail in this process; the app does it through `worker`
pub fn make(path: &Path) -> Result<RgbaImage, String> {
    let real = packed::open(path).map_err(|e| e.to_string())?;
    let path = real.path();
    if is_stand_in(path) {
        return Err(NOT_DOWNLOADED.into());
    }
    let maker = maker_of(&path.to_string_lossy());
    maker.ok_or("no thumbnail for this kind of file")?(path)
}

/// what there is to show for a file
#[derive(Default)]
pub struct Thumb {
    /// the picture, and whether it has see-through parts
    pub picture: Option<(Pixels, bool)>,
    pub failed: Option<String>,
}

/// one file the makers are done with, for measuring
pub struct Made {
    pub path: String,
    pub time: Duration,
    pub failed: Option<String>,
}

/// newest first, without doubles, the oldest dropped when full
#[derive(Default)]
struct Newest<T>(VecDeque<(Arc<File>, T)>);

impl<T> Newest<T> {
    fn push(&mut self, file: Arc<File>, value: T) {
        self.0.retain(|(f, _)| f.path != file.path);
        self.0.push_front((file, value));
        self.0.truncate(QUEUE);
    }

    fn pop(&mut self) -> Option<(Arc<File>, T)> {
        self.0.pop_front()
    }
}

/// what the makers work through: what is on screen, then the rest in path order
#[derive(Default)]
struct Jobs {
    urgent: Newest<()>,
    rest: VecDeque<Arc<File>>,
    busy: HashSet<String>,
}

impl Jobs {
    fn quiet(&self) -> bool {
        self.rest.is_empty() && self.busy.is_empty()
    }

    /// the file, and whether it comes from the rest
    fn next(&mut self) -> Option<(Arc<File>, bool)> {
        while let Some((file, ())) = self.urgent.pop() {
            if !self.busy.contains(&file.path) {
                return Some((file, false));
            }
        }
        // a busy one stays: it may have changed since its maker took it
        let at = self
            .rest
            .iter()
            .position(|f| !self.busy.contains(&f.path))?;
        self.rest.remove(at).map(|file| (file, true))
    }
}

struct Picture {
    px: u32,
    pixels: Pixels,
    transparent: bool,
    bytes: usize,
    shown: u64,
}

struct Entry {
    size: u64,
    modified: i64,
    /// the reason, and whether the cache holds it too
    failed: Option<(String, bool)>,
    pictures: Vec<Picture>,
}

/// decoded pictures by path, bounded by their bytes
#[derive(Default)]
struct Memory {
    entries: HashMap<String, Entry>,
    bytes: usize,
    limit: usize,
    tick: u64,
}

impl Memory {
    /// the entry for this file as it is now
    fn entry(&mut self, file: &File) -> &mut Entry {
        let new = || Entry {
            size: file.size,
            modified: file.modified,
            failed: None,
            pictures: Vec::new(),
        };
        let entry = self.entries.entry(file.path.clone()).or_insert_with(new);
        if entry.size != file.size || entry.modified != file.modified {
            self.bytes -= entry.pictures.iter().map(|p| p.bytes).sum::<usize>();
            *entry = new();
        }
        entry
    }

    /// what is known, and whether the loader has something left to do
    fn get(&mut self, file: &File, px: u32) -> (Thumb, bool) {
        self.tick += 1;
        let tick = self.tick;
        let entry = self.entry(file);
        if let Some((reason, _)) = &entry.failed {
            let failed = Some(reason.clone());
            return (
                Thumb {
                    failed,
                    picture: None,
                },
                false,
            );
        }
        // another size does while the right one loads
        let found = entry.pictures.iter_mut().max_by_key(|p| (p.px == px, p.px));
        let missing = found.as_ref().is_none_or(|p| p.px != px);
        let picture = found.map(|p| {
            p.shown = tick;
            (p.pixels.clone(), p.transparent)
        });
        (
            Thumb {
                picture,
                failed: None,
            },
            missing,
        )
    }

    fn insert(&mut self, file: &File, px: u32, image: RgbaImage, transparent: bool) {
        self.tick += 1;
        let tick = self.tick;
        let (w, h) = image.dimensions();
        let bytes = image.as_raw().len();
        let pixels = Pixels::from_rgba(w, h, image.into_raw());
        let entry = self.entry(file);
        if entry.pictures.iter().any(|p| p.px == px) {
            return;
        }
        entry.pictures.push(Picture {
            px,
            pixels,
            transparent,
            bytes,
            shown: tick,
        });
        self.bytes += bytes;
        if self.bytes > self.limit {
            self.shrink();
        }
    }

    // drops the least recently shown, a tenth more than needed so this stays rare
    fn shrink(&mut self) {
        let mut shown: Vec<(u64, usize)> = self
            .entries
            .values()
            .flat_map(|e| e.pictures.iter().map(|p| (p.shown, p.bytes)))
            .collect();
        shown.sort_unstable();
        let mut bytes = self.bytes;
        let mut oldest = 0;
        for (tick, size) in shown {
            if bytes <= self.limit / 10 * 9 {
                break;
            }
            bytes -= size;
            oldest = tick;
        }
        for entry in self.entries.values_mut() {
            entry.pictures.retain(|p| p.shown > oldest);
        }
        self.entries
            .retain(|_, e| e.failed.is_some() || !e.pictures.is_empty());
        self.bytes = bytes;
    }
}

struct Inner {
    // for the loaders, with the size in pixels
    wanted: Newest<u32>,
    jobs: Jobs,
    // for the one maker that has blender
    blender: Jobs,
    // on screen and not in the cache yet
    waiting: HashSet<String>,
    memory: Memory,
    /// files that have a maker
    total: usize,
    // a library the planner has not looked at
    library: Option<Arc<Library>>,
    status_at: Instant,
    hold_until: Instant,
    watch: Option<Sender<Made>>,
    error: Option<String>,
    paused: bool,
    stop: bool,
}

struct Shared {
    inner: Mutex<Inner>,
    load: Condvar,
    make: Condvar,
    blend: Condvar,
    plan: Condvar,
    // something the window shows is different
    changed: AtomicBool,
    wake: Box<dyn Fn() + Send + Sync>,
    data_dir: PathBuf,
    exe: PathBuf,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn changed(&self) {
        self.changed.store(true, Ordering::Release);
        (self.wake)();
    }

    fn cache(&self) -> Option<Cache> {
        Cache::open(&self.data_dir).ok()
    }
}

/// dropping it lets the threads end
pub struct Thumbs(Arc<Shared>);

impl Thumbs {
    /// `exe` is run with `--thumb-worker` to make the pictures. returns at once,
    /// the disk is only touched by the threads
    pub fn start(data_dir: &Path, exe: PathBuf, wake: impl Fn() + Send + Sync + 'static) -> Thumbs {
        let shared = Arc::new(Shared {
            inner: Mutex::new(Inner {
                wanted: Newest(VecDeque::new()),
                jobs: Jobs::default(),
                blender: Jobs::default(),
                waiting: HashSet::new(),
                memory: Memory {
                    limit: MEMORY,
                    ..Memory::default()
                },
                total: 0,
                library: None,
                status_at: Instant::now(),
                hold_until: Instant::now(),
                watch: None,
                error: None,
                paused: false,
                stop: false,
            }),
            load: Condvar::new(),
            make: Condvar::new(),
            blend: Condvar::new(),
            plan: Condvar::new(),
            changed: AtomicBool::new(false),
            wake: Box::new(wake),
            data_dir: data_dir.to_owned(),
            exe,
        });
        let started = shared.clone();
        thread::spawn(move || planner(&started));
        Thumbs(shared)
    }

    /// why there are no thumbnails at all
    pub fn take_error(&self) -> Option<String> {
        self.0.lock().error.take()
    }

    /// makes what is missing for these files, in the background
    pub fn set_library(&self, library: Arc<Library>) {
        self.0.lock().library = Some(library);
        self.0.plan.notify_all();
    }

    /// what to show now; anything missing arrives later, followed by a wake.
    /// `px` is the side of the square it is shown in, in device pixels
    pub fn get(&self, file: &Arc<File>, px: u32) -> Thumb {
        if !has_maker(&file.path) {
            return Thumb::default();
        }
        // steps, so that a window resize does not decode everything again and again
        let px = px.next_multiple_of(32).min(SIDE);
        let mut inner = self.0.lock();
        let (mut thumb, missing) = inner.memory.get(file, px);
        // many packages hold no picture, which is nothing to report
        if unreal::is_package(&file.path) {
            thumb.failed = None;
        }
        if missing {
            inner.wanted.push(file.clone(), px);
            self.0.load.notify_one();
        }
        thumb
    }

    /// the user is scrolling or typing, so nothing new is made for a moment
    pub fn hold(&self) {
        self.0.lock().hold_until = Instant::now() + HOLD;
    }

    /// while true the makers take no new file
    pub fn pause(&self, paused: bool) {
        self.0.lock().paused = paused;
        self.0.make.notify_all();
        self.0.blend.notify_all();
    }

    /// removes every cached thumbnail and asks for them again
    pub fn clear_cache(&self) -> Result<(), String> {
        self.forget();
        let data_dir = self.0.data_dir.clone();
        let db = rusqlite::Connection::open(data_dir.join("thumbs.db"))
            .map_err(|e| format!("cannot open the thumbnail cache: {e}"))?;
        db.execute("delete from thumbs", [])
            .map_err(|e| format!("cannot clear the thumbnail cache: {e}"))?;
        let library = self.0.lock().library.clone();
        if let Some(library) = library {
            self.set_library(library);
        }
        Ok(())
    }

    /// drops the pictures held for the window, the cache keeps them
    pub fn forget(&self) {
        let mut inner = self.0.lock();
        inner.wanted.0.clear();
        inner.memory.entries.clear();
        inner.memory.bytes = 0;
    }

    /// done and total while the background work runs
    pub fn progress(&self) -> Option<(usize, usize)> {
        let inner = self.0.lock();
        let lanes = [&inner.jobs, &inner.blender];
        let left: usize = lanes.iter().map(|j| j.rest.len() + j.busy.len()).sum();
        lanes
            .iter()
            .any(|j| !j.rest.is_empty() || !j.busy.is_empty())
            .then(|| (inner.total.saturating_sub(left), inner.total))
    }

    /// whether the window should be drawn again since the last call
    pub fn take_changed(&self) -> bool {
        self.0.changed.swap(false, Ordering::AcqRel)
    }

    /// every file the makers finish from now on
    pub fn watch(&self) -> Receiver<Made> {
        let (tx, rx) = mpsc::channel();
        self.0.lock().watch = Some(tx);
        rx
    }
}

impl Drop for Thumbs {
    fn drop(&mut self) {
        self.0.lock().stop = true;
        self.0.load.notify_all();
        self.0.make.notify_all();
        self.0.blend.notify_all();
        self.0.plan.notify_all();
    }
}

fn loader(shared: &Shared) {
    let Some(cache) = shared.cache() else {
        return;
    };
    loop {
        let (file, px) = {
            let mut inner = shared.lock();
            loop {
                if inner.stop {
                    return;
                }
                if let Some(want) = inner.wanted.pop() {
                    // asked for twice before it arrived
                    if inner.memory.get(&want.0, want.1).1 {
                        break want;
                    }
                    continue;
                }
                inner = shared.load.wait(inner).unwrap_or_else(|e| e.into_inner());
            }
        };
        let row = cache.get(&file);
        let row = row.map(|row| match row {
            Row::Picture(bytes) => picture::decode(&bytes, px),
            Row::Failed(reason) => Err(reason),
        });
        let mut inner = shared.lock();
        match row {
            Some(Ok((image, transparent))) => inner.memory.insert(&file, px, image, transparent),
            Some(Err(reason)) => inner.memory.entry(&file).failed = Some((reason, true)),
            None => {
                inner.waiting.insert(file.path.clone());
                if needs_blender(&file.path) {
                    inner.blender.urgent.push(file, ());
                    shared.blend.notify_one();
                } else {
                    inner.jobs.urgent.push(file, ());
                    shared.make.notify_one();
                }
                continue;
            }
        }
        drop(inner);
        shared.changed();
    }
}

fn maker(shared: &Shared) {
    let mut worker = Worker::new(shared.exe.clone(), TIMEOUT).background();
    work(
        shared,
        |inner| &mut inner.jobs,
        &shared.make,
        |path| match path {
            Some(path) => Some(worker.make(path)),
            // an idle child only holds memory
            None => {
                worker.stop();
                None
            }
        },
    );
}

/// slow, so a single one that nothing else waits for
fn blender_maker(shared: &Shared) {
    let mut worker = Worker::new(shared.exe.clone(), TIMEOUT).background();
    let folder = shared.data_dir.join("blender");
    let mut blender = None;
    let mut broken: Option<(Instant, String)> = None;
    work(
        shared,
        |inner| &mut inner.blender,
        &shared.blend,
        |path| {
            let Some(path) = path else {
                blender.iter_mut().for_each(Blender::rest);
                worker.stop();
                return None;
            };
            if is_stand_in(Path::new(path)) {
                return Some(Answer::Failed(NOT_DOWNLOADED.into()));
            }
            if blender::is_video(Path::new(path)) {
                let answer = worker.make(path);
                if !matches!(answer, Answer::Failed(_)) {
                    return Some(answer);
                }
            }
            if let Some((since, reason)) = &broken
                && since.elapsed() < BLENDER_RETRY
            {
                return Some(Answer::Unavailable(reason.clone()));
            }
            if blender.is_none() {
                // looked for each time, it may have been installed meanwhile
                blender = crate::export::blenders()
                    .into_iter()
                    .next()
                    .map(|exe| Blender::new(exe, &folder));
            }
            let Some(found) = &mut blender else {
                return Some(Answer::Unavailable("needs Blender for a preview".into()));
            };
            let real = match packed::open(Path::new(path)) {
                Ok(real) => real,
                Err(e) if e.kind() == ErrorKind::StorageFull => {
                    return Some(Answer::Unavailable(e.to_string()));
                }
                Err(e) => return Some(Answer::Failed(e.to_string())),
            };
            Some(match found.convert(real.path()) {
                Ok(result) => worker.make(&result.to_string_lossy()),
                Err(Failure::File(reason)) => Answer::Failed(reason),
                Err(Failure::Unavailable(reason)) => Answer::Unavailable(reason),
                Err(Failure::Start(reason)) => {
                    // forgotten, so that the next try looks for one again
                    blender = None;
                    broken = Some((Instant::now(), reason.clone()));
                    Answer::Unavailable(reason)
                }
            })
        },
    );
}

/// takes one job after another. `make` is called without a path when there was nothing to do
fn work(
    shared: &Shared,
    jobs: fn(&mut Inner) -> &mut Jobs,
    bell: &Condvar,
    mut make: impl FnMut(Option<&str>) -> Option<Answer>,
) {
    let Some(cache) = shared.cache() else {
        return;
    };
    loop {
        let (file, from_rest) = {
            let mut inner = shared.lock();
            loop {
                if inner.stop {
                    return;
                }
                let hold = inner.hold_until.saturating_duration_since(Instant::now());
                if !hold.is_zero() {
                    inner = bell
                        .wait_timeout(inner, hold)
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                    continue;
                }
                let paused = inner.paused;
                let jobs = jobs(&mut inner);
                if !paused && let Some(job) = jobs.next() {
                    jobs.busy.insert(job.0.path.clone());
                    break job;
                }
                let (woken, slept) = bell
                    .wait_timeout(inner, IDLE)
                    .unwrap_or_else(|e| e.into_inner());
                inner = woken;
                if slept.timed_out() {
                    drop(inner);
                    make(None);
                    inner = shared.lock();
                }
            }
        };

        // why there is no picture, and whether the cache remembers
        let mut failed = None;
        let mut time = None;
        if !cache.has(&file) {
            let started = Instant::now();
            let saved = match make(Some(&file.path)) {
                None => Ok(None),
                Some(Answer::Picture(bytes)) => {
                    cache.put(&file, &Row::Picture(bytes)).map(|()| None)
                }
                Some(Answer::Failed(reason)) => cache
                    .put(&file, &Row::Failed(reason.clone()))
                    .map(|()| Some((reason, true))),
                // tried again after the next library update
                Some(Answer::Unavailable(reason)) => Ok(Some((reason, false))),
            };
            failed = saved
                .unwrap_or_else(|e| Some((format!("could not save the thumbnail: {e}"), false)));
            time = Some(started.elapsed());
        }

        let mut inner = shared.lock();
        jobs(&mut inner).busy.remove(&file.path);
        if let Some(failed) = &failed {
            inner.memory.entry(&file).failed = Some(failed.clone());
        }
        if let (Some(time), Some(watch)) = (time, &inner.watch) {
            let _ = watch.send(Made {
                path: file.path.clone(),
                time,
                failed: failed.map(|f| f.0),
            });
        }
        let waited = inner.waiting.remove(&file.path);
        let done = jobs(&mut inner).quiet();
        let status = from_rest && (done || inner.status_at.elapsed() >= STATUS_EVERY);
        if status {
            inner.status_at = Instant::now();
        }
        drop(inner);
        if waited || status {
            shared.changed();
        }
    }
}

/// going through a big library takes a second, and another program may save files all day.
/// what is in view does not wait for this, so the planner rests this many times as long
const REST: u32 = 30;
const LONGEST_REST: Duration = Duration::from_secs(60);

// finds what a library is missing, and forgets files that have left it
fn planner(shared: &Arc<Shared>) {
    // the others start once the database is set up, which only one should do at a time
    let mut cache = match Cache::open(&shared.data_dir) {
        Ok(cache) => cache,
        Err(e) => {
            shared.lock().error = Some(format!("No thumbnails, their cache can't be opened: {e}"));
            return shared.changed();
        }
    };
    if let Err(e) = cache.forget_failures(ATTEMPT) {
        eprintln!("old thumbnail failures stay: {e}");
    }
    let cores = thread::available_parallelism().map_or(2, |n| n.get());
    let chosen = MAX_MAKERS.load(Ordering::Relaxed);
    let makers = if chosen == 0 {
        (cores / 2).clamp(1, 8)
    } else {
        chosen.clamp(1, 16)
    };
    for _ in 0..makers {
        let shared = shared.clone();
        thread::spawn(move || maker(&shared));
    }
    {
        let shared = shared.clone();
        thread::spawn(move || blender_maker(&shared));
    }
    for _ in 0..LOADERS {
        let shared = shared.clone();
        thread::spawn(move || loader(&shared));
    }
    let mut rested = Instant::now();
    loop {
        let library = {
            let mut inner = shared.lock();
            loop {
                if inner.stop {
                    return;
                }
                let left = rested.saturating_duration_since(Instant::now());
                if left.is_zero()
                    && let Some(library) = inner.library.take()
                {
                    break library;
                }
                inner = if left.is_zero() {
                    shared.plan.wait(inner).unwrap_or_else(|e| e.into_inner())
                } else {
                    let woken = shared.plan.wait_timeout(inner, left);
                    woken.unwrap_or_else(|e| e.into_inner()).0
                };
            }
        };
        let start = Instant::now();
        let rows = cache.all().unwrap_or_default();
        let mut total = 0;
        let rest = library
            .files
            .iter()
            .filter(|f| has_maker(&f.path))
            // packed ones are made when they come on screen, to spare the disk
            .filter(|f| packed::zip_in(&library.files, &f.path).is_none())
            .inspect(|_| total += 1)
            .filter(|f| {
                rows.get(&f.path)
                    .is_none_or(|row| *row != (f.size, f.modified, VERSION))
            })
            .cloned()
            .partition(|f| needs_blender(&f.path));
        let gone = gone(&library, rows.into_keys());
        let mut inner = shared.lock();
        inner.total = total;
        (inner.blender.rest, inner.jobs.rest) = rest;
        // files that could not be opened get another try
        for entry in inner.memory.entries.values_mut() {
            entry.failed.take_if(|f| !f.1);
        }
        shared.make.notify_all();
        shared.blend.notify_all();
        drop(inner);
        shared.changed();
        rested = Instant::now() + (start.elapsed() * REST).min(LONGEST_REST);

        // removed at a quiet moment
        loop {
            let inner = shared.lock();
            if inner.stop || inner.library.is_some() {
                break;
            }
            if inner.jobs.quiet() && inner.blender.quiet() {
                drop(inner);
                let _ = cache.remove(&gone);
                break;
            }
            drop(shared.plan.wait_timeout(inner, Duration::from_secs(1)));
        }
    }
}

/// cached files that have left the library, but only where the disk can confirm it:
/// below a root that can be read, or outside all roots with their folder still there
fn gone(library: &Library, cached: impl Iterator<Item = String>) -> Vec<String> {
    // nothing loaded, so nothing is known
    if library.roots.is_empty() {
        return Vec::new();
    }
    let roots: Vec<(String, bool)> = library
        .roots
        .iter()
        .map(|r| (prefix(r), std::fs::read_dir(r).is_ok()))
        .collect();
    let listed = |path: &str| {
        let files = &library.files;
        files
            .binary_search_by(|f| f.path.as_str().cmp(path))
            .is_ok()
    };
    cached
        .filter(|path| !listed(path))
        .filter(|path| match roots.iter().find(|r| path.starts_with(&r.0)) {
            Some(root) => root.1,
            None => Path::new(path).parent().is_some_and(Path::is_dir),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str) -> Arc<File> {
        Arc::new(File::new(path.into(), 1, 1))
    }

    #[test]
    fn newest_visible_first_then_the_rest_in_order() {
        let mut jobs = Jobs {
            urgent: Newest(VecDeque::new()),
            rest: ["a", "b", "c"].map(file).into(),
            busy: HashSet::new(),
        };
        for path in ["x", "y", "x", "z"] {
            jobs.urgent.push(file(path), ());
        }
        jobs.busy.insert("z".into());
        jobs.busy.insert("b".into());
        let order: Vec<String> = std::iter::from_fn(|| jobs.next())
            .map(|(f, _)| f.path.clone())
            .collect();
        assert_eq!(order, ["x", "y", "a", "c"]);
    }

    #[test]
    fn a_full_queue_forgets_the_oldest() {
        let mut queue = Newest(VecDeque::new());
        for i in 0..QUEUE + 1 {
            queue.push(file(&i.to_string()), ());
        }
        assert_eq!(queue.0.len(), QUEUE);
        assert_eq!(queue.0.back().map(|f| f.0.path.as_str()), Some("1"));
    }

    #[test]
    fn memory_drops_what_was_shown_longest_ago() {
        let mut memory = Memory {
            limit: 4 * 64 * 64 * 3,
            ..Memory::default()
        };
        let files = ["a", "b", "c", "d"].map(file);
        for f in &files[..3] {
            memory.insert(f, 64, RgbaImage::new(64, 64), false);
        }
        memory.get(&files[0], 64);
        memory.insert(&files[3], 64, RgbaImage::new(64, 64), false);
        let held = |m: &mut Memory, i: usize| m.get(&files[i], 64).0.picture.is_some();
        assert!(held(&mut memory, 0) && held(&mut memory, 3));
        assert!(!held(&mut memory, 1));
    }

    #[test]
    fn rows_stay_while_their_drive_is_away() {
        let here = std::env::temp_dir().to_string_lossy().into_owned();
        let here = here.trim_end_matches('\\');
        let away = r"Q:\no such drive";
        let library = Library::new(vec![here.into(), away.into()], vec![]);
        let cached = [format!(r"{here}\a.png"), format!(r"{away}\b.png")];
        assert_eq!(gone(&library, cached.clone().into_iter()), cached[..1]);
    }
}
