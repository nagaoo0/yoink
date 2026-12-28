//! git repositories inside the library: finding them, checking them after changes

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use notify::event::{EventKind, ModifyKind};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use rune::{El, Waker, col, row, text};
pub use yoink::repo::Change;
use yoink::repo::{self, Hidden, Status, fold, is_repo, repo_above};

use crate::state::{Place, State};
use crate::theme;
use crate::widgets::button;

/// git runs after this long without another change
const QUIET: Duration = Duration::from_secs(1);
/// or after this long at the latest, when something never stops writing
const LONGEST: Duration = Duration::from_secs(10);
/// how many `git status` run at once
const AT_ONCE: usize = 4;

#[derive(Clone)]
pub struct Repo {
    pub path: String,
    pub name: String,
    /// lowercase folders ending in a backslash: the repo and where git keeps its data
    prefix: String,
    git_dir: String,
    /// or why it was not checked
    pub status: Result<Arc<Status>, String>,
}

impl Repo {
    fn new(dir: &Path) -> Repo {
        let path = dir.to_string_lossy().replace('/', "\\");
        let name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.clone());
        // submodules and worktrees have a file that points to the folder
        let pointed = fs::read_to_string(dir.join(".git")).ok();
        let git_dir = match pointed.as_deref().and_then(|t| t.strip_prefix("gitdir:")) {
            // without "..", to compare with what the watcher reports
            Some(to) => std::path::absolute(dir.join(to.trim())).unwrap_or_default(),
            None => dir.join(".git"),
        };
        Repo {
            path,
            name,
            prefix: repo::prefix(dir),
            git_dir: repo::prefix(&git_dir),
            status: Err(String::new()),
        }
    }
}

enum Msg {
    Event(notify::Result<notify::Event>),
    Stop,
}

/// what happened since the last check
#[derive(Default)]
struct Changes {
    /// lowercase, as `fold` writes them
    paths: HashSet<String>,
    /// folders that appeared, which may hold repos
    folders: BTreeSet<PathBuf>,
    /// events were lost
    all: bool,
}

impl Changes {
    fn add(&mut self, event: notify::Result<notify::Event>) {
        let event = match event {
            Ok(event) if !event.need_rescan() => event,
            _ => {
                self.all = true;
                return;
            }
        };
        let appeared = matches!(
            event.kind,
            EventKind::Create(_) | EventKind::Modify(ModifyKind::Name(_))
        );
        let written = matches!(event.kind, EventKind::Modify(_)) && !appeared;
        for path in event.paths {
            // windows also reports a folder when something in it changes, often late
            if written && path.is_dir() {
                continue;
            }
            self.paths.insert(fold(&path));
            // a new .git makes its folder a repo, whether it is a file or a folder
            if path.file_name().is_some_and(|n| n == ".git") {
                self.folders.extend(path.parent().map(Path::to_path_buf));
            } else if appeared && path.is_dir() {
                self.folders.insert(path);
            }
        }
    }
}

#[derive(Default)]
pub struct Git {
    pub repos: Vec<Repo>,
    /// the ignored files left out of listings
    pub hidden: Arc<Hidden>,
    /// roots, offline roots and the allow setting the worker was started with
    watching: Option<(Vec<String>, Vec<String>, bool)>,
    rx: Option<Receiver<Vec<Repo>>>,
    worker: Option<Sender<Msg>>,
    download: Option<Receiver<Result<(), String>>>,
    waker: Option<Waker>,
}

impl Git {
    pub fn set_waker(&mut self, waker: Waker) {
        self.waker = Some(waker);
    }

