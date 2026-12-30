//! the "Check models" window: models with missing textures, very many triangles or no uvs

use std::cmp::Reverse;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

use rune::{El, GrowthSpec, ScrollSpec, Tx, Waker, col, row, text};
use yoink::health::{self, Progress, Report};
use yoink::library::File;

use crate::duplicates_view::{picture, tool_row, words};
use crate::format::grouped;
use crate::list::small_thumbnail;
use crate::state::{State, parent_folder};
use crate::theme;
use crate::widgets::{button, filled_button, hline};

// missing files of one model drawn at once
const MAX_NAMES: usize = 100;

const LIMITS: [(u64, &str); 5] = [
    (health::FEWEST_TRIANGLES, "100k"),
    (250_000, "250k"),
    (500_000, "500k"),
    (1_000_000, "1M"),
    (5_000_000, "5M"),
];

/// which models get checked
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Scope {
    Selected,
    #[default]
    Shown,
    All,
}

const SCOPES: [(Scope, &str, &str); 3] = [
    (Scope::Selected, "health-selected", "Selected"),
    (Scope::Shown, "health-shown", "Shown now"),
    (Scope::All, "health-all", "All models"),
];

/// which problems are listed
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Filter {
    #[default]
    All,
    Missing,
    Triangles,
    Uvs,
    Unread,
}

const FILTERS: [(Filter, &str, &str); 5] = [
    (Filter::All, "health-problems", "All problems"),
    (Filter::Missing, "health-missing", "Missing files"),
    (Filter::Triangles, "health-triangles", "Many triangles"),
    (Filter::Uvs, "health-uvs", "No UVs"),
    (Filter::Unread, "health-unread", "Can't be read"),
];

impl Filter {
    fn lists(self, r: &Report, limit: u64) -> bool {
        let many = r.triangles.is_some_and(|t| t >= limit);
        match self {
            Filter::All => many || !r.missing.is_empty() || r.bare > 0 || r.failed.is_some(),
            Filter::Missing => !r.missing.is_empty(),
            Filter::Triangles => many,
            Filter::Uvs => r.bare > 0,
            Filter::Unread => r.failed.is_some(),
        }
    }
}

pub struct Health {
    pub open: bool,
    pub scope: Scope,
    // the scope of the results, none before the first check
    ran: Option<Scope>,
    // models of each scope that can be checked, counted when the window opens
    counts: [usize; 3],
    pub running: bool,
    pub finished: bool,
    checked: usize,
    total: usize,
    skipped: usize,
    /// by path
    pub reports: Vec<Report>,
    filter: Filter,
    limit: u64,
    /// the listed reports, in the order of the list
    pub shown: Vec<usize>,
    // how many each filter lists
    found: [usize; FILTERS.len()],
    // bumped when the list changes, for the virtual rows
    version: u64,
    // by path, as reports move when more arrive
    chosen: Option<String>,
    /// the report of the chosen row, if it is listed
    pub at: Option<usize>,
    error: Option<String>,
    rx: Option<Receiver<Progress>>,
    stop: Arc<AtomicBool>,
    waker: Option<Waker>,
}

impl Default for Health {
    fn default() -> Self {
        Health {
            open: false,
            scope: Scope::default(),
            ran: None,
            counts: [0; 3],
            running: false,
            finished: false,
            checked: 0,
            total: 0,
            skipped: 0,
            reports: Vec::new(),
            filter: Filter::default(),
            limit: 500_000,
            shown: Vec::new(),
            found: [0; FILTERS.len()],
            version: 0,
            chosen: None,
            at: None,
            error: None,
            rx: None,
            stop: Arc::default(),
            waker: None,
        }
    }
}

impl Health {
    pub fn set_waker(&mut self, waker: Waker) {
        self.waker = Some(waker);
    }

    /// clears the old results for a check of `total` models
    pub(crate) fn begin(&mut self, total: usize) {
        self.ran = Some(self.scope);
        self.running = true;
        self.finished = false;
        (self.checked, self.total, self.skipped) = (0, total, 0);
        self.reports.clear();
        self.chosen = None;
        self.error = None;
        self.rebuild();
    }

    pub(crate) fn take(&mut self, progress: Progress) {
        (self.checked, self.skipped) = (progress.checked, progress.skipped);
        if progress.finished {
            self.finished = true;
            self.running = false;
        }
        if !progress.found.is_empty() {
            self.reports.extend(progress.found);
            self.reports.sort_by(|a, b| a.file.path.cmp(&b.file.path));
            self.rebuild();
        }
    }

