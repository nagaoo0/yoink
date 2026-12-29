use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use rusqlite::Connection;
use yoink::health::{Report, check};
use yoink::library::{File, Library};
use yoink::scan;

const YOINK: &str = env!("CARGO_BIN_EXE_yoink");

/// a folder of its own for each test
struct Temp(PathBuf);

impl Temp {
    fn new(test: &str) -> Temp {
        let name = format!("yoink-health-{}-{test}", std::process::id());
        let temp = Temp(std::env::temp_dir().join(name));
        let _ = fs::remove_dir_all(&temp.0);
        fs::create_dir_all(&temp.0).unwrap();
        temp
    }

    fn write(&self, name: &str, content: &str) -> Arc<File> {
        let path = self.0.join(name);
        fs::write(&path, content).unwrap();
        let path = path.to_string_lossy().replace('/', "\\");
        let meta = fs::metadata(&path).unwrap();
        Arc::new(scan::file(path, &meta))
    }

    fn library(&self, files: &[Arc<File>]) -> Library {
        let mut files = files.to_vec();
        files.sort_by(|a, b| a.path.cmp(&b.path));
        Library::new(vec![self.0.to_string_lossy().into_owned()], files)
    }

    // the reports by name, checked and skipped
    fn check(&self, files: &[Arc<File>]) -> (Vec<Report>, usize, usize) {
        let (mut reports, mut counts, mut finished) = (Vec::new(), (0, 0), false);
        let stop = AtomicBool::new(false);
        check(
            &self.library(files),
            files,
            &self.0,
            YOINK.into(),
            &stop,
            |progress| {
                reports.extend(progress.found);
                counts = (progress.checked, progress.skipped);
                finished = progress.finished;
            },
        );
        assert!(finished);
        reports.sort_by(|a, b| a.file.path.cmp(&b.file.path));
        (reports, counts.0, counts.1)
    }

    fn db(&self) -> Connection {
        Connection::open(self.0.join("health.db")).unwrap()
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const BARE: &str = "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n";
const FINE: &str = "v 0 0 0\nv 1 0 0\nv 0 1 0\nvt 0 0\nf 1/1 2/1 3/1\n";

#[test]
fn only_what_is_wrong_is_reported() {
    let temp = Temp::new("wrong");
    temp.write("there.mtl", "map_Kd there.png\n");
    temp.write("there.png", "x");
    temp.write("lost.mtl", "map_Kd lost.png\n");
    let files = [
        temp.write("a_bare.obj", BARE),
        temp.write("b_fine.obj", FINE),
        temp.write("c_there.obj", &format!("mtllib there.mtl\n{FINE}")),
        temp.write("d_lost.obj", &format!("mtllib lost.mtl\n{FINE}")),
        temp.write("e_broken.glb", "not a model"),
    ];
    let (reports, checked, skipped) = temp.check(&files);
    assert_eq!((checked, skipped), (5, 0));
    let names: Vec<&str> = reports.iter().map(|r| r.file.name()).collect();
    assert_eq!(names, ["a_bare.obj", "d_lost.obj", "e_broken.glb"]);
    assert_eq!((reports[0].triangles, reports[0].bare), (Some(1), 1));
    assert_eq!(reports[1].missing, ["lost.png"]);
    assert!(reports[2].failed.is_some());
}

#[test]
fn a_second_run_takes_from_the_db_until_the_file_changes() {
    let temp = Temp::new("db");
    let files = [temp.write("a.obj", BARE), temp.write("b.obj", FINE)];
    assert_eq!(temp.check(&files).0.len(), 1);
    let sql = "update health set read = ?1";
    let made_up = r#"{"Ok":{"triangles":7,"bare":7,"files":[]}}"#;
    assert_eq!(temp.db().execute(sql, [made_up]).unwrap(), 2);
    let again = temp.check(&files).0;
    assert_eq!(again.iter().map(|r| r.bare).collect::<Vec<_>>(), [7, 7]);
    // a run over one file keeps the other's row
    let changed = temp.write("a.obj", &format!("{BARE}f 3 2 1\n"));
    assert_eq!(temp.check(&[changed]).0[0].bare, 2);
    let rows: i64 = temp
        .db()
        .query_row("select count(*) from health", (), |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 2);
    // an older reader's rows are read again
    temp.db().execute_batch("pragma user_version = 0").unwrap();
    assert!(temp.check(&files[1..]).0.is_empty());
}

#[test]
fn files_that_are_not_here_are_skipped() {
    let temp = Temp::new("skip");
    let files = [
        temp.write("changed.obj", BARE),
        temp.write(
            "pointer.obj",
            "version https://git-lfs.github.com/spec/v1\nsize 9\n",
        ),
    ];
    temp.write("changed.obj", FINE);
    let (reports, checked, skipped) = temp.check(&files);
    assert!(reports.is_empty());
    assert_eq!((checked, skipped), (2, 2));
}

#[test]
fn a_stopped_check_says_nothing() {
    let temp = Temp::new("stop");
    let files = [temp.write("a.obj", BARE)];
    let mut sent = 0;
    check(
        &temp.library(&files),
        &files,
        &temp.0,
        YOINK.into(),
        &AtomicBool::new(true),
        |_| sent += 1,
    );
    assert_eq!(sent, 0);
}