    /// starts the worker again when what it watches has changed
    pub fn sync(&mut self, roots: &[String], offline: &[String], allow_custom: bool) {
        if let Some((r, o, a)) = &self.watching
            && (r.as_slice(), o.as_slice(), *a) == (roots, offline, allow_custom)
        {
            return;
        }
        self.watching = Some((roots.to_vec(), offline.to_vec(), allow_custom));
        if let Some(old) = self.worker.take() {
            let _ = old.send(Msg::Stop);
        }
        let (events, inbox) = mpsc::channel();
        // a new channel, so nothing more is taken from the old worker
        let (tx, rx) = mpsc::channel();
        self.worker = Some(events.clone());
        self.rx = Some(rx);
        let roots = roots.to_vec();
        let waker = self.waker.clone();
        thread::spawn(move || {
            let send = |repos| {
                let sent = tx.send(repos).is_ok();
                if let Some(waker) = &waker {
                    waker();
                }
                sent
            };
            work(&roots, allow_custom, events, inbox, send);
        });
    }

    pub fn poll(&mut self) -> bool {
        let newest = self.rx.as_ref().and_then(|rx| rx.try_iter().last());
        let changed = newest.is_some();
        if let Some(repos) = newest {
            self.repos = repos;
        }
        changed
    }

    /// works out again what is left out, true when that is different
    pub fn rehide(&mut self, shown: &[String]) -> bool {
        let roots = self.watching.iter().flat_map(|w| &w.0);
        let repos = self.repos.iter().map(|r| {
            // a folder added on purpose is listed, also where git ignores all of it
            let added = |s: &Status| roots.clone().any(|root| s.is_ignored(Path::new(root)));
            let hides = |s: &&Arc<Status>| !shown.contains(&r.path) && !added(s);
            let status = r.status.as_ref().ok().filter(hides);
            (r.prefix.clone(), status.cloned())
        });
        let hidden = Hidden::new(repos.collect());
        let changed = hidden != *self.hidden;
        if changed {
            self.hidden = Arc::new(hidden);
        }
        changed
    }

    /// fetches lfs files on a thread of its own, one request at a time
    pub fn download(&mut self, files: Vec<PathBuf>, allow_custom: bool) {
        if self.downloading() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.download = Some(rx);
        let waker = self.waker.clone();
        thread::spawn(move || {
            let _ = tx.send(repo::download_all(&files, allow_custom));
            if let Some(waker) = waker {
                waker();
            }
        });
    }

    pub fn downloading(&self) -> bool {
        self.download.is_some()
    }

    /// how the download went, once
    pub fn downloaded(&mut self) -> Option<Result<(), String>> {
        let done = self.download.as_ref()?.try_recv().ok()?;
        self.download = None;
        Some(done)
    }

    pub fn change_for(&self, path: &str) -> Option<Change> {
        self.info(path).and_then(|(_, change)| change)
    }

    /// whether git lists something new or changed in a folder, also in repos inside it
    fn changes_in(&self, folder: &str) -> bool {
        let around = self.info(folder).map(|(repo, _)| repo);
        let below = repo::prefix(Path::new(folder));
        let inside = self.repos.iter().filter(|r| r.prefix.starts_with(&below));
        around
            .into_iter()
            .chain(inside)
            .filter_map(|r| r.status.as_ref().ok())
            .any(|s| s.marks_in(Path::new(folder)))
    }

    /// what to know before deleting a file or folder, from the last check
    pub fn delete_note(&self, path: &str, folder: bool) -> Option<&'static str> {
        let status = self
            .info(path)
            .and_then(|(repo, _)| repo.status.as_ref().ok());
        if status.is_some_and(|s| s.is_ignored(Path::new(path))) {
            return Some("Git ignores this and has no copy of it.");
        }
        if folder {
            let changes = self.changes_in(path);
            return changes.then_some("Holds files that are new or changed in git.");
        }
        Some(match self.change_for(path)? {
            Change::New => "Git has no committed copy of this file.",
            Change::Modified => "Has changes that are not committed to git.",
            Change::Conflicted => "Has a merge conflict in git.",
        })
    }

    /// the repo a path is in, and what git says about the file
    pub fn info(&self, path: &str) -> Option<(&Repo, Option<Change>)> {
        let lower = fold(Path::new(path));
        let repo = self
            .repos
            .iter()
            .filter(|r| lower.starts_with(&r.prefix))
            .max_by_key(|r| r.prefix.len())?;
        let status = repo.status.as_ref().ok();
        Some((repo, status.and_then(|s| s.mark(Path::new(path)))))
    }
}

