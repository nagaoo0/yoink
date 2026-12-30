//! the "Downloads inbox" window: new downloads, and where the user lets them go

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use rune::{
    El, FileDialogOptions, Key, KeyEvent, Latest, ScrollSpec, TextEdit, Tx, Waker, col, el, row,
    spacer, text,
};
use rune_kit::TextInput;
use yoink::inbox::{self, Advice, Download, Moved, Order, Watch, What};
use yoink::indexer::AgentHandle;
use yoink::library::{File, Kind};
use yoink::tagging::Tagging;
use yoink::thumbs::has_maker;

use crate::duplicates_view::{picture, tool_row, words};
use crate::format::{grouped, size_label};
use crate::list::small_thumbnail;
use crate::state::{Place, State, parent_folder};
use crate::tag_settings::check_row;
use crate::theme;
use crate::toolbar::chip;
use crate::widgets::{accent_button, button, filled_button, hline, note};

// thumbnails shown of what is in one download
const PICTURES: usize = 8;
// how often the window hears how far a move is
const PROGRESS_TICK: Duration = Duration::from_millis(200);

/// a download with what is shown of it, worked out off the window's thread as it can
/// hold thousands of files
pub struct Item {
    pub download: Arc<Download>,
    pictures: Vec<Arc<File>>,
    about: String,
}

/// what the user has chosen for one download
#[derive(Default)]
pub struct Draft {
    pub name: TextEdit,
    /// none until it has been looked for
    pub advice: Option<Advice>,
    pub folder: Option<String>,
    /// a folder the user chose that was not suggested
    pub other: Option<String>,
    /// and whether each one is to be given
    pub tags: Vec<(String, bool)>,
    pub tag: TextEdit,
    pub error: Option<String>,
}

struct Job {
    order: Order,
    tags: Vec<String>,
}

struct Running {
    path: String,
    size: u64,
    done: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    result: Receiver<Result<Moved, String>>,
    thread: Option<JoinHandle<()>>,
    // the percent last drawn
    drawn: u64,
}

impl Running {
    fn percent(&self) -> u64 {
        let done = self.done.load(Ordering::Relaxed);
        (done.saturating_mul(100) / self.size.max(1)).min(100)
    }
}

/// the last download moved
pub struct Done {
    folder: String,
    /// set when it is one file
    file: Option<String>,
    note: Option<String>,
}

// "Show" was pressed, and the library may not have the folder yet
struct Goto {
    // where the user was: going elsewhere calls it off
    from: Place,
    folder: String,
    file: Option<String>,
}

#[derive(Default)]
pub struct Inbox {
    pub open: bool,
    /// the folder watched, or to be watched
    pub folder: Option<PathBuf>,
    /// newest first
    pub items: Vec<Item>,
    // bumped when the items change, for the virtual rows
    version: u64,
    pub shown: Option<String>,
    drafts: HashMap<String, Draft>,
    advice: Latest<(String, Advice)>,
    watch: Option<Watch>,
    found: Option<Receiver<Vec<Item>>>,
    queue: VecDeque<Job>,
    running: Option<Running>,
    pub done: Option<Done>,
    goto: Option<Goto>,
    waker: Option<Waker>,
}

impl Inbox {
    pub fn set_waker(&mut self, waker: Waker) {
        self.advice.set_waker(waker.clone());
        self.waker = Some(waker);
    }

    pub fn shown_item(&self) -> Option<&Item> {
        let path = self.shown.as_ref()?;
        self.items.iter().find(|i| &i.download.path == path)
    }

    pub fn draft(&self) -> Option<&Draft> {
        self.drafts.get(self.shown.as_ref()?)
    }

    pub fn draft_mut(&mut self) -> Option<&mut Draft> {
        self.drafts.get_mut(self.shown.as_ref()?)
    }

    // waiting for its turn or being moved
    fn taken(&self, path: &str) -> bool {
        self.running.as_ref().is_some_and(|r| r.path == path)
            || self.queue.iter().any(|j| j.order.download.path == path)
    }

    fn progress(&self, path: &str) -> Option<String> {
        match &self.running {
            Some(r) if r.path == path => Some(format!("Moving {}%", r.percent())),
            _ => self.taken(path).then(|| "Waiting".into()),
        }
    }

    // shows the first one if the one shown is gone, with a draft for it
    fn settle(&mut self) {
        if self.shown_item().is_none() {
            self.shown = self.items.first().map(|i| i.download.path.clone());
        }
        let Some(download) = self.shown_item().map(|i| i.download.clone()) else {
            return;
        };
        self.drafts
            .entry(download.path.clone())
            .or_insert_with(|| Draft {
                name: TextEdit::new(download.name.clone()),
                ..Draft::default()
            });
    }

    // drafts of what is no longer listed go, and advice can be asked for again
    fn changed(&mut self) {
        let items = &self.items;
        let before = self.drafts.len();
        self.drafts
            .retain(|path, _| items.iter().any(|i| &i.download.path == path));
        if self.drafts.len() < before {
            self.advice.cancel();
        }
        self.version += 1;
        self.settle();
    }