    fn rebuild(&mut self) {
        let (reports, limit) = (&self.reports, self.limit);
        self.found = FILTERS.map(|(filter, ..)| {
            let listed = reports.iter().filter(|r| filter.lists(r, limit));
            listed.count()
        });
        self.shown.clear();
        let filter = self.filter;
        self.shown
            .extend((0..reports.len()).filter(|&i| filter.lists(&reports[i], limit)));
        if filter == Filter::Triangles {
            self.shown.sort_by_key(|&i| Reverse(reports[i].triangles));
        }
        let chosen = self.chosen.as_deref();
        self.at = chosen.and_then(|path| {
            let mut shown = self.shown.iter().copied();
            shown.find(|&i| reports[i].file.path == path)
        });
        self.version += 1;
    }
}

impl Drop for Health {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

// the app itself, which reads the models in helpers of its own
fn helper() -> io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    // a test runs from deps, with the app built next to that
    #[cfg(test)]
    let exe = exe.parent().unwrap().with_file_name("yoink.exe");
    Ok(exe)
}

impl State {
    fn in_scope(&self, scope: Scope) -> Box<dyn Iterator<Item = &Arc<File>> + '_> {
        let files: Box<dyn Iterator<Item = &Arc<File>>> = match scope {
            Scope::Selected => Box::new(self.selection.iter()),
            Scope::Shown => Box::new(self.shown_files()),
            Scope::All => Box::new(self.lib.files.iter()),
        };
        let listed = &self.lib.files;
        Box::new(files.filter(move |f| {
            health::can_check(f) && yoink::packed::zip_in(listed, &f.path).is_none()
        }))
    }

    pub fn open_health(&mut self) {
        let counts = SCOPES.map(|(scope, ..)| self.in_scope(scope).count());
        let h = &mut self.health;
        h.counts = counts;
        // a running or stopped check keeps its scope, for Continue
        let halfway = h.ran == Some(h.scope) && !h.finished;
        if !h.running && !(halfway && (h.scope != Scope::Selected || counts[0] > 0)) {
            h.scope = if counts[0] > 1 {
                Scope::Selected
            } else {
                Scope::Shown
            };
        }
        h.error = None;
        h.open = true;
    }

    pub fn close_health(&mut self) {
        self.health.open = false;
    }

    pub fn check_models(&mut self) {
        // a demo scene has nowhere to remember what was read
        let (Some(dir), false) = (self.data_dir.clone(), self.health.running) else {
            return;
        };
        let exe = match helper() {
            Ok(exe) => exe,
            Err(e) => {
                self.health.error = Some(format!("Could not start the check: {e}"));
                return;
            }
        };
        let files: Vec<Arc<File>> = self.in_scope(self.health.scope).cloned().collect();
        let lib = self.lib.clone();
        let h = &mut self.health;
        h.begin(files.len());
        let (tx, rx) = mpsc::channel();
        h.rx = Some(rx);
        h.stop = Arc::default();
        let (stop, waker) = (h.stop.clone(), h.waker.clone());
        thread::spawn(move || {
            health::check(&lib, &files, &dir, exe, &stop, |progress| {
                if tx.send(progress).is_ok()
                    && let Some(waker) = &waker
                {
                    waker();
                }
            });
        });
    }

    pub fn stop_health(&mut self) {
        // what was found until now stays
        self.poll_health();
        self.health.stop.store(true, Ordering::Relaxed);
        self.health.rx = None;
        self.health.running = false;
    }

    pub fn poll_health(&mut self) -> bool {
        let mut changed = false;
        let h = &mut self.health;
        let Some(rx) = h.rx.take() else {
            return changed;
        };
        let over = loop {
            match rx.try_recv() {
                Ok(progress) => h.take(progress),
                Err(e) => break e == TryRecvError::Disconnected,
            }
            changed = true;
        };
        if over {
            changed = true;
            h.running = false;
        } else {
            h.rx = Some(rx);
        }
        changed
    }

    fn pick_scope(&mut self, scope: Scope) {
        if !self.health.running {
            self.health.scope = scope;
        }
    }

    fn pick_problem(&mut self, filter: Filter) {
        self.health.filter = filter;
        self.health.rebuild();
    }

    fn pick_limit(&mut self, limit: u64) {
        self.health.limit = limit;
        self.health.rebuild();
    }

    fn choose_model(&mut self, path: &str) {
        self.health.chosen = Some(path.to_owned());
        self.health.error = None;
        self.health.rebuild();
    }

    /// makes a collection of the models listed now
    pub fn collect_models(&mut self) {
        let h = &self.health;
        let paths: Vec<String> = h
            .shown
            .iter()
            .map(|&i| h.reports[i].file.path.clone())
            .collect();
        if paths.is_empty() {
            return;
        }
        self.close_health();
        self.new_collection(paths);
    }

    fn show_model(&mut self, file: &Arc<File>) {
        // the library may be newer than the check
        let files = &self.lib.files;
        let now = files.binary_search_by(|f| f.path.cmp(&file.path));
        let file = now.map_or_else(|_| file.clone(), |i| files[i].clone());
        self.close_health();
        self.show_in_folder(&file);
    }

    fn reveal_model(&mut self, path: &str, tx: &mut Tx) {
        if let Err(e) = tx.reveal_path(path) {
            let e = format!("Could not open Explorer: {e}");
            self.health.error = Some(e.clone());
            self.error = Some(e);
        }
    }
}

