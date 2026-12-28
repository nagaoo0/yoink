use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Once};
use std::time::Duration;
use std::{env, fs, process};

use yoink::lfs::stand_in;
use yoink::repo::{
    Change, Hidden, Problem, download, download_all, fold, is_repo, move_warnings, not_lfs, prefix,
    repo_above, status,
};

const LIMIT: Duration = Duration::from_secs(20);

/// a throwaway folder
struct Temp(PathBuf);

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl std::ops::Deref for Temp {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

fn unique(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = env::temp_dir().join(format!("yoink-repo-{}-{name}-{n}", process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// every test starts here, so git only ever sees our own home folder
fn temp() -> Temp {
    static HOME: Once = Once::new();
    HOME.call_once(|| {
        let home = env::temp_dir().join("yoink-repo-home");
        fs::create_dir_all(&home).unwrap();
        // safety: all tests wait here before they read the environment or spawn
        unsafe {
            env::set_var("HOME", &home);
            env::set_var("GIT_CONFIG_NOSYSTEM", "1");
            env::remove_var("XDG_CONFIG_HOME");
        }
        for (key, value) in [
            ("user.name", "test"),
            ("user.email", "test@example.com"),
            ("init.defaultBranch", "main"),
            ("protocol.file.allow", "always"),
            // or a checkout on windows would change the contents
            ("core.autocrlf", "false"),
        ] {
            git(&home, &["config", "--global", key, value]);
        }
        git(&home, &["lfs", "install"]);
    });
    Temp(unique("repo"))
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "git {args:?}: {error}");
}

fn write(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn commit(dir: &Path) {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-qm", "step"]);
}

fn repo() -> Temp {
    let dir = temp();
    git(&dir, &["init", "-q"]);
    dir
}

#[test]
fn marks_and_ignored() {
    let dir = repo();
    write(&dir, ".gitignore", "cache/\n*.tmp\n");
    write(&dir, "Tex/Wood.png", "one");
    write(&dir, "gone.txt", "bye");
    write(&dir, "old name.txt", "a file that will move");
    write(&dir, "my [art] ü/a b.txt", "one");
    write(&dir, "clean.txt", "same");
    commit(&dir);
    write(&dir, "Tex/Wood.png", "two");
    write(&dir, "my [art] ü/a b.txt", "two");
    write(&dir, "fresh ü [1].txt", "new");
    write(&dir, "added.txt", "staged");
    write(&dir, "intended.txt", "later");
    write(&dir, "folder/deep/x.txt", "new");
    write(&dir, "cache/deep/y.bin", "skip");
    write(&dir, "z.tmp", "skip");
    fs::remove_file(dir.join("gone.txt")).unwrap();
    git(&dir, &["mv", "old name.txt", "new name.txt"]);
    git(&dir, &["add", "added.txt"]);
    git(&dir, &["add", "-N", "intended.txt"]);

    let s = status(&dir, false).unwrap();
    let mark = |name: &str| s.mark(&dir.join(name));
    assert_eq!(s.branch.as_deref(), Some("main"));
    assert_eq!(s.ahead_behind, None);
    assert_eq!(mark("tex/WOOD.png"), Some(Change::Modified));
    assert_eq!(mark("my [art] ü/a b.txt"), Some(Change::Modified));
    assert_eq!(mark("fresh Ü [1].txt"), Some(Change::New));
    assert_eq!(mark("added.txt"), Some(Change::New));
    assert_eq!(mark("intended.txt"), Some(Change::New));
    assert_eq!(mark("new name.txt"), Some(Change::Modified));
    assert_eq!(mark("folder"), Some(Change::New));
    assert_eq!(mark("folder/deep/x.txt"), Some(Change::New));
    assert_eq!(mark("clean.txt"), None);
    assert_eq!(mark("gone.txt"), None);
    assert_eq!(mark("folder2"), None);
    assert!(s.is_ignored(&dir.join("cache")));
    assert!(s.is_ignored(&dir.join("cache/deep/y.bin")));
    assert!(s.is_ignored(&dir.join("z.tmp")));
    assert!(!s.is_ignored(&dir.join("clean.txt")));
    assert_eq!(s.changed, 8);
}

#[test]
fn no_commits_yet() {
    let dir = repo();
    write(&dir, "a.txt", "a");
    let s = status(&dir, false).unwrap();
    assert_eq!(s.branch.as_deref(), Some("main"));
    assert_eq!(s.mark(&dir.join("a.txt")), Some(Change::New));
    assert_eq!(s.changed, 1);
}

#[test]
fn conflict_then_detached() {
    let dir = repo();
    write(&dir, "a.txt", "base");
    commit(&dir);
    git(&dir, &["checkout", "-qb", "side"]);
    write(&dir, "a.txt", "side");
    commit(&dir);
    git(&dir, &["checkout", "-q", "main"]);
    write(&dir, "a.txt", "main");
    commit(&dir);
    let merge = Command::new("git")
        .arg("-C")
        .arg(&*dir)
        .args(["merge", "side"])
        .output()
        .unwrap();
    assert!(!merge.status.success());
    let s = status(&dir, false).unwrap();
    assert_eq!(s.mark(&dir.join("a.txt")), Some(Change::Conflicted));

    git(&dir, &["merge", "--abort"]);
    git(&dir, &["checkout", "-q", "--detach"]);
    assert_eq!(status(&dir, false).unwrap().branch, None);
}

#[test]
fn ahead_and_behind() {
    let root = temp();
    git(&root, &["init", "-q", "--bare", "server.git"]);
    git(&root, &["clone", "-q", "server.git", "one"]);
    let one = root.join("one");
    write(&one, "a.txt", "a");
    commit(&one);
    git(&one, &["push", "-q", "origin", "main"]);
    git(&root, &["clone", "-q", "server.git", "two"]);
    let two = root.join("two");
    write(&one, "b.txt", "b");
    commit(&one);
    git(&one, &["push", "-q"]);
    for name in ["c.txt", "d.txt"] {
        write(&two, name, name);
        commit(&two);
    }
    git(&two, &["fetch", "-q"]);
    assert_eq!(status(&two, false).unwrap().ahead_behind, Some((2, 1)));
}

#[test]
fn finds_repos() {
    let root = temp();
    let main = root.join("main");
    let lib = root.join("lib");
    for dir in [&main, &lib] {
        fs::create_dir(dir).unwrap();
        git(dir, &["init", "-q"]);
        write(dir, "a.txt", "a");
        commit(dir);
    }
    git(&main, &["submodule", "add", "-q", "../lib", "sub"]);
    git(&main, &["worktree", "add", "-q", "../tree"]);
    for dir in [main.clone(), main.join("sub"), root.join("tree")] {
        assert!(is_repo(&dir), "{dir:?}");
        status(&dir, false).unwrap();
    }
    assert!(main.join("sub/.git").is_file());
    assert!(!is_repo(&root));
    assert_eq!(repo_above(&root), None);
    assert_eq!(repo_above(&main.join("sub/deeper")), Some(main.join("sub")));
    assert!(matches!(status(&root, false), Err(Problem::Failed(_))));
}

#[test]
fn refuses_programs() {
    for (key, value) in [
        ("core.fsmonitor", "some-program"),
        ("Core.FSMonitor", ".git/hooks/watch"),
        ("filter.x.clean", "some-program"),
        ("filter.A.b.Smudge", "some-program"),
        ("filter.lfs.process", "git-lfs filter-process; some-program"),
        ("lfs.extension.x.clean", "some-program"),
    ] {
        let dir = repo();
        git(&dir, &["config", key, value]);
        let result = status(&dir, false);
        assert!(
            matches!(&result, Err(Problem::NotTrusted(name)) if name.eq_ignore_ascii_case(key)),
            "{key}: {result:?}"
        );
        assert!(download(&dir, &[], false).is_err());
        // unless the user allowed it
        download(&dir, &[], true).unwrap();
    }
}

#[test]
fn refuses_included_and_worktree_config() {
    let dir = repo();
    write(
        &dir,
        ".git/extra",
        "[filter \"x\"]\n\tclean = some-program\n",
    );
    git(&dir, &["config", "include.path", "extra"]);
    let refused = Problem::NotTrusted("filter.x.clean".to_owned());
    assert_eq!(status(&dir, false).unwrap_err(), refused);

    let dir = repo();
    git(&dir, &["config", "extensions.worktreeConfig", "true"]);
    status(&dir, false).unwrap();
    git(&dir, &["config", "--worktree", "core.fsmonitor", "program"]);
    let refused = Problem::NotTrusted("core.fsmonitor".to_owned());
    assert_eq!(status(&dir, false).unwrap_err(), refused);
}

#[test]
fn accepts_normal_settings() {
    let dir = repo();
    git(&dir, &["lfs", "install", "--local"]);
    git(&dir, &["config", "core.fsmonitor", "True"]);
    status(&dir, false).unwrap();
    git(
        &dir,
        &["lfs", "install", "--local", "--skip-smudge", "--force"],
    );
    status(&dir, false).unwrap();
}

#[test]
fn pointer_sizes() {
    let dir = temp();
    let pointer = "version https://git-lfs.github.com/spec/v1\noid sha256:ab\nsize 12345\n";
    write(&dir, "p", pointer);
    write(&dir, "plain", "size 5\n");
    write(&dir, "big", &format!("{pointer}{}", "x".repeat(2000)));
    let size = |name: &str| {
        let path = dir.join(name);
        stand_in(&path, fs::metadata(&path).unwrap().len())
    };
    assert_eq!(size("p"), Some(12345));
    assert_eq!(size("plain"), None);
    assert_eq!(size("big"), None);
    assert_eq!(stand_in(&dir.join("missing"), 10), None);
}

/// relative path and bytes of everything under .git
fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.push((path.clone(), Vec::new()));
            found.extend(snapshot(&path));
        } else {
            found.push((path.clone(), fs::read(&path).unwrap()));
        }
    }
    found.sort();
    found
}

#[test]
fn status_writes_nothing() {
    let dir = repo();
    write(&dir, "a.txt", "a");
    commit(&dir);
    // a new date makes a plain status want to refresh the index
    let file = fs::File::options()
        .write(true)
        .open(dir.join("a.txt"))
        .unwrap();
    file.set_modified(std::time::UNIX_EPOCH).unwrap();
    let before = snapshot(&dir.join(".git"));
    status(&dir, false).unwrap();
    assert!(before == snapshot(&dir.join(".git")));
}

/// a server with these lfs files, and a clone holding only pointers
fn lfs_clone(root: &Path, names: &[&str]) -> PathBuf {
    git(root, &["init", "-q", "--bare", "server.git"]);
    git(root, &["clone", "-q", "server.git", "source"]);
    let source = root.join("source");
    git(&source, &["lfs", "track", "*.png"]);
    for name in names {
        write(&source, name, &format!("content of {name}"));
    }
    commit(&source);
    git(&source, &["push", "-q", "origin", "main"]);
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["clone", "-q", "server.git", "clone"])
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .output()
        .unwrap();
    assert!(output.status.success());
    root.join("clone")
}