    fn remove(&mut self, path: &str) {
        let at = self.items.iter().position(|i| i.download.path == path);
        let Some(at) = at else { return };
        self.items.remove(at);
        // the one that moved up is shown next
        if self.shown.as_deref() == Some(path) {
            let next = self.items.get(at).or(self.items.last());
            self.shown = next.map(|i| i.download.path.clone());
        }
        self.changed();
    }
}

impl Drop for Inbox {
    fn drop(&mut self) {
        if let Some(mut running) = self.running.take() {
            running.stop.store(true, Ordering::Relaxed);
            // it takes back what it wrote
            if let Some(thread) = running.thread.take() {
                thread.join().ok();
            }
        }
    }
}

// the site a page is on
fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let site = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let site = site.rsplit('@').next().unwrap_or_default();
    let site = site.split(':').next().unwrap_or_default();
    site.strip_prefix("www.").unwrap_or(site)
}

fn files_label(n: usize) -> String {
    format!("{} {}", grouped(n), if n == 1 { "file" } else { "files" })
}

impl Item {
    pub fn new(download: Arc<Download>) -> Item {
        let rank = |f: &File| match f.kind {
            Kind::Model => 0,
            Kind::Texture => 1,
            _ => 2,
        };
        let mut pictures: Vec<Arc<File>> = Vec::new();
        for wanted in 0..3 {
            let fit = download.files.iter();
            let fit = fit.filter(|f| rank(f) == wanted && has_maker(&f.path));
            pictures.extend(fit.take(PICTURES - pictures.len()).cloned());
        }

        let mut counts = [0; 4];
        for file in &download.files {
            counts[match file.kind {
                Kind::Model => 0,
                Kind::Texture => 1,
                Kind::Audio => 2,
                _ => 3,
            }] += 1;
        }
        let words = [
            ("model", "models"),
            ("texture", "textures"),
            ("sound", "sounds"),
            ("other", "other"),
        ];
        let kinds: Vec<String> = counts
            .into_iter()
            .zip(words)
            .filter(|(n, _)| *n > 0)
            .map(|(n, (one, many))| format!("{} {}", grouped(n), if n == 1 { one } else { many }))
            .collect();
        let mut about = files_label(download.files.len());
        // "3 files: 3 other" says nothing
        if counts[3] < download.files.len() {
            about = format!("{about}: {}", kinds.join(", "));
        }
        about = format!("{about}. {}", size_label(download.size));
        if let Some(from) = &download.from {
            about = format!("{about}. From {}", host(from));
        }
        Item {
            download,
            pictures,
            about,
        }
    }
}

// runs one move and then tags what was moved
fn run(job: Job, roots: Vec<String>, handle: Option<AgentHandle>, waker: Option<Waker>) -> Running {
    let (tx, result) = mpsc::channel();
    let done = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let path = job.order.download.path.clone();
    let download = &job.order.download;
    // an archive is written out at its unpacked size
    let size = match download.what {
        What::Archive => download.files.iter().map(|f| f.size).sum(),
        _ => download.size,
    };
    let (moved_so_far, asked_to_stop) = (done.clone(), stop.clone());
    let thread = thread::spawn(move || {
        let wake = || {
            if let Some(waker) = &waker {
                waker();
            }
        };
        let moved = thread::scope(|scope| {
            let moving =
                scope.spawn(|| inbox::carry_out(&job.order, &roots, &moved_so_far, &asked_to_stop));
            while !moving.is_finished() {
                thread::sleep(PROGRESS_TICK);
                wake();
            }
            let failed = |_| Err("Moving failed. Look in both folders and try again.".into());
            moving.join().unwrap_or_else(failed)
        });
        let moved = moved.map(|mut moved| {
            for name in &job.tags {
                let tagged = handle.as_ref().map(|h| h.tag(name, moved.files.clone()));
                if let Some(Err(e)) = tagged {
                    let note = moved.note.get_or_insert_default();
                    *note = format!("{note} Could not add the tag {name}: {e}")
                        .trim_start()
                        .to_owned();
                }
            }
            moved
        });
        tx.send(moved).ok();
        wake();
    });
    Running {
        path,
        size,
        done,
        stop,
        result,
        thread: Some(thread),
        drawn: 0,
    }
}

impl State {
    pub fn open_inbox(&mut self) {
        self.inbox.open = true;
        self.inbox_folder();
        self.inbox.settle();
        self.ask_advice();
    }

    pub fn close_inbox(&mut self) {
        self.inbox.open = false;
    }

    // asked of windows only once it is needed
    fn inbox_folder(&mut self) -> Option<PathBuf> {
        if self.inbox.folder.is_none() {
            let chosen = self.settings.inbox_folder.as_ref().map(PathBuf::from);
            self.inbox.folder = chosen.or_else(inbox::downloads_folder);
        }
        self.inbox.folder.clone()
    }

