use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::io::ErrorKind;
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use notify::event::{EventKind, ModifyKind, RenameMode};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};

use crate::classes::{self, Classes};
use crate::library::{File, Library, Query, Sort, prefix};
use crate::marks::{Give, Marks};
use crate::origins::{Origin, Records};
use crate::packed;
use crate::pairs::{self, Recent};
use crate::scan::{self, Scan};
use crate::store::{Changes, Store};
use crate::team::{self, Team, TeamFolder};
use crate::unreal;

const BATCH: Duration = Duration::from_millis(200);
/// a batch waits this many times as long as the last one took. with a million files each
/// one is seconds of work, and another program may save files all day
const REST: u32 = 8;
const LONGEST_REST: Duration = Duration::from_secs(5);
/// how often the roots are looked at, to notice one going away or coming back
const RECHECK: Duration = Duration::from_secs(2);
/// how long quitting waits for the worker before leaving it to the OS
const STOP_WAIT: Duration = Duration::from_secs(3);
/// how long a move, undo, copy or queueing may take before its caller gives up
pub const LONG_JOB: Duration = Duration::from_secs(600);

pub enum Update {
    Library(Arc<Library>),
    /// folder being scanned, None when idle
    Scanning(Option<String>),
    Error(String),
    /// sent after loading and after every change
    Lists(Arc<Lists>),
}

/// what the user put together by hand, kept even while the files are not indexed
#[derive(Clone, Default)]
pub struct Lists {
    /// sorted folder paths
    pub favourites: Vec<String>,
    /// sorted by name, ignoring case
    pub collections: Vec<Collection>,
    /// sorted by name, ignoring case
    pub tags: Vec<Tag>,
    pub links: Arc<Links>,
    /// files coding agents suggested for deletion; only the window can delete them
    pub queued: Vec<Queued>,
    /// stars and colour labels
    pub marks: Arc<Marks>,
    pub records: Arc<Records>,
    /// shared folders, and those offered for joining
    pub team: Arc<Vec<TeamFolder>>,
    /// per file of a shared folder, who changed it last; see `changed_by`
    pub changed: Arc<HashMap<u64, u64>>,
}

#[derive(Clone, Debug)]
pub struct Queued {
    pub path: String,
    pub reason: String,
    pub size: u64,
    pub modified: i64,
    /// indexed models that refer to this file when it was queued
    pub used_by: Vec<String>,
}

#[derive(Clone)]
pub struct Collection {
    pub id: i64,
    pub name: String,
    pub files: Arc<BTreeSet<String>>,
    /// a smart collection holds a saved search instead of files
    pub query: Option<Query>,
    /// the team of a shared folder has it too
    pub shared: bool,
}

/// what a smart collection saves: enough to find its files again, without the place it came from
fn smart_query(q: &Query) -> Query {
    Query {
        text: q.text.clone(),
        folder: q.folder.clone(),
        kinds: q.kinds.clone(),
        extensions: q.extensions.clone(),
        show_code: q.show_code,
        tagged: q.tagged.clone(),
        origin: q.origin.clone(),
        records: Arc::default(),
        sort: Sort::default(),
        hidden_extensions: Vec::new(),
        hidden: Default::default(),
        only: None,
        tags: Vec::new(),
        synonyms: Arc::default(),
        marks: Arc::default(),
        stars: q.stars,
        labels: q.labels.clone(),
    }
}

#[derive(Clone)]
pub struct Tag {
    pub name: String,
    pub files: Arc<BTreeSet<String>>,
}

/// pairs of files linked by hand, and pairs the user does not want linked
#[derive(Clone, Default)]
pub struct Links(BTreeMap<String, BTreeMap<String, bool>>);

impl Links {
    /// the other file of each pair with this one; true if linked, false if hidden
    pub fn of(&self, path: &str) -> impl Iterator<Item = (&str, bool)> {
        let others = self.0.get(path).into_iter().flatten();
        others.map(|(other, linked)| (other.as_str(), *linked))
    }

    pub fn set(&mut self, a: &str, b: &str, linked: bool) {
        for (from, to) in [(a, b), (b, a)] {
            let others = self.0.entry(from.to_owned()).or_default();
            others.insert(to.to_owned(), linked);
        }
    }

    pub(crate) fn remove(&mut self, a: &str, b: &str) {
        for (from, to) in [(a, b), (b, a)] {
            if let Some(others) = self.0.get_mut(from) {
                others.remove(to);
                if others.is_empty() {
                    self.0.remove(from);
                }
            }
        }
    }

    /// every pair, once in each direction
    pub(crate) fn pairs(&self) -> impl Iterator<Item = (&str, &str, bool)> {
        self.0.iter().flat_map(|(a, others)| {
            others
                .iter()
                .map(move |(b, linked)| (a.as_str(), b.as_str(), *linked))
        })
    }
}

enum Msg {
    Add(PathBuf),
    DropFolders(Vec<PathBuf>),
    Remove(String),
    Watch(String, notify::Result<notify::Event>),
    Scanned(PathBuf, Scan),
    Classed(Classes),
    Listed(packed::Listed),
    LookInZips(bool),
    /// whether a root can be read, and whether someone shares it
    Probed(String, bool, bool),
    Share(PathBuf, String),
    Leave(String),
    Decline(String),
    ShareCollection(i64),
    Team(team::Report),
    Favourite(String, bool),
    Create(String, Vec<String>),
    CreateSmart(String, Query),
    Rename(i64, String),
    Delete(i64),
    AddFiles(i64, Vec<String>),
    RemoveFiles(i64, Vec<String>),
    Tag(String, Vec<String>),
    Untag(String, Vec<String>),
    Link(String, String, bool),
    Mark(Give, Vec<String>),
    Origin(Vec<String>, Origin),
    /// files, where they went and when
    Sent(Vec<String>, String, i64),
    ForgetSent(Vec<String>, String),
    Rescan(String),
    /// a job, its answer, and when the caller stops waiting for it
    Agent(AgentCmd, Reply, Option<Instant>),
    Stop,
}

type Reply = Sender<Result<serde_json::Value, String>>;

fn agent_ok() -> serde_json::Value {
    serde_json::json!({"ok": true})
}

enum AgentCmd {
    Tag(String, Vec<String>),
    Untag(String, Vec<String>),
    Collect {
        name: String,
        add: Vec<String>,
        remove: Vec<String>,
    },
    Link(String, String, bool),
    Move {
        moves: Vec<(String, String)>,
        confirm: Option<String>,
    },
    Undo {
        id: Option<i64>,
    },
    Copy {
        files: Vec<String>,
        to: String,
    },
    QueueDelete {
        files: Vec<String>,
        reason: String,
        remove: bool,
    },
}

/// changes from outside the window, each answered once the change is saved
#[derive(Clone)]
pub struct AgentHandle {
    tx: Sender<Msg>,
}

impl AgentHandle {
    fn ask(&self, cmd: AgentCmd) -> Result<serde_json::Value, String> {
        let (reply, answer) = mpsc::channel();
        let wait = match cmd {
            AgentCmd::Move { .. }
            | AgentCmd::Undo { .. }
            | AgentCmd::Copy { .. }
            | AgentCmd::QueueDelete { .. } => LONG_JOB,
            _ => Duration::from_secs(120),
        };
        self.tx
            .send(Msg::Agent(cmd, reply, Some(Instant::now() + wait)))
            .map_err(|_| "Yoink is not running".to_owned())?;
        answer.recv_timeout(wait).map_err(|_| {
            "Yoink did not answer in time. The job may still finish: check before trying again"
                .to_owned()
        })?
    }

    pub fn tag(&self, name: &str, files: Vec<String>) -> Result<(), String> {
        self.ask(AgentCmd::Tag(name.to_owned(), files)).map(|_| ())
    }

    pub fn untag(&self, name: &str, files: Vec<String>) -> Result<(), String> {
        self.ask(AgentCmd::Untag(name.to_owned(), files))
            .map(|_| ())
    }

    pub fn collect(&self, name: &str, add: Vec<String>, remove: Vec<String>) -> Result<(), String> {
        self.ask(AgentCmd::Collect {
            name: name.to_owned(),
            add,
            remove,
        })
        .map(|_| ())
    }

    pub fn link(&self, a: &str, b: &str, on: bool) -> Result<(), String> {
        self.ask(AgentCmd::Link(a.to_owned(), b.to_owned(), on))
            .map(|_| ())
    }

    pub fn move_files(
        &self,
        moves: Vec<(String, String)>,
        confirm: Option<String>,
    ) -> Result<serde_json::Value, String> {
        self.ask(AgentCmd::Move { moves, confirm })
    }

    pub fn undo(&self, id: Option<i64>) -> Result<serde_json::Value, String> {
        self.ask(AgentCmd::Undo { id })
    }

    pub fn copy_into(&self, files: Vec<String>, to: String) -> Result<serde_json::Value, String> {
        self.ask(AgentCmd::Copy { files, to })
    }

    pub fn queue_delete(
        &self,
        files: Vec<String>,
        reason: String,
        remove: bool,
    ) -> Result<serde_json::Value, String> {
        self.ask(AgentCmd::QueueDelete {
            files,
            reason,
            remove,
        })
    }

    /// takes rows out of the deletion queue without waiting, for the window.
    /// a failed save is reported like any other
    pub fn unqueue(&self, files: Vec<String>) {
        let cmd = AgentCmd::QueueDelete {
            files,
            reason: String::new(),
            remove: true,
        };
        let _ = self.tx.send(Msg::Agent(cmd, mpsc::channel().0, None));
    }
}

/// per queued file or folder, the models outside it that name something in it
pub(crate) fn used_by(
    library: &Library,
    targets: &[String],
    check: &mut crate::moves::Check,
) -> Vec<Vec<String>> {
    let at: HashMap<String, usize> = targets
        .iter()
        .enumerate()
        .map(|(i, path)| (path.to_lowercase(), i))
        .collect();
    // the targets that are this path or a folder above it
    let covering = |path: &str| -> Vec<usize> {
        let lower = path.to_lowercase();
        lower
            .match_indices('\\')
            .map(|(end, _)| end)
            .chain([lower.len()])
            .filter_map(|end| at.get(&lower[..end]).copied())
            .collect()
    };
    let names = crate::moves::names_of(
        library
            .files
            .iter()
            .filter(|f| !covering(&f.path).is_empty())
            .map(|f| f.path.as_str()),
    );
    let mut users = vec![Vec::new(); targets.len()];
    let sources: Vec<&str> = targets.iter().map(String::as_str).collect();
    for file in crate::moves::nearby(library, &sources) {
        let Some(stored) = check.stored(&file.path) else {
            continue;
        };
        if !crate::moves::mentions(&stored, &names) {
            continue;
        }
        let own = covering(&file.path);
        let needed: BTreeSet<usize> = crate::links::find(library, file, &stored)
            .iter()
            .filter(|link| link.how == crate::links::How::Stored)
            .flat_map(|link| covering(&link.file.path))
            .filter(|i| !own.contains(i))
            .collect();
        for i in needed {
            users[i].push(file.path.clone());
        }
    }
    users.iter_mut().for_each(|u| u.sort_unstable());
    users
}

/// `to` as the disk spells it, refused unless it is in a library folder
pub(crate) fn spelled_inside(roots: &[String], to: &str) -> Result<String, String> {
    let clean = crate::moves::clean_path(to).ok_or_else(|| format!("not a usable path: '{to}'"))?;
    let spelled = crate::moves::disk_spelling(&clean, &mut HashMap::new());
    let lower = spelled.to_lowercase();
    if !roots.iter().any(|root| {
        root.trim_end_matches('\\').to_lowercase() == lower
            || crate::moves::below(&spelled, root).is_some()
    }) {
        return Err(format!("{spelled} is not inside a library folder"));
    }
    if !crate::moves::really_inside(&spelled, roots) {
        return Err(format!(
            "{spelled} is reached through a link that leaves the library"
        ));
    }
    let real = crate::moves::real_folder(&spelled).unwrap_or_default();
    if crate::moves::touches_git(&spelled) || crate::moves::touches_git(&real) {
        return Err(format!("{spelled}: a .git folder is never written to"));
    }
    Ok(spelled)
}