/// checks everything once, then whatever changes, until told to stop
fn work(
    roots: &[String],
    allow_custom: bool,
    events: Sender<Msg>,
    inbox: Receiver<Msg>,
    send: impl Fn(Vec<Repo>) -> bool,
) {
    // watching first, so that nothing changed during the first check is missed
    let _watchers = watch(roots, events);
    let mut repos = discover(roots);
    check(&mut repos, allow_custom, |_| true);
    if !send(repos.clone()) {
        return;
    }
    while let Ok(first) = inbox.recv() {
        let mut changes = Changes::default();
        let began = Instant::now();
        let mut next = Ok(first);
        while let Ok(msg) = next {
            match msg {
                Msg::Event(event) => changes.add(event),
                Msg::Stop => return,
            }
            let left = LONGEST.saturating_sub(began.elapsed());
            next = inbox.recv_timeout(QUIET.min(left));
        }
        if changes.all {
            repos = discover(roots);
            check(&mut repos, allow_custom, |_| true);
        } else {
            let before = repos.len();
            repos.retain(|r| is_repo(Path::new(&r.path)));
            let dropped = before - repos.len();
            let new = merge(&mut repos, roots, &changes.folders);
            let mut dirty: HashSet<String> = changes
                .paths
                .iter()
                .filter_map(|p| owner(&repos, p))
                .map(|r| r.prefix.clone())
                .collect();
            dirty.extend(new);
            if dirty.is_empty() && dropped == 0 {
                continue;
            }
            check(&mut repos, allow_custom, |r| dirty.contains(&r.prefix));
        }
        if !send(repos.clone()) {
            return;
        }
    }
}

/// watches each root, or the whole of the repo it is inside
fn watch(roots: &[String], events: Sender<Msg>) -> Vec<RecommendedWatcher> {
    let tops: BTreeSet<PathBuf> = roots
        .iter()
        .map(|root| repo_above(Path::new(root)).unwrap_or_else(|| root.into()))
        .collect();
    let watch_one = |top: PathBuf| {
        let events = events.clone();
        let mut watcher =
            notify::recommended_watcher(move |mut event: notify::Result<notify::Event>| {
                if let Ok(event) = &mut event
                    && !event.need_rescan()
                {
                    let kind = event.kind;
                    event.paths.retain(|p| !noise(&fold(p), kind));
                    if event.paths.is_empty() {
                        return;
                    }
                }
                let _ = events.send(Msg::Event(event));
            })
            .ok()?;
        watcher.watch(&top, RecursiveMode::Recursive).ok()?;
        Some(watcher)
    };
    tops.into_iter().filter_map(watch_one).collect()
}

/// changes that mean nothing, many of which a check causes itself
fn noise(path: &str, kind: EventKind) -> bool {
    let written = path.split_once("\\.git\\").is_some_and(|(_, inside)| {
        inside.ends_with(".lock") || inside.split('\\').any(|p| p == "objects" || p == "lfs")
    });
    matches!(kind, EventKind::Access(_)) || written
}

/// the deepest repo a changed path belongs to
fn owner<'a>(repos: &'a [Repo], path: &str) -> Option<&'a Repo> {
    let depth = |r: &Repo| {
        let folders = [&r.prefix, &r.git_dir].into_iter();
        folders
            .filter(|f| path.starts_with(*f))
            .map(String::len)
            .max()
    };
    let found = repos.iter().filter_map(|r| Some((depth(r)?, r)));
    found.max_by_key(|f| f.0).map(|f| f.1)
}

/// every folder under the roots that holds a .git entry, plus a repo above a root
fn discover(roots: &[String]) -> Vec<Repo> {
    let mut found = BTreeSet::new();
    for root in roots {
        // a library folder may sit inside a repo
        found.extend(repo_above(Path::new(root)));
        walk(Path::new(root), &mut found);
    }
    let mut repos: Vec<Repo> = found.iter().map(|dir| Repo::new(dir)).collect();
    repos.sort_by(|a, b| a.prefix.cmp(&b.prefix));
    repos.dedup_by(|a, b| a.prefix == b.prefix);
    repos
}