    /// starts over on the folder chosen
    pub fn watch_downloads(&mut self) {
        self.forget_downloads();
        // a demo scene has nowhere to keep what was seen
        let (Some(folder), Some(dir)) = (self.inbox_folder(), self.data_dir.clone()) else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        let waker = self.inbox.waker.clone();
        self.inbox.found = Some(rx);
        self.inbox.watch = Some(Watch::start(folder, &dir, move |found| {
            let items = found.into_iter().map(Item::new).collect();
            if tx.send(items).is_ok()
                && let Some(waker) = &waker
            {
                waker();
            }
        }));
    }

    // what is being moved stays listed
    fn forget_downloads(&mut self) {
        self.inbox.watch = None;
        self.inbox.found = None;
        self.inbox_found(Vec::new());
    }

    pub fn start_watching(&mut self) {
        self.settings.inbox_on = true;
        self.save_settings();
        self.watch_downloads();
    }

    pub fn stop_watching(&mut self) {
        self.settings.inbox_on = false;
        self.save_settings();
        self.forget_downloads();
    }

    fn set_inbox_folder(&mut self, folder: PathBuf) {
        self.settings.inbox_folder = Some(folder.to_string_lossy().into_owned());
        self.save_settings();
        self.inbox.folder = Some(folder);
    }

    fn show_all_downloads(&mut self) {
        if let Some(watch) = &self.inbox.watch {
            watch.show_all();
        }
    }

    /// takes in the list of what is in the folder now
    pub fn inbox_found(&mut self, mut found: Vec<Item>) {
        let inbox = &mut self.inbox;
        // one being moved may be gone from the folder already, its row is still needed
        for (i, old) in std::mem::take(&mut inbox.items).into_iter().enumerate() {
            let path = &old.download.path;
            if inbox.taken(path) && !found.iter().any(|f| &f.download.path == path) {
                found.insert(i.min(found.len()), old);
            }
        }
        inbox.items = found;
        inbox.changed();
    }

    pub fn show_download(&mut self, path: &str) {
        self.inbox.shown = Some(path.to_owned());
        self.inbox.settle();
        self.ask_advice();
    }

    // for the download shown, if it has none yet
    fn ask_advice(&self) {
        let waiting = self.inbox.draft().is_some_and(|d| d.advice.is_none());
        let (true, true, Some(item), Some(dir)) = (
            self.inbox.open && waiting,
            self.loaded,
            self.inbox.shown_item(),
            &self.data_dir,
        ) else {
            return;
        };
        let (download, lib) = (item.download.clone(), self.lib.clone());
        let (lists, dir) = (self.lists.clone(), dir.clone());
        self.inbox
            .advice
            .request_if_changed(&download.path.clone(), move |path| {
                let vocab = Tagging::load(&dir).vocab_entries();
                let own: Vec<String> = lists.tags.iter().map(|t| t.name.clone()).collect();
                (path, inbox::advise(&download, &lib, &vocab, &own))
            });
    }

    /// fills in what the user has not chosen themselves
    pub fn inbox_advised(&mut self, path: &str, advice: Advice) {
        let Some(draft) = self.inbox.drafts.get_mut(path) else {
            return;
        };
        if draft.folder.is_none() {
            draft.folder = advice.places.first().map(|p| p.folder.clone());
        }
        let mut tags: Vec<(String, bool)> = advice.tags.iter().map(|t| (t.clone(), true)).collect();
        for (name, on) in draft.tags.drain(..) {
            match tags.iter_mut().find(|t| t.0.eq_ignore_ascii_case(&name)) {
                Some(tag) => tag.1 = on,
                None => tags.push((name, on)),
            }
        }
        draft.tags = tags;
        draft.advice = Some(advice);
    }

    /// a folder chosen in the dialog, which has to be in the library
    pub fn choose_place(&mut self, path: &str, folder: String) {
        let trimmed = folder.trim_end_matches('\\');
        let inside = self.lib.roots.iter().any(|root| {
            root.trim_end_matches('\\').eq_ignore_ascii_case(trimmed)
                || yoink::moves::below(&folder, root).is_some()
        });
        let Some(draft) = self.inbox.drafts.get_mut(path) else {
            return;
        };
        if !inside {
            draft.error = Some("Choose a folder inside your library.".into());
            return;
        }
        draft.error = None;
        draft.other = Some(folder.clone());
        draft.folder = Some(folder);
    }

    /// adds what is in the tag field, all of it or what is before the last comma
    fn add_download_tags(&mut self, all: bool) {
        let Some(draft) = self.inbox.draft_mut() else {
            return;
        };
        let typed = draft.tag.text.clone();
        let (names, rest) = if all {
            (typed.as_str(), "")
        } else if let Some(split) = typed.rsplit_once(',') {
            split
        } else {
            return;
        };
        for name in names.split(',').map(str::trim).filter(|n| !n.is_empty()) {
            match draft
                .tags
                .iter_mut()
                .find(|t| t.0.eq_ignore_ascii_case(name))
            {
                Some(tag) => tag.1 = true,
                None => draft.tags.push((name.to_owned(), true)),
            }
        }
        let rest = rest.trim_start().to_owned();
        draft.tag.replace_text(rest);
    }