/// renames the moved files of the index, the part of a move that needs no disk
fn remap(files: &mut BTreeMap<String, Arc<File>>, map: &crate::moves::Moved) -> Changes {
    let mut changes = Changes::default();
    let moved: Vec<(String, String)> = files
        .keys()
        .filter_map(|old| Some((old.clone(), map.get(old)?)))
        .filter(|(old, new)| old != new)
        .collect();
    // all taken out before any goes in, so that no new name hides an old one
    let taken: Vec<(Arc<File>, String)> = moved
        .into_iter()
        .filter_map(|(old, new)| {
            let file = files.remove(&old)?;
            changes.remove.push(old);
            Some((file, new))
        })
        .collect();
    for (file, new) in taken {
        let mut next = File::new(new.clone(), file.size, file.modified);
        if let Some(class) = &file.class {
            next.set_class(class.clone());
        }
        let next = Arc::new(next);
        files.insert(new, next.clone());
        changes.put.push(next);
    }
    changes
}

/// dropping it saves what was sent so far and stops the background threads
pub struct Indexer {
    tx: Sender<Msg>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    /// a message when the worker has finished
    done: Receiver<()>,
}

impl Indexer {
    pub fn start(data_dir: PathBuf, publish: impl Fn(Update) + Send + 'static) -> Indexer {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let own = own_folder(&data_dir);
        Indexer::launch(data_dir, publish, stop, move |dir| {
            scan::scan(dir, &own, &flag)
        })
    }

    fn launch(
        data_dir: PathBuf,
        publish: impl Fn(Update) + Send + 'static,
        stop: Arc<AtomicBool>,
        scan: impl Fn(&Path) -> Scan + Send + 'static,
    ) -> Indexer {
        let (tx, rx) = mpsc::channel();

        // neither thread is joined: a read from a dead network drive can take very long
        let (scanner, jobs) = mpsc::channel::<PathBuf>();
        let (results, stopped) = (tx.clone(), stop.clone());
        thread::spawn(move || {
            for dir in jobs {
                let found = scan(&dir);
                if stopped.load(Ordering::Relaxed) {
                    break;
                }
                let _ = results.send(Msg::Scanned(dir, found));
            }
        });
        let results = tx.clone();
        let classer = classes::start(stop.clone(), move |found| {
            let _ = results.send(Msg::Classed(found));
        });
        let results = tx.clone();
        let lister = packed::lister(stop.clone(), move |found| {
            let _ = results.send(Msg::Listed(found));
        });

        let events = tx.clone();
        let (done_tx, done) = mpsc::channel();
        let worker = thread::spawn(move || {
            Worker {
                data_dir: data_dir.clone(),
                own: own_folder(&data_dir),
                roots: Vec::new(),
                offline: BTreeSet::new(),
                files: BTreeMap::new(),
                lists: Lists::default(),
                next_id: 1,
                store: None,
                watchers: HashMap::new(),
                unwatchable: HashSet::new(),
                jobs: VecDeque::new(),
                scanning: None,
                scanner,
                classer,
                lister,
                probe_at: None,
                events,
                team: Team::default(),
                recent: Recent::default(),
                publish: Box::new(publish),
            }
            .run(&data_dir, &rx);
            let _ = done_tx.send(());
        });
        Indexer {
            tx,
            stop,
            worker: Some(worker),
            done,
        }
    }

    fn send(&self, msg: Msg) {
        let _ = self.tx.send(msg);
    }

    pub fn agent_handle(&self) -> AgentHandle {
        AgentHandle {
            tx: self.tx.clone(),
        }
    }

    pub fn add_folder(&self, path: PathBuf) {
        self.send(Msg::Add(path));
    }

    /// checks on the worker thread, so a slow network path does not hold up the window
    pub fn drop_folders(&self, paths: Vec<PathBuf>) {
        self.send(Msg::DropFolders(paths));
    }

    /// only forgets it in the index, never touches the disk
    pub fn remove_folder(&self, path: &str) {
        self.send(Msg::Remove(path.to_owned()));
    }

    /// lists what is in zips, or forgets it
    pub fn look_in_zips(&self, on: bool) {
        self.send(Msg::LookInZips(on));
    }

    /// reads a source folder again, or looks for it if it is away
    pub fn rescan(&self, root: &str) {
        self.send(Msg::Rescan(root.to_owned()));
    }

    pub fn set_favourite(&self, folder: &str, on: bool) {
        self.send(Msg::Favourite(folder.to_owned(), on));
    }

    pub fn create_collection(&self, name: &str, files: Vec<String>) {
        self.send(Msg::Create(name.to_owned(), files));
    }

    pub fn create_smart_collection(&self, name: &str, query: Query) {
        self.send(Msg::CreateSmart(name.to_owned(), query));
    }

    pub fn rename_collection(&self, id: i64, name: &str) {
        self.send(Msg::Rename(id, name.to_owned()));
    }

    pub fn delete_collection(&self, id: i64) {
        self.send(Msg::Delete(id));
    }

    pub fn add_to_collection(&self, id: i64, files: Vec<String>) {
        self.send(Msg::AddFiles(id, files));
    }

    pub fn remove_from_collection(&self, id: i64, files: Vec<String>) {
        self.send(Msg::RemoveFiles(id, files));
    }

    /// starts sharing a library folder, or joins those who share it. `name` is what
    /// the others see
    pub fn share_folder(&self, path: &str, name: &str) {
        self.send(Msg::Share(path.into(), name.to_owned()));
    }

    /// stops sharing; everything stays here
    pub fn leave_team(&self, path: &str) {
        self.send(Msg::Leave(path.to_owned()));
    }

    /// does not offer this folder again
    pub fn decline_team(&self, path: &str) {
        self.send(Msg::Decline(path.to_owned()));
    }

    pub fn share_collection(&self, id: i64) {
        self.send(Msg::ShareCollection(id));
    }

    /// creates the tag if it is new
    pub fn tag(&self, name: &str, files: Vec<String>) {
        self.send(Msg::Tag(name.to_owned(), files));
    }

    /// a tag left without files disappears
    pub fn untag(&self, name: &str, files: Vec<String>) {
        self.send(Msg::Untag(name.to_owned(), files));
    }

    /// stars or a label, the other of the two stays as it was
    pub fn mark(&self, give: Give, files: Vec<String>) {
        self.send(Msg::Mark(give, files));
    }

    pub fn link(&self, a: &str, b: &str) {
        self.send(Msg::Link(a.to_owned(), b.to_owned(), true));
    }

    /// also hides a link that was only suggested
    pub fn unlink(&self, a: &str, b: &str) {
        self.send(Msg::Link(a.to_owned(), b.to_owned(), false));
    }

    /// for files, or a folder and all in it
    pub fn set_origin(&self, paths: Vec<String>, origin: Origin) {
        self.send(Msg::Origin(paths, origin));
    }

    /// `at` is in unix seconds
    pub fn add_sent(&self, files: Vec<String>, to: &str, at: i64) {
        self.send(Msg::Sent(files, to.to_owned(), at));
    }

    pub fn forget_sent(&self, files: Vec<String>, to: &str) {
        self.send(Msg::ForgetSent(files, to.to_owned()));
    }
}

impl Drop for Indexer {
    fn drop(&mut self) {
        // abandons a running scan; everything sent before is still handled
        self.stop.store(true, Ordering::Relaxed);
        self.send(Msg::Stop);
        if self.done.recv_timeout(STOP_WAIT).is_ok()
            && let Some(worker) = self.worker.take()
        {
            let _ = worker.join();
        }
    }
}

pub fn data_dir() -> PathBuf {
    match std::env::var_os("YOINK_DATA") {
        Some(dir) => dir.into(),
        None => PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("Yoink"),
    }
}

/// the data folder as scans compare it
fn own_folder(data_dir: &Path) -> String {
    normalize(data_dir).unwrap_or_default().to_lowercase()
}

/// what the watchers reported since the last flush
#[derive(Default)]
struct Pending {
    /// true if a folder there has to be scanned
    paths: BTreeMap<PathBuf, bool>,
    renames: Vec<(String, PathBuf, PathBuf)>,
    /// the first half of a rename, per root
    from: HashMap<String, PathBuf>,
}

struct Worker {
    data_dir: PathBuf,
    own: String,
    roots: Vec<String>,
    /// roots that cannot be read now
    offline: BTreeSet<String>,
    files: BTreeMap<String, Arc<File>>,
    lists: Lists,
    next_id: i64,
    store: Option<Store>,
    watchers: HashMap<String, RecommendedWatcher>,
    /// readable roots that refused a watcher, so they are not rescanned over and over
    unwatchable: HashSet<String>,
    /// folders sent to the scanner and not answered yet, oldest first
    jobs: VecDeque<PathBuf>,
    /// the root last reported as being scanned
    scanning: Option<String>,
    scanner: Sender<PathBuf>,
    /// reads the class of unreal packages
    classer: Sender<Arc<File>>,
    /// lists what is in zips
    lister: Sender<Arc<File>>,
    /// None while the prober is busy
    probe_at: Option<Instant>,
    events: Sender<Msg>,
    team: Team,
    recent: Recent,
    publish: Box<dyn Fn(Update) + Send>,
}

impl Worker {
    fn run(mut self, data_dir: &Path, rx: &Receiver<Msg>) {
        self.load(data_dir);
        self.publish_lists();
        self.publish_library();
        // the first look at the roots watches and scans them
        self.probe_at = Some(Instant::now());

        let mut pending = Pending::default();
        let mut deadline: Option<Instant> = None;
        let mut rested = Instant::now();
        loop {
            let now = Instant::now();
            if self.probe_at.is_some_and(|at| at <= now) {
                self.probe();
            }
            // changes on disk wait while a scan runs, its result may be older than they are
            let flush_at = deadline.filter(|_| self.jobs.is_empty());
            // checked first, so a steady stream of events cannot hold it back
            if flush_at.is_some_and(|at| at <= now) {
                deadline = None;
                self.flush(std::mem::take(&mut pending));
                rested = Instant::now() + (now.elapsed() * REST).min(LONGEST_REST);
                continue;
            }
            let msg = match flush_at.into_iter().chain(self.probe_at).min() {
                None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
                Some(at) => rx.recv_timeout(at.saturating_duration_since(now)),
            };
            match msg {
                Ok(Msg::Add(path)) => self.add(&path),
                Ok(Msg::DropFolders(paths)) => self.drop_folders(paths),
                Ok(Msg::Remove(path)) => self.remove(&path),
                Ok(Msg::Rescan(root)) => self.rescan(root),
                Ok(Msg::Favourite(folder, on)) => self.set_favourite(folder, on),
                Ok(Msg::Create(name, files)) => {
                    let _ = self.create_collection(&name, files);
                }
                Ok(Msg::CreateSmart(name, query)) => {
                    let _ = self.create_smart_collection(&name, query);
                }
                Ok(Msg::Rename(id, name)) => {
                    let _ = self.rename_collection(id, &name);
                }
                Ok(Msg::Delete(id)) => self.delete_collection(id),
                Ok(Msg::AddFiles(id, files)) => {
                    let _ = self.add_files(id, files);
                }
                Ok(Msg::RemoveFiles(id, files)) => {
                    let _ = self.remove_files(id, &files);
                }
                Ok(Msg::Tag(name, files)) => {
                    let _ = self.tag(&name, files);
                }
                Ok(Msg::Untag(name, files)) => {
                    let _ = self.untag(&name, &files);
                }
                Ok(Msg::Link(a, b, linked)) => {
                    let _ = self.set_link(&a, &b, linked);
                }
                Ok(Msg::Mark(give, files)) => self.mark(give, files),
                Ok(Msg::Origin(paths, origin)) => self.set_origin(&paths, origin),
                Ok(Msg::Sent(files, to, at)) => self.add_sent(&files, &to, at),
                Ok(Msg::ForgetSent(files, to)) => self.forget_sent(&files, &to),
                Ok(Msg::Agent(cmd, reply, until)) => {
                    // nobody waits for it any more, and it was said to have failed
                    if until.is_some_and(|at| at <= Instant::now()) {
                        continue;
                    }
                    let result = self.agent(cmd);
                    let _ = reply.send(result);
                }
                Ok(Msg::Watch(root, event)) => {
                    self.collect(root, event, &mut pending);
                    deadline.get_or_insert_with(|| rested.max(Instant::now() + BATCH));
                }
                Ok(Msg::Scanned(dir, found)) => {
                    self.jobs.pop_front();
                    self.scanned(&dir, found);
                    // else the flush to come does it, knowing more
                    if deadline.is_none() {
                        self.follow_pairs();
                    }
                    self.publish_scanning();
                }
                Ok(Msg::Probed(root, readable, offered)) => self.probed(root, readable, offered),
                Ok(Msg::Share(path, name)) => self.share_folder(&path, &name),
                Ok(Msg::Leave(path)) => {
                    self.leave_team(&path);
                    self.publish_lists();
                }
                Ok(Msg::Decline(path)) => {
                    self.team.decline(&path);
                    self.publish_lists();
                }
                Ok(Msg::ShareCollection(id)) => self.share_collection(id),
                Ok(Msg::Team(report)) => self.merge(report),
                Ok(Msg::Classed(found)) => self.classed(found),
                Ok(Msg::Listed(found)) => self.listed(found),
                Ok(Msg::LookInZips(on)) => self.look_in_zips(on),
                Err(RecvTimeoutError::Timeout) => {}
                Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => {
                    // renames seen but not handled yet would be lost for the lists
                    self.flush(pending);
                    return;
                }
            }
        }
    }