fn downloaded<'a>(clone: &Path, names: &[&'a str]) -> Vec<&'a str> {
    let real =
        |name: &&str| fs::read_to_string(clone.join(name)).unwrap() == format!("content of {name}");
    names.iter().copied().filter(real).collect()
}

#[test]
fn downloads_only_what_was_asked() {
    let names = [
        "a.png",
        "sub/a.png",
        "tex/a.png",
        "other/tex/a.png",
        "x[1].png",
        "x1.png",
        "b,c ü.png",
        "bXc ü.png",
        "d,e/f.png",
        "!g #h.png",
        "i!j.png",
        "{k}.png",
    ];
    let root = temp();
    let clone = lfs_clone(&root, &names);
    assert!(downloaded(&clone, &names).is_empty());

    download(&clone, &[], false).unwrap();
    assert!(downloaded(&clone, &names).is_empty());

    let mut wanted = vec![];
    for name in [
        "a.png",
        "tex/a.png",
        "x[1].png",
        "b,c ü.png",
        "d,e/f.png",
        "!g #h.png",
        "i!j.png",
        "{k}.png",
    ] {
        download(&clone, &[clone.join(name)], false).unwrap();
        wanted.push(name);
        let mut got = downloaded(&clone, &names);
        got.sort();
        let mut expected = wanted.clone();
        expected.sort();
        assert_eq!(got, expected);
    }
    assert!(download(&clone, &[root.join("elsewhere.png")], false).is_err());
}