    pub fn move_download(&mut self) {
        let keep = self.settings.inbox_keep_zips;
        let Some(download) = self.inbox.shown_item().map(|i| i.download.clone()) else {
            return;
        };
        let taken = self.inbox.taken(&download.path);
        let Some(draft) = self.inbox.draft_mut() else {
            return;
        };
        let name = draft.name.text.trim().to_owned();
        let (Some(folder), false, false) = (draft.folder.clone(), name.is_empty(), taken) else {
            return;
        };
        draft.error = None;
        let on = draft.tags.iter().filter(|t| t.1);
        let tags = on.map(|t| t.0.clone()).collect();
        let recycle = download.what == What::Archive && !keep;
        let order = Order {
            download,
            folder,
            name,
            recycle,
        };
        self.inbox.queue.push_back(Job { order, tags });
        self.run_next_move();
    }

    fn run_next_move(&mut self) {
        if self.inbox.running.is_some() {
            return;
        }
        if let Some(job) = self.inbox.queue.pop_front() {
            let handle = self.indexer.as_ref().map(|i| i.agent_handle());
            let waker = self.inbox.waker.clone();
            self.inbox.running = Some(run(job, self.lib.roots.clone(), handle, waker));
        }
    }

    fn stop_move(&mut self, path: &str) {
        match &self.inbox.running {
            Some(r) if r.path == path => r.stop.store(true, Ordering::Relaxed),
            _ => self.inbox.queue.retain(|j| j.order.download.path != path),
        }
    }

    /// leaves it in the folder and takes it off the list
    pub fn leave_download(&mut self, path: &str) {
        if let Some(watch) = &self.inbox.watch {
            watch.dismiss(path);
        }
        self.inbox.remove(path);
        self.ask_advice();
    }

    pub fn move_ended(&mut self, path: &str, stopped: bool, result: Result<Moved, String>) {
        match result {
            Ok(moved) => {
                // a zip that was kept must not come back
                if let Some(watch) = &self.inbox.watch {
                    watch.dismiss(path);
                }
                self.inbox.remove(path);
                let single = matches!(&moved.files[..], [one] if *one == moved.path);
                let folder = if single {
                    parent_folder(&moved.path).unwrap_or_default()
                } else {
                    moved.path.clone()
                };
                self.inbox.done = Some(Done {
                    folder,
                    file: single.then_some(moved.path),
                    note: moved.note,
                });
            }
            Err(e) => {
                if let Some(draft) = self.inbox.drafts.get_mut(path)
                    && !stopped
                {
                    draft.error = Some(e);
                }
            }
        }
    }

    fn show_moved(&mut self) {
        let Some(done) = &self.inbox.done else { return };
        self.inbox.goto = Some(Goto {
            from: self.place.clone(),
            folder: done.folder.clone(),
            file: done.file.clone(),
        });
        self.close_inbox();
        self.follow_goto();
    }

    // goes there once the library has it
    fn follow_goto(&mut self) -> bool {
        let Some(goto) = &self.inbox.goto else {
            return false;
        };
        if goto.from != self.place {
            self.inbox.goto = None;
            return false;
        }
        let files = &self.lib.files;
        let file = goto.file.as_ref().and_then(|path| {
            let at = files.binary_search_by(|f| f.path.cmp(path)).ok()?;
            Some(files[at].clone())
        });
        if !self.tree.contains(&goto.folder) || goto.file.is_some() && file.is_none() {
            return false;
        }
        let folder = goto.folder.clone();
        self.inbox.goto = None;
        self.set_place(Place::Folder(folder));
        if let Some(file) = file {
            self.cursor = Some(file.path.clone());
            self.selection.click_at(&[file], 0, false, false);
        }
        true
    }

    pub fn poll_inbox(&mut self) -> bool {
        let mut changed = false;
        let newest = self
            .inbox
            .found
            .as_ref()
            .and_then(|rx| rx.try_iter().last());
        if let Some(found) = newest {
            self.inbox_found(found);
            changed = true;
        }
        if let Some((path, advice)) = self.inbox.advice.take() {
            self.inbox_advised(&path, advice);
            changed = true;
        }
        if let Some(running) = &mut self.inbox.running {
            match running.result.try_recv() {
                Ok(result) => {
                    let path = running.path.clone();
                    let stopped = running.stop.load(Ordering::Relaxed);
                    self.inbox.running = None;
                    self.move_ended(&path, stopped, result);
                    self.run_next_move();
                    changed = true;
                }
                Err(_) => {
                    let percent = running.percent();
                    changed |= percent != running.drawn && self.inbox.open;
                    running.drawn = percent;
                }
            }
        }
        self.ask_advice();
        changed | self.follow_goto()
    }
}

/// the row in the sidebar
pub fn sidebar(s: &State) -> El {
    let mut row = tool_row("downloads-inbox", "Downloads inbox", None).on_press(State::open_inbox);
    if !s.inbox.items.is_empty() {
        row = row.child(
            text(grouped(s.inbox.items.len()))
                .font(theme::CAPTION)
                .color(theme::text_dim()),
        );
    }
    row
}