    fn load(&mut self, data_dir: &Path) {
        let loaded =
            Store::open(data_dir).and_then(|store| Ok((store.load()?, store.load_lists()?, store)));
        match loaded {
            Ok(((roots, files), lists, store)) => {
                self.next_id = lists.collections.iter().map(|c| c.id).max().unwrap_or(0) + 1;
                self.lists = lists;
                self.sort_lists();
                self.roots = roots;
                self.files = files
                    .into_iter()
                    .map(|f| (f.path.clone(), Arc::new(f)))
                    .collect();
                let shared = store.team_collections().unwrap_or_default();
                self.store = Some(store);
                let events = self.events.clone();
                self.team = Team::load(data_dir, &mut self.lists, shared, move |report| {
                    let _ = events.send(Msg::Team(report));
                });
                self.report_team();
                self.finish_moves();
                self.files.values().for_each(|f| self.ask_class(f));
                // those with something listed below them have not changed
                self.files
                    .values()
                    .filter(|f| packed::is_archive(&f.path) && !self.has_below(&f.path))
                    .for_each(|f| self.ask_zip(f));
            }
            Err(e) => self.error(format!(
                "Can't open the index in {}, changes will not be saved: {e}",
                data_dir.display()
            )),
        }
    }

    fn error(&self, message: String) {
        (self.publish)(Update::Error(message));
    }

    fn publish_library(&self) {
        let files = self.files.values().cloned().collect();
        let mut library = Library::new(self.roots.clone(), files);
        library.offline = self.offline.iter().cloned().collect();
        (self.publish)(Update::Library(Arc::new(library)));
    }

    /// saves changed files and roots and publishes the result
    fn commit(&mut self, changes: Changes) {
        if changes.is_empty() {
            return;
        }
        if let Some(Err(e)) = self.store.as_mut().map(|s| s.apply(&changes)) {
            self.error(format!("Can't save the index: {e}"));
        }
        for file in &changes.put {
            self.ask_class(file);
            self.ask_zip(file);
        }
        self.publish_library();
    }

    fn ask_class(&self, file: &Arc<File>) {
        if file.class.is_none()
            && unreal::is_package(&file.path)
            && self.zip_of(&file.path).is_none()
        {
            let _ = self.classer.send(file.clone());
        }
    }

    fn ask_zip(&self, file: &Arc<File>) {
        // archives in archives are not looked into
        if packed::on() && packed::is_archive(&file.path) && self.zip_of(&file.path).is_none() {
            let _ = self.lister.send(file.clone());
        }
    }

