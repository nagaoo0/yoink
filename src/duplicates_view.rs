//! the "Find duplicates" window: sets of copies, and which of them the user queues for deletion

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

use rune::{El, GrowthSpec, Latest, ScrollSpec, Tx, Waker, col, el, icon, row, text};
use rune_kit::glyphs::CHECK;
use yoink::duplicates::{self, Group, News, Notes};
use yoink::indexer::AgentHandle;
use yoink::library::File;

use crate::format::{date_label, grouped, size_label};
use crate::list::small_thumbnail;
use crate::state::{State, folder_name, parent_folder};
use crate::theme;
use crate::widgets::{button, filled_button, hline, thumbnail};

// copies of one set drawn at once, every one of them costs time on each frame
const MAX_ROWS: usize = 100;

/// the notes of one set, by path as copies can go while it is shown
pub struct Told {
    id: u64,
    copies: HashMap<String, Notes>,
    warning: Option<String>,
}

#[derive(Default)]
pub struct Duplicates {
    pub open: bool,
    started: bool,
    pub running: bool,
    pub checked: usize,
    pub total: usize,
    pub finished: bool,
    /// the most wasted space first
    pub groups: Vec<Group>,
    // bumped when the groups change, for the virtual rows
    version: u64,
    pub shown: Option<u64>,
    /// copies of the shown set ticked by the user
    pub picked: BTreeSet<String>,
    rx: Option<Receiver<News>>,
    stop: Arc<AtomicBool>,
    waker: Option<Waker>,
    // paths that left the library since they were found
    gone: Latest<HashSet<String>>,
    pub notes: Latest<Told>,
    pub told: Option<Told>,
    pub queueing: Latest<(u64, Result<(), String>)>,
    pub error: Option<String>,
}

impl Duplicates {
    pub fn set_waker(&mut self, waker: Waker) {
        self.gone.set_waker(waker.clone());
        self.notes.set_waker(waker.clone());
        self.queueing.set_waker(waker.clone());
        self.waker = Some(waker);
    }

    fn shown_group(&self) -> Option<&Group> {
        self.groups.iter().find(|g| Some(g.id) == self.shown)
    }
}

impl Drop for Duplicates {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

// still in the library as it was when its content was read
fn listed(files: &[Arc<File>], file: &File) -> bool {
    files
        .binary_search_by(|f| f.path.cmp(&file.path))
        .is_ok_and(|at| {
            let now = &files[at];
            !now.missing && (now.size, now.modified) == (file.size, file.modified)
        })
}

// off the ui thread: the files are read once more, as the disk may have changed since
fn queue(
    handle: AgentHandle,
    picked: &[Arc<File>],
    staying: &[Arc<File>],
    mut gone: Vec<String>,
) -> Result<(), String> {
    let files: Vec<String> = picked.iter().map(|f| f.path.clone()).collect();
    gone.extend(files.iter().cloned());
    let stays = staying
        .iter()
        .find(|f| duplicates::unchanged(f) && duplicates::survives(&f.path, &gone))
        .ok_or("No other copy would be left. Nothing was queued.")?;
    for file in &files {
        if !duplicates::same_content(file, &stays.path).unwrap_or(false) {
            return Err(format!(
                "{file} has changed since it was checked. Nothing was queued."
            ));
        }
    }
    let reason = format!("Same content as {}", stays.path);
    handle.queue_delete(files, reason, false).map(drop)
}

impl State {
    pub fn open_duplicates(&mut self) {
        self.duplicates.error = None;
        self.duplicates.open = true;
    }

    pub fn close_duplicates(&mut self) {
        self.duplicates.open = false;
    }