// the virtual rows and the button in them go by the same key
fn row_key(path: &str) -> String {
    format!("download-{path}")
}

fn download_row(s: &State, i: usize, scale: f32) -> El {
    let item = &s.inbox.items[i];
    let download = &item.download;
    let on = s.inbox.shown.as_ref() == Some(&download.path);
    let error = s.inbox.drafts.get(&download.path);
    let error = error.and_then(|d| d.error.clone());
    let (about, ink) = match (s.inbox.progress(&download.path), error) {
        (Some(progress), _) => (progress, theme::text()),
        (None, Some(error)) => (error, theme::danger()),
        (None, None) => {
            let files = files_label(download.files.len());
            let about = format!("{files}, {}", size_label(download.size));
            (about, theme::text_dim())
        }
    };
    let thumb = match item.pictures.first().or(download.files.first()) {
        Some(file) => small_thumbnail(s, file, theme::DUPLICATE_THUMB, scale),
        None => el()
            .w(theme::DUPLICATE_THUMB)
            .h(theme::DUPLICATE_THUMB)
            .shrink_by(0.0)
            .radius(theme::RADIUS)
            .fill(theme::well()),
    };
    let path = download.path.clone();
    button(row_key(&path), &download.name)
        .w_full()
        .h(theme::DUPLICATE_ROW_H)
        .px(theme::GAP_TIGHT)
        .gap(theme::GAP)
        .justify_start()
        .a11y_selected(on)
        .fill(if on {
            theme::selected()
        } else {
            theme::panel()
        })
        .child(thumb)
        .child(
            col()
                .w(0.0)
                .grow(1.0)
                .min_w(0.0)
                .child(
                    text(download.name.clone())
                        .w_full()
                        .truncate_middle()
                        .font(theme::LABEL)
                        .color(theme::text()),
                )
                .child(
                    text(about.clone())
                        .w_full()
                        .truncate()
                        .help_when_truncated(about)
                        .font(theme::CAPTION)
                        .color(ink),
                ),
        )
        .on_press(move |s: &mut State| s.show_download(&path))
}

fn list(s: &State, scale: f32) -> El {
    let rows = col()
        .w_full()
        .growth(rune::GrowthSpec::default())
        .virtual_rows(
            s.inbox.items.len(),
            theme::DUPLICATE_ROW_H,
            |s: &State, i| row_key(&s.inbox.items[i].download.path).into(),
            move |s: &State, i| download_row(s, i, scale),
        )
        .virtual_rows_version(s.inbox.version);
    col()
        .key("inbox-list")
        .w(theme::DUPLICATES_LIST_W)
        .shrink_by(0.0)
        .h_full()
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(rows)
}

fn section(title: &str) -> El {
    col().w_full().gap(theme::GAP_TIGHT).child(
        text(title.to_owned())
            .font(theme::SECTION)
            .color(theme::text_dim()),
    )
}

fn place_row(folder: &str, why: Option<&str>, on: bool) -> El {
    let mut mark = col()
        .size(theme::ICON, theme::ICON)
        .shrink_by(0.0)
        .radius(theme::ICON / 2.0)
        .border(theme::LINE_W, theme::line_strong())
        .center();
    if on {
        mark = mark.child(
            el().size(theme::DOT, theme::DOT)
                .radius(theme::DOT / 2.0)
                .fill(theme::text()),
        );
    }
    let mut about = col().w(0.0).grow(1.0).min_w(0.0).child(
        text(folder.to_owned())
            .w_full()
            .truncate_middle()
            .help_when_truncated(folder.to_owned())
            .font(theme::MONO)
            .color(theme::text()),
    );
    if let Some(why) = why {
        about = about.child(
            text(why.to_owned())
                .w_full()
                .truncate()
                .help_when_truncated(why.to_owned())
                .font(theme::CAPTION)
                .color(theme::text_dim()),
        );
    }
    let chosen = folder.to_owned();
    button(format!("place-{folder}"), folder)
        .role("radio")
        .checked(on)
        .w_full()
        .h(theme::PLACE_ROW_H)
        .px(theme::GAP_TIGHT)
        .gap(theme::GAP)
        .justify_start()
        .child(mark)
        .child(about)
        .on_press(move |s: &mut State| {
            if let Some(draft) = s.inbox.draft_mut() {
                draft.folder = Some(chosen.clone());
                draft.error = None;
            }
        })
}