    /// the indexed archive this path is packed in
    fn zip_of<'a>(&self, path: &'a str) -> Option<&'a str> {
        packed::find(path, |zip| self.files.contains_key(zip)).map(|(zip, _)| zip)
    }

    fn listed(&mut self, found: packed::Listed) {
        let mut changes = Changes::default();
        for (zip, files) in found {
            // not if it changed or went while it was being read
            let now = self.files.get(&zip.path);
            if !packed::on() || !now.is_some_and(|f| Arc::ptr_eq(f, &zip)) {
                continue;
            }
            let mut gone: HashSet<String> = self.below(&zip.path).into_iter().collect();
            for file in files {
                gone.remove(&file.path);
                self.put(file, &mut changes);
            }
            for path in gone {
                self.drop_file(&path, &mut changes);
            }
        }
        self.commit(changes);
    }

    fn look_in_zips(&mut self, on: bool) {
        packed::set_on(on);
        if on {
            self.files.values().for_each(|f| self.ask_zip(f));
            return;
        }
        let inside: Vec<String> = self
            .files
            .keys()
            .filter(|path| self.zip_of(path).is_some())
            .cloned()
            .collect();
        let mut changes = Changes::default();
        for path in inside {
            self.drop_file(&path, &mut changes);
        }
        self.commit(changes);
    }

    fn classed(&mut self, found: Classes) {
        let mut changes = Changes::default();
        for (read, class) in found {
            // not if it changed or went while it was being read
            let now = self.files.get(&read.path);
            if now.is_some_and(|f| Arc::ptr_eq(f, &read)) {
                let mut file = File::new(read.path.clone(), read.size, read.modified);
                file.set_class(class);
                let file = Arc::new(file);
                self.files.insert(file.path.clone(), file.clone());
                changes.put.push(file);
            }
        }
        self.commit(changes);
    }

    fn publish_lists(&mut self) {
        self.team.show(&mut self.lists);
        (self.publish)(Update::Lists(Arc::new(self.lists.clone())));
    }

    /// writes one change of the lists and publishes the result
    fn save_lists(
        &mut self,
        write: impl FnOnce(&mut Store) -> rusqlite::Result<()>,
    ) -> Result<(), String> {
        let result = match self.store.as_mut().map(write) {
            Some(Ok(())) => Ok(()),
            Some(Err(e)) => Err(format!("Can't save: {e}")),
            None => Err("Not saved, the index could not be opened".into()),
        };
        if let Err(e) = &result {
            self.error(e.clone());
        }
        self.publish_lists();
        result
    }

    fn report_team(&mut self) {
        for e in self.team.errors() {
            self.error(e);
        }
    }

    /// publishes an error on its way back to whoever asked
    fn refuse<T>(&self, result: Result<T, String>) -> Result<T, String> {
        result.inspect_err(|e| self.error(e.clone()))
    }

    /// what arrived from a team
    fn merge(&mut self, report: team::Report) {
        let (rows, dirty) = self.team.apply(report, &mut self.lists, &mut self.next_id);
        if let Some(Err(e)) = self.store.as_mut().map(|s| s.merge(&rows)) {
            self.error(format!("Can't save: {e}"));
        }
        self.report_team();
        if dirty {
            self.sort_lists();
            self.publish_lists();
        }
    }

    fn share_folder(&mut self, path: &Path, name: &str) {
        let result = self
            .library_folder(path)
            .and_then(|path| self.team.share(&path, name));
        let _ = self.refuse(result);
        self.report_team();
        self.publish_lists();
    }

    /// the path as the index spells it, if it is in a source folder
    fn library_folder(&self, path: &Path) -> Result<String, String> {
        if self.store.is_none() {
            return Err("Not shared, the index could not be opened".into());
        }
        let text = normalize(path).ok_or("not a usable path")?;
        let lower = prefix(&text).to_lowercase();
        let root = self
            .roots
            .iter()
            .find(|r| lower.starts_with(&prefix(r).to_lowercase()));
        match root {
            Some(root) if prefix(root).to_lowercase() == lower => Ok(root.clone()),
            Some(root) => Ok(recase(&text, root).unwrap_or(text)),
            None => Err(format!("{text} is not inside a library folder")),
        }
    }

    fn leave_team(&mut self, path: &str) {
        if let Some(key) = self.team.leave(path, &mut self.lists)
            && let Some(Err(e)) = self.store.as_mut().map(|s| s.leave_team(&key))
        {
            self.error(format!("Can't save: {e}"));
        }
        self.report_team();
    }

    fn share_collection(&mut self, id: i64) {
        let Some(collection) = self.lists.collections.iter().find(|c| c.id == id) else {
            return self.error(format!("no collection with id {id}"));
        };
        let result = self.team.share_collection(collection);
        self.report_team();
        if let Ok(Some((key, cid))) = self.refuse(result) {
            if let Some(collection) = self.collection(id) {
                collection.shared = true;
            }
            let _ = self.save_lists(|store| store.share_collection(id, &key, &cid));
        }
    }

    fn set_favourite(&mut self, folder: String, on: bool) {
        match (self.lists.favourites.binary_search(&folder), on) {
            (Err(i), true) => self.lists.favourites.insert(i, folder.clone()),
            (Ok(i), false) => {
                self.lists.favourites.remove(i);
            }
            _ => return,
        }
        let _ = self.save_lists(|store| store.set_favourite(&folder, on));
    }

    /// the trimmed name, if no other collection than `id` has it
    fn free_name(&self, name: &str, id: Option<i64>) -> Result<String, String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("A collection needs a name".into());
        }
        let lower = name.to_lowercase();
        let taken = |c: &Collection| Some(c.id) != id && c.name.to_lowercase() == lower;
        if self.lists.collections.iter().any(taken) {
            return Err(format!("There is already a collection called {name}"));
        }
        Ok(name.to_owned())
    }

    fn agent(&mut self, cmd: AgentCmd) -> Result<serde_json::Value, String> {
        match cmd {
            AgentCmd::Tag(name, files) => self.tag(&name, files).map(|()| agent_ok()),
            AgentCmd::Untag(name, files) => self.untag(&name, &files).map(|()| agent_ok()),
            AgentCmd::Collect { name, add, remove } => {
                self.collect_files(&name, add, remove).map(|()| agent_ok())
            }
            AgentCmd::Link(a, b, on) => self.set_link(&a, &b, on).map(|()| agent_ok()),
            AgentCmd::Move { moves, confirm } => self.agent_move(moves, confirm),
            AgentCmd::Undo { id } => self.agent_undo(id),
            AgentCmd::Copy { files, to } => self.agent_copy(files, to),
            AgentCmd::QueueDelete {
                files,
                reason,
                remove,
            } => self.agent_queue_delete(files, reason, remove),
        }
    }

    fn agent_queue_delete(
        &mut self,
        files: Vec<String>,
        reason: String,
        remove: bool,
    ) -> Result<serde_json::Value, String> {
        if remove {
            let lower: Vec<String> = files
                .iter()
                .map(|f| f.replace('/', "\\").trim_end_matches('\\').to_lowercase())
                .collect();
            let before = self.lists.queued.len();
            self.lists.queued.retain(|q| {
                let path = q.path.to_lowercase();
                !lower
                    .iter()
                    .any(|f| path == *f || path.starts_with(&format!("{f}\\")))
            });
            let removed = before - self.lists.queued.len();
            if removed == 0 {
                return Err("none of those paths were queued for deletion".into());
            }
            self.save_moved()?;
            return Ok(serde_json::json!({"ok": true, "removed": removed}));
        }
        let reason = reason.trim();
        if reason.is_empty() {
            return Err("queue-delete needs a reason".into());
        }
        let library = self.library_now();
        let mut targets = Vec::new();
        let mut unknown = Vec::new();
        for raw in files {
            let Some(path) = crate::moves::clean_path(&raw) else {
                unknown.push(raw);
                continue;
            };
            if crate::moves::touches_git(&path) || crate::moves::really_in_git(&path) {
                return Err(format!("{path}: nothing in a .git folder is queued"));
            }
            crate::moves::real_name(&path, &self.roots)?;
            let lower = path.to_lowercase();
            if self
                .roots
                .iter()
                .any(|r| r.to_lowercase() == lower || crate::moves::below(r, &path).is_some())
            {
                return Err(format!("{path} is a library folder or holds one"));
            }
            if let Some(file) = library
                .files
                .iter()
                .find(|f| f.path.to_lowercase() == lower)
            {
                targets.push((file.path.clone(), file.size, file.modified, false));
            } else if let Some(dir) = library.dirs.iter().find(|d| d.to_lowercase() == lower) {
                let (_, size, modified) = crate::moves::folder_total(&library, dir);
                targets.push((dir.clone(), size, modified, true));
            } else {
                unknown.push(raw);
            }
        }
        let packed = targets
            .iter()
            .find_map(|t| Some((&t.0, self.zip_of(&t.0)?)));
        if let Some((path, archive)) = packed {
            let format = packed::format(archive);
            return Err(format!(
                "{path} is inside a {format}, which Yoink never changes. Queue the {format} instead"
            ));
        }
        let mut new: Vec<(String, bool)> = Vec::new();
        let mut already = 0usize;
        for (target, size, modified, folder) in targets {
            if self.lists.queued.iter().any(|q| {
                q.path.eq_ignore_ascii_case(&target)
                    || crate::moves::below(&target, &q.path).is_some()
            }) {
                already += 1;
                continue;
            }
            if folder {
                // its rows go: the folder covers them
                let outside = |path: &str| crate::moves::below(path, &target).is_none();
                self.lists.queued.retain(|q| outside(&q.path));
                new.retain(|(path, _)| outside(path));
            }
            self.lists.queued.push(Queued {
                path: target.clone(),
                reason: reason.to_owned(),
                size,
                modified,
                used_by: Vec::new(),
            });
            new.push((target, folder));
        }
        if new.is_empty() {
            if !unknown.is_empty() {
                return Err(format!("not in the Yoink index: {}", unknown.join(", ")));
            }
            return Err("all of those are already queued for deletion".into());
        }
        let paths: Vec<String> = new.iter().map(|(path, _)| path.clone()).collect();
        let mut check = crate::moves::Check::new();
        for (path, users) in paths.iter().zip(used_by(&library, &paths, &mut check)) {
            if let Some(q) = self.lists.queued.iter_mut().find(|q| q.path == *path) {
                q.used_by = users;
            }
        }
        self.lists.queued.sort_by(|a, b| a.path.cmp(&b.path));
        self.save_moved()?;
        let folders: Vec<serde_json::Value> = new
            .iter()
            .filter(|(_, folder)| *folder)
            .map(|(path, _)| {
                let (files, size, _) = crate::moves::folder_total(&library, path);
                serde_json::json!({"path": path, "files": files, "size": size})
            })
            .collect();
        let mut answer = serde_json::json!({
            "ok": true,
            "queued": new.len(),
            "already_queued": already,
        });
        if let Some(warning) = check.warning() {
            answer["warning"] = serde_json::json!(warning);
        }
        if !folders.is_empty() {
            answer["folders"] = serde_json::json!(folders);
        }
        if !unknown.is_empty() {
            answer["not_found"] = serde_json::json!(unknown);
        }
        Ok(answer)
    }

    fn agent_copy(&mut self, files: Vec<String>, to: String) -> Result<serde_json::Value, String> {
        let sources: Vec<PathBuf> = files.into_iter().map(PathBuf::from).collect();
        let folder_text = spelled_inside(&self.roots, &to)?;
        let folder = PathBuf::from(&folder_text);
        for path in sources.iter().filter_map(|s| s.to_str()) {
            if let Some(path) = crate::moves::clean_path(path) {
                crate::moves::real_name(&path, &self.roots)?;
            }
        }
        let message = crate::export::copy_into_library(&folder, &sources)?;
        self.scan(PathBuf::from(folder_text));
        Ok(serde_json::json!({"ok": true, "message": message}))
    }

    fn library_now(&self) -> Library {
        Library::new(self.roots.clone(), self.files.values().cloned().collect())
    }

    fn agent_move(
        &mut self,
        raw: Vec<(String, String)>,
        confirm: Option<String>,
    ) -> Result<serde_json::Value, String> {
        let library = self.library_now();
        let plan = crate::moves::plan(&library, &raw);
        let Some(code) = confirm else {
            return serde_json::to_value(&plan).map_err(|e| e.to_string());
        };
        let mut log = crate::moves::load_log(&self.data_dir())?;
        // the answer to the first time may have been lost
        if let Some(id) = crate::moves::already_made(&log, &code, &raw) {
            return Err(format!(
                "these moves were already made, as move number {id}: nothing was changed. Undo number {id} puts them back"
            ));
        }
        if !plan.ready {
            let reasons: Vec<String> = plan.problems.iter().chain(&plan.clashes).cloned().collect();
            return Err(format!("the moves cannot be made: {}", reasons.join("; ")));
        }
        if code != plan.code {
            return Err(
                "the code does not match this list of moves. Run the trial again and use its code"
                    .into(),
            );
        }
        let batch = crate::moves::next_batch(&log, plan.entries.clone());
        log.push(batch.clone());
        crate::moves::save_log(&self.data_dir(), &log)?;
        if let Err((e, all_back)) = crate::moves::carry_out(&plan.entries, crate::moves::rename) {
            if !all_back {
                return Err(format!(
                    "{e}. Putting back what had already moved failed too; undo number {} finishes it",
                    batch.id
                ));
            }
            crate::moves::remove_made(&batch.made, &self.roots);
            // take back the log entry that did not happen
            log.pop();
            let _ = crate::moves::save_log(&self.data_dir(), &log);
            return Err(e);
        }
        if let Err(e) = self.apply_agent_moves(&plan.entries, false) {
            return Err(format!(
                "the files were moved, but {e}. Undo number {} still puts them back",
                batch.id
            ));
        }
        let mut warnings = plan.lost_textures;
        warnings.extend(plan.warnings);
        Ok(serde_json::json!({
            "ok": true,
            "dry_run": false,
            "moved": plan.moving,
            "undo_id": batch.id,
            "entries": plan.entries,
            "warnings": warnings,
        }))
    }

    fn agent_undo(&mut self, id: Option<i64>) -> Result<serde_json::Value, String> {
        let mut log = crate::moves::load_log(&self.data_dir())?;
        // without a number nothing changes: a resent request must not undo a second move
        let Some(id) = id else {
            let Some(last) = log.iter().rfind(|b| !b.undone) else {
                return Err("there is nothing to undo".into());
            };
            let count = last.moves.len();
            let entries = if count == 1 { "entry" } else { "entries" };
            let example = last
                .moves
                .first()
                .map(|e| format!(", for example {} -> {}", e.from, e.to))
                .unwrap_or_default();
            return Err(format!(
                "nothing was changed. The last move is number {0} ({count} {entries}{example}). To undo it send undo --id {0}, over MCP id {0}",
                last.id
            ));
        };
        let Some(at) = log.iter().rposition(|b| b.id == id) else {
            return Err(format!("no move number {id} in the log"));
        };
        if log[at].undone {
            return Err(format!("move {} was already undone", log[at].id));
        }
        if let Some(newer) = crate::moves::newer_on_top(&log, at) {
            return Err(format!(
                "cannot undo move {}: move {newer} came later and touches the same paths. Undo number {newer} first",
                log[at].id
            ));
        }
        let mut back = crate::moves::reverse(&log[at].moves);
        let (todo, skipped, problems) = crate::moves::undo_plan(&back);
        if !problems.is_empty() {
            return Err(format!(
                "cannot undo move {}: {}",
                log[at].id,
                problems.join("; ")
            ));
        }
        // noted first, so that a stop halfway is found at the next start
        let started_before = std::mem::replace(&mut log[at].undoing, true);
        // some programs save by replacing the file
        for entry in &mut log[at].moves {
            if entry.created.is_some() {
                entry.created = crate::moves::created(&entry.to).or(entry.created);
            }
        }
        // another item is in the old place of these, so they and their lists stay
        back.retain(|entry| !skipped.contains(entry));
        crate::moves::save_log(&self.data_dir(), &log)?;
        if let Err((e, all_back)) = crate::moves::carry_out(&todo, crate::moves::rename) {
            if all_back && !started_before {
                // nothing changed, so there is nothing to find at the next start
                log[at].undoing = false;
                let _ = crate::moves::save_log(&self.data_dir(), &log);
            }
            return Err(e);
        }
        if let Err(e) = self.apply_agent_moves(&back, true) {
            return Err(format!(
                "the files were put back, but {e}. Undo number {} again to bring the tags along",
                log[at].id
            ));
        }
        crate::moves::remove_made(&log[at].made, &self.roots);
        log[at].undoing = false;
        log[at].undone = true;
        crate::moves::save_log(&self.data_dir(), &log)?;
        // the creation times are for the log, not for whoever asked
        back.iter_mut().for_each(|entry| entry.created = None);
        Ok(serde_json::json!({
            "ok": true,
            "undo_id": log[at].id,
            "restored": todo.len(),
            "entries": back,
            "skipped": skipped.iter().map(|e| &e.to).collect::<Vec<_>>(),
        }))
    }

    /// moves the index and the lists along with files this app just moved on disk.
    /// `undo` puts things back, so nothing is taken along from the folder left
    fn apply_agent_moves(
        &mut self,
        entries: &[crate::moves::Entry],
        undo: bool,
    ) -> Result<(), String> {
        let mut origins: Vec<(&str, Option<Origin>)> = entries
            .iter()
            .map(|e| {
                let was = (!undo).then(|| self.origin_before(&e.from, &e.to));
                (e.to.as_str(), was.flatten())
            })
            .collect();
        // a folder before what is moved into it
        origins.sort_unstable_by_key(|(to, _)| *to);
        let map = crate::moves::Moved::new(entries);
        let changes = remap(&mut self.files, &map);
        let mut result = Ok(());
        if !changes.is_empty() {
            if let Some(Err(e)) = self.store.as_mut().map(|s| s.apply(&changes)) {
                let e = format!("Can't save the index: {e}");
                self.error(e.clone());
                result = Err(e);
            }
            self.publish_library();
        }
        let mut changed = self.move_lists(|path| map.get(path));
        for (to, was) in origins {
            changed |= self.keep_origin(to, was);
        }
        if changed {
            self.save_moved()?;
        }
        result
    }

    /// a stop between moving files and saving leaves the lists on the old paths.
    /// that can only be the last move, or one whose undo had started
    fn finish_moves(&mut self) {
        let log = match crate::moves::load_log(&self.data_dir) {
            Ok(log) => log,
            Err(e) => return self.error(e),
        };
        for (i, batch) in log.iter().enumerate() {
            if i + 1 == log.len() || (batch.undoing && !batch.undone) {
                self.finish_move(batch);
            }
        }
    }

    /// carries the lists to where the disk says the files of one move are
    fn finish_move(&mut self, batch: &crate::moves::Batch) {
        let mut spellings = HashMap::new();
        let entries: Vec<crate::moves::Entry> = batch
            .moves
            .iter()
            .filter_map(|e| {
                let (old, new) = (Path::new(&e.from).exists(), Path::new(&e.to).exists());
                let back = || crate::moves::Entry {
                    from: e.to.clone(),
                    to: e.from.clone(),
                    created: e.created,
                };
                match (old, new) {
                    (false, true) => Some(e.clone()),
                    (true, false) if e.is_item(&e.from) => Some(back()),
                    // only the capitals differ, the disk says which way it went
                    (true, true) if e.from.to_lowercase() == e.to.to_lowercase() => {
                        let now = crate::moves::disk_spelling(&e.from, &mut spellings);
                        Some(if now == e.to { e.clone() } else { back() })
                    }
                    _ => None,
                }
            })
            .collect();
        // paths nothing is kept under are left as they are
        let undo = batch.undoing || batch.undone;
        if let Err(e) = self.apply_agent_moves(&entries, undo) {
            self.error(e);
        }
    }

    fn data_dir(&self) -> PathBuf {
        self.data_dir.clone()
    }

    fn collect_files(
        &mut self,
        name: &str,
        add: Vec<String>,
        remove: Vec<String>,
    ) -> Result<(), String> {
        let found = self
            .lists
            .collections
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(name.trim()))
            .map(|c| c.id);
        match found {
            None if add.is_empty() => Err(format!("no collection named '{}'", name.trim())),
            None => self.create_collection(name, add),
            Some(id) => {
                if self
                    .lists
                    .collections
                    .iter()
                    .any(|c| c.id == id && c.query.is_some())
                {
                    return Err(format!(
                        "'{name}' is a smart collection and follows its saved search; it cannot be changed by hand"
                    ));
                }
                if !add.is_empty() {
                    self.add_files(id, add)?;
                }
                if !remove.is_empty() {
                    self.remove_files(id, &remove)?;
                }
                Ok(())
            }
        }
    }

    fn sort_lists(&mut self) {
        self.lists
            .collections
            .sort_by_cached_key(|c| c.name.to_lowercase());
        self.lists
            .tags
            .sort_by_cached_key(|t| t.name.to_lowercase());
    }

    fn collection(&mut self, id: i64) -> Option<&mut Collection> {
        self.lists.collections.iter_mut().find(|c| c.id == id)
    }

    fn create_collection(&mut self, name: &str, files: Vec<String>) -> Result<(), String> {
        let name = match self.free_name(name, None) {
            Ok(name) => name,
            Err(e) => {
                self.error(e.clone());
                return Err(e);
            }
        };
        let id = self.next_id;
        self.next_id += 1;
        let files: BTreeSet<String> = files.into_iter().collect();
        let collection = Collection {
            id,
            name: name.clone(),
            files: Arc::new(files),
            query: None,
            shared: false,
        };
        let files = collection.files.clone();
        self.lists.collections.push(collection);
        self.sort_lists();
        self.save_lists(|store| store.create_collection(id, &name, &files, None))
    }

    fn create_smart_collection(&mut self, name: &str, query: Query) -> Result<(), String> {
        let name = match self.free_name(name, None) {
            Ok(name) => name,
            Err(e) => {
                self.error(e.clone());
                return Err(e);
            }
        };
        let id = self.next_id;
        self.next_id += 1;
        let query = smart_query(&query);
        self.lists.collections.push(Collection {
            id,
            name: name.clone(),
            files: Arc::default(),
            query: Some(query.clone()),
            shared: false,
        });
        self.sort_lists();
        self.save_lists(|store| store.create_collection(id, &name, &BTreeSet::new(), Some(&query)))
    }

    fn rename_collection(&mut self, id: i64, name: &str) -> Result<(), String> {
        let name = match self.free_name(name, Some(id)) {
            Ok(name) => name,
            Err(e) => {
                self.error(e.clone());
                return Err(e);
            }
        };
        self.refuse(self.team.check_collection(id))?;
        let Some(collection) = self.collection(id) else {
            return Err(format!("no collection with id {id}"));
        };
        collection.name.clone_from(&name);
        self.team.renamed(id, &name);
        self.report_team();
        self.sort_lists();
        self.save_lists(|store| store.rename_collection(id, &name))
    }

    fn delete_collection(&mut self, id: i64) {
        if self.refuse(self.team.check_collection(id)).is_err() {
            return;
        }
        self.team.deleted(id);
        self.report_team();
        self.lists.collections.retain(|c| c.id != id);
        let _ = self.save_lists(|store| store.delete_collection(id));
    }

    /// a private collection may hold files of a view only folder, a shared one not
    fn check_members(&self, id: i64, files: &[String]) -> Result<(), String> {
        let mut shared = self.lists.collections.iter().filter(|c| c.shared);
        if !shared.any(|c| c.id == id) {
            return Ok(());
        }
        self.refuse(self.team.check(files.iter().map(String::as_str)))
    }

    fn add_files(&mut self, id: i64, files: Vec<String>) -> Result<(), String> {
        self.check_members(id, &files)?;
        let Some(collection) = self.collection(id) else {
            return Err(format!("no collection with id {id}"));
        };
        let new = files.iter().filter(|f| !collection.files.contains(*f));
        let new: Vec<String> = new.cloned().collect();
        Arc::make_mut(&mut collection.files).extend(files.iter().cloned());
        self.team.members(id, &new, true);
        self.report_team();
        self.save_lists(|store| store.add_members(id, &files))
    }

    fn remove_files(&mut self, id: i64, files: &[String]) -> Result<(), String> {
        self.check_members(id, files)?;
        let Some(collection) = self.collection(id) else {
            return Err(format!("no collection with id {id}"));
        };
        let members = Arc::make_mut(&mut collection.files);
        let gone: Vec<String> = files
            .iter()
            .filter(|f| members.remove(*f))
            .cloned()
            .collect();
        self.team.members(id, &gone, false);
        self.report_team();
        self.save_lists(|store| store.remove_members(id, files))
    }

    /// where the tag with this name is, ignoring case
    fn find_tag(&self, name: &str) -> Option<usize> {
        let lower = name.to_lowercase();
        let tags = &self.lists.tags;
        tags.iter().position(|t| t.name.to_lowercase() == lower)
    }

    fn tag(&mut self, name: &str, files: Vec<String>) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("A tag needs a name".into());
        }
        if files.is_empty() {
            return Err("no files given".into());
        }
        self.refuse(self.team.check(files.iter().map(String::as_str)))?;
        let i = self.find_tag(name).unwrap_or_else(|| {
            self.lists.tags.push(Tag {
                name: name.to_owned(),
                files: Arc::default(),
            });
            self.lists.tags.len() - 1
        });
        let tag = &mut self.lists.tags[i];
        let name = tag.name.clone();
        let new = files.iter().filter(|f| !tag.files.contains(*f));
        let new: Vec<String> = new.cloned().collect();
        Arc::make_mut(&mut tag.files).extend(files.iter().cloned());
        self.team.tagged(&name, &new, true);
        self.report_team();
        self.sort_lists();
        self.save_lists(|store| store.tag(&name, &files))
    }

    fn untag(&mut self, name: &str, files: &[String]) -> Result<(), String> {
        let Some(i) = self.find_tag(name.trim()) else {
            return Err(format!("no tag named '{}'", name.trim()));
        };
        self.refuse(self.team.check(files.iter().map(String::as_str)))?;
        let tag = &mut self.lists.tags[i];
        let name = tag.name.clone();
        let members = Arc::make_mut(&mut tag.files);
        let gone: Vec<String> = files
            .iter()
            .filter(|f| members.remove(*f))
            .cloned()
            .collect();
        if members.is_empty() {
            self.lists.tags.remove(i);
        }
        self.team.tagged(&name, &gone, false);
        self.report_team();
        self.save_lists(|store| store.untag(&name, files))
    }

    fn set_link(&mut self, a: &str, b: &str, linked: bool) -> Result<(), String> {
        if a == b {
            return Err("cannot link a file to itself".into());
        }
        self.refuse(self.team.check([a, b]))?;
        let new = !self.lists.links.of(a).any(|l| l == (b, linked));
        Arc::make_mut(&mut self.lists.links).set(a, b, linked);
        if new {
            self.team.linked(a, b, linked);
            self.report_team();
        }
        self.save_lists(|store| store.set_link(a, b, linked))
    }

    fn mark(&mut self, give: Give, files: Vec<String>) {
        if self
            .refuse(self.team.check(files.iter().map(String::as_str)))
            .is_err()
        {
            return;
        }
        let marks = Arc::make_mut(&mut self.lists.marks);
        let mut new = Vec::new();
        let rows: Vec<_> = files
            .into_iter()
            .map(|path| {
                let mut mark = marks.get(&path).copied().unwrap_or_default();
                let was = mark;
                give.apply(&mut mark);
                if mark != was {
                    new.push(path.clone());
                }
                if mark == Default::default() {
                    marks.remove(&path);
                } else {
                    marks.insert(path.clone(), mark);
                }
                (path, mark)
            })
            .collect();
        self.team.marked(give, &new);
        self.report_team();
        let _ = self.save_lists(|store| store.set_marks(&rows));
    }

    fn set_origin(&mut self, paths: &[String], origin: Origin) {
        if self
            .refuse(self.team.check(paths.iter().map(String::as_str)))
            .is_err()
        {
            return;
        }
        let records = Arc::make_mut(&mut self.lists.records);
        let mut new = Vec::new();
        for path in paths {
            let was = records.origins.get(path).cloned();
            records.set_origin(path, origin.clone());
            if records.origins.get(path) != was.as_ref() {
                new.push(path.clone());
            }
        }
        let records = self.lists.records.clone();
        self.team.origins(&new, &records);
        self.report_team();
        let _ = self.save_lists(|store| store.set_origins(paths, &records));
    }

    fn add_sent(&mut self, files: &[String], to: &str, at: i64) {
        let records = Arc::make_mut(&mut self.lists.records);
        files.iter().for_each(|f| records.add_sent(f, to, at));
        let _ = self.save_lists(|store| store.add_sent(files, to, at));
    }

    fn forget_sent(&mut self, files: &[String], to: &str) {
        let records = Arc::make_mut(&mut self.lists.records);
        files.iter().for_each(|f| records.forget_sent(f, to));
        let _ = self.save_lists(|store| store.forget_sent(files, to));
    }

    /// gives every entry of the lists that `moved` has a new path for that path,
    /// true if there was one; `save_moved` writes them
    fn move_lists(&mut self, moved: impl Fn(&str) -> Option<String>) -> bool {
        // told first, while the lists still have the old paths
        let mut changed = self.team.moved(&self.lists, &moved);
        self.report_team();
        for folder in &mut self.lists.favourites {
            if let Some(new) = moved(folder) {
                *folder = new;
                changed = true;
            }
        }
        self.lists.favourites.sort_unstable();
        self.lists.favourites.dedup();

        for collection in &mut self.lists.collections {
            if let Some(folder) = collection.query.as_mut().and_then(|q| q.folder.as_mut())
                && let Some(new) = moved(folder)
            {
                *folder = new;
                changed = true;
            }
        }

        let collections = self.lists.collections.iter_mut().map(|c| &mut c.files);
        let tags = self.lists.tags.iter_mut().map(|t| &mut t.files);
        for files in collections.chain(tags) {
            let found: Vec<_> = files
                .iter()
                .filter_map(|old| Some((old.clone(), moved(old)?)))
                .collect();
            if !found.is_empty() {
                let files = Arc::make_mut(files);
                for (old, _) in &found {
                    files.remove(old);
                }
                files.extend(found.into_iter().map(|(_, new)| new));
                changed = true;
            }
        }

        let found: Vec<_> = self
            .lists
            .marks
            .keys()
            .filter_map(|old| Some((old.clone(), moved(old)?)))
            .collect();
        if !found.is_empty() {
            let marks = Arc::make_mut(&mut self.lists.marks);
            // all taken out before any goes in, two files may have swapped names
            let taken: Vec<_> = found
                .into_iter()
                .filter_map(|(old, new)| Some((new, marks.remove(&old)?)))
                .collect();
            marks.extend(taken);
            changed = true;
        }

        let links: Vec<_> = self
            .lists
            .links
            .pairs()
            .filter(|(a, b, _)| moved(a).is_some() || moved(b).is_some())
            .map(|(a, b, linked)| (a.to_owned(), b.to_owned(), linked))
            .collect();
        if !links.is_empty() {
            let all = Arc::make_mut(&mut self.lists.links);
            // both directions are in there, so this takes each pair out whole
            for (a, b, _) in &links {
                if let Some(others) = all.0.get_mut(a) {
                    others.remove(b);
                    if others.is_empty() {
                        all.0.remove(a);
                    }
                }
            }
            for (a, b, linked) in links {
                let a = moved(&a).unwrap_or(a);
                let b = moved(&b).unwrap_or(b);
                if a != b {
                    all.set(&a, &b, linked);
                }
            }
            changed = true;
        }
        changed |= crate::origins::follow(&mut self.lists.records, &moved);
        let (mut queued, mut stayed) = (Vec::new(), Vec::new());
        for mut row in std::mem::take(&mut self.lists.queued) {
            if let Some(new) = moved(&row.path) {
                row.path = new;
                changed = true;
                queued.push(row);
            } else {
                stayed.push(row);
            }
        }
        // the path is the key in the index: a row that followed its file wins
        queued.extend(stayed);
        queued.sort_by(|a, b| a.path.cmp(&b.path));
        queued.dedup_by(|a, b| a.path == b.path);
        self.lists.queued = queued;
        changed
    }

    /// what is known about a file or folder that moves, for `keep_origin`. nothing
    /// if the index has it under the new path already, so the move was seen before,
    /// or a program saved through a temporary file
    fn origin_before(&self, from: &str, to: &str) -> Option<Origin> {
        let origin = self.lists.records.origin(from)?.1;
        let indexed = |path: &str| self.files.contains_key(path) || self.has_below(path);
        (indexed(from) || !indexed(to)).then(|| origin.clone())
    }

    /// after a move: what was known stays with it, under whatever folder it is now.
    /// true if the records changed
    fn keep_origin(&mut self, to: &str, was: Option<Origin>) -> bool {
        let Some(origin) = self.lists.records.to_settle(to, was) else {
            return false;
        };
        Arc::make_mut(&mut self.lists.records).set_origin(to, origin);
        self.team.origins(&[to.to_owned()], &self.lists.records);
        self.report_team();
        true
    }

    fn save_moved(&mut self) -> Result<(), String> {
        let lists = self.lists.clone();
        self.save_lists(|store| store.rewrite_lists(&lists))
    }

    fn watch(&self, root: &str) -> notify::Result<RecommendedWatcher> {
        let events = self.events.clone();
        let name = root.to_owned();
        let mut watcher = notify::recommended_watcher(move |event| {
            let _ = events.send(Msg::Watch(name.clone(), event));
        })?;
        watcher.watch(Path::new(root), RecursiveMode::Recursive)?;
        Ok(watcher)
    }

    /// watches and scans a root that can be read and has no watcher
    fn connect(&mut self, root: &str) {
        self.offline.remove(root);
        // watched first, so that nothing changing during the scan is missed
        match self.watch(root) {
            Ok(watcher) => {
                self.watchers.insert(root.to_owned(), watcher);
                self.unwatchable.remove(root);
            }
            Err(e) => {
                if !self.unwatchable.insert(root.to_owned()) {
                    return;
                }
                self.error(format!("Can't watch {root}: {e}"));
            }
        }
        self.scan(PathBuf::from(root));
    }

    fn disconnect(&mut self, root: &str) {
        self.watchers.remove(root);
        self.unwatchable.remove(root);
        self.offline.remove(root);
    }

    fn lost(&mut self, root: &str) {
        let new = !self.offline.contains(root);
        self.disconnect(root);
        self.offline.insert(root.to_owned());
        if new {
            self.publish_library();
        }
    }

    /// each root on a thread of its own, so one dead share holds up only itself
    fn probe(&mut self) {
        if self.roots.is_empty() {
            self.probe_at = Some(Instant::now() + RECHECK);
            return;
        }
        self.probe_at = None;
        for root in self.roots.clone() {
            self.ask_probe(root);
        }
    }

    fn ask_probe(&self, root: String) {
        let events = self.events.clone();
        thread::spawn(move || {
            let readable = fs::read_dir(&root).is_ok();
            let logs = fs::read_dir(Path::new(&root).join(team::DIR));
            let offered = logs.into_iter().flatten().flatten().any(|entry| {
                let name = entry.file_name();
                name.to_string_lossy().ends_with(".log")
            });
            let _ = events.send(Msg::Probed(root, readable, offered));
        });
    }

    fn probed(&mut self, root: String, readable: bool, offered: bool) {
        self.probe_at = Some(Instant::now() + RECHECK);
        if !self.roots.contains(&root) {
            return;
        }
        if self.team.offer(&root, offered) {
            self.publish_lists();
        }
        if !readable {
            self.lost(&root);
        } else if !self.watchers.contains_key(&root) {
            let was_offline = self.offline.contains(&root);
            self.connect(&root);
            if was_offline {
                self.publish_library();
            }
        }
    }

    fn scan(&mut self, dir: PathBuf) {
        let _ = self.scanner.send(dir.clone());
        self.jobs.push_back(dir);
        self.publish_scanning();
    }

    /// small folders picked up by the watchers are not worth reporting
    fn publish_scanning(&mut self) {
        let jobs = self.jobs.iter().filter_map(|dir| dir.to_str());
        let root = jobs
            .filter(|dir| self.roots.iter().any(|r| r == dir))
            .map(str::to_owned)
            .next();
        if root != self.scanning {
            self.scanning.clone_from(&root);
            (self.publish)(Update::Scanning(root));
        }
    }

    fn scanned(&mut self, dir: &Path, found: Scan) {
        let Some(text) = dir.to_str() else {
            return;
        };
        let is_root = self.roots.iter().any(|r| r == text);
        // the folder may have been removed from the index meanwhile
        if !is_root && !self.roots.iter().any(|r| text.starts_with(&prefix(r))) {
            return;
        }
        if found.failed.first().is_some_and(|f| f == text) {
            if is_root {
                return self.lost(text);
            }
            // gone since it was queued, the watcher reports that
            if !dir.exists() {
                return;
            }
        }
        let mut changes = Changes::default();
        self.sync(text, found, &mut changes);
        self.commit(changes);
    }

    fn drop_folders(&mut self, paths: Vec<PathBuf>) {
        let (folders, files): (Vec<_>, Vec<_>) = paths.into_iter().partition(|p| p.is_dir());
        if !files.is_empty() {
            self.error("Only folders can be added, not single files.".into());
        }
        for folder in folders {
            self.add(&folder);
        }
    }

    fn add(&mut self, path: &Path) {
        let Some(root) = normalize(path).filter(|p| Path::new(p).is_dir()) else {
            self.error(format!("Can't open folder {}", path.display()));
            return;
        };
        let lower = prefix(&root).to_lowercase();
        let parent = self
            .roots
            .iter()
            .find(|r| lower.starts_with(&prefix(r).to_lowercase()))
            .cloned();
        if let Some(parent) = parent {
            // already indexed, but a way to say that it is back
            if !self.watchers.contains_key(&parent) {
                let was_offline = self.offline.contains(&parent);
                self.unwatchable.remove(&parent);
                self.connect(&parent);
                if was_offline {
                    self.publish_library();
                }
            } else if prefix(&parent).to_lowercase() == lower {
                self.error(format!("{root} is already added."));
            } else {
                self.error(format!("{root} is already added, inside {parent}."));
            }
            return;
        }

        let mut changes = Changes::default();
        let (children, mut roots): (Vec<String>, Vec<String>) = std::mem::take(&mut self.roots)
            .into_iter()
            .partition(|r| prefix(r).to_lowercase().starts_with(&lower));
        // files of the folders being replaced take the new root's letter case
        let mut listed = false;
        for child in children {
            self.disconnect(&child);
            self.team.offer(&child, false);
            let below = prefix(&child);
            listed |= self.move_lists(|path| {
                let inside = path == child || path.starts_with(&below);
                recase(path, &root).filter(|new| inside && new != path)
            });
            for old in self.below(&child) {
                if let Some(new) = recase(&old, &root).filter(|new| *new != old) {
                    self.move_file(&old, new, &mut changes);
                }
            }
        }
        if listed {
            let _ = self.save_moved();
        }
        roots.push(root.clone());
        roots.sort_unstable();
        self.roots = roots;
        changes.roots = Some(self.roots.clone());
        // saved before the scan, which may take long or never finish
        self.commit(changes);
        self.connect(&root);
    }

    fn rescan(&mut self, root: String) {
        if !self.roots.contains(&root) {
            return;
        }
        if self.watchers.contains_key(&root) {
            self.scan(PathBuf::from(root));
        } else {
            // look for it on a thread, so that a dead drive holds nothing up
            self.unwatchable.remove(&root);
            self.ask_probe(root);
        }
    }

    fn remove(&mut self, root: &str) {
        let Some(i) = self.roots.iter().position(|r| r == root) else {
            return;
        };
        self.roots.remove(i);
        self.disconnect(root);
        let shared = self.team.within(root);
        if self.team.offer(root, false) || !shared.is_empty() {
            shared.iter().for_each(|path| self.leave_team(path));
            self.publish_lists();
        }
        let mut changes = Changes {
            roots: Some(self.roots.clone()),
            ..Changes::default()
        };
        for path in self.below(root) {
            self.drop_file(&path, &mut changes);
        }
        self.commit(changes);
        self.publish_scanning();
    }

    /// brings the index below a folder in line with a fresh scan of it
    fn sync(&mut self, dir: &str, found: Scan, changes: &mut Changes) {
        let mut gone: HashSet<String> = self.below(dir).into_iter().collect();
        // the first look at a new source folder says nothing about what just came
        let keep = !gone.is_empty() || !self.roots.iter().any(|r| r == dir);
        let mut fresh = Vec::new();
        for file in found.files {
            gone.remove(&file.path);
            if keep && !self.files.contains_key(&file.path) {
                fresh.push(file.path.clone());
            }
            self.put(file, changes);
        }
        if let Some(first) = found.failed.first() {
            for failed in &found.failed {
                gone.remove(failed);
                for path in self.below(failed) {
                    gone.remove(&path);
                }
            }
            let more = match found.failed.len() - 1 {
                0 => String::new(),
                n => format!(" and {n} more"),
            };
            self.error(format!(
                "Can't read {first}{more}, keeping what was indexed"
            ));
        }
        // what is packed in a zip is not on disk, it stays while its zip is there
        let held: Vec<String> = gone
            .iter()
            .filter(|path| self.zip_of(path).is_some_and(|zip| !gone.contains(zip)))
            .cloned()
            .collect();
        for path in held {
            gone.remove(&path);
        }
        let dropped: Vec<_> = gone
            .iter()
            .filter_map(|path| self.files.get(path).cloned())
            .collect();
        let loose = dropped.iter().filter(|f| self.zip_of(&f.path).is_none());
        let loose = loose.cloned().collect();
        for path in gone {
            self.drop_file(&path, changes);
        }
        self.recased(&dropped, changes);
        self.recent.add(loose, fresh);
    }

    /// a path found under other capitals than the index has was renamed while nothing
    /// watched; the lists follow, for the folders above it too
    fn recased(&mut self, dropped: &[Arc<File>], changes: &Changes) {
        if dropped.is_empty() || changes.put.is_empty() {
            return;
        }
        let was: HashMap<String, &Arc<File>> = dropped
            .iter()
            .map(|file| (file.path.to_lowercase(), file))
            .collect();
        let mut moved = HashMap::new();
        for file in &changes.put {
            let same = |old: &&&Arc<File>| old.size == file.size && old.modified == file.modified;
            let Some(old) = was.get(&file.path.to_lowercase()).filter(same) else {
                continue;
            };
            let (mut from, mut to) = (String::new(), String::new());
            for (a, b) in old.path.split('\\').zip(file.path.split('\\')) {
                from.push_str(a);
                to.push_str(b);
                if from != to {
                    moved.insert(from.clone(), to.clone());
                }
                from.push('\\');
                to.push('\\');
            }
        }
        // a folder that still has files is another one, where the disk tells capitals apart
        moved.retain(|from, _| !self.has_below(from));
        if !moved.is_empty() && self.move_lists(|path| moved.get(path).cloned()) {
            let _ = self.save_moved();
        }
    }

    /// whether any file is indexed below `dir`, without going through them
    fn has_below(&self, dir: &str) -> bool {
        let prefix = prefix(dir);
        self.files
            .range::<str, _>((Bound::Included(prefix.as_str()), Bound::Unbounded))
            .next()
            .is_some_and(|(path, _)| path.starts_with(&prefix))
    }

    fn below(&self, dir: &str) -> Vec<String> {
        let prefix = prefix(dir);
        self.files
            .range::<str, _>((Bound::Included(prefix.as_str()), Bound::Unbounded))
            .map(|(path, _)| path)
            .take_while(|path| path.starts_with(&prefix))
            .cloned()
            .collect()
    }

    fn put(&mut self, file: File, changes: &mut Changes) {
        let old = self.files.get(&file.path);
        let same = old.is_some_and(|old| old.size == file.size && old.modified == file.modified);
        if !same {
            // a changed archive is listed again
            if old.is_some() && packed::is_archive(&file.path) {
                for path in self.below(&file.path) {
                    self.drop_file(&path, changes);
                }
            }
            let file = Arc::new(file);
            self.files.insert(file.path.clone(), file.clone());
            changes.put.push(file);
        }
    }

    fn drop_file(&mut self, path: &str, changes: &mut Changes) {
        if self.files.remove(path).is_some() {
            changes.remove.push(path.to_owned());
        }
    }

    fn move_file(&mut self, old: &str, new: String, changes: &mut Changes) {
        if let Some(file) = self.files.get(old) {
            let mut moved = File::new(new, file.size, file.modified);
            if let Some(class) = &file.class {
                moved.set_class(class.clone());
            }
            self.drop_file(old, changes);
            self.put(moved, changes);
        }
    }

    fn collect(&mut self, root: String, event: notify::Result<notify::Event>, to: &mut Pending) {
        let event = match event {
            Ok(event) if !event.need_rescan() => event,
            Ok(_) => {
                // events were lost; a scan that has not started yet will do
                let queued = self.jobs.iter().skip(1).any(|d| d == Path::new(&root));
                if !queued && self.watchers.contains_key(&root) {
                    self.scan(PathBuf::from(root));
                }
                return;
            }
            // the next look at the roots watches it again, or reports it gone
            Err(_) => {
                self.watchers.remove(&root);
                return;
            }
        };
        if event.kind.is_remove() && event.paths.iter().any(|p| p == Path::new(&root)) {
            self.watchers.remove(&root);
        }
        // windows sends the two halves of a rename one right after the other
        match (event.kind, event.paths.as_slice()) {
            (EventKind::Modify(ModifyKind::Name(RenameMode::From)), [from]) => {
                to.from.insert(root.clone(), from.clone());
            }
            (EventKind::Modify(ModifyKind::Name(RenameMode::To)), [new]) => {
                if let Some(old) = to.from.remove(&root) {
                    to.renames.push((root.clone(), old, new.clone()));
                }
            }
            (EventKind::Modify(ModifyKind::Name(RenameMode::Both)), [old, new]) => {
                to.renames.push((root.clone(), old.clone(), new.clone()));
            }
            _ => {}
        }
        // windows reports a folder as modified whenever something in it changes,
        // and those changes arrive as events of their own
        let deep = !matches!(
            event.kind,
            EventKind::Access(_)
                | EventKind::Modify(
                    ModifyKind::Any | ModifyKind::Data(_) | ModifyKind::Metadata(_)
                )
        );
        for path in event.paths {
            let mut parts = path.components().map(|c| c.as_os_str());
            if !parts.any(|p| p.eq_ignore_ascii_case(team::DIR)) {
                *to.paths.entry(path).or_default() |= deep;
            }
        }
    }

    fn flush(&mut self, pending: Pending) {
        let mut changes = Changes::default();
        let mut listed = false;
        for (root, old, new) in &pending.renames {
            listed |= self.follow(root, old, new, &mut changes);
        }
        for (root, old, new) in self.moved_folders(&pending.paths) {
            listed |= self.follow(&root, &old, &new, &mut changes);
        }
        if listed {
            let _ = self.save_moved();
        }
        // noted before the index forgets what went and takes in what came
        let (mut gone, mut fresh) = (Vec::new(), Vec::new());
        for path in pending.paths.keys().filter_map(|path| path.to_str()) {
            if !self.files.contains_key(path) {
                fresh.push(path.to_owned());
            }
            if missing(path) {
                gone.extend(self.files.get(path).cloned());
                gone.extend(self.below(path).iter().map(|p| self.files[p].clone()));
            }
        }
        // what is packed in a zip follows its zip
        gone.retain(|file| self.zip_of(&file.path).is_none());
        let mut scanned: Option<PathBuf> = None;
        for (path, deep) in pending.paths {
            // sorted, so the content of a scanned folder follows right after it
            if !scanned.as_ref().is_some_and(|dir| path.starts_with(dir))
                && self.touch(&path, deep, &mut changes)
            {
                scanned = Some(path);
            }
        }
        // a copy may reach its full size after the original went, on another drive's watcher
        self.recent.added |= !changes.is_empty();
        self.commit(changes);
        fresh.retain(|path| self.files.contains_key(path));
        self.recent.add(gone, fresh);
        self.follow_pairs();
    }

    /// takes the lists along with files that went and came under other paths, also in
    /// different batches or scans
    fn follow_pairs(&mut self) {
        // a scan still to come may find another file like one of them
        if !self.jobs.is_empty() || !std::mem::take(&mut self.recent.added) {
            return;
        }
        self.recent.forget_old();
        let came = self.recent.came.iter();
        let came = came.filter_map(|(_, path)| self.files.get(path));
        let mut new: HashMap<&str, &Arc<File>> =
            came.map(|file| (file.path.as_str(), file)).collect();
        // only what could be paired is looked up on disk
        let like: HashSet<_> = new.values().map(|f| (f.size, f.modified)).collect();
        // an unplugged or renamed root makes everything look gone
        let mut readable = HashMap::new();
        let went = self.recent.went.iter().map(|(_, file)| file);
        let old: HashMap<&str, &Arc<File>> = went
            .filter(|file| {
                let mut roots = self.roots.iter();
                like.contains(&(file.size, file.modified))
                    && missing(&file.path)
                    && roots
                        .find(|r| file.path.starts_with(&prefix(r)))
                        .is_some_and(|r| {
                            *readable.entry(r).or_insert_with(|| fs::read_dir(r).is_ok())
                        })
            })
            .map(|file| (file.path.as_str(), file))
            .collect();
        if old.is_empty() {
            return;
        }
        new.retain(|path, _| !old.contains_key(path));
        let old: Vec<_> = old.into_values().cloned().collect();
        let new: Vec<_> = new.into_values().cloned().collect();
        let entries: Vec<crate::moves::Entry> = pairs::pair(&old, &new, self.files.values())
            .into_iter()
            .map(|(from, to)| crate::moves::Entry {
                from,
                to,
                created: None,
            })
            .collect();
        if entries.is_empty() {
            return;
        }
        self.recent.forget(&entries);
        // not `origin_before`: the old path has left the index and the new one is in it
        let origins: Vec<_> = entries
            .iter()
            .map(|e| {
                let was = self.lists.records.origin(&e.from);
                (e.to.as_str(), was.map(|(_, origin)| origin.clone()))
            })
            .collect();
        let map = crate::moves::Moved::new(&entries);
        let mut changed = self.move_lists(|path| map.get(path));
        for (to, was) in origins {
            changed |= self.keep_origin(to, was);
        }
        if changed {
            // a failed save is reported where it happens
            let _ = self.save_moved();
        }
    }

    /// a folder moved to another parent comes as one removed and one added folder. they
    /// are the same when every indexed file of the old one is in the new one as it was
    fn moved_folders(&self, paths: &BTreeMap<PathBuf, bool>) -> Vec<(String, PathBuf, PathBuf)> {
        // only a folder with indexed files can be told again, so nothing else is looked up
        let mut gone: BTreeMap<&Path, &str> = paths
            .keys()
            .filter_map(|path| Some((path.as_path(), path.to_str()?)))
            .filter(|(path, text)| {
                self.has_below(text)
                    && fs::symlink_metadata(path).is_err_and(|e| e.kind() == ErrorKind::NotFound)
            })
            .collect();
        if gone.is_empty() {
            return Vec::new();
        }
        // an unplugged or renamed root makes everything look gone
        let readable: Vec<String> = self
            .roots
            .iter()
            .filter(|r| fs::read_dir(r).is_ok())
            .map(|r| prefix(r))
            .collect();
        gone.retain(|_, text| readable.iter().any(|r| text.starts_with(r)));
        let names: HashSet<_> = gone.keys().filter_map(|path| path.file_name()).collect();
        let mut added: HashMap<_, Vec<&PathBuf>> = HashMap::new();
        for (path, deep) in paths {
            if let Some(name) = path.file_name()
                && *deep
                && names.contains(name)
                && !gone.contains_key(path.as_path())
                && fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
            {
                added.entry(name).or_default().push(path);
            }
        }
        // folders of one name ask for the same files
        let mut seen: HashMap<PathBuf, Option<(u64, i64)>> = HashMap::new();
        let mut look = |at: PathBuf| {
            *seen.entry(at).or_insert_with_key(|at| {
                let meta = fs::symlink_metadata(at).ok().filter(|m| m.is_file())?;
                let file = scan::file(String::new(), &meta);
                Some((file.size, file.modified))
            })
        };
        let mut pairs = Vec::new();
        for (old, from) in gone {
            let Some(named) = old.file_name().and_then(|name| added.get(name)) else {
                continue;
            };
            let mut files = self.below(from);
            files.retain(|path| self.zip_of(path).is_none());
            // empty files are alike, so they prove nothing
            if files.iter().all(|path| self.files[path].size == 0) {
                continue;
            }
            let cut = prefix(from).len();
            let mut fits = named.iter().filter(|new| {
                files.iter().all(|path| {
                    let was = &self.files[path];
                    look(new.join(&path[cut..])) == Some((was.size, was.modified))
                })
            });
            // and nothing to choose between two
            if let (Some(new), None) = (fits.next(), fits.next())
                && let Some(root) = self
                    .roots
                    .iter()
                    .find(|r| new.to_string_lossy().starts_with(&prefix(r)))
            {
                pairs.push((root.clone(), old.to_path_buf(), (*new).clone()));
            }
        }
        // one added folder cannot be two removed ones
        let mut taken: HashMap<PathBuf, usize> = HashMap::new();
        for pair in &pairs {
            *taken.entry(pair.2.clone()).or_default() += 1;
        }
        pairs.retain(|pair| taken[&pair.2] == 1);
        pairs
    }

    /// takes the lists, and the index, along with a renamed file or folder;
    /// true if the lists changed
    fn follow(&mut self, root: &str, old: &Path, new: &Path, changes: &mut Changes) -> bool {
        let (Some(from), Some(to)) = (old.to_str(), new.to_str()) else {
            return false;
        };
        // a program saving a file often renames it away and writes it anew
        if old.exists() && !renamed_case(old, root) {
            return false;
        }
        let below = prefix(from);
        let moved = |path: &str| {
            if path == from {
                return Some(to.to_owned());
            }
            let rest = path.strip_prefix(&below)?;
            Some(format!("{}{rest}", prefix(to)))
        };
        let was = self.origin_before(from, to);
        let mut listed = self.move_lists(moved);
        listed |= self.keep_origin(to, was);
        // moved in the index at once, so that nothing disappears while a folder is scanned
        let name = new.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        if new.exists() && !renamed_case(new, root) && !scan::skipped(name) {
            // what was packed goes when the new name is no archive any more
            let unzipped = self.files.contains_key(from)
                && packed::is_archive(from)
                && !packed::is_archive(to);
            // an archive goes before what is packed in it, which it would otherwise drop
            let mut paths = vec![from.to_owned()];
            paths.extend(self.below(from));
            for path in paths {
                if unzipped && path != from {
                    self.drop_file(&path, changes);
                } else if let Some(new) = moved(&path) {
                    self.move_file(&path, new, changes);
                }
            }
        }
        listed
    }

    /// updates one path from the disk, true if it is to be scanned as a folder
    fn touch(&mut self, path: &Path, deep: bool, changes: &mut Changes) -> bool {
        let lossy = path.to_string_lossy();
        let Some(root) = self.roots.iter().find(|r| lossy.starts_with(&prefix(r))) else {
            return false;
        };
        let root = root.clone();
        if lossy[prefix(&root).len()..].split('\\').any(scan::skipped) {
            return false;
        }
        let lower = lossy.to_lowercase();
        if lower == self.own || lower.starts_with(&prefix(&self.own)) {
            return false;
        }
        let Some(text) = path.to_str().map(str::to_owned) else {
            self.error(format!("Can't read {lossy}, its name is not valid"));
            return false;
        };
        let meta = match fs::symlink_metadata(path) {
            // a link, or the old spelling of a name that only changed its letter case
            Ok(meta) if meta.is_symlink() || renamed_case(path, &root) => None,
            Ok(meta) => Some(meta),
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => {
                self.error(format!("Can't read {text}, keeping what was indexed: {e}"));
                return false;
            }
        };
        match meta {
            Some(meta) if meta.is_dir() => {
                self.drop_file(&text, changes);
                if deep {
                    self.scan(path.to_owned());
                }
                deep
            }
            Some(meta) => {
                // what is packed in an archive is left to `put`
                if !(packed::is_archive(&text) && self.files.contains_key(&text)) {
                    for old in self.below(&text) {
                        self.drop_file(&old, changes);
                    }
                }
                self.put(scan::file(text, &meta), changes);
                false
            }
            None => {
                // an unplugged or renamed root makes everything look gone
                if fs::read_dir(&root).is_ok() {
                    self.drop_file(&text, changes);
                    for old in self.below(&text) {
                        self.drop_file(&old, changes);
                    }
                }
                false
            }
        }
    }
}

