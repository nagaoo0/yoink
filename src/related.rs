//! the lower part of the details: tags and the other files of the same asset

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread;
use std::time::{Duration, Instant};

use rune::{El, FileDialogOptions, Latest, Mods, SurfaceFit, TextEdit, Tx, col, el, row, text};
use rune_kit::glyphs::WARNING;
use yoink::library::{File, Library};
use yoink::links::{self, How, Link, gone};
use yoink::origins::{self, Hint};
use yoink::packed;
use yoink::unreal::{self, Package};

use crate::grid::extension;
use crate::origin_view;
use crate::state::{CHIPS, Place, State, parent_folder};
use crate::theme;
use crate::widgets::{button, filled_button};

// what was read from the file itself and holds while it does not change
type Known = (Arc<Vec<String>>, Option<Arc<Package>>);

/// how long the selection has to rest before its file is read
const REST: Duration = Duration::from_millis(150);
/// a file that takes longer, on a drive that went away, is given up on
const GIVE_UP: Duration = Duration::from_secs(10);
/// the largest packed file that is unpacked for its links and facts
const UNPACK: u64 = 256 << 20;
/// results kept, so that going back and forth is instant
const KEPT: usize = 8;
const ROWS: usize = 8;
const GONE_ROWS: usize = 3;

pub struct Related {
    /// the "Add tag" field
    pub tag: TextEdit,
    /// the suggestion the arrow keys are on
    pub pick: Option<usize>,
    pub counted: RefCell<Option<crate::tags::Counted>>,
    // the file whose linked files are all shown
    all: Option<String>,
    // selected from a row, to scroll to once the grid shows it
    pub reveal: Option<String>,
    pub search: Latest<Option<Found>>,
    cache: VecDeque<Found>,
    // one lookup at a time per file, shared by requests that arrive while it runs
    looking: Looking,
}

type LookingKey = (String, u64, i64);
type Looking = Arc<Mutex<HashMap<LookingKey, Arc<Pending>>>>;

#[derive(Default)]
struct Pending {
    result: Mutex<Option<Option<Found>>>,
    ready: Condvar,
}

impl Default for Related {
    fn default() -> Self {
        Related {
            tag: TextEdit::default(),
            pick: None,
            counted: RefCell::default(),
            all: None,
            reveal: None,
            search: Latest::default().debounce(REST),
            cache: VecDeque::new(),
            looking: Arc::default(),
        }
    }
}

/// what was worked out for one file
#[derive(Clone)]
pub struct Found {
    path: String,
    size: u64,
    modified: i64,
    // the library it was looked up in
    lib: Weak<Library>,
    // none if the file could not be read now
    stored: Option<Arc<Vec<String>>>,
    links: Vec<Link>,
    /// names the file refers to that are not on disk
    gone: Vec<String>,
    /// what an unreal package says about itself
    package: Option<Arc<Package>>,
    /// what the file says about itself, such as the size of an image
    facts: Vec<(&'static str, String)>,
    /// what was noticed beside the file about where it came from
    hint: Option<Hint>,
}

#[derive(Clone)]
struct Wanted {
    file: Arc<File>,
    lib: Arc<Library>,
}

impl PartialEq for Wanted {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.lib, &other.lib) && self.file.path == other.file.path
    }
}

// on a thread of its own: a read that hangs must not hold up the threads search uses.
// a newer request for the same file waits on the one already running
fn look(wanted: Wanted, known: Option<Known>, looking: &Looking) -> Option<Found> {
    let key = (
        wanted.file.path.clone(),
        wanted.file.size,
        wanted.file.modified,
    );
    let (pending, start) = {
        let mut map = looking.lock().unwrap_or_else(|e| e.into_inner());
        match map.get(&key) {
            Some(pending) => (pending.clone(), false),
            None => {
                let pending = Arc::new(Pending::default());
                map.insert(key.clone(), pending.clone());
                (pending, true)
            }
        }
    };
    if start {
        let (looking, running) = (looking.clone(), pending.clone());
        thread::spawn(move || {
            let result = catch_unwind(AssertUnwindSafe(|| read(&wanted, known))).ok();
            let mut slot = running.result.lock().unwrap_or_else(|e| e.into_inner());
            *slot = Some(result);
            running.ready.notify_all();
            looking
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&key);
        });
    }
    let deadline = Instant::now() + GIVE_UP;
    let mut slot = pending.result.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if let Some(result) = slot.as_ref() {
            return result.clone();
        }
        let left = deadline.checked_duration_since(Instant::now())?;
        let (next, waited) = pending
            .ready
            .wait_timeout(slot, left)
            .unwrap_or_else(|e| e.into_inner());
        slot = next;
        if waited.timed_out() && slot.is_none() {
            return None;
        }
    }
}