    pub fn find_duplicates(&mut self) {
        let (lib, d) = (self.lib.clone(), &mut self.duplicates);
        // a demo scene has nowhere to keep the hashes
        let (Some(dir), false) = (self.data_dir.clone(), d.running) else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        d.rx = Some(rx);
        d.stop = Arc::default();
        d.started = true;
        d.running = true;
        d.finished = false;
        (d.checked, d.total) = (0, 0);
        d.gone.cancel();
        d.groups.clear();
        d.version += 1;
        d.shown = None;
        d.told = None;
        d.error = None;
        d.picked.clear();
        let (stop, waker) = (d.stop.clone(), d.waker.clone());
        thread::spawn(move || {
            duplicates::find(&lib, &dir, &stop, |news| {
                if tx.send(news).is_ok()
                    && let Some(waker) = &waker
                {
                    waker();
                }
            });
        });
    }

    pub fn stop_duplicates(&mut self) {
        // what was found until now stays
        self.poll_duplicates();
        self.duplicates.stop.store(true, Ordering::Relaxed);
        self.duplicates.rx = None;
        self.duplicates.running = false;
    }

    pub fn poll_duplicates(&mut self) -> bool {
        let mut changed = false;
        let d = &mut self.duplicates;
        if let Some(rx) = d.rx.take() {
            let over = loop {
                let news = match rx.try_recv() {
                    Ok(news) => news,
                    Err(e) => break e == TryRecvError::Disconnected,
                };
                changed = true;
                match news {
                    News::Found(mut group) => {
                        // the library may be newer than the one being checked
                        group.files.retain(|f| listed(&self.lib.files, f));
                        if group.files.len() > 1 {
                            let at = d.groups.partition_point(|g| g.wasted() >= group.wasted());
                            d.groups.insert(at, group);
                            d.version += 1;
                        }
                    }
                    News::Checked(checked, total) => (d.checked, d.total) = (checked, total),
                    News::Done => d.finished = true,
                }
            };
            if over {
                changed = true;
                d.running = false;
            } else {
                d.rx = Some(rx);
            }
        }
        if let Some(gone) = d.gone.take() {
            changed |= !gone.is_empty();
            self.drop_copies(&gone);
        }
        let d = &mut self.duplicates;
        if let Some(told) = d.notes.take()
            && Some(told.id) == d.shown
        {
            d.told = Some(told);
            changed = true;
        }
        if let Some((id, done)) = d.queueing.take() {
            changed = true;
            match done {
                Ok(()) if d.shown == Some(id) => d.picked.clear(),
                Ok(()) => {}
                Err(e) => {
                    self.error = Some(e.clone());
                    d.error = Some(e);
                }
            }
        }
        changed
    }

    /// looks for copies that are no longer in the library as they were read. on a
    /// thread, as it takes a second with a very large library
    pub fn check_copies(&self) {
        let d = &self.duplicates;
        if d.groups.is_empty() {
            return;
        }
        let files: Vec<Arc<File>> = d.groups.iter().flat_map(|g| &g.files).cloned().collect();
        d.gone
            .request((self.lib.clone(), files), |(lib, mut files)| {
                files.retain(|f| !listed(&lib.files, f));
                files.iter().map(|f| f.path.clone()).collect()
            });
    }

    fn drop_copies(&mut self, gone: &HashSet<String>) {
        if gone.is_empty() {
            return;
        }
        let d = &mut self.duplicates;
        let copies = d.shown_group().map(|g| g.files.len());
        d.groups.retain_mut(|g| {
            g.files.retain(|f| !gone.contains(&f.path));
            g.files.len() > 1
        });
        d.groups.sort_by_key(|g| Reverse(g.wasted()));
        d.version += 1;
        d.picked.retain(|p| !gone.contains(p));
        match d.shown_group().map(|g| g.files.len()) {
            None => {
                d.shown = None;
                d.picked.clear();
                d.told = None;
            }
            left if left != copies => self.ask_notes(),
            _ => {}
        }
    }

    pub fn show_copies(&mut self, id: u64) {
        if self.duplicates.shown == Some(id) {
            return;
        }
        self.duplicates.shown = Some(id);
        self.duplicates.picked.clear();
        self.duplicates.told = None;
        self.duplicates.error = None;
        self.ask_notes();
    }