fn places(path: &str, draft: &Draft) -> El {
    let mut list = section("Move to").role("radiogroup").label("Move to");
    let suggested = draft.advice.as_ref().map(|a| a.places.as_slice());
    let hint = match suggested {
        None => Some("Looking for a fitting folder"),
        Some([]) if draft.other.is_none() => Some("No folder to suggest. Choose one yourself."),
        _ => None,
    };
    list = list.children(hint.map(|hint| words(hint).color(theme::text_dim())));
    let suggested = suggested.unwrap_or_default();
    for place in suggested {
        let on = draft.folder.as_ref() == Some(&place.folder);
        list = list.child(place_row(&place.folder, Some(&place.why), on));
    }
    if let Some(other) = &draft.other
        && !suggested.iter().any(|p| &p.folder == other)
    {
        let on = draft.folder.as_ref() == Some(other);
        list = list.child(place_row(other, None, on));
    }
    let path = path.to_owned();
    list.child(row().child(
        filled_button("inbox-choose", "Choose another folder").on_press(
            move |_: &mut State, tx: &mut Tx| {
                let path = path.clone();
                pick_folder(tx, move |s, folder| s.choose_place(&path, folder));
            },
        ),
    ))
}

fn pick_folder(tx: &mut Tx, take: impl FnOnce(&mut State, String) + 'static) {
    let options = FileDialogOptions {
        title: "Choose folder".into(),
        ..Default::default()
    };
    tx.open_folder(options, |s: &mut State, answer, _| match answer {
        Ok(Some(folder)) => take(s, folder.to_string_lossy().into_owned()),
        Ok(None) => {}
        Err(e) => s.error = Some(format!("Could not show the folder dialog: {e}")),
    });
}

fn tags(draft: &Draft) -> El {
    let mut chips = row()
        .key("inbox-chips")
        .w_full()
        .flex_wrap()
        .gap(theme::GAP_TIGHT);
    for (i, (name, on)) in draft.tags.iter().enumerate() {
        let ink = if *on { theme::window() } else { theme::text() };
        chips = chips.child(
            chip(format!("inbox-tag-{name}"), name, *on)
                .role("checkbox")
                .max_w_full()
                .child(
                    text(name.clone())
                        .min_w(0.0)
                        .truncate_middle()
                        .font(theme::LABEL)
                        .color(ink),
                )
                .on_press(move |s: &mut State| {
                    if let Some(tag) = s.inbox.draft_mut().and_then(|d| d.tags.get_mut(i)) {
                        tag.1 = !tag.1;
                    }
                }),
        );
    }
    let mut list = section("Tags");
    if !draft.tags.is_empty() {
        list = list.child(chips);
    }
    let field = TextInput::new(&draft.tag)
        .placeholder("Add tag")
        .label("Add tag")
        .width(None)
        .reveal_caret_on_focus(true)
        .on_edit_opt(|s: &mut State| s.inbox.draft_mut().map(|d| &mut d.tag))
        .on_change(|s: &mut State, _| s.add_download_tags(false))
        .on_submit(|s: &mut State, _| s.add_download_tags(true))
        .on_key_preview(|s: &mut State, ev: &KeyEvent, _| {
            // escape empties the field before it closes the window
            let typed = s.inbox.draft().is_some_and(|d| !d.tag.text.is_empty());
            let clear = ev.key == Key::Escape && typed;
            if let (true, Some(draft)) = (clear, s.inbox.draft_mut()) {
                draft.tag.clear();
            }
            clear
        })
        .build(&theme::kit())
        .key("inbox-new-tag")
        .w_full();
    list.child(field)
}

fn about_download(s: &State, item: &Item, draft: &Draft, scale: f32) -> El {
    let download = &item.download;
    let mut content = col().w_full().gap(theme::GAP_WIDE);
    if !item.pictures.is_empty() {
        let pictures = item.pictures.iter();
        content = content.child(
            row()
                .w_full()
                .flex_wrap()
                .gap(theme::GAP_TIGHT)
                .children(pictures.map(|f| picture(s, f, theme::QUEUE_THUMB, scale))),
        );
    }
    let mut about = words(item.about.clone()).key("inbox-about");
    if let Some(from) = &download.from {
        about = about.help(from.clone());
    }
    content = content.child(about);
    if let Some(note) = &download.note {
        content = content.child(words(note.clone()));
    }
    let name = TextInput::new(&draft.name)
        .label("Name")
        .width(None)
        .reveal_caret_on_focus(true)
        .on_edit_opt(|s: &mut State| s.inbox.draft_mut().map(|d| &mut d.name))
        .build(&theme::kit())
        .key("inbox-name")
        .w_full();
    content = content
        .child(section("Name").child(name))
        .child(places(&download.path, draft))
        .child(tags(draft));
    if download.what == What::Archive {
        content = content.child(row().child(check_row(
            "inbox-recycle",
            "Put the ZIP, RAR or 7z file in the Recycle Bin afterwards",
            !s.settings.inbox_keep_zips,
            |s| {
                s.settings.inbox_keep_zips = !s.settings.inbox_keep_zips;
                s.save_settings();
            },
        )));
    }
    content
}

