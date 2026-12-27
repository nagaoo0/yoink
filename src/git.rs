//! git repositories inside the library: finding them, their branch and which files changed

use std::collections::HashMap;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use rune::{El, Waker, col, row, text};

use crate::state::{Place, State};
use crate::theme;
use crate::widgets::button;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Change {
    Modified,
    New,
    Conflicted,
}

impl Change {
    pub fn words(self) -> &'static str {
        match self {
            Change::Modified => "Changed",
            Change::New => "New",
            Change::Conflicted => "Conflicted",
        }
    }
}

#[derive(Clone)]
pub struct Repo {
    pub path: String,
    pub name: String,
    pub branch: String,
    pub changed: usize,
    pub checked: bool,
    pub message: Option<String>,
    /// lowercase file paths below this repo and what git says about them
    pub files: HashMap<String, Change>,
}

struct Message {
    repos: Vec<Repo>,
}

#[derive(Default)]
pub struct Git {
    pub repos: Vec<Repo>,
    roots: Vec<String>,
    rx: Option<Receiver<Message>>,
    tx: Option<Sender<Message>>,
    waker: Option<Waker>,
    started: bool,
    refreshing: bool,
    allow_custom: bool,
}

impl Git {
    pub fn set_waker(&mut self, waker: Waker) {
        self.waker = Some(waker);
    }

    pub fn sync(&mut self, roots: &[String], allow_custom: bool) {
        if roots == self.roots.as_slice() && self.started && allow_custom == self.allow_custom {
            return;
        }
        self.allow_custom = allow_custom;
        self.roots = roots.to_vec();
        self.started = true;
        self.refreshing = false;
        let (tx, rx) = mpsc::channel();
        self.tx = Some(tx.clone());
        self.rx = Some(rx);
        let roots = roots.to_vec();
        let waker = self.waker.clone();
        thread::spawn(move || {
            let repos = discover(&roots);
            let repos = add_status_with(repos, allow_custom);
            let _ = tx.send(Message { repos });
            if let Some(waker) = waker {
                waker();
            }
        });
    }

    pub fn refresh(&mut self) {
        // updates can arrive far faster than git status runs; one check at a time is enough
        if self.refreshing {
            return;
        }
        if let Some(tx) = &self.tx {
            self.refreshing = true;
            let roots = self.roots.clone();
            let tx = tx.clone();
            let waker = self.waker.clone();
            let allow_custom = self.allow_custom;
            thread::spawn(move || {
                let repos = add_status_with(discover(&roots), allow_custom);
                let _ = tx.send(Message { repos });
                if let Some(waker) = waker {
                    waker();
                }
            });
        }
    }

    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        if let Some(rx) = &self.rx {
            while let Ok(msg) = rx.try_recv() {
                self.repos = msg.repos;
                self.refreshing = false;
                changed = true;
            }
        }
        changed
    }

    pub fn change_for(&self, path: &str) -> Option<Change> {
        self.info(path).and_then(|(_, change)| change)
    }

    /// the repo a path is in, and what git says about the file
    pub fn info(&self, path: &str) -> Option<(&Repo, Option<Change>)> {
        let lower = path.replace('/', "\\").to_lowercase();
        let repo = self
            .repos
            .iter()
            .filter(|r| lower.starts_with(&prefix(&r.path)))
            .max_by_key(|r| r.path.len())?;
        let change = repo.files.get(&lower).copied();
        Some((repo, change))
    }
}

fn prefix(path: &str) -> String {
    format!("{}\\", path.trim_end_matches('\\').to_lowercase())
}