fn read(Wanted { file, lib }: &Wanted, known: Option<Known>) -> Found {
    let path = Path::new(&file.path);
    let offline = lib.offline.iter().any(|root| path.starts_with(root));
    // a huge packed file is not unpacked just to be looked at
    let huge = file.size > UNPACK && packed::zip_in(&lib.files, &file.path).is_some();
    let real = (!offline && !huge)
        .then(|| packed::open(path).ok())
        .flatten();
    let copy = real.as_ref().map(packed::Real::path);
    let (stored, package) = known.map_or_else(
        || {
            let stored = (!offline).then(|| Arc::new(copy.map_or_else(Vec::new, links::stored)));
            let package = copy
                .filter(|_| unreal::is_package(&file.path))
                .map(|copy| unreal::read(copy).ok().map(Arc::new));
            (stored, package.flatten())
        },
        |(stored, package)| (Some(stored), package),
    );
    let paths = stored.as_deref().map_or(&[][..], Vec::as_slice);
    let facts = copy
        .filter(|copy| copy.is_file())
        .map_or_else(Vec::new, yoink::thumbs::facts);
    Found {
        path: file.path.clone(),
        size: file.size,
        modified: file.modified,
        lib: Arc::downgrade(lib),
        links: links::find(lib, file, paths),
        gone: gone(path, paths, links::missing(lib, file, paths)),
        stored,
        package,
        facts,
        hint: (!offline)
            .then(|| origins::hint(&file.path, &lib.roots))
            .flatten(),
    }
}

fn name_of(path: &str) -> &str {
    path.rsplit('\\').next().unwrap_or(path)
}

/// the indexed file at this path
fn indexed<'a>(lib: &'a Library, path: &str) -> Option<&'a Arc<File>> {
    let at = lib.files.binary_search_by(|f| f.path.as_str().cmp(path));
    at.ok().map(|i| &lib.files[i])
}

impl State {
    pub fn related_poll(&mut self, tx: &mut Tx) -> bool {
        // the grid has the new files by now
        if !self.search.is_pending()
            && let Some(path) = self.related.reveal.take()
        {
            self.scroll_to(&path, tx);
        }
        let Some(Some(found)) = self.related.search.take() else {
            return false;
        };
        self.related.keep(found);
        true
    }

    /// selects a linked file in the grid, going to its folder if it is not shown
    pub fn show_linked(&mut self, file: &Arc<File>, tx: &mut Tx) {
        self.unhide(&file.path);
        if self.hits.iter().any(|f| f.path == file.path) {
            self.click(&file.path, Mods::NONE);
            self.scroll_to(&file.path, tx);
            return;
        }
        self.show_in_folder(file);
    }

    /// opens the folder of a file, with that file selected and in view
    pub fn show_in_folder(&mut self, file: &Arc<File>) {
        // nothing may hide it where we are going
        self.query.clear();
        self.git_filter = None;
        self.drop_similar();
        self.chips = [false; CHIPS.len()];
        self.tagged.clear();
        self.views.extensions.on.clear();
        self.origin_filter = None;
        if file.kind == yoink::library::Kind::Code {
            self.show_code = true;
        }
        if let Some(folder) = parent_folder(&file.path) {
            self.set_place(Place::Folder(folder));
        }
        self.query_changed();
        // the file is scrolled to, not the top
        self.scroll_top = false;
        let only = std::slice::from_ref(file);
        self.selection.click(only, &file.path, false, false);
        self.cursor = Some(file.path.clone());
        self.related.reveal = Some(file.path.clone());
    }