fn actions(s: &State, download: &Download, draft: &Draft) -> El {
    let path = download.path.clone();
    let line = row().w_full().gap(theme::GAP).center_y();
    if let Some(progress) = s.inbox.progress(&path) {
        return line
            .child(
                text(progress)
                    .key("inbox-progress")
                    .font(theme::LABEL)
                    .color(theme::text()),
            )
            .child(
                filled_button("inbox-stop", "Stop")
                    .on_press(move |s: &mut State| s.stop_move(&path)),
            );
    }
    let label = if download.what == What::Archive {
        "Unpack and move"
    } else {
        "Move"
    };
    let idle = draft.folder.is_none() || draft.name.text.trim().is_empty();
    let mut main = accent_button("inbox-move", label)
        .child(text(label).font(theme::LABEL).color(theme::accent_ink()))
        .disabled(idle);
    main = if idle {
        main.opacity(theme::FADED)
    } else {
        main.on_press(State::move_download)
    };
    line.child(main).child(
        filled_button("inbox-leave", "Leave in Downloads")
            .h(theme::EXPORT_H)
            .on_press(move |s: &mut State| s.leave_download(&path)),
    )
}

fn detail(s: &State, scale: f32) -> El {
    let side = col().w(0.0).grow(1.0).min_w(0.0).h_full().gap(theme::GAP);
    let (Some(item), Some(draft)) = (s.inbox.shown_item(), s.inbox.draft()) else {
        return side;
    };
    let mut foot = col().w_full().shrink_by(0.0).gap(theme::GAP_TIGHT);
    if let Some(error) = &draft.error {
        foot = foot.child(
            words(error.clone())
                .key("inbox-error")
                .color(theme::danger()),
        );
    }
    side.child(
        col()
            // another download starts at its top
            .key(format!("inbox-detail-{}", item.download.path))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(about_download(s, item, draft, scale)),
    )
    .child(hline())
    .child(foot.child(actions(s, &item.download, draft)))
}

fn folder_line(folder: &str) -> El {
    text(folder.to_owned())
        .max_w_full()
        .truncate_middle()
        .help_when_truncated(folder.to_owned())
        .font(theme::MONO)
        .color(theme::text_dim())
}

fn off(s: &State) -> El {
    let folder = s.inbox.folder.as_ref().map(|f| f.to_string_lossy());
    let mut start = accent_button("inbox-start", "Start watching")
        .child(
            text("Start watching")
                .font(theme::LABEL)
                .color(theme::accent_ink()),
        )
        .disabled(folder.is_none());
    start = if folder.is_none() {
        start.opacity(theme::FADED)
    } else {
        start.on_press(State::start_watching)
    };
    let choose = filled_button("inbox-folder", "Choose another folder")
        .h(theme::EXPORT_H)
        .on_press(|_: &mut State, tx: &mut Tx| {
            pick_folder(tx, |s, folder| s.set_inbox_folder(folder.into()));
        });
    col()
        .w_full()
        .grow(1.0)
        .center()
        .gap(theme::GAP_WIDE)
        .child(
            text("Yoink can watch your Downloads folder. New models, textures and sounds show up here with a suggested folder and tags. Nothing is moved until you say so.")
                .max_w(theme::ABOUT_W)
                .wrap()
                .font(theme::BODY)
                .color(theme::text()),
        )
        .child(folder_line(
            folder
                .as_deref()
                .unwrap_or("Could not find the Downloads folder. Choose it yourself."),
        ))
        .child(row().gap(theme::GAP).child(start).child(choose))
}

fn nothing_new(s: &State) -> El {
    let folder = s.inbox.folder.as_ref();
    let folder = folder.map_or_else(Default::default, |f| f.to_string_lossy().into_owned());
    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .center()
        .child(
            note(
                "No new downloads".into(),
                &format!("New files in {folder} show up here."),
            )
            .grow(0.0),
        )
        .child(
            filled_button("inbox-show-all", "Show what is already there")
                .on_press(State::show_all_downloads),
        )
}

fn done_line(done: &Done) -> El {
    let moved = format!("Moved to {}", done.folder);
    let mut lines = col().w_full().shrink_by(0.0).gap(theme::GAP_TIGHT).child(
        row()
            .w_full()
            .gap(theme::GAP)
            .center_y()
            .child(
                text(moved.clone())
                    .key("inbox-done")
                    .shrink()
                    .min_w(0.0)
                    .truncate_middle()
                    .help_when_truncated(moved)
                    .font(theme::CAPTION)
                    .color(theme::text()),
            )
            .child(filled_button("inbox-show", "Show").on_press(State::show_moved)),
    );
    if let Some(note) = &done.note {
        lines = lines.child(words(note.clone()));
    }
    lines
}