#[test]
fn downloads_long_lists() {
    let names: Vec<String> = (0..150)
        .map(|i| format!("{}/{i:03}.png", "long folder name_".repeat(5)))
        .collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let root = temp();
    let clone = lfs_clone(&root, &names);
    let files: Vec<PathBuf> = names.iter().map(|name| clone.join(name)).collect();
    download(&clone, &files, false).unwrap();
    assert_eq!(downloaded(&clone, &names).len(), names.len());
}

#[test]
fn hides_what_the_deepest_repo_ignores() {
    let dir = repo();
    let sub = dir.join("sub");
    fs::create_dir(&sub).unwrap();
    git(&sub, &["init", "-q"]);
    write(&dir, ".gitignore", "*.tmp\ncache/\n");
    write(&dir, "cache/a.png", "a");
    write(&dir, "a.tmp", "a");
    write(&sub, "b.tmp", "b");
    let outer = Arc::new(status(&dir, false).unwrap());
    let inner = Arc::new(status(&sub, false).unwrap());
    let hidden = Hidden::new(vec![
        (prefix(&dir), Some(outer.clone())),
        (prefix(&sub), Some(inner)),
    ]);
    let has = |hidden: &Hidden, name: &str| hidden.contains(&fold(&dir.join(name)));
    assert!(has(&hidden, "cache/a.png"));
    assert!(has(&hidden, "A.tmp"));
    assert!(!has(&hidden, ".gitignore"));
    assert!(!has(&hidden, "sub/b.tmp"));
    let shown = Hidden::new(vec![(prefix(&dir), None)]);
    assert!(!has(&shown, "a.tmp"));
    assert!(shown == Hidden::default());
    assert!(hidden != shown);
}

