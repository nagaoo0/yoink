//! what git knows about files, asked of the installed git program

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{MAIN_SEPARATOR, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use crate::lfs::stand_in;

/// longest include list per call, far below the 32k command line limit on windows
const LIST_MAX: usize = 8000;

#[derive(Debug, Clone, Copy, PartialEq)]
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

#[derive(Debug, PartialEq)]
pub enum Problem {
    NotInstalled,
    /// the repo's own config names a program, this is the setting
    NotTrusted(String),
    Failed(String),
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Problem::NotInstalled => f.write_str("git is not installed"),
            Problem::NotTrusted(key) => write!(f, "this repo's config runs a program: {key}"),
            Problem::Failed(message) => f.write_str(message),
        }
    }
}

#[derive(Debug)]
pub struct Status {
    /// none when the head is detached
    pub branch: Option<String>,
    pub ahead_behind: Option<(u32, u32)>,
    /// entries git lists as changed, deleted ones included
    pub changed: usize,
    /// lowercase with backslashes, like the paths below
    root: String,
    marks: HashMap<String, Change>,
    ignored: HashSet<String>,
}

impl Status {
    pub fn has_ignored(&self) -> bool {
        !self.ignored.is_empty()
    }

    /// the mark for a full path, if any
    pub fn mark(&self, path: &Path) -> Option<Change> {
        let full = format!("{}\\", fold(path));
        let found = self
            .covering(&full)
            .find_map(|key| self.marks.get(key))
            .or_else(|| {
                self.marks
                    .get(full.strip_prefix(&self.root)?.trim_end_matches('\\'))
            });
        found.copied()
    }

    /// true when the path or a folder above it is ignored
    pub fn is_ignored(&self, path: &Path) -> bool {
        let full = fold(path);
        self.ignores(&full) || self.ignores(&format!("{full}\\"))
    }

    /// the same for a file's lowercase path with backslashes, without allocating
    fn ignores(&self, path: &str) -> bool {
        let rest = path.strip_prefix(&self.root);
        self.covering(path)
            .chain(rest)
            .any(|key| self.ignored.contains(key))
    }

    /// every folder on the way to a path, as the entries name them
    fn covering<'a>(&self, path: &'a str) -> impl Iterator<Item = &'a str> {
        let rest = path.strip_prefix(&self.root).unwrap_or_default();
        rest.match_indices('\\').map(|(i, _)| &rest[..=i])
    }
}

/// which files git ignores, in the repos that leave them out
#[derive(Default)]
pub struct Hidden(Vec<(String, Option<Arc<Status>>)>);

impl Hidden {
    /// takes every repo as its `prefix`, with its status if ignored files are left out
    pub fn new(mut repos: Vec<(String, Option<Arc<Status>>)>) -> Hidden {
        if repos
            .iter()
            .all(|(_, s)| s.as_ref().is_none_or(|s| s.ignored.is_empty()))
        {
            repos.clear();
        }
        // deepest first
        repos.sort_by_key(|(root, _)| std::cmp::Reverse(root.len()));
        Hidden(repos)
    }

    /// takes a lowercase path with backslashes; the deepest repo around it decides
    pub fn contains(&self, path: &str) -> bool {
        let repo = self.0.iter().find(|(root, _)| path.starts_with(root));
        repo.and_then(|(_, status)| status.as_ref())
            .is_some_and(|status| status.ignores(path))
    }
}

/// equal when the same files are hidden
impl PartialEq for Hidden {
    fn eq(&self, other: &Hidden) -> bool {
        let key = |(root, s): &(String, Option<Arc<Status>>)| {
            (root.clone(), s.as_ref().map(|s| s.ignored.clone()))
        };
        self.0.len() == other.0.len() && self.0.iter().map(key).eq(other.0.iter().map(key))
    }
}

/// true for a repo, submodule or worktree root
pub fn is_repo(dir: &Path) -> bool {
    dir.join(".git").exists()
}

/// the nearest repo at or above a folder
pub fn repo_above(dir: &Path) -> Option<PathBuf> {
    dir.ancestors().find(|d| is_repo(d)).map(Path::to_path_buf)
}