/// adds the repos in new folders, and says which they are
fn merge(repos: &mut Vec<Repo>, roots: &[String], folders: &BTreeSet<PathBuf>) -> Vec<String> {
    let mut found = BTreeSet::new();
    let mut walked: Option<&PathBuf> = None;
    for dir in folders {
        // sorted, so what is inside a walked folder follows right after it
        if walked.is_some_and(|w| dir.starts_with(w)) {
            continue;
        }
        let inside = roots.iter().find_map(|root| dir.strip_prefix(root).ok());
        let skipped = |part: &std::ffi::OsStr| part == ".git" || skip_walk(&part.to_string_lossy());
        if inside.is_some_and(|rest| !rest.iter().any(skipped)) {
            walk(dir, &mut found);
            walked = Some(dir);
        }
    }
    let mut new = Vec::new();
    for repo in found.iter().map(|dir| Repo::new(dir)) {
        if !repos.iter().any(|r| r.prefix == repo.prefix) {
            new.push(repo.prefix.clone());
            repos.push(repo);
        }
    }
    repos.sort_by(|a, b| a.prefix.cmp(&b.prefix));
    new
}

fn walk(dir: &Path, found: &mut BTreeSet<PathBuf>) {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if is_repo(&dir) {
            found.insert(dir.clone());
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.eq_ignore_ascii_case(".git") || skip_walk(&name) {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if meta.is_dir() && !meta.is_symlink() {
                stack.push(entry.path());
            }
        }
    }
}

fn skip_walk(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "node_modules" | "__pycache__" | "target"
    )
}

/// runs git status in the wanted repos, a few at a time
fn check(repos: &mut [Repo], allow_custom: bool, wanted: impl Fn(&Repo) -> bool) {
    // held so that a worker just replaced can't add to the number running
    static CHECKING: Mutex<()> = Mutex::new(());
    let _one = CHECKING.lock();
    let todo = Mutex::new(repos.iter_mut().filter(|r| wanted(r)).collect::<Vec<_>>());
    thread::scope(|scope| {
        for _ in 0..AT_ONCE {
            scope.spawn(|| {
                loop {
                    // taken on its own line, so the lock is not held while git runs
                    let next = todo.lock().unwrap().pop();
                    let Some(repo) = next else {
                        break;
                    };
                    repo.status = repo::status(Path::new(&repo.path), allow_custom)
                        .map(Arc::new)
                        .map_err(|e| e.to_string());
                }
            });
        }
    });
}

fn repo_row(s: &State, repo: &Repo) -> El {
    let mut help = repo.path.clone();
    let mut label = repo.name.clone();
    let mut facts = Vec::new();
    let mut ignores = false;
    match &repo.status {
        Ok(status) => {
            let branch = status.branch.as_deref().unwrap_or("detached");
            label.push_str(&format!("  ({branch})"));
            if status.changed > 0 {
                facts.push(status.changed.to_string());
            }
            if let Some((ahead, behind)) = status.ahead_behind.filter(|ab| *ab != (0, 0)) {
                facts.push(format!("{ahead} ahead, {behind} behind"));
            }
            ignores = status.has_ignored();
        }
        Err(why) => {
            facts.push("Not checked".to_owned());
            help = format!("{help}\n{why}");
        }
    }
    let path = repo.path.clone();
    let open = button(format!("git-repo-{path}"), &label)
        .h(theme::ROW_H)
        .px(theme::GAP_TIGHT)
        .w(0.0)
        .grow(1.0)
        .justify_start()
        .help(help)
        .child(
            text(label.clone())
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .truncate_middle()
                .font(theme::LABEL)
                .color(theme::text()),
        )
        .children(
            facts
                .into_iter()
                .map(|f| text(f).font(theme::CAPTION).color(theme::text_dim())),
        )
        .on_press(move |s: &mut State| s.set_place(Place::Folder(path.clone())));
    let shown = s.settings.show_ignored.contains(&repo.path);
    let toggle = ignores.then(|| {
        let path = repo.path.clone();
        button(format!("git-ignored-{path}"), "Show ignored files")
            .role("checkbox")
            .checked(shown)
            .h(theme::ROW_H)
            .px(theme::GAP_TIGHT)
            .help("Show ignored files")
            .fill(if shown {
                theme::selected()
            } else {
                rune::Color::TRANSPARENT
            })
            .child(text("Ignored").font(theme::CAPTION).color(if shown {
                theme::text()
            } else {
                theme::text_dim()
            }))
            .on_press(move |s: &mut State| s.toggle_ignored(&path))
    });
    row().w_full().child(open).children(toggle)
}