#[test]
fn downloads_across_repos() {
    let names = ["a.png", "b.png"];
    let (one, two) = (temp(), temp());
    let clones = [lfs_clone(&one, &names), lfs_clone(&two, &names)];
    let mut files: Vec<PathBuf> = clones.iter().map(|c| c.join("a.png")).collect();
    // not a pointer, so nothing to do for it
    files.push(clones[0].join(".gitattributes"));
    download_all(&files, false).unwrap();
    for clone in &clones {
        assert_eq!(downloaded(clone, &names), ["a.png"]);
    }
}

#[test]
fn finds_files_without_an_lfs_rule() {
    let dir = repo();
    write(&dir, ".gitattributes", "*.png filter=lfs\n");
    write(&dir, "sub/.gitattributes", "*.fbx filter=lfs\n");
    let files = ["a.png", "a.fbx", "sub/a.fbx"].map(|name| dir.join(name));
    assert_eq!(not_lfs(&dir, &files).unwrap(), [dir.join("a.fbx")]);
}

#[test]
fn a_download_refuses_programs_used_to_connect() {
    let repo = repo();
    write(&repo, "a.txt", "a");
    let files = [repo.join("a.txt")];
    for key in [
        "core.sshCommand",
        "credential.https://example.com.helper",
        "lfs.customtransfer.x.path",
        "alias.lfs",
    ] {
        git(&repo, &["config", key, "some-program"]);
        // a check never connects, so it still runs
        assert!(status(&repo, false).is_ok(), "{key}");
        let error = download(&repo, &files, false).unwrap_err();
        assert!(error.contains("runs a program"), "{error}");
        git(&repo, &["config", "--unset", key]);
    }
}

#[test]
fn a_download_runs_no_hook_of_the_repo() {
    let root = temp();
    let clone = lfs_clone(&root, &["a.png"]);
    let ran = root.join("ran");
    let hook = clone.join(".git/hooks/post-index-change");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    let to = ran.to_string_lossy().replace('\\', "/");
    fs::write(&hook, format!("#!/bin/sh\necho x > '{to}'\n")).unwrap();
    #[cfg(unix)]
    fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();

    download(&clone, &[clone.join("a.png")], false).unwrap();
    assert!(!ran.exists());
    // the hook does work, so the check above means something
    git(&clone, &["update-index", "--force-remove", "a.png"]);
    assert!(ran.exists());
}