/// the row in the sidebar
pub fn sidebar(s: &State) -> El {
    let h = &s.health;
    let progress = h.running.then_some((h.checked, h.total));
    tool_row("check-models", "Check models", progress).on_press(State::open_health)
}

fn summary(h: &Health) -> String {
    if h.ran.is_none() {
        return String::new();
    }
    let problems = h.found[Filter::All as usize];
    let mut line = if h.finished && problems == 0 {
        "No problems found.".to_owned()
    } else {
        format!(
            "Checked {} of {} models. {} with problems.",
            grouped(h.checked),
            grouped(h.total),
            grouped(problems)
        )
    };
    match h.skipped {
        0 => {}
        1 => line.push_str(" 1 could not be opened and was skipped."),
        n => line.push_str(&format!(
            " {} could not be opened and were skipped.",
            grouped(n)
        )),
    }
    line
}

fn triangle_label(triangles: u64) -> String {
    let s = if triangles == 1 { "" } else { "s" };
    format!("{} triangle{s}", grouped(triangles as usize))
}

// the line under the name in the list
fn short_line(r: &Report, limit: u64) -> String {
    if r.failed.is_some() {
        return "Can't be read".into();
    }
    let mut parts = Vec::new();
    match r.missing.len() {
        0 => {}
        1 => parts.push("1 missing file".to_owned()),
        n => parts.push(format!("{} missing files", grouped(n))),
    }
    if let Some(t) = r.triangles.filter(|&t| t >= limit) {
        parts.push(triangle_label(t));
    }
    if r.bare > 0 {
        parts.push(match bare_percent(r) {
            None => "no UVs".into(),
            Some(p) => format!("{p}% without UVs"),
        });
    }
    parts.join(", ")
}

// none when no triangle has uvs
fn bare_percent(r: &Report) -> Option<u64> {
    let all = r.triangles.unwrap_or_default();
    // rounded up, so a few bare ones do not read as 0%
    (r.bare < all).then(|| (r.bare * 100).div_ceil(all).min(99))
}

// one of a row of buttons of which one is on
fn choice(key: &str, label: String, on: bool) -> El {
    let mut choice = filled_button(key, &label).a11y_selected(on);
    if on {
        choice = choice.fill(theme::selected());
    }
    choice
}

fn scopes(s: &State) -> El {
    let h = &s.health;
    let mut line = row().w_full().shrink_by(0.0).gap(theme::GAP_TIGHT);
    for ((scope, key, name), count) in SCOPES.into_iter().zip(h.counts) {
        if scope == Scope::Selected && count == 0 && h.scope != scope {
            continue;
        }
        let on = h.scope == scope;
        let label = format!("{name} ({})", grouped(count));
        let mut button = choice(key, label, on).disabled(h.running);
        if h.running && !on {
            button = button.opacity(theme::FADED);
        }
        line = line.child(button.on_press(move |s: &mut State| s.pick_scope(scope)));
    }
    line
}

fn filters(h: &Health) -> El {
    let mut problems = row().w_full().gap(theme::GAP_TIGHT);
    for ((filter, key, name), count) in FILTERS.into_iter().zip(h.found) {
        let label = format!("{name} ({})", grouped(count));
        let button = choice(key, label, h.filter == filter);
        problems = problems.child(button.on_press(move |s: &mut State| s.pick_problem(filter)));
    }
    let mut limits = row().w_full().gap(theme::GAP_TIGHT).center_y().child(
        text("Many triangles means at least")
            .font(theme::CAPTION)
            .color(theme::text_dim()),
    );
    for (limit, name) in LIMITS {
        let button = choice(
            &format!("health-limit-{name}"),
            name.into(),
            h.limit == limit,
        );
        limits = limits.child(button.on_press(move |s: &mut State| s.pick_limit(limit)));
    }
    col()
        .w_full()
        .shrink_by(0.0)
        .gap(theme::GAP)
        .child(problems)
        .child(limits)
}