fn read_branch(repo: &Path) -> String {
    let dotgit = repo.join(".git");
    let gitdir: PathBuf = if dotgit.is_dir() {
        dotgit
    } else {
        let Ok(text) = fs::read_to_string(&dotgit) else {
            return "unknown".into();
        };
        let Some(rest) = text.trim().strip_prefix("gitdir:") else {
            return "unknown".into();
        };
        let dir = PathBuf::from(rest.trim());
        if dir.is_absolute() {
            dir
        } else {
            repo.join(dir)
        }
    };
    let Ok(head) = fs::read_to_string(gitdir.join("HEAD")) else {
        return "unknown".into();
    };
    let head = head.trim();
    if let Some(branch) = head.strip_prefix("ref: refs/heads/") {
        branch.to_owned()
    } else if head.len() >= 8 && head.chars().all(|c| c.is_ascii_hexdigit()) {
        format!("detached at {}", &head[..7])
    } else {
        "unknown".into()
    }
}

/// every folder under the roots that holds a .git entry, plus a repo above a root
pub fn discover(roots: &[String]) -> Vec<Repo> {
    let mut found: Vec<Repo> = Vec::new();
    let mut seen: HashMap<String, bool> = HashMap::new();
    let mut add = |dir: &Path| {
        let text = dir.to_string_lossy().replace('/', "\\");
        let key = text.to_lowercase();
        if seen.contains_key(&key) {
            return;
        }
        let name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| text.clone());
        let branch = read_branch(dir);
        seen.insert(key, true);
        found.push(Repo {
            path: text,
            name,
            branch,
            changed: 0,
            checked: false,
            message: None,
            files: HashMap::new(),
        });
    };
    for root in roots {
        let root_path = PathBuf::from(root);
        // a library folder may sit inside a repo
        for ancestor in root_path.ancestors().skip(1) {
            if ancestor.join(".git").exists() {
                add(ancestor);
                break;
            }
        }
        let mut stack = vec![root_path];
        while let Some(dir) = stack.pop() {
            if dir.join(".git").exists() {
                add(&dir);
            }
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.eq_ignore_ascii_case(".git") || crate::git::skip_walk(&name) {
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
    found.sort_by_key(|a| a.path.to_lowercase());
    found
}

fn skip_walk(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "node_modules" | "__pycache__" | "target"
    )
}

/// runs git status in each repo; a configuration that would run another program is refused
fn add_status_with(mut repos: Vec<Repo>, allow_custom: bool) -> Vec<Repo> {
    for repo in &mut repos {
        match status(repo, allow_custom) {
            Ok((files, changed)) => {
                repo.files = files;
                repo.changed = changed;
                repo.checked = true;
            }
            Err(e) => {
                repo.message = Some(e);
                repo.checked = false;
            }
        }
    }
    repos
}

fn git_exe() -> String {
    "git".into()
}

/// git is a console program: without this every call opens a terminal window
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn status(repo: &mut Repo, allow_custom: bool) -> Result<(HashMap<String, Change>, usize), String> {
    let dir = Path::new(&repo.path);
    // config that could run a program during status
    let out = Command::new(git_exe())
        .current_dir(dir)
        .args(["config", "--local", "--name-only", "--list", "--includes"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Could not run git: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    let config = String::from_utf8_lossy(&out.stdout);
    for key in config.lines() {
        let low = key.to_ascii_lowercase();
        let risky = (low.starts_with("filter.") && !low.ends_with(".lfs"))
            || low.starts_with("diff.")
            || low.contains("fsmonitor")
            || low.starts_with("credential.")
            || low.starts_with("core.hookspath");
        if !allow_custom
            && risky
            && low != "filter.lfs.clean"
            && low != "filter.lfs.smudge"
            && low != "filter.lfs.process"
        {
            return Err(format!(
                "Not checked: this repo's git settings name a program ({key})"
            ));
        }
    }
    let out = Command::new(git_exe())
        .current_dir(dir)
        .args([
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "status",
            "--porcelain=v2",
            "--branch",
            "--ignored",
            "--ignore-submodules=all",
            "-z",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Could not run git: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    let mut files: HashMap<String, Change> = HashMap::new();
    let mut changed = 0usize;
    let root = dir.to_string_lossy().replace('/', "\\");
    for record in String::from_utf8_lossy(&out.stdout).split('\0') {
        if let Some(branch) = record.strip_prefix("# branch.head ") {
            if branch != "(detached)" {
                repo.branch = branch.to_owned();
            }
            continue;
        }
        if record.is_empty() || record.starts_with('#') || record.starts_with('!') {
            continue;
        }
        let (change, path) = if let Some(rest) = record.strip_prefix("1 ") {
            let mut parts = rest.splitn(8, ' ');
            let xy = parts.next().unwrap_or("").to_owned();
            let path = parts.nth(6).unwrap_or("").to_owned();
            let code = xy.chars().next().unwrap_or('.');
            let change = match code {
                'U' => Change::Conflicted,
                '.' => Change::Modified,
                _ => Change::Modified,
            };
            (change, path)
        } else if let Some(rest) = record.strip_prefix("2 ") {
            let mut parts = rest.splitn(9, ' ');
            let xy = parts.next().unwrap_or("").to_owned();
            let path = parts.nth(7).unwrap_or("").to_owned();
            let code = xy.chars().next().unwrap_or('.');
            (
                if code == 'U' {
                    Change::Conflicted
                } else {
                    Change::Modified
                },
                path,
            )
        } else if let Some(rest) = record.strip_prefix("u ") {
            let path = rest.splitn(10, ' ').nth(9).unwrap_or("").to_owned();
            (Change::Conflicted, path)
        } else if let Some(rest) = record.strip_prefix("? ") {
            (Change::New, rest.to_owned())
        } else {
            continue;
        };
        let full = format!("{root}\\{}", path.replace('/', "\\")).to_lowercase();
        files.insert(full, change);
        changed += 1;
    }
    Ok((files, changed))
}

pub fn sidebar(s: &State) -> Option<El> {
    if s.git.repos.is_empty() {
        return None;
    }
    let rows: Vec<El> = s
        .git
        .repos
        .iter()
        .map(|repo| {
            let mut label = format!("{}  ({})", repo.name, repo.branch);
            if repo.checked && repo.changed > 0 {
                label.push_str(&format!("  {}", repo.changed));
            }
            let path = repo.path.clone();
            button(format!("git-repo-{}", repo.path), &label)
                .h(theme::ROW_H)
                .px(theme::GAP_TIGHT)
                .w_full()
                .font(theme::LABEL)
                .color(theme::text())
                .truncate_middle()
                .help_when_truncated(repo.path.clone())
                .on_press(move |s: &mut State| s.set_place(Place::Folder(path.clone())))
        })
        .collect();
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
    use super::*;

    #[test]
    fn finds_repos_their_branch_and_changed_files() {
        let base = std::env::temp_dir().join(format!("yoink-git-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let repo = base.join("Proj");
        fs::create_dir_all(&repo).unwrap();
        let run = |args: &[&str]| {
            let out = Command::new("git")
                .current_dir(&repo)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test"]);
        fs::write(repo.join("a.txt"), "one").unwrap();
        run(&["add", "a.txt"]);
        run(&["commit", "-q", "-m", "first"]);
        fs::write(repo.join("a.txt"), "two").unwrap();
        fs::write(repo.join("new.txt"), "new").unwrap();

        let root = base.to_string_lossy().into_owned();
        let repos = discover(&[root]);
        assert_eq!(repos.len(), 1);
        assert_eq!(repos[0].branch, "main");
        let repos = add_status_with(repos, false);
        assert!(repos[0].checked, "{:?}", repos[0].message);
        assert_eq!(repos[0].changed, 2);
        let a = repo
            .join("a.txt")
            .to_string_lossy()
            .replace('/', "\\")
            .to_lowercase();
        let new = repo
            .join("new.txt")
            .to_string_lossy()
            .replace('/', "\\")
            .to_lowercase();
        assert_eq!(repos[0].files.get(&a), Some(&Change::Modified));
        assert_eq!(repos[0].files.get(&new), Some(&Change::New));
        let _ = fs::remove_dir_all(&base);
    }
}