pub fn sidebar(s: &State) -> Option<El> {
    if s.git.repos.is_empty() {
        return None;
    }
    let rows: Vec<El> = s.git.repos.iter().map(|repo| repo_row(s, repo)).collect();
    Some(
        col()
            .key("git-repos")
            .w_full()
            .child(
                row()
                    .w_full()
                    .px(theme::GAP_TIGHT)
                    .h(theme::SECTION_H)
                    .child(
                        text("Git repositories")
                            .font(theme::SECTION)
                            .color(theme::text_dim()),
                    ),
            )
            .child(
                col()
                    .key("git-repo-list")
                    .w_full()
                    .max_h(theme::LIST_MAX_H)
                    .shrink()
                    .scroll(rune::ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(col().w_full().children(rows)),
            ),
    )
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use notify::event::{CreateKind, DataChange};

    use super::*;

    #[test]
    fn finds_repos_and_checks_them() {
        let base = std::env::temp_dir().join(format!("yoink-git-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let repo = base.join("Proj");
        fs::create_dir_all(&repo).unwrap();
        let out = Command::new("git")
            .current_dir(&repo)
            .args(["init", "-q", "-b", "main"])
            .output()
            .unwrap();
        assert!(out.status.success());
        fs::write(repo.join("new.txt"), "new").unwrap();

        let root = base.to_string_lossy().into_owned();
        let mut repos = discover(std::slice::from_ref(&root));
        assert_eq!(repos.len(), 1);
        check(&mut repos, false, |_| true);
        let status = repos[0].status.as_ref().unwrap();
        assert_eq!(status.branch.as_deref(), Some("main"));
        assert_eq!(status.mark(&repo.join("new.txt")), Some(Change::New));

        let sub = repo.join("sub");
        fs::create_dir_all(sub.join(".git")).unwrap();
        let new = merge(&mut repos, &[root], &BTreeSet::from([sub.clone()]));
        assert_eq!(new, [repo::prefix(&sub)]);
        let owns = |path: &Path| owner(&repos, &fold(path)).map(|r| r.name.as_str());
        assert_eq!(owns(&repo.join("new.txt")), Some("Proj"));
        assert_eq!(owns(&sub.join("a.txt")), Some("sub"));
        assert_eq!(owns(&sub), Some("Proj"));
        assert_eq!(owns(&base.join("loose.txt")), None);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn notes_before_deleting_look_into_repos_below() {
        let base = std::env::temp_dir().join(format!("yoink-git-note-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        for name in ["Clean", "Dirty"] {
            fs::create_dir_all(base.join(name)).unwrap();
            let out = Command::new("git")
                .current_dir(base.join(name))
                .args(["init", "-q"])
                .output()
                .unwrap();
            assert!(out.status.success());
        }
        let new = base.join("Dirty").join("a.png");
        fs::write(&new, "x").unwrap();
        let ignored = base.join("Clean").join(".git").join("info").join("exclude");
        fs::write(&ignored, "old.png\n").unwrap();
        let old = base.join("Clean").join("old.png");
        fs::write(&old, "x").unwrap();
        let mut repos = discover(&[base.to_string_lossy().into_owned()]);
        check(&mut repos, false, |_| true);
        let git = Git {
            repos,
            ..Git::default()
        };
        let note = |path: &Path, folder| git.delete_note(&path.to_string_lossy(), folder);
        assert!(note(&new, false).unwrap().contains("no committed copy"));
        assert!(note(&old, false).unwrap().contains("ignores"));
        assert!(note(&base.join("Dirty"), true).is_some());
        assert!(note(&base, true).is_some());
        assert!(note(&base.join("Clean"), true).is_none());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_library_folder_that_git_ignores_is_still_listed() {
        let base = std::env::temp_dir().join(format!("yoink-git-root-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let ignored = base.join("target").join("a.png");
        fs::create_dir_all(ignored.parent().unwrap()).unwrap();
        fs::write(&ignored, "x").unwrap();
        fs::write(base.join(".gitignore"), "target/\n").unwrap();
        let out = Command::new("git")
            .current_dir(&base)
            .args(["init", "-q"])
            .output()
            .unwrap();
        assert!(out.status.success());
        for (root, hidden) in [(base.clone(), true), (base.join("target"), false)] {
            let roots = vec![root.to_string_lossy().into_owned()];
            let mut repos = discover(&roots);
            check(&mut repos, false, |_| true);
            let mut git = Git {
                repos,
                watching: Some((roots, Vec::new(), false)),
                ..Git::default()
            };
            git.rehide(&[]);
            assert_eq!(git.hidden.contains(&fold(&ignored)), hidden);
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn the_window_leaves_ignored_files_out_and_offers_downloads() {
        use crate::tests::{click, runtime, settle, wait};
        let listed = |s: &State, name: &str| s.hits.iter().any(|f| f.name() == name);

        let base = std::env::temp_dir().join(format!("yoink-git-ui-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let proj = base.join("Proj");
        fs::create_dir_all(proj.join("Saved")).unwrap();
        let out = Command::new("git")
            .current_dir(&proj)
            .args(["init", "-q", "-b", "main"])
            .output()
            .unwrap();
        assert!(out.status.success());
        fs::write(proj.join(".gitignore"), "Saved/\n").unwrap();
        fs::write(proj.join("Saved").join("old.png"), "x").unwrap();
        fs::write(
            proj.join("rock.fbx"),
            "version https://git-lfs.github.com/spec/v1\noid sha256:abc\nsize 600000000\n",
        )
        .unwrap();

        let mut state = State::default();
        state.open(base.join("data"), Arc::new(|| {}));
        let mut rt = runtime(state);
        wait(&mut rt, "load", |s| s.loaded);
        rt.update(|s, _| s.add_folders(vec![proj.clone()]));
        wait(&mut rt, "check", |s| {
            listed(s, "rock.fbx") && !s.git.repos.is_empty() && !listed(s, "old.png")
        });
        rt.click_by_role("checkbox", "Show ignored files");
        wait(&mut rt, "ignored files", |s| listed(s, "old.png"));

        click(&mut rt, "rock.fbx");
        settle(&mut rt);
        assert!(rt.find("download").is_some());
        click(&mut rt, "old.png");
        settle(&mut rt);
        assert!(rt.find("download").is_none());
        drop(rt);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_check_does_not_set_off_the_next() {
        let written = EventKind::Modify(ModifyKind::Data(DataChange::Any));
        let made = EventKind::Create(CreateKind::Any);
        for path in [
            "c:\\a\\.git\\index.lock",
            "c:\\a\\.git\\objects\\ab\\cd",
            "c:\\a\\.git\\lfs\\tmp\\x",
            "c:\\a\\.git\\modules\\b\\lfs\\tmp",
        ] {
            assert!(noise(path, made), "{path}");
        }
        assert!(!noise("c:\\a\\.git", made));
        for path in [
            "c:\\a\\.git\\index",
            "c:\\a\\cargo.lock",
            "c:\\a\\objects\\x.png",
        ] {
            assert!(!noise(path, written), "{path}");
        }
    }
}