/// branch and file marks, without writing to the repo
pub fn status(repo: &Path, allow_custom: bool) -> Result<Status, Problem> {
    if !allow_custom {
        check_trust(repo, names_program)?;
    }
    let text = run(git(repo)
        // a partial clone must not go online for this, older versions only know the second
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "none")
        .args(["status", "--porcelain=v2", "--branch", "--ignored"])
        .args(["--ignore-submodules=all", "-z"]))?;
    Ok(parse(repo, &text))
}

/// fetches the real content of these lfs files
pub fn download(repo: &Path, files: &[PathBuf], allow_custom: bool) -> Result<(), String> {
    // pull runs the filters too, and whatever the connection needs
    let risky = |key: &str, value: &str| names_program(key, value) || connects_with(key, value);
    if !allow_custom {
        check_trust(repo, risky).map_err(|e| e.to_string())?;
    }
    let mut lists: Vec<String> = Vec::new();
    for file in files {
        let next = pattern(repo, file)?;
        match lists.last_mut() {
            Some(list) if list.len() + next.len() < LIST_MAX => {
                list.push(',');
                list.push_str(&next);
            }
            _ => lists.push(next),
        }
    }
    for list in &lists {
        run(git(repo).args(["lfs", "pull", "--include", list, "--exclude", ""]))
            .map_err(|e| e.to_string())?;
    }
    // git lfs reports success even when a pattern matched nothing
    match files.iter().find(|f| is_pointer(f)) {
        Some(file) => Err(format!("git lfs did not download {}", file.display())),
        None => Ok(()),
    }
}

/// `download` for files of any repos, the ones already there are skipped
pub fn download_all(files: &[PathBuf], allow_custom: bool) -> Result<(), String> {
    let mut repos: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    for file in files.iter().filter(|f| is_pointer(f)) {
        let Some(repo) = file.parent().and_then(repo_above) else {
            return Err(format!("{} is not inside a git repository", file.display()));
        };
        repos.entry(repo).or_default().push(file.clone());
    }
    repos
        .iter()
        .try_for_each(|(repo, files)| download(repo, files, allow_custom))
}

fn is_pointer(file: &Path) -> bool {
    file.metadata()
        .is_ok_and(|m| stand_in(file, m.len()).is_some())
}

/// those of these files in the repo that no git lfs rule covers
pub fn not_lfs(repo: &Path, files: &[PathBuf]) -> Result<Vec<PathBuf>, Problem> {
    let text = run(git(repo)
        .args(["check-attr", "-z", "filter", "--"])
        .args(files))?;
    // path, attribute, value
    let fields: Vec<&str> = text.split('\0').collect();
    Ok(fields
        .as_chunks::<3>()
        .0
        .iter()
        .filter(|c| c[2] != "lfs")
        .map(|c| PathBuf::from(c[0]))
        .collect())
}

/// an include pattern that matches one file, anchored at the repo root
fn pattern(repo: &Path, file: &Path) -> Result<String, String> {
    let rest = file.strip_prefix(repo).ok().and_then(Path::to_str);
    let Some(rest) = rest else {
        return Err(format!("{} is not a file in this repo", file.display()));
    };
    let mut pattern = String::from("/");
    for c in rest.replace(MAIN_SEPARATOR, "/").chars() {
        match c {
            // a comma always splits the list, so match it by the range from + to -
            ',' => pattern.push_str("[+--]"),
            // not ! or #: git lfs reads "\!" as a path separator
            '\\' | '[' | ']' | '*' | '?' => pattern.extend(['\\', c]),
            _ => pattern.push(c),
        }
    }
    Ok(pattern)
}

