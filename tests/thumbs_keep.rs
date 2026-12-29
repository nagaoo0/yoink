//! thumbnails are kept between runs and made again when their file changes

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::thread::sleep;
use std::time::{Duration, Instant};

use image::{Rgba, RgbaImage};
use yoink::library::{File, Library};
use yoink::scan;
use yoink::thumbs::cache::{Cache, Row};
use yoink::thumbs::{Made, Thumbs};

const YOINK: &str = env!("CARGO_BIN_EXE_yoink");
/// long enough to be sure that nothing more is coming
const QUIET: Duration = Duration::from_secs(2);

struct Temp(PathBuf);

impl Temp {
    fn new(test: &str) -> Temp {
        let name = format!("yoink-keep-{}-{test}", std::process::id());
        let temp = Temp(std::env::temp_dir().join(name));
        fs::create_dir_all(temp.0.join("assets")).unwrap();
        temp
    }

    fn path(&self, name: &str) -> String {
        self.0
            .join("assets")
            .join(name)
            .to_string_lossy()
            .into_owned()
    }

    fn data(&self) -> PathBuf {
        self.0.join("data")
    }

    /// a square of one colour, its size on disk differing with the side
    fn picture(&self, name: &str, side: u32) {
        let red = RgbaImage::from_pixel(side, side, Rgba([200, 0, 0, 255]));
        red.save(self.path(name)).unwrap();
    }

    /// the files as they are on disk now, as the indexer would list them
    fn library(&self, more_roots: &[&str]) -> Arc<Library> {
        let root = self.0.join("assets").to_string_lossy().into_owned();
        let files = fs::read_dir(&root).unwrap().map(|entry| {
            let entry = entry.unwrap();
            let path = entry.path().to_string_lossy().into_owned();
            Arc::new(scan::file(path, &entry.metadata().unwrap()))
        });
        let mut files: Vec<Arc<File>> = files.collect();
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let roots = std::iter::once(root.as_str()).chain(more_roots.iter().copied());
        Arc::new(Library {
            roots: roots.map(str::to_owned).collect(),
            files,
            ..Library::default()
        })
    }

    /// one run of the app's thumbnails
    fn start(&self) -> (Thumbs, Receiver<Made>) {
        let thumbs = Thumbs::start(&self.data(), YOINK.into(), || {});
        let made = thumbs.watch();
        (thumbs, made)
    }

    fn rows(&self) -> Vec<String> {
        let rows = Cache::open(&self.data()).unwrap().all().unwrap();
        let mut names: Vec<String> = rows
            .into_keys()
            .map(|p| p.rsplit('\\').next().unwrap().to_owned())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// the names of everything made until nothing more comes
fn made(from: &Receiver<Made>, expected: usize) -> Vec<String> {
    let mut names = Vec::new();
    loop {
        let wait = if names.len() < expected {
            Duration::from_secs(120)
        } else {
            QUIET
        };
        match from.recv_timeout(wait) {
            Ok(made) => names.push(made.path.rsplit('\\').next().unwrap().to_owned()),
            Err(_) => break,
        }
    }
    names.sort();
    names
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(60), "{what}");
        sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_restart_reuses_and_only_changed_files_are_made_again() {
    let temp = Temp::new("restart");
    temp.picture("a.png", 64);
    temp.picture("b.png", 64);
    fs::write(temp.path("broken.png"), "not a picture").unwrap();
    {
        let (thumbs, from) = temp.start();
        thumbs.set_library(temp.library(&[]));
        assert_eq!(made(&from, 3), ["a.png", "b.png", "broken.png"]);
        // while running
        temp.picture("a.png", 96);
        thumbs.set_library(temp.library(&[]));
        assert_eq!(made(&from, 1), ["a.png"]);
    }
    {
        let (thumbs, from) = temp.start();
        let library = temp.library(&[]);
        thumbs.set_library(library.clone());
        assert_eq!(made(&from, 0), [""; 0]);
        wait_for("the kept picture loads", || {
            thumbs.get(&library.files[0], 64).picture.is_some()
        });
        assert!(made(&from, 0).is_empty());
    }
    // while closed
    temp.picture("b.png", 128);
    let (thumbs, from) = temp.start();
    thumbs.set_library(temp.library(&[]));
    assert_eq!(made(&from, 1), ["b.png"]);
}

#[test]
fn rows_of_deleted_files_go_and_those_of_a_drive_that_is_away_stay() {
    let temp = Temp::new("deleted");
    temp.picture("a.png", 64);
    temp.picture("b.png", 64);
    let away = r"Q:\no such drive";
    let kept = File::new(format!(r"{away}\kept.png"), 1, 1);
    let cache = Cache::open(&temp.data()).unwrap();
    // a failure would be tried again, which drops its row
    cache.put(&kept, &Row::Picture(Vec::new())).unwrap();
    drop(cache);

    let (thumbs, from) = temp.start();
    thumbs.set_library(temp.library(&[away]));
    assert_eq!(made(&from, 2), ["a.png", "b.png"]);
    fs::remove_file(temp.path("b.png")).unwrap();
    thumbs.set_library(temp.library(&[away]));
    wait_for("the row of b goes", || temp.rows() == ["a.png", "kept.png"]);
}

#[test]
fn a_pause_holds_the_makers_until_it_ends() {
    let temp = Temp::new("pause");
    temp.picture("a.png", 64);
    let (thumbs, from) = temp.start();
    thumbs.pause(true);
    thumbs.set_library(temp.library(&[]));
    assert!(made(&from, 0).is_empty());
    assert_eq!(thumbs.progress(), Some((0, 1)));
    thumbs.pause(false);
    assert_eq!(made(&from, 1), ["a.png"]);
}