fn missing(path: &str) -> bool {
    fs::symlink_metadata(path).is_err_and(|e| e.kind() == ErrorKind::NotFound)
}

/// the path with its leading folders spelled as in `root`
fn recase(path: &str, root: &str) -> Option<String> {
    // counts the empty parts of a network path too
    let depth = prefix(root).matches('\\').count();
    let rest = path.splitn(depth + 1, '\\').nth(depth)?;
    Some(format!("{}{rest}", prefix(root)))
}

/// whether the disk spells some part of the path below `root` differently
fn renamed_case(path: &Path, root: &str) -> bool {
    let below = path.components().count() - Path::new(root).components().count();
    fs::canonicalize(path).is_ok_and(|real| {
        !real
            .components()
            .rev()
            .take(below)
            .eq(path.components().rev().take(below))
    })
}

/// absolute, backslashes, no trailing one except on a drive root
fn normalize(path: &Path) -> Option<String> {
    let mut text = std::path::absolute(path).ok()?.to_str()?.to_owned();
    while text.ends_with('\\') {
        text.pop();
    }
    if text.as_bytes().get(1) == Some(&b':') {
        text[..1].make_ascii_uppercase();
    }
    if text.ends_with(':') {
        text.push('\\');
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(test: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/unit-test")
            .join(format!("{}-{test}", std::process::id()));
        fs::create_dir_all(dir.join("lib")).unwrap();
        dir
    }

    /// an indexer whose scans run `after` once the disk is read
    fn start(dir: &Path, after: impl Fn() + Send + 'static) -> (Indexer, Receiver<Update>) {
        let (tx, rx) = mpsc::channel();
        let publish = move |update| {
            let _ = tx.send(update);
        };
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let indexer = Indexer::launch(dir.join("data"), publish, stop, move |path| {
            let found = scan::scan(path, "", &flag);
            after();
            found
        });
        (indexer, rx)
    }

    // here and not with the others: the switch is for the whole process
    #[test]
    fn switching_zips_off_drops_what_is_in_them_until_on_again() {
        let dir = temp("zips");
        let path = dir.join("lib").join("a.zip");
        let mut zip = zip::ZipWriter::new(fs::File::create(path).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("in.png", options).unwrap();
        zip.finish().unwrap();
        let (indexer, updates) = start(&dir, || {});
        indexer.add_folder(dir.join("lib"));
        let count = |wanted| loop {
            let update = updates.recv_timeout(Duration::from_secs(10)).unwrap();
            if let Update::Library(library) = update
                && library.files.len() == wanted
            {
                break;
            }
        };
        count(2);
        indexer.look_in_zips(false);
        count(1);
        indexer.look_in_zips(true);
        count(2);
    }

    #[test]
    fn recasing_a_network_path() {
        let recased = |path, root| recase(path, root).unwrap();
        assert_eq!(
            recased(r"\\nas\assets\props\a.png", r"\\NAS\Assets"),
            r"\\NAS\Assets\props\a.png"
        );
        assert_eq!(recased(r"d:\x\a.png", r"D:\"), r"D:\x\a.png");
        assert_eq!(recased(r"d:\x\a.png", r"D:\X"), r"D:\X\a.png");
    }

    #[test]
    #[ignore = "a timing, run with --ignored --nocapture"]
    fn five_thousand_moves_are_applied_to_a_million_files() {
        let mut files: BTreeMap<String, Arc<File>> = (0..1_000_000)
            .map(|i| {
                let path = format!(r"D:\Lib\pack{:03}\tex_{i}.png", i / 10_000);
                (path.clone(), Arc::new(File::new(path, 1, 1)))
            })
            .collect();
        let entries: Vec<crate::moves::Entry> = files
            .keys()
            .step_by(200)
            .map(|from| crate::moves::Entry {
                from: from.clone(),
                to: from.replace(r"\Lib\", r"\Lib\sorted\"),
                created: None,
            })
            .collect();
        let clock = Instant::now();
        let changes = remap(&mut files, &crate::moves::Moved::new(&entries));
        println!(
            "applied to the index without its save: {:?}",
            clock.elapsed()
        );
        assert_eq!((changes.put.len(), files.len()), (5000, 1_000_000));
    }

    /// a worker with no thread, for timing one step over a made-up index
    fn bare_worker(dir: &Path) -> Worker {
        Worker {
            data_dir: dir.join("data"),
            own: String::new(),
            roots: vec![r"D:\Lib".into()],
            offline: BTreeSet::new(),
            files: BTreeMap::new(),
            lists: Lists::default(),
            next_id: 1,
            store: None,
            watchers: HashMap::new(),
            unwatchable: HashSet::new(),
            jobs: VecDeque::new(),
            scanning: None,
            scanner: mpsc::channel().0,
            classer: mpsc::channel().0,
            lister: mpsc::channel().0,
            probe_at: None,
            events: mpsc::channel().0,
            team: Team::default(),
            recent: Recent::default(),
            publish: Box::new(|_| {}),
        }
    }

    #[test]
    fn a_folder_that_still_has_files_is_not_taken_for_a_recased_one() {
        let mut worker = bare_worker(&temp("cased"));
        let file = |path: &str, size| File::new(path.into(), size, 1);
        for (path, size) in [
            (r"D:\Lib\Kit\a.png", 1),
            (r"D:\Lib\Kit\b.png", 2),
            (r"D:\Lib\Kit\c.png", 5),
        ] {
            worker.files.insert(path.into(), Arc::new(file(path, size)));
        }
        let tagged = |paths: [&str; 2]| Arc::new(BTreeSet::from(paths.map(str::to_owned)));
        worker.lists.favourites = vec![r"D:\Lib\Kit".into()];
        worker.lists.tags = vec![Tag {
            name: "kept".into(),
            files: tagged([r"D:\Lib\Kit\b.png", r"D:\Lib\Kit\c.png"]),
        }];
        let found = Scan {
            files: vec![
                file(r"D:\Lib\Kit\a.png", 1),
                file(r"D:\Lib\kit\b.png", 3),
                file(r"D:\Lib\kit\c.png", 5),
            ],
            failed: Vec::new(),
        };
        worker.sync(r"D:\Lib", found, &mut Changes::default());
        assert_eq!(worker.lists.favourites, [r"D:\Lib\Kit"]);
        let kept = tagged([r"D:\Lib\Kit\b.png", r"D:\Lib\kit\c.png"]);
        assert_eq!(worker.lists.tags[0].files, kept);
    }

    /// indexes a file under `old` as it is found at `new`, and reports both folders
    fn moved_in(
        worker: &mut Worker,
        old: &Path,
        new: &Path,
        name: &str,
    ) -> BTreeMap<PathBuf, bool> {
        let found = scan::file(String::new(), &fs::metadata(new.join(name)).unwrap());
        let path = old.join(name).to_str().unwrap().to_owned();
        let file = Arc::new(File::new(path.clone(), found.size, found.modified));
        worker.files.insert(path, file);
        BTreeMap::from([(old.to_owned(), false), (new.to_owned(), true)])
    }

    #[test]
    fn an_empty_file_is_no_proof_of_a_moved_folder() {
        let lib = temp("emptyproof").join("lib");
        let new = lib.join(r"B\Kit");
        fs::create_dir_all(&new).unwrap();
        fs::write(new.join(".keep"), "").unwrap();
        let mut worker = bare_worker(&lib);
        worker.roots = vec![lib.to_str().unwrap().to_owned()];
        let paths = moved_in(&mut worker, &lib.join(r"A\Kit"), &new, ".keep");
        assert!(worker.moved_folders(&paths).is_empty());
    }

    #[test]
    fn a_library_folder_that_cannot_be_read_has_not_moved_anything() {
        let dir = temp("unplugged");
        let (lib, away) = (dir.join("lib"), dir.join("away"));
        let new = lib.join("Kit");
        fs::create_dir_all(&new).unwrap();
        fs::write(new.join("a.png"), "a").unwrap();
        let mut worker = bare_worker(&dir);
        worker.roots = [&lib, &away].map(|r| r.to_str().unwrap().to_owned()).into();
        let paths = moved_in(&mut worker, &away.join("Kit"), &new, "a.png");
        assert!(worker.moved_folders(&paths).is_empty());
        fs::create_dir_all(&away).unwrap();
        assert_eq!(worker.moved_folders(&paths).len(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[ignore = "a timing, run with --ignored --nocapture"]
    fn four_thousand_new_folders_are_paired_quickly() {
        let lib = temp("newfolders").join("lib");
        let mut worker = bare_worker(&lib);
        worker.roots = vec![lib.to_str().unwrap().to_owned()];
        let mut paths = BTreeMap::new();
        for i in 0..4000 {
            let new = lib.join(format!("kit{i:04}"));
            fs::create_dir_all(&new).unwrap();
            for n in 0..10 {
                fs::write(new.join(format!("{n}.png")), "x").unwrap();
                paths.insert(new.join(format!("{n}.png")), true);
            }
            paths.insert(new, true);
        }
        let other = lib.join("other");
        let path = other.join("x.png").to_str().unwrap().to_owned();
        let file = Arc::new(File::new(path.clone(), 1, 1));
        worker.files.insert(path, file);
        let mut slowest = Duration::ZERO;
        for label in ["nothing removed", "one folder removed"] {
            let clock = Instant::now();
            assert!(worker.moved_folders(&paths).is_empty());
            println!("{label}: {:?}", clock.elapsed());
            slowest = slowest.max(clock.elapsed());
            paths.insert(other.clone(), false);
        }
        fs::remove_dir_all(lib).unwrap();
        assert!(slowest < Duration::from_secs(2), "{slowest:?}");
    }

    #[test]
    #[ignore = "a timing, run with --ignored --nocapture"]
    fn two_hundred_folders_moved_in_a_million_files() {
        let dir = temp("folders");
        let lib = dir.join("lib");
        let mut worker = bare_worker(&dir);
        worker.roots = vec![lib.to_str().unwrap().to_owned()];
        let mut add = |path: PathBuf, size, modified| {
            let path = path.to_str().unwrap().to_owned();
            let file = Arc::new(File::new(path.clone(), size, modified));
            worker.files.insert(path, file);
        };
        let mut paths = BTreeMap::new();
        for i in 0..200 {
            let name = format!("kit{i:03}");
            let new = lib.join("new").join(&name);
            fs::create_dir_all(&new).unwrap();
            for n in 0..50 {
                let at = new.join(format!("{n}.png"));
                fs::write(&at, "x").unwrap();
                let found = scan::file(String::new(), &fs::metadata(&at).unwrap());
                let old = lib.join("old").join(&name).join(format!("{n}.png"));
                add(old, found.size, found.modified);
            }
            paths.insert(lib.join("old").join(&name), false);
            paths.insert(new, true);
        }
        for i in 0..990_000 {
            add(
                lib.join(format!(r"pack{:03}\tex_{i}.png", i / 10_000)),
                1,
                1,
            );
        }
        let clock = Instant::now();
        let found = worker.moved_folders(&paths);
        println!("200 folders of 50 files: {:?}", clock.elapsed());
        assert_eq!(found.len(), 200);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[ignore = "a timing, run with --ignored --nocapture"]
    fn a_scan_of_a_million_files_is_compared() {
        let dir = temp("million");
        let mut worker = bare_worker(&dir);
        let scan_of = |folder: &str| scan::Scan {
            files: (0..1_000_000)
                .map(|i| {
                    let pack = if i < 10_000 { folder } else { "pack" };
                    File::new(format!(r"D:\Lib\{pack}{:03}\tex_{i}.png", i / 10_000), 1, 1)
                })
                .collect(),
            failed: Vec::new(),
        };
        let mut time = |label: &str, found: scan::Scan| {
            let mut changes = Changes::default();
            let clock = Instant::now();
            worker.sync(r"D:\Lib", found, &mut changes);
            println!("{label}: {:?}", clock.elapsed());
        };
        time("first scan", scan_of("pack"));
        for _ in 0..3 {
            time("same again", scan_of("pack"));
        }
        time("10,000 with other capitals", scan_of("PACK"));
    }

    #[test]
    fn changes_during_a_scan_are_not_lost_to_its_result() {
        let dir = temp("stale");
        let lib = dir.join("lib");
        fs::write(lib.join("old.png"), "x").unwrap();
        let (changed, first) = (lib.clone(), AtomicBool::new(true));
        let (indexer, updates) = start(&dir, move || {
            if first.swap(false, Ordering::Relaxed) {
                fs::write(changed.join("new.png"), "x").unwrap();
                fs::remove_file(changed.join("old.png")).unwrap();
                // long enough for the watcher to report it and the batch to end
                thread::sleep(3 * BATCH);
            }
        });
        indexer.add_folder(lib);
        indexer.create_collection("made during the scan", Vec::new());
        let (mut names, mut listed_first, mut idle) = (Vec::new(), false, false);
        while !(idle && names == ["new.png"]) {
            match updates.recv_timeout(Duration::from_secs(10)).unwrap() {
                Update::Library(l) => names = l.files.iter().map(|f| f.name().to_owned()).collect(),
                Update::Lists(l) => listed_first |= !idle && !l.collections.is_empty(),
                Update::Scanning(dir) => idle = dir.is_none(),
                Update::Error(e) => panic!("{e}"),
            }
        }
        assert!(listed_first);
        // nothing comes after that would undo it
        while let Ok(update) = updates.recv_timeout(3 * BATCH) {
            if let Update::Library(l) = update {
                assert_eq!(l.files.len(), 1);
                assert_eq!(l.files[0].name(), "new.png");
            }
        }
        drop(indexer);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn dropping_abandons_a_scan_and_keeps_what_was_sent() {
        let dir = temp("abandon");
        fs::write(dir.join("lib/a.png"), "x").unwrap();
        let (indexer, updates) = start(&dir, || thread::sleep(Duration::from_secs(5)));
        indexer.add_folder(dir.join("lib"));
        indexer.create_collection("c", Vec::new());
        let time = Instant::now();
        drop(indexer);
        assert!(time.elapsed() < Duration::from_secs(3));
        drop(updates);

        let store = Store::open(&dir.join("data")).unwrap();
        assert_eq!(store.load().unwrap().0.len(), 1);
        assert_eq!(store.load_lists().unwrap().collections.len(), 1);
        drop(store);
        fs::remove_dir_all(dir).unwrap();
    }
}