fn git(repo: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(repo)
        .args(["--no-optional-locks", "-c", "core.fsmonitor=false"])
        // git lfs pull would run the hooks a repo brings along
        .args(["-c", "core.hooksPath=/dev/null"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null());
    // no console window flashing up
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
    command
}

fn run(command: &mut Command) -> Result<String, Problem> {
    let output = command.output().map_err(|e| match e.kind() {
        ErrorKind::NotFound => Problem::NotInstalled,
        _ => Problem::Failed(e.to_string()),
    })?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr);
        return Err(Problem::Failed(message.trim().to_owned()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// reads the repo's config, which runs nothing, and refuses one that names programs
fn check_trust(repo: &Path, risky: impl Fn(&str, &str) -> bool) -> Result<(), Problem> {
    let text = run(git(repo).args(["config", "--list", "--show-scope", "--includes", "-z"]))?;
    let mut fields = text.split('\0');
    while let (Some(scope), Some(setting)) = (fields.next(), fields.next()) {
        // a key without a value means true
        let (key, value) = setting.split_once('\n').unwrap_or((setting, "true"));
        if matches!(scope, "local" | "worktree") && risky(key, value) {
            return Err(Problem::NotTrusted(key.to_owned()));
        }
    }
    Ok(())
}

/// git already prints section and variable names in lowercase
fn names_program(key: &str, value: &str) -> bool {
    if key == "core.fsmonitor" {
        let booleans = ["true", "false", "yes", "no", "on", "off", "1", "0", ""];
        return !booleans.contains(&value.to_ascii_lowercase().as_str());
    }
    let Some((section, name)) = key.rsplit_once('.') else {
        return false;
    };
    if section.starts_with("lfs.extension.") {
        return matches!(name, "clean" | "smudge");
    }
    let normal: &[&str] = match name {
        "clean" => &["git-lfs clean -- %f"],
        "smudge" => &["git-lfs smudge -- %f", "git-lfs smudge --skip -- %f"],
        "process" => &["git-lfs filter-process", "git-lfs filter-process --skip"],
        _ => return false,
    };
    section.starts_with("filter.") && !normal.contains(&value)
}

/// settings that name a program a download could start
fn connects_with(key: &str, value: &str) -> bool {
    let program = matches!(key, "core.sshcommand" | "core.askpass" | "core.gitproxy")
        // stands in for git lfs where that is not installed
        || key.starts_with("alias.lfs")
        || (key.starts_with("credential.") && key.ends_with(".helper"))
        || (key.starts_with("lfs.customtransfer.") && key.ends_with(".path"));
    program && !value.is_empty()
}

/// lowercase with backslashes, for comparing paths
pub fn fold(path: &Path) -> String {
    path.to_string_lossy().replace('/', "\\").to_lowercase()
}

/// a folder as `fold` writes it, ending in a backslash
pub fn prefix(folder: &Path) -> String {
    format!("{}\\", fold(folder).trim_end_matches('\\'))
}

fn parse(repo: &Path, text: &str) -> Status {
    let mut status = Status {
        branch: None,
        ahead_behind: None,
        changed: 0,
        root: prefix(repo),
        marks: HashMap::new(),
        ignored: HashSet::new(),
    };
    let mut records = text.split('\0');
    while let Some(record) = records.next() {
        let Some((kind, rest)) = record.split_once(' ') else {
            continue;
        };
        // how many fields sit between the kind and the path
        let skip = match kind {
            "1" => 7,
            "2" => 8,
            "u" => 9,
            "?" => 0,
            "!" => {
                status.ignored.insert(fold(Path::new(rest)));
                continue;
            }
            "#" => {
                if let Some(head) = rest.strip_prefix("branch.head ") {
                    status.branch = (head != "(detached)").then(|| head.to_owned());
                } else if let Some(counts) = rest.strip_prefix("branch.ab ") {
                    status.ahead_behind = counts.split_once(' ').and_then(|(a, b)| {
                        let ahead = a.strip_prefix('+')?.parse().ok()?;
                        Some((ahead, b.strip_prefix('-')?.parse().ok()?))
                    });
                }
                continue;
            }
            _ => continue,
        };
        // a rename is followed by the old path, which we don't need
        if kind == "2" {
            records.next();
        }
        let Some(path) = rest.splitn(skip + 1, ' ').nth(skip) else {
            continue;
        };
        status.changed += 1;
        let codes = rest.split(' ').next().unwrap_or_default();
        let mark = match kind {
            "u" => Change::Conflicted,
            "?" => Change::New,
            // gone from disk, nothing to mark
            _ if codes.contains('D') => continue,
            _ if codes.contains('A') => Change::New,
            _ => Change::Modified,
        };
        status.marks.insert(fold(Path::new(path)), mark);
    }
    status
}