// the virtual rows and the button in them go by the same key
fn row_key(path: &str) -> String {
    format!("model-{path}")
}

fn model_row(s: &State, at: usize, scale: f32) -> El {
    let h = &s.health;
    let i = h.shown[at];
    let report = &h.reports[i];
    let file = &report.file;
    let on = h.at == Some(i);
    let path = file.path.clone();
    button(row_key(&file.path), file.name())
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
        .child(small_thumbnail(s, file, theme::DUPLICATE_THUMB, scale))
        .child(
            col()
                .w(0.0)
                .grow(1.0)
                .min_w(0.0)
                .child(
                    text(file.name().to_owned())
                        .w_full()
                        .truncate_middle()
                        .font(theme::LABEL)
                        .color(theme::text()),
                )
                .child(
                    text(short_line(report, h.limit))
                        .w_full()
                        .truncate()
                        .font(theme::CAPTION)
                        .color(theme::text_dim()),
                ),
        )
        .on_press(move |s: &mut State| s.choose_model(&path))
}

fn models(s: &State, scale: f32) -> El {
    let h = &s.health;
    let list = col()
        // another filter starts at its top
        .key(format!("health-list-{}", h.filter as usize))
        .w(theme::DUPLICATES_LIST_W)
        .shrink_by(0.0)
        .h_full()
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    if h.shown.is_empty() {
        let none = match h.filter {
            _ if h.running => "Nothing found yet.",
            Filter::All => "No problems found.",
            _ => "No models with this problem.",
        };
        return list.child(words(none).color(theme::text_dim()));
    }
    let rows = col()
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows(
            h.shown.len(),
            theme::DUPLICATE_ROW_H,
            |s: &State, at| row_key(&s.health.reports[s.health.shown[at]].file.path).into(),
            move |s: &State, at| model_row(s, at, scale),
        )
        .virtual_rows_version(h.version);
    list.child(rows)
}

fn model(s: &State, report: &Report, scale: f32) -> El {
    let file = &report.file;
    let path = file.path.clone();
    let mut about = col()
        .w_full()
        .gap(theme::GAP)
        .child(picture(s, file, theme::DUPLICATE_PREVIEW, scale))
        .child(words(file.name()).font(theme::LABEL))
        .child(words(parent_folder(&path).unwrap_or_default()).font(theme::MONO));
    if let Some(why) = &report.failed {
        about = about.child(words(format!("Could not be read: {why}")));
    }
    let missing = report.missing.len();
    if missing > 0 {
        let needs = if missing == 1 {
            "Needs 1 file that was not found:".to_owned()
        } else {
            format!("Needs {} files that were not found:", grouped(missing))
        };
        let mut names = col().w_full().gap(theme::GAP_TIGHT).child(words(needs));
        for name in report.missing.iter().take(MAX_NAMES) {
            names = names.child(words(name.clone()).font(theme::MONO));
        }
        if missing > MAX_NAMES {
            names = names.child(words(format!("and {} more", grouped(missing - MAX_NAMES))));
        }
        about = about.child(names);
    }
    if let Some(t) = report.triangles.filter(|&t| t >= s.health.limit) {
        about = about.child(words(triangle_label(t)));
    }
    if report.bare > 0 {
        about = about.child(words(match bare_percent(report) {
            None => "No triangle has UVs.".to_owned(),
            Some(p) => format!("{p}% of the triangles have no UVs."),
        }));
    }
    let file = file.clone();
    let show = filled_button("health-show", "Show in Yoink")
        .on_press(move |s: &mut State| s.show_model(&file));
    let explorer = filled_button("health-explorer", "Show in Explorer")
        .on_press(move |s: &mut State, tx: &mut Tx| s.reveal_model(&path, tx));
    about.child(row().w_full().gap(theme::GAP).child(show).child(explorer))
}

fn detail(s: &State, scale: f32) -> El {
    let h = &s.health;
    let content = match h.at {
        Some(i) => model(s, &h.reports[i], scale),
        None => words("Choose a model to see what is wrong with it.").color(theme::text_dim()),
    };
    col()
        // another model starts at its top
        .key(format!(
            "health-model-{}",
            h.chosen.as_deref().unwrap_or_default()
        ))
        .w(0.0)
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(content)
}