#[test]
fn finds_marks_in_a_folder() {
    let repo = repo();
    write(&repo, "a/kept.txt", "a");
    write(&repo, "b/edited.txt", "b");
    write(&repo, "b2/kept.txt", "b");
    commit(&repo);
    write(&repo, "b/edited.txt", "changed");
    write(&repo, "new/deep/c.txt", "c");
    let status = status(&repo, false).unwrap();
    for (folder, marked) in [
        ("", true),
        ("a", false),
        ("b", true),
        ("B", true),
        ("b2", false),
        ("new", true),
        // inside a folder that is new as a whole
        ("new/deep", true),
    ] {
        assert_eq!(status.marks_in(&repo.join(folder)), marked, "{folder}");
    }
    assert!(status.marks_in(repo.parent().unwrap()));
}

#[test]
fn warns_about_moves_across_repos_and_out_of_lfs() {
    let root = temp();
    for name in ["one", "two"] {
        git(&root, &["init", "-q", name]);
    }
    write(&root, "one/.gitattributes", "tex/*.png filter=lfs\n");
    write(&root, "two/.gitattributes", "*.png filter=lfs\n");
    let warned = |from: &str, to: &str| {
        let moves = [(root.join(from), root.join(to))];
        move_warnings(&moves, &moves, LIMIT)
    };
    assert!(warned("loose/a.png", "other/a.png").is_empty());
    assert!(warned("one/tex/a.png", "one/tex/b.png").is_empty());
    let lost = "1 of 1 checked files lose their Git LFS rule in one";
    assert!(warned("one/tex/a.png", "one/b.png")[0].starts_with(lost));
    assert!(warned("one/tex/a.png", "a.png")[0].contains("out of the git repo one"));
    assert!(warned("a.png", "two/new folder/a.png")[0].contains("into the git repo two"));
    let across = warned("one/tex/a.png", "two/a.png");
    assert_eq!(across.len(), 1, "{across:?}");
    assert!(across[0].contains("from the git repo one to two"));

    // a whole repo takes its rules along
    let folder = [(root.join("one"), root.join("sub/one"))];
    let file = [(root.join("one/tex/a.png"), root.join("sub/one/tex/a.png"))];
    assert!(move_warnings(&folder, &file, LIMIT).is_empty());
    let into = [(root.join("one"), root.join("two/one"))];
    let file = [(root.join("one/tex/a.png"), root.join("two/one/tex/a.png"))];
    assert_eq!(move_warnings(&into, &file, LIMIT).len(), 1);

    // and so does a folder with rules of its own
    write(&root, "one/set/.gitattributes", "*.fbx filter=lfs\n");
    let folder = [(root.join("one/set"), root.join("one/new"))];
    let file = [(root.join("one/set/a.fbx"), root.join("one/new/a.fbx"))];
    assert!(move_warnings(&folder, &file, LIMIT).is_empty());
}

#[test]
fn looking_up_rules_never_goes_online() {
    let root = temp();
    git(&root, &["init", "-q", "server"]);
    let server = root.join("server");
    git(&server, &["config", "uploadpack.allowFilter", "true"]);
    write(&server, ".gitattributes", "*.png filter=lfs\n");
    commit(&server);
    // a clone that would fetch the rules when it needs them
    let url = format!("file://{}", server.display());
    let filter = ["clone", "-q", "--no-checkout", "--filter=blob:none"];
    git(&root, &[&filter[..], &[url.as_str(), "partial"]].concat());
    let partial = root.join("partial");
    git(&partial, &["read-tree", "HEAD"]);
    let missing = || {
        let list = ["rev-list", "--objects", "--missing=print", "HEAD"];
        let out = Command::new("git")
            .arg("-C")
            .arg(&partial)
            .args(list)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).contains('?')
    };
    assert!(missing());
    // some versions of git give up here, others go on without the rules
    let _ = not_lfs(&partial, &[partial.join("a.png")]);
    assert!(missing());
}

#[test]
fn many_complaints_do_not_hold_git_up() {
    let root = temp();
    git(&root, &["init", "-q"]);
    // git complains about each of these
    let rules = "!bad.png text\n".repeat(3000) + "*.png filter=lfs\n";
    write(&root, ".gitattributes", &rules);
    let file = root.join("a.png");
    assert_eq!(not_lfs(&root, &[file]), Ok(vec![]));
}