    pub fn link_files(&mut self, a: &str, b: &str, linked: bool) {
        if let Some(indexer) = &self.indexer {
            if linked {
                indexer.link(a, b);
            } else {
                indexer.unlink(a, b);
            }
        }
    }

    /// links the file the picker returned, if it is one Yoink knows
    pub fn link_picked(&mut self, from: &str, picked: &Path) {
        let path = picked.to_string_lossy();
        // the dialog may spell it in another case
        let found = indexed(&self.lib, &path).or_else(|| {
            let mut files = self.lib.files.iter();
            files.find(|f| f.path.eq_ignore_ascii_case(&path))
        });
        match found.map(|f| f.path.clone()) {
            Some(to) => self.link_files(from, &to, true),
            None => {
                self.error = Some(format!(
                    "Not linked: {} is not in a folder Yoink lists. Add its folder first.",
                    name_of(&path)
                ));
            }
        }
    }
}

fn pick_file(s: &mut State, tx: &mut Tx) {
    let Some(from) = s.selection.single().map(|f| f.path.clone()) else {
        return;
    };
    let options = FileDialogOptions {
        title: "Link a file".into(),
        directory: parent_folder(&from).map(PathBuf::from),
        confirm_label: Some("Link".into()),
        ..Default::default()
    };
    tx.open_file(options, move |s: &mut State, answer, _| match answer {
        Ok(Some(picked)) => s.link_picked(&from, &picked),
        Ok(None) => {}
        Err(e) => s.error = Some(format!("Could not show the file dialog: {e}")),
    });
}

impl Related {
    fn keep(&mut self, found: Found) {
        self.cache.retain(|f| f.path != found.path);
        self.cache.push_front(found);
        self.cache.truncate(KEPT);
    }

    /// of an unreal package, once it has been read
    pub fn package(&self, file: &Arc<File>, lib: &Arc<Library>) -> Option<&Package> {
        self.of(file, lib)?.package.as_deref()
    }

    /// facts of an image, Substance or Houdini file, once it has been read
    pub fn file_facts(&self, file: &Arc<File>, lib: &Arc<Library>) -> &[(&'static str, String)] {
        self.of(file, lib).map_or(&[], |f| f.facts.as_slice())
    }

    /// a licence or source noticed near the file, once it has been looked for
    pub fn hint(&self, file: &Arc<File>, lib: &Arc<Library>) -> Option<&Hint> {
        self.of(file, lib)?.hint.as_ref()
    }

    // what is known about the file, asking for it if that is nothing or old.
    // called while drawing, so it covers every way a selection changes
    fn of(&self, file: &Arc<File>, lib: &Arc<Library>) -> Option<&Found> {
        let had = self.cache.iter().find(|f| f.path == file.path);
        let same = had.filter(|f| f.size == file.size && f.modified == file.modified);
        let fresh = same.is_some_and(|f| std::ptr::eq(f.lib.as_ptr(), Arc::as_ptr(lib)));
        if !fresh {
            let known = same.and_then(|f| Some((f.stored.clone()?, f.package.clone())));
            let wanted = Wanted {
                file: file.clone(),
                lib: lib.clone(),
            };
            let looking = self.looking.clone();
            self.search
                .request_if_changed(&wanted, move |w| look(w, known, &looking));
        }
        had
    }
}

/// tags for any selection, then linked files for one file or two
pub fn sections(s: &State, body: El) -> El {
    let body = body
        .child(crate::tags::tags(s))
        .child(origin_view::licence(s))
        .child(origin_view::sent(s));
    match (s.selection.single(), s.selection.len()) {
        (Some(file), _) => body.child(linked(s, file)),
        (None, 2) => match pair(s) {
            Some(button) => body.child(section("Linked files").child(button)),
            None => body,
        },
        _ => body,
    }
}

pub fn section(title: &'static str) -> El {
    col()
        .key(title)
        .w_full()
        .gap(theme::GAP_TIGHT)
        .child(text(title).font(theme::SECTION).color(theme::text_dim()))
}

// none when the two are linked already
fn pair(s: &State) -> Option<El> {
    let two = s.selection.sample(2);
    let (a, b) = (two[0].path.clone(), two[1].path.clone());
    if s.lists.links.of(&a).any(|(other, on)| on && other == b) {
        return None;
    }
    let button = filled_button("link-two", "Link these two files");
    Some(button.on_press(move |s: &mut State| s.link_files(&a, &b, true)))
}

#[derive(Clone, Copy, PartialEq)]
enum Source {
    Hand,
    Stored,
    Name,
}

// links made by hand, then what the file names itself, then files named alike
fn rows<'a>(s: &'a State, path: &str, found: Option<&Found>) -> Vec<(&'a Arc<File>, Source)> {
    let mut rows = Vec::new();
    let mut taken = Vec::new();
    for (other, on) in s.lists.links.of(path) {
        taken.push(other);
        if let Some(file) = indexed(&s.lib, other).filter(|_| on) {
            rows.push((file, Source::Hand));
        }
    }
    for link in found.map_or(&[][..], |f| &f.links) {
        if taken.contains(&link.file.path.as_str()) {
            continue;
        }
        let from = match link.how {
            How::Stored => Source::Stored,
            How::Name => Source::Name,
        };
        // the library may have moved on since this was found
        if let Some(file) = indexed(&s.lib, &link.file.path) {
            rows.push((file, from));
        }
    }
    rows
}