fn results(s: &State, scale: f32) -> El {
    let h = &s.health;
    let empty = h.shown.is_empty();
    let mut collect = filled_button("health-collect", "Make collection from these")
        .disabled(empty)
        .on_press(State::collect_models);
    if empty {
        collect = collect.opacity(theme::FADED);
    }
    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(theme::GAP_WIDE)
        .child(filters(h))
        .child(
            row()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .gap(theme::GAP_WIDE)
                .child(models(s, scale))
                .child(detail(s, scale)),
        )
        .child(row().w_full().shrink_by(0.0).child(collect))
}

pub fn overlay(s: &State, scale: f32) -> Option<El> {
    let h = &s.health;
    if !h.open {
        return None;
    }
    let run = if h.running {
        filled_button("health-run", "Stop").on_press(State::stop_health)
    } else {
        // the results of another scope are not continued
        let label = match (h.ran == Some(h.scope), h.finished) {
            (false, _) => "Start",
            (true, false) => "Continue",
            (true, true) => "Check again",
        };
        let none = h.counts[h.scope as usize] == 0;
        let mut run = filled_button("health-run", label)
            .disabled(none)
            .on_press(State::check_models);
        if none {
            run = run.opacity(theme::FADED);
        }
        run
    };
    let header = row()
        .w_full()
        .shrink_by(0.0)
        .gap(theme::GAP)
        .center_y()
        .child(text("Check models").font(theme::TITLE).color(theme::text()))
        .child(
            text(summary(h))
                .w(0.0)
                .grow(1.0)
                .min_w(0.0)
                .wrap()
                .font(theme::CAPTION)
                .color(theme::text_dim()),
        )
        .child(run)
        .child(filled_button("health-close", "Close").on_press(State::close_health));
    let body = if h.ran.is_some() {
        results(s, scale)
    } else {
        col().w_full().grow(1.0).center().child(
            text("Finds models with missing textures or material files, very many triangles or no UVs. It only reads your files. FBX, OBJ, glTF, STL, PLY, DAE and Blender files are checked, Unreal packages, USD and Alembic are not. For Blender files only missing files can be checked.")
                .max_w_full()
                .wrap()
                .font(theme::BODY)
                .color(theme::text()),
        )
    };
    let mut dialog = col()
        .key("health-dialog")
        .role("dialog")
        .label("Check models")
        .modal(true, State::close_health)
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
        .child(scopes(s))
        .child(hline())
        .child(body);
    if let Some(error) = &h.error {
        dialog = dialog.child(
            words(error.clone())
                .key("health-error")
                .color(theme::danger()),
        );
    }
    Some(
        col()
            .key("health-scrim")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(theme::scrim())
            .padding(theme::DUPLICATES_MARGIN)
            .center()
            .child(dialog),
    )
}

/// the demo library with made-up reports of each kind
pub fn scene(s: &mut State) {
    crate::demo::demo(s);
    let report = |path: &str, triangles, bare, missing: &[&str], failed: Option<&str>| Report {
        file: Arc::new(File::new(
            format!(r"D:\Library\{path}"),
            4_404_019,
            1_790_000_000,
        )),
        triangles,
        bare,
        missing: missing.iter().map(|n| (*n).to_owned()).collect(),
        failed: failed.map(str::to_owned),
    };
    let found = vec![
        report(
            r"Characters\Knight\knight_body_lowpoly_final_v03.fbx",
            Some(1_240_000),
            148_800,
            &["knight_albedo_2k.png", "knight_rough_2k.png"],
            None,
        ),
        report(
            r"Characters\Knight\knight_armor.obj",
            Some(8_400),
            8_400,
            &[],
            None,
        ),
        report(
            r"Characters\Knight\rig_test.blend",
            None,
            0,
            &["skin.png"],
            None,
        ),
        report(
            r"Environment\Rocks\rock_cliff_large_01.fbx",
            Some(6_300_000),
            0,
            &[],
            None,
        ),
        report(
            r"Characters\Mage\mage_staff.glb",
            None,
            0,
            &[],
            Some("the file ends too early"),
        ),
    ];
    let h = &mut s.health;
    h.counts = [0, 1_204, 214_930];
    h.begin(1_204);
    h.chosen = Some(found[0].file.path.clone());
    h.take(Progress {
        found,
        checked: 1_204,
        skipped: 30,
        finished: true,
    });
    h.open = true;
}
