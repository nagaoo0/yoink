use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

use image::{Rgba, RgbaImage};
use yoink::library::{File, Library};
use yoink::thumbs::worker::{Answer, Worker};
use yoink::thumbs::{TIMEOUT, Thumbs};

const YOINK: &str = env!("CARGO_BIN_EXE_yoink");

/// a folder of its own for each test, holding a good and a broken picture
struct Temp(PathBuf);

impl Temp {
    fn new(test: &str) -> Temp {
        let name = format!("yoink-thumbs-{}-{test}", std::process::id());
        let temp = Temp(std::env::temp_dir().join(name));
        fs::create_dir_all(&temp.0).unwrap();
        let red = RgbaImage::from_pixel(600, 300, Rgba([200, 0, 0, 255]));
        red.save(temp.path("good.png")).unwrap();
        fs::write(temp.path("broken.png"), "not a picture").unwrap();
        temp
    }

    fn path(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().into_owned()
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn picture(answer: Answer) -> RgbaImage {
    match answer {
        Answer::Picture(bytes) => image::load_from_memory(&bytes).unwrap().into_rgba8(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_broken_file_fails_and_the_next_one_still_works() {
    let temp = Temp::new("broken");
    let mut worker = Worker::new(YOINK.into(), TIMEOUT);
    let broken = worker.make(&temp.path("broken.png"));
    assert!(
        matches!(&broken, Answer::Failed(r) if r.contains("PNG")),
        "{broken:?}"
    );
    let gone = worker.make(&temp.path("gone.png"));
    assert!(matches!(gone, Answer::Unavailable(_)), "{gone:?}");
    let good = picture(worker.make(&temp.path("good.png")));
    assert_eq!(good.dimensions(), (512, 256));
}

/// a worker that misbehaves the first time it is started and is the real one after that
fn flaky(temp: &Temp, misbehaviour: &str) -> PathBuf {
    let script = temp.path("flaky.cmd");
    let lines = [
        "@echo off",
        "if exist \"%~dp0started\" goto real",
        "type nul > \"%~dp0started\"",
        "set /p line=",
        misbehaviour,
        ":real",
        &format!("\"{YOINK}\" %*"),
    ];
    fs::write(&script, lines.join("\r\n")).unwrap();
    script.into()
}

#[test]
fn a_child_that_hangs_or_dies_is_replaced() {
    // busy forever, idle forever, gone.
    // on a busy machine the busy one needs long to use up its time
    let (short, long) = (Duration::from_secs(2), Duration::from_secs(120));
    for (name, misbehaviour, patience, expected) in [
        (
            "spin",
            "for /l %%i in (1,0,2) do rem",
            long,
            "Failed(\"took too long\")",
        ),
        ("wait", "set /p line=", short, "Unavailable"),
        (
            "die",
            "exit /b 1",
            long,
            "Failed(\"crashed or ran out of memory\")",
        ),
    ] {
        let temp = Temp::new(name);
        let mut worker = Worker::new(flaky(&temp, misbehaviour), short);
        worker.patience = patience;
        let good = temp.path("good.png");
        let first = format!("{:?}", worker.make(&good));
        assert!(first.starts_with(expected), "{name}: {first}");
        worker.patience = long;
        assert_eq!(picture(worker.make(&good)).width(), 512);
    }
}

#[test]
fn names_with_separators_are_refused_without_starting_a_worker() {
    let mut worker = Worker::new("missing.exe".into(), Duration::from_secs(1));
    for name in ["a\tb.png", "a\nb.png", "a\rb.png"] {
        assert!(matches!(worker.make(name), Answer::Failed(_)), "{name:?}");
        assert!(
            matches!(worker.picture(name, 64), Answer::Failed(_)),
            "{name:?}"
        );
    }
}

#[test]
fn packed_files_get_pictures() {
    let temp = Temp::new("packed");
    let path = temp.path("props.zip");
    let mut zip = zip::ZipWriter::new(fs::File::create(&path).unwrap());
    let png = fs::read(temp.path("good.png")).unwrap();
    let obj: &[u8] = b"v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n";
    for (name, content) in [("in/good.png", &png[..]), ("triangle.obj", obj)] {
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file(name, options).unwrap();
        zip.write_all(content).unwrap();
    }
    zip.finish().unwrap();
    let mut worker = Worker::new(YOINK.into(), TIMEOUT);
    let good = picture(worker.make(&format!(r"{path}\in\good.png")));
    assert_eq!(good.dimensions(), (512, 256));
    picture(worker.make(&format!(r"{path}\triangle.obj")));
    let gone = worker.make(&format!(r"{path}\gone.png"));
    assert!(matches!(gone, Answer::Failed(_)), "{gone:?}");
}

#[test]
fn a_library_gets_its_pictures() {
    let temp = Temp::new("library");
    let files = ["broken.png", "good.png"].map(|name| {
        let path = temp.path(name);
        let size = fs::metadata(&path).unwrap().len();
        Arc::new(File::new(path, size, 1))
    });
    let thumbs = Thumbs::start(&temp.0.join("data"), YOINK.into(), || {});
    let made = thumbs.watch();
    thumbs.set_library(Arc::new(Library {
        roots: vec![temp.0.to_string_lossy().into_owned()],
        files: files.to_vec(),
        ..Library::default()
    }));
    for _ in 0..2 {
        made.recv_timeout(Duration::from_secs(60)).unwrap();
    }
    let start = Instant::now();
    loop {
        let good = thumbs.get(&files[1], 100);
        let broken = thumbs.get(&files[0], 100);
        if good.picture.is_some() && broken.failed.is_some() {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(20));
        sleep(Duration::from_millis(10));
    }
}