    fn ask_notes(&mut self) {
        let Some(group) = self.duplicates.shown_group() else {
            return;
        };
        let paths: Vec<String> = group.files.iter().map(|f| f.path.clone()).collect();
        let input = (self.lib.clone(), group.id, paths);
        self.duplicates.notes.request(input, |(lib, id, paths)| {
            let (notes, warning) = duplicates::notes(&lib, &paths);
            Told {
                id,
                copies: paths.into_iter().zip(notes).collect(),
                warning,
            }
        });
    }

    /// in the deletion queue itself or inside a queued folder
    fn queued_already(&self, path: &str) -> bool {
        self.lists.queued.iter().any(|q| {
            q.path.eq_ignore_ascii_case(path) || yoink::moves::below(path, &q.path).is_some()
        })
    }

    /// the copies of the shown set that would be queued, and those that would stay
    fn split_copies(&self) -> (Vec<Arc<File>>, Vec<Arc<File>>) {
        let files = self.duplicates.shown_group().map(|g| g.files.as_slice());
        files
            .unwrap_or_default()
            .iter()
            .filter(|f| !self.queued_already(&f.path))
            .cloned()
            .partition(|f| self.duplicates.picked.contains(&f.path))
    }

    /// ticks or unticks a copy. one copy of a set always stays
    pub fn pick_copy(&mut self, path: &str) {
        if self.duplicates.picked.remove(path) {
            return;
        }
        let staying = self.split_copies().1;
        if staying.len() > 1 && staying.iter().any(|f| f.path == path) {
            self.duplicates.picked.insert(path.to_owned());
        }
    }

    pub fn queue_copies(&mut self) {
        let (picked, staying) = self.split_copies();
        let d = &mut self.duplicates;
        let (Some(indexer), Some(id)) = (&self.indexer, d.shown) else {
            return;
        };
        if picked.is_empty() || d.queueing.is_pending() {
            return;
        }
        d.error = None;
        let queued = self.lists.queued.iter().map(|q| q.path.clone()).collect();
        let input = (indexer.agent_handle(), picked, staying, queued);
        d.queueing
            .request(input, move |(handle, picked, staying, queued)| {
                (id, queue(handle, &picked, &staying, queued))
            });
    }