fn linked(s: &State, file: &Arc<File>) -> El {
    let found = s.related.of(file, &s.lib);
    let rows = rows(s, &file.path, found);
    let all = s.related.all.as_ref() == Some(&file.path);
    let shown = if all { rows.len() } else { ROWS };
    let mut list = section("Linked files");
    let mut alike = false;
    for &(other, from) in rows.iter().take(shown) {
        if from == Source::Name && !alike {
            alike = true;
            list = list.child(quiet("Same name".into()).key("same-name"));
        }
        list = list.child(linked_row(s, &file.path, other, from));
    }
    if rows.len() > shown {
        let path = file.path.clone();
        list = list.child(
            filled_button("show-all", &format!("Show all {}", rows.len()))
                .on_press(move |s: &mut State| s.related.all = Some(path.clone())),
        );
    }
    match found {
        None => list = list.child(quiet("Looking for linked files".into()).key("looking")),
        Some(found) => {
            for name in found.gone.iter().take(GONE_ROWS) {
                list = list.child(gone_row(name));
            }
            if found.gone.len() > GONE_ROWS {
                let more = found.gone.len() - GONE_ROWS;
                list = list.child(quiet(format!("And {more} more not found")).key("more-gone"));
            }
        }
    }
    list.child(filled_button("link-file", "Link a file...").on_press(pick_file))
}

fn quiet(words: String) -> El {
    text(words).font(theme::CAPTION).color(theme::text_dim())
}

fn linked_row(s: &State, from: &str, file: &Arc<File>, kind: Source) -> El {
    let path = file.path.as_str();
    let name = file.name().to_owned();
    let go = file.clone();
    let main = button(format!("linked-{path}"), &name)
        .w_full()
        .h(theme::LINK_ROW_H)
        .px(theme::GAP_TIGHT)
        .gap(theme::GAP)
        .help(path.to_owned())
        .child(small_thumbnail(s, file))
        .child(
            text(name.clone())
                .w(0.0)
                .grow(1.0)
                .truncate_middle()
                .font(theme::LABEL)
                .color(theme::text()),
        )
        .child(
            text(extension(&name))
                .font(theme::CAPTION)
                .color(theme::kind_color(file.kind)),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| s.show_linked(&go, tx));

    // over the right end of the row, there while it is hovered or has focus
    let mut actions = row()
        .pin(None, Some(0.0), Some(theme::GAP_TIGHT), Some(0.0))
        .center_y()
        .gap(theme::GAP_TIGHT)
        .group_opacity(0.0, 1.0);
    let action = |label: &'static str, help: &'static str, linked: bool| {
        let (a, b) = (from.to_owned(), path.to_owned());
        filled_button(format!("{label}-{path}"), label)
            .help(help)
            .on_press(move |s: &mut State| s.link_files(&a, &b, linked))
    };
    if kind == Source::Name {
        actions = actions.child(action("Link", "Keep as a linked file", true));
    }
    let help = match kind {
        Source::Hand => "Remove this link",
        _ => "Do not list this file here",
    };
    actions = actions.child(action("Unlink", help, false));

    row()
        .key(format!("row-{path}"))
        .w_full()
        .shrink_by(0.0)
        .hover_group()
        .child(main)
        .child(actions)
}