pub fn overlay(s: &State, scale: f32) -> Option<El> {
    let inbox = &s.inbox;
    if !inbox.open {
        return None;
    }
    let on = s.settings.inbox_on;
    let mut header = row()
        .w_full()
        .shrink_by(0.0)
        .gap(theme::GAP)
        .center_y()
        .child(
            text("Downloads inbox")
                .font(theme::TITLE)
                .color(theme::text()),
        );
    header = match &inbox.folder {
        Some(folder) if on => header
            .child(
                col()
                    .w(0.0)
                    .grow(1.0)
                    .min_w(0.0)
                    .child(folder_line(&folder.to_string_lossy())),
            )
            .child(
                filled_button("inbox-show-all-top", "Show what is already there")
                    .on_press(State::show_all_downloads),
            )
            .child(filled_button("inbox-off", "Stop watching").on_press(State::stop_watching)),
        _ => header.child(spacer()),
    };
    header = header.child(filled_button("inbox-close", "Close").on_press(State::close_inbox));
    // what is still being moved stays in view after watching is stopped
    let body = if !inbox.items.is_empty() {
        row()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .gap(theme::GAP_WIDE)
            .child(list(s, scale))
            .child(detail(s, scale))
    } else if on {
        nothing_new(s)
    } else {
        off(s)
    };
    let mut dialog = col()
        .key("inbox-dialog")
        .role("dialog")
        .label("Downloads inbox")
        .modal(true, State::close_inbox)
        .w_full()
        .h_full()
        .max_w(theme::DUPLICATES_W)
        .max_h(theme::DUPLICATES_H)
        .padding(theme::GAP_WIDE)
        .gap(theme::GAP_WIDE)
        .radius(theme::RADIUS_TILE)
        .fill(theme::panel())
        .border(theme::LINE_W, theme::line())
        .child(header)
        .child(hline())
        .child(body);
    if let Some(done) = &inbox.done {
        dialog = dialog.child(done_line(done));
    }
    Some(
        col()
            .key("inbox-scrim")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(theme::scrim())
            .padding(theme::DUPLICATES_MARGIN)
            .center()
            .child(dialog),
    )
}

fn demo_download(
    name: &str,
    what: What,
    files: &[(&str, u64)],
    from: Option<&str>,
    note: Option<&str>,
) -> Item {
    let path = format!(r"C:\Users\Sam\Downloads\{name}");
    let files: Vec<Arc<File>> = files
        .iter()
        .map(|&(inner, size)| {
            let path = match what {
                What::File => path.clone(),
                _ => format!(r"{path}\{inner}"),
            };
            Arc::new(File::new(path, size, 1_790_000_000))
        })
        .collect();
    Item::new(Arc::new(Download {
        path,
        what,
        size: files.iter().map(|f| f.size).sum(),
        files,
        name: match what {
            What::Archive => name.trim_end_matches(".zip").to_owned(),
            _ => name.to_owned(),
        },
        from: from.map(str::to_owned),
        note: note.map(str::to_owned),
    }))
}

/// the demo library with made-up downloads
pub fn scene(s: &mut State) {
    crate::demo::demo(s);
    let kit = demo_download(
        "castle_modular_kit.zip",
        What::Archive,
        &[
            (r"Models\wall_straight.fbx", 24_000_000),
            (r"Models\wall_corner.fbx", 18_000_000),
            (r"Models\tower.fbx", 96_000_000),
            (r"Models\gate.obj", 41_000_000),
            (r"Textures\stone_albedo_4k.png", 62_000_000),
            (r"Textures\stone_normal_4k.png", 71_000_000),
            (r"Textures\wood_albedo_4k.png", 48_000_000),
            (r"Textures\wood_normal_4k.png", 55_000_000),
            (r"Textures\iron_albedo_4k.png", 33_000_000),
            ("License.txt", 1_200),
        ],
        Some("https://www.polyhaven.com/a/castle_modular_kit?download=zip"),
        None,
    );
    let folder = demo_download(
        "mossy_rock_4k",
        What::Folder,
        &[
            ("mossy_rock_albedo.png", 22_000_000),
            ("mossy_rock_normal.png", 26_000_000),
            ("mossy_rock_roughness.png", 9_000_000),
        ],
        None,
        None,
    );
    let wav = demo_download(
        "door_creak.wav",
        What::File,
        &[("", 2_100_000)],
        Some("https://freesound.org/s/1234/"),
        None,
    );
    let locked = demo_download(
        "vehicles.7z",
        What::File,
        &[("", 310_000_000)],
        None,
        Some(
            "Yoink can't unpack 7z files. Unpack it yourself and the folder shows up here, or move it as it is.",
        ),
    );
    let path = kit.download.path.clone();
    s.settings.inbox_on = true;
    s.inbox.folder = Some(r"C:\Users\Sam\Downloads".into());
    s.inbox_found(vec![kit, folder, wav, locked]);
    let place = |folder: &str, why: &str| inbox::Place {
        folder: format!(r"D:\Library\{folder}"),
        why: why.into(),
    };
    s.inbox_advised(
        &path,
        Advice {
            places: vec![
                place(r"Environment\Castle", "Its name fits: castle"),
                place("Packs", "Next to props"),
                place(r"Environment\Rocks", "Most of your models are here"),
            ],
            tags: ["castle", "modular", "stone", "medieval", "wood"]
                .map(str::to_owned)
                .to_vec(),
        },
    );
    s.inbox.open = true;
}

/// the window before watching is turned on
pub fn scene_off(s: &mut State) {
    crate::demo::demo(s);
    s.inbox.folder = Some(r"C:\Users\Sam\Downloads".into());
    s.inbox.open = true;
}