    fn reveal_copy(&mut self, path: &str, tx: &mut Tx) {
        if let Err(e) = tx.reveal_path(path) {
            let e = format!("Could not open Explorer: {e}");
            self.duplicates.error = Some(e.clone());
            self.error = Some(e);
        }
    }
}

/// the row in the sidebar
pub fn sidebar(s: &State) -> El {
    let d = &s.duplicates;
    let progress = d.running.then_some((d.checked, d.total));
    tool_row("find-duplicates", "Find duplicates", progress).on_press(State::open_duplicates)
}

/// a sidebar row that opens a window, with the percent done while it works
pub(crate) fn tool_row(key: &str, name: &str, progress: Option<(usize, usize)>) -> El {
    let mut line = button(key, name)
        .w_full()
        .h(theme::ROW_H)
        .px(theme::GAP_TIGHT)
        .justify_start()
        .child(
            text(name.to_owned())
                .grow(1.0)
                .font(theme::LABEL)
                .color(theme::text()),
        );
    if let Some((done, total)) = progress {
        line = line.child(
            text(format!("{}%", done * 100 / total.max(1)))
                .font(theme::CAPTION)
                .color(theme::text_dim()),
        );
    }
    line
}

fn found_line(groups: &[Group]) -> String {
    let sets = if groups.len() == 1 { "set" } else { "sets" };
    format!(
        "{} {sets} of copies, {} to win back.",
        grouped(groups.len()),
        size_label(groups.iter().map(Group::wasted).sum())
    )
}

fn summary(d: &Duplicates) -> String {
    if !d.started {
        String::new()
    } else if !d.finished {
        format!(
            "Checked {} of {} files. {}",
            grouped(d.checked),
            grouped(d.total),
            found_line(&d.groups)
        )
    } else if d.groups.is_empty() {
        "No duplicates found.".into()
    } else {
        found_line(&d.groups)
    }
}

pub(crate) fn words(words: impl Into<String>) -> El {
    text(words.into())
        .w_full()
        .wrap()
        .font(theme::CAPTION)
        .color(theme::text())
}

pub(crate) fn picture(s: &State, file: &Arc<File>, side: f32, scale: f32) -> El {
    thumbnail(s, file, side * scale, false)
        .w(side)
        .h(side)
        .shrink_by(0.0)
}

// the virtual rows and the button in them go by the same key
fn row_key(id: u64) -> String {
    format!("set-{id}")
}

fn set_row(s: &State, i: usize, scale: f32) -> El {
    let group = &s.duplicates.groups[i];
    let (id, first) = (group.id, &group.files[0]);
    let about = format!(
        "{} copies, {} to win back",
        grouped(group.files.len()),
        size_label(group.wasted())
    );
    button(row_key(id), first.name())
        .w_full()
        .h(theme::DUPLICATE_ROW_H)
        .px(theme::GAP_TIGHT)
        .gap(theme::GAP)
        .justify_start()
        .a11y_selected(s.duplicates.shown == Some(id))
        .fill(if s.duplicates.shown == Some(id) {
            theme::selected()
        } else {
            theme::panel()
        })
        .child(small_thumbnail(s, first, theme::DUPLICATE_THUMB, scale))
        .child(
            col()
                .w(0.0)
                .grow(1.0)
                .min_w(0.0)
                .child(
                    text(first.name().to_owned())
                        .w_full()
                        .truncate_middle()
                        .font(theme::LABEL)
                        .color(theme::text()),
                )
                .child(
                    text(about)
                        .w_full()
                        .truncate()
                        .font(theme::CAPTION)
                        .color(theme::text_dim()),
                ),
        )
        .on_press(move |s: &mut State| s.show_copies(id))
}

fn used_line(used_by: &[String]) -> String {
    let names: Vec<&str> = used_by.iter().take(3).map(|p| folder_name(p)).collect();
    let mut line = format!("Used by {}", names.join(", "));
    if used_by.len() > 3 {
        line.push_str(&format!(" and {} more", used_by.len() - 3));
    }
    line
}

fn copy_row(s: &State, file: &Arc<File>, title: &str, last: bool) -> El {
    let d = &s.duplicates;
    let path = file.path.clone();
    let queued = s.queued_already(&path);
    let folder = parent_folder(&path).unwrap_or_default();
    let mut about = col()
        .w(0.0)
        .grow(1.0)
        .min_w(0.0)
        .gap(theme::GAP_TIGHT)
        .child(
            text(folder.clone())
                .w_full()
                .truncate_middle()
                .help_when_truncated(folder)
                .font(theme::MONO)
                .color(theme::text()),
        );
    if file.name() != title {
        about = about.child(words(file.name()));
    }
    about = about.child(words(date_label(file.modified)).color(theme::text_dim()));
    if queued {
        about = about.child(words("Already queued for deletion"));
    } else if last {
        about = about.child(words("One copy always stays."));
    }
    if let Some(notes) = d.told.as_ref().and_then(|t| t.copies.get(&path)) {
        if !notes.used_by.is_empty() {
            about = about.child(words(used_line(&notes.used_by)));
        }
        if let Some(project) = &notes.project {
            about = about.child(words(format!(
                "In the Unreal project {}. Unreal finds files by their place, so removing it can break the project.",
                folder_name(project)
            )));
        }
    }
    if let Some((repo, _)) = s.git.info(&path) {
        let note = s.git.delete_note(&path, false);
        about = about.child(words(format!(
            "In the git repo {}. {}",
            repo.name,
            note.unwrap_or("Deleting it shows up there as a change.")
        )));
    }
    let tick = if queued {
        el().w(theme::CHECKBOX).shrink_by(0.0)
    } else {
        let on = d.picked.contains(&path);
        let mut tick = button(format!("copy-{path}"), &path)
            .role("checkbox")
            .checked(on)
            .w(theme::CHECKBOX)
            .h(theme::CHECKBOX)
            .px(0.0)
            .border(
                theme::LINE_W,
                if last {
                    theme::line()
                } else {
                    theme::line_strong()
                },
            );
        if on {
            tick = tick.child(icon(&CHECK, theme::ICON_SMALL).color(theme::text()));
        }
        if last {
            tick = tick.help("One copy always stays.");
        }
        let path = path.clone();
        tick.on_press(move |s: &mut State| s.pick_copy(&path))
    };
    let show = filled_button(format!("show-{path}"), "Show in Explorer")
        .on_press(move |s: &mut State, tx: &mut Tx| s.reveal_copy(&path, tx));
    row()
        .key(format!("row-{}", file.path))
        .w_full()
        .gap(theme::GAP)
        .items_start()
        .child(tick)
        .child(about)
        .child(show)
}

fn copies(s: &State, group: &Group, scale: f32) -> El {
    let first = &group.files[0];
    let mut list = col()
        .w_full()
        .gap(theme::GAP_WIDE)
        .child(picture(s, first, theme::DUPLICATE_PREVIEW, scale))
        .child(words(format!("{} each", size_label(group.size))));
    match &s.duplicates.told {
        None => list = list.child(words("Looking for models that use these files")),
        Some(told) => {
            if let Some(warning) = &told.warning {
                list = list.child(words(warning.clone()));
            }
        }
    }
    let staying = s.split_copies().1;
    for file in group.files.iter().take(MAX_ROWS) {
        let last = staying.len() == 1 && staying[0].path == file.path;
        list = list.child(copy_row(s, file, first.name(), last));
    }
    if group.files.len() > MAX_ROWS {
        let more = grouped(group.files.len() - MAX_ROWS);
        list = list.child(words(format!(
            "{more} more copies. They show up here as the ones above go."
        )));
    }
    list
}

fn detail(s: &State, scale: f32) -> El {
    let d = &s.duplicates;
    let content = match d.shown_group() {
        Some(group) => copies(s, group, scale),
        None => words("Choose a set of copies to see them.").color(theme::text_dim()),
    };
    let count = s.split_copies().0.len();
    let busy = d.queueing.is_pending();
    let label = match count {
        _ if busy => "Queueing".into(),
        0 => "Queue for deletion".into(),
        n => format!("Queue {n} for deletion"),
    };
    let idle = busy || count == 0;
    let mut queue = filled_button("duplicates-queue", &label)
        .disabled(idle)
        .on_press(State::queue_copies);
    if idle {
        queue = queue.opacity(theme::FADED);
    }
    let mut actions = row().w_full().gap(theme::GAP).child(queue);
    if !s.lists.queued.is_empty() {
        actions = actions.child(
            filled_button("duplicates-open-queued", "Open Queued for deletion").on_press(
                |s: &mut State| {
                    s.close_duplicates();
                    s.open_queued();
                },
            ),
        );
    }
    let mut foot = col().w_full().shrink_by(0.0).gap(theme::GAP_TIGHT);
    if let Some(error) = &d.error {
        foot = foot.child(
            words(error.clone())
                .key("duplicates-error")
                .color(theme::danger()),
        );
    }
    foot = foot.child(actions).child(
        words("They go to the Queued for deletion list, where you confirm each one.")
            .color(theme::text_dim()),
    );
    col()
        .w(0.0)
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .gap(theme::GAP)
        .child(
            col()
                // a new set starts at its top
                .key(format!("copies-{}", d.shown.unwrap_or_default()))
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(content),
        )
        .child(foot)
}

fn sets(s: &State, scale: f32) -> El {
    let rows = col()
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows(
            s.duplicates.groups.len(),
            theme::DUPLICATE_ROW_H,
            |s: &State, i| row_key(s.duplicates.groups[i].id).into(),
            move |s: &State, i| set_row(s, i, scale),
        )
        .virtual_rows_version(s.duplicates.version);
    col()
        .key("duplicate-sets")
        .w(theme::DUPLICATES_LIST_W)
        .shrink_by(0.0)
        .h_full()
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(rows)
}

pub fn overlay(s: &State, scale: f32) -> Option<El> {
    let d = &s.duplicates;
    if !d.open {
        return None;
    }
    let run = if d.running {
        filled_button("duplicates-run", "Stop").on_press(State::stop_duplicates)
    } else {
        let label = match (d.started, d.finished) {
            (false, _) => "Start",
            (true, false) => "Continue",
            (true, true) => "Check again",
        };
        filled_button("duplicates-run", label).on_press(State::find_duplicates)
    };
    let header = row()
        .w_full()
        .shrink_by(0.0)
        .gap(theme::GAP)
        .center_y()
        .child(text("Duplicates").font(theme::TITLE).color(theme::text()))
        .child(
            text(summary(d))
                .w(0.0)
                .grow(1.0)
                .min_w(0.0)
                .wrap()
                .font(theme::CAPTION)
                .color(theme::text_dim()),
        )
        .child(run)
        .child(filled_button("duplicates-close", "Close").on_press(State::close_duplicates));
    let body = if d.started {
        row()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .gap(theme::GAP_WIDE)
            .child(sets(s, scale))
            .child(detail(s, scale))
    } else {
        col().w_full().grow(1.0).center().child(
            text("Compares the contents of files that have the same size, in all your folders. Big files come first. Nothing is selected or deleted by itself.")
                .max_w_full()
                .wrap()
                .font(theme::BODY)
                .color(theme::text()),
        )
    };
    let dialog = col()
        .key("duplicates-dialog")
        .role("dialog")
        .label("Duplicates")
        .modal(true, State::close_duplicates)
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
    Some(
        col()
            .key("duplicates-scrim")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(theme::scrim())
            .padding(theme::DUPLICATES_MARGIN)
            .center()
            .child(dialog),
    )
}

/// the demo library with made-up sets of copies
pub fn scene(s: &mut State) {
    crate::demo::demo(s);
    let set = |id: u64, size: u64, paths: &[&str]| Group {
        id,
        size,
        files: paths
            .iter()
            .map(|p| Arc::new(File::new(format!(r"D:\Library\{p}"), size, 1_790_000_000)))
            .collect(),
    };
    let groups = vec![
        set(
            1,
            734_003_200,
            &[
                r"Environment\Rocks\cliff_scan.fbx",
                r"Packs\Old kit\cliff_scan.fbx",
                r"Packs\Unsorted\cliff_scan_copy.fbx",
            ],
        ),
        set(2, 88_080_384, &[r"Audio\theme.wav", r"Video\theme.wav"]),
        set(
            3,
            22_369_621,
            &[
                r"Characters\Knight\knight_albedo_4k.png",
                r"Packs\Old kit\knight_albedo_4k.png",
            ],
        ),
        set(4, 4_404_019, &[r"Docs\style guide.pdf", r"Packs\guide.pdf"]),
        set(5, 1_200, &[r"Tools\export.py", r"Packs\export.py"]),
    ];
    let path = |i: usize| groups[0].files[i].path.clone();
    let used = Notes {
        used_by: vec![r"D:\Library\Environment\Rocks\rock_cliff_large_01.fbx".into()],
        project: None,
    };
    let mut lists = (*s.lists).clone();
    lists.queued = vec![yoink::indexer::Queued {
        path: path(2),
        reason: format!("Same content as {}", path(0)),
        size: groups[0].size,
        modified: 1_790_000_000,
        used_by: Vec::new(),
    }];
    let told = Told {
        id: 1,
        copies: [(path(0), used), (path(1), Notes::default())].into(),
        warning: None,
    };
    s.lists = Arc::new(lists);
    let d = &mut s.duplicates;
    d.shown = Some(1);
    d.picked.insert(path(1));
    d.told = Some(told);
    (d.checked, d.total) = (540_000, 540_000);
    d.groups = groups;
    (d.open, d.started, d.finished) = (true, true, true);
}