// the picture, or a dot in the colour of the kind: the format stands beside the name
fn small_thumbnail(s: &State, file: &Arc<File>) -> El {
    let well = col()
        .size(theme::LINK_THUMB, theme::LINK_THUMB)
        .shrink_by(0.0)
        .radius(theme::RADIUS)
        .center()
        .fill(theme::well());
    // twice the points, for sharpness on a scaled display
    let px = 2 * theme::LINK_THUMB as u32;
    let thumb = s.thumbs.as_ref().map(|t| t.get(file, px));
    match thumb.and_then(|t| t.picture) {
        Some((pixels, _)) => well.child(
            el().size(theme::LINK_THUMB, theme::LINK_THUMB)
                .radius(theme::RADIUS)
                .pixels_fit(&pixels, SurfaceFit::Fit),
        ),
        None => well.child(
            el().size(theme::DOT, theme::DOT)
                .radius(theme::DOT / 2.0)
                .fill(theme::kind_color(file.kind)),
        ),
    }
}

fn gone_row(name: &str) -> El {
    let words = format!("Not found: {name}");
    row()
        .w_full()
        .h(theme::LINK_ROW_H)
        .shrink_by(0.0)
        .px(theme::GAP_TIGHT)
        .gap(theme::GAP)
        .center_y()
        .key(format!("gone-{name}"))
        .child(
            col()
                .size(theme::LINK_THUMB, theme::LINK_THUMB)
                .shrink_by(0.0)
                .center()
                .child(rune::icon(&WARNING, theme::ICON).color(theme::text_dim())),
        )
        .child(
            text(words.clone())
                .w(0.0)
                .grow(1.0)
                .truncate_middle()
                .help_when_truncated(words)
                .font(theme::LABEL)
                .color(theme::text_dim()),
        )
}

/// for a snapshot: as if the file had been read and this had been found
pub fn pretend(s: &mut State, file: &Arc<File>, package: Package, stored: &[&str]) {
    let stored: Vec<String> = stored.iter().map(|p| p.replace('/', "\\")).collect();
    let found = Found {
        path: file.path.clone(),
        size: file.size,
        modified: file.modified,
        lib: Arc::downgrade(&s.lib),
        links: links::find(&s.lib, file, &stored),
        gone: gone(
            Path::new(&file.path),
            &stored,
            links::missing(&s.lib, file, &stored),
        ),
        stored: Some(Arc::new(stored)),
        package: Some(Arc::new(package)),
        facts: Vec::new(),
        hint: None,
    };
    s.related.keep(found);
}

/// a knight with a bit of everything, for snapshots; nothing of it is on disk
pub fn scene(s: &mut State) {
    let file = |s: &State, name: &str| {
        let found = s.lib.files.iter().find(|f| f.name() == name);
        found.expect("demo file").clone()
    };
    let armor = file(s, "knight_armor.obj");
    let stored = [
        "knight_albedo_4k.png",
        "knight_normal_4k.png",
        "wood.png",
        "a_very_long_name_of_a_texture_that_nobody_kept_4k.png",
        "metal.png",
        "cloth.png",
    ]
    .map(str::to_owned);
    let mut links = links::find(&s.lib, &armor, &stored);
    for name in ["rig_test.blend", "mage_staff.glb"] {
        links.push(Link {
            file: file(s, name),
            how: How::Name,
        });
    }
    let found = Found {
        path: armor.path.clone(),
        size: armor.size,
        modified: armor.modified,
        lib: Arc::downgrade(&s.lib),
        gone: links::missing(&s.lib, &armor, &stored),
        stored: Some(Arc::new(stored.to_vec())),
        links,
        package: None,
        facts: Vec::new(),
        hint: None,
    };
    s.related.keep(found);
    s.selection.clear();
    s.click(&armor.path, Mods::NONE);
}
