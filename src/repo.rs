//! what git knows about files, asked of the installed git program

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{ErrorKind, Read};
use std::path::{MAIN_SEPARATOR, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::lfs::stand_in;

/// longest include list per call, far below the 32k command line limit on windows
const LIST_MAX: usize = 8000;
/// how long a look at the lfs rules may take after a copy
const RULES_TIME: Duration = Duration::from_secs(10);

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

impl From<std::io::Error> for Problem {
    fn from(e: std::io::Error) -> Problem {
        match e.kind() {
            ErrorKind::NotFound => Problem::NotInstalled,
            _ => Problem::Failed(e.to_string()),
        }
    }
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
    /// sorted, so that what is inside a folder sits together
    marks: BTreeMap<String, Change>,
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

    /// true when something in a folder is new or changed
    pub fn marks_in(&self, folder: &Path) -> bool {
        let folder = prefix(folder);
        // the whole repo when the folder is at or above its root
        let inside = folder.strip_prefix(&self.root).unwrap_or_default();
        let next = self.marks.range(inside.to_owned()..).next();
        next.is_some_and(|(path, _)| path.starts_with(inside))
            || self.mark(folder.as_ref()).is_some()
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
    let covered = lfs_rules(repo, files, Instant::now() + RULES_TIME)?;
    let bare = files.iter().zip(covered).filter(|(_, lfs)| !lfs);
    Ok(bare.map(|(file, _)| file.clone()).collect())
}

/// for each path in the repo whether a git lfs rule covers it, the files need not exist
fn lfs_rules(repo: &Path, files: &[PathBuf], until: Instant) -> Result<Vec<bool>, Problem> {
    let mut covered = Vec::new();
    // in parts, for the command line limit on windows
    for files in files.chunks(50) {
        let inside = files.iter().map(|f| f.strip_prefix(repo).unwrap_or(f));
        let mut command = git(repo);
        command
            .args(["check-attr", "-z", "filter", "--"])
            .args(inside);
        let text = run_until(&mut command, until)?;
        // path, attribute, value
        let fields: Vec<&str> = text.split('\0').collect();
        covered.extend(fields.as_chunks::<3>().0.iter().map(|c| c[2] == "lfs"));
    }
    Ok(covered)
}

/// the nearest repo around the folder of each path, asking the disk once per folder
#[derive(Default)]
struct Nearest(HashMap<PathBuf, Option<PathBuf>>);

impl Nearest {
    fn get(&mut self, path: &Path) -> Option<PathBuf> {
        let dir = path.parent()?;
        let known = self.0.entry(dir.to_owned());
        known.or_insert_with(|| repo_above(dir)).clone()
    }
}

/// a path and where it goes
pub type Move = (PathBuf, PathBuf);

/// what these moves of files or folders mean for git. `files` are the single files they move,
/// their lfs rules are looked up until the time is over
pub fn move_warnings(moves: &[Move], files: &[Move], limit: Duration) -> Vec<String> {
    let until = Instant::now() + limit;
    let mut nearest = Nearest::default();
    let mut across: BTreeMap<_, usize> = BTreeMap::new();
    for (from, to) in moves {
        let repos = (nearest.get(from), nearest.get(to));
        if repos.0 != repos.1 {
            *across.entry(repos).or_default() += 1;
        }
    }
    let mut warnings: Vec<String> = across
        .into_iter()
        .map(|((old, new), n)| {
            let moves = if n == 1 {
                "1 move goes".to_owned()
            } else {
                format!("{n} moves go")
            };
            match (old, new) {
                (Some(old), Some(new)) => format!(
                    "{moves} from the git repo {} to {}, the history stays behind",
                    name(&old),
                    name(&new)
                ),
                (Some(old), None) => format!(
                    "{moves} out of the git repo {}, which will list the files as deleted",
                    name(&old)
                ),
                (_, new) => format!(
                    "{moves} into the git repo {}, which will list the files as new",
                    new.as_deref().map(name).unwrap_or_default()
                ),
            }
        })
        .collect();

    let mut within: BTreeMap<_, (Vec<PathBuf>, Vec<PathBuf>)> = BTreeMap::new();
    for (from, to) in files {
        let (Some(old), Some(new)) = (nearest.get(from), nearest.get(to)) else {
            continue;
        };
        // a folder that moves takes the repo or the rules inside it along
        let moved = moves.iter().find(|(moved, _)| from.starts_with(moved));
        let brings_rules = moved.is_some_and(|(moved, _)| {
            let folders = from.ancestors().skip(1);
            folders
                .take_while(|dir| dir.starts_with(moved))
                .any(|dir| is_repo(dir) || dir.join(".gitattributes").exists())
        });
        if !brings_rules {
            let (before, after) = within.entry((old, new)).or_default();
            before.push(from.clone());
            after.push(to.clone());
        }
    }
    for ((old, new), (from, to)) in within {
        let rules = lfs_rules(&old, &from, until)
            .and_then(|before| Ok((before, lfs_rules(&new, &to, until)?)));
        match rules {
            Ok((before, after)) => {
                let lost = before.iter().zip(after).filter(|(b, a)| **b && !a).count();
                if lost > 0 {
                    warnings.push(format!(
                        "{lost} of {} checked files lose their Git LFS rule in {}, so git would store them whole",
                        from.len(),
                        name(&new)
                    ));
                }
            }
            Err(e) => warnings.push(format!("the Git LFS rules could not be checked: {e}")),
        }
    }
    warnings
}

fn name(repo: &Path) -> String {
    let name = repo.file_name().unwrap_or(repo.as_os_str());
    name.to_string_lossy().into_owned()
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
        // a partial clone would fetch what it lacks, with a program the repo can name.
        // older versions only know the second. git lfs has its own ways to download
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "none")
        .stdin(Stdio::null());
    #[cfg(windows)]
    no_window(&mut command);
    command
}

/// no console window flashing up
#[cfg(windows)]
fn no_window(command: &mut Command) {
    std::os::windows::process::CommandExt::creation_flags(command, 0x0800_0000);
}

fn run(command: &mut Command) -> Result<String, Problem> {
    let output = command.output()?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr);
        return Err(Problem::Failed(message.trim().to_owned()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// the same, but stops the program when the time is up
fn run_until(command: &mut Command, until: Instant) -> Result<String, Problem> {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // read both meanwhile, a full pipe would hold the program up
    let out = read_all(child.stdout.take().unwrap());
    let errors = read_all(child.stderr.take().unwrap());
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= until {
            stop(&mut child);
            return Err(Problem::Failed("git took too long".to_owned()));
        }
        thread::sleep(Duration::from_millis(5));
    };
    if !status.success() {
        return Err(Problem::Failed(errors.join().unwrap()?.trim().to_owned()));
    }
    Ok(out.join().unwrap()?)
}

fn read_all(mut pipe: impl Read + Send + 'static) -> JoinHandle<std::io::Result<String>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        pipe.read_to_end(&mut bytes)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    })
}

fn stop(child: &mut Child) {
    // git.exe on the path only starts the real one, so end what it started too
    #[cfg(windows)]
    {
        let mut kill = Command::new("taskkill");
        kill.args(["/T", "/F", "/PID", &child.id().to_string()]);
        no_window(&mut kill);
        let _ = kill.output();
    }
    let _ = child.kill();
    let _ = child.wait();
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
        marks: BTreeMap::new(),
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

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::{env, fs, process};

    #[test]
    fn a_program_that_takes_too_long_is_stopped_with_what_it_started() {
        let root = env::temp_dir().join(format!("yoink-stop-{}", process::id()));
        fs::create_dir_all(&root).unwrap();
        let mut slow = Command::new("cmd");
        slow.args(["/C", "ping", "-n", "60", "127.0.0.1"])
            .current_dir(&root);
        let until = Instant::now() + Duration::from_secs(2);
        let stopped = Problem::Failed("git took too long".to_owned());
        assert_eq!(run_until(&mut slow, until), Err(stopped));
        // windows keeps the folder while a program still runs in it
        let gone = (0..50).any(|_| {
            thread::sleep(Duration::from_millis(200));
            fs::remove_dir_all(&root).is_ok()
        });
        assert!(gone);
    }
}
