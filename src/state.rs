use std::cell::Cell;
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};

use rune::{DragItem, Key, Latest, Mods, TextEdit, Tx, Waker};
use rune_kit::{TreeModel, natural_cmp};
use yoink::indexer::{self, Collection, Indexer, Lists, Update};
use yoink::library::{File, Hits, Kind, Library, Query, Synonyms};
use yoink::tagging::Tagging;
use yoink::thumbs::Thumbs;

use crate::browse::{Browse, saved_sort};
use crate::exporting::Exporting;
use crate::intro::Intro;
use crate::list::Views;
use crate::preview::{self, Previews};
use crate::related::Related;
use crate::selection::{Selection, index_of};
use crate::settings::Settings;
use crate::sources::{Sources, root_name};
use crate::theme::{self, Highlight};
use crate::tray::Background;

/// the filter chips and the kinds each one stands for, the first of which gives its colour
pub const CHIPS: [(&str, &[Kind]); 7] = [
    ("Models", &[Kind::Model]),
    ("Textures", &[Kind::Texture]),
    ("Scenes", &[Kind::Work]),
    ("Audio", &[Kind::Audio]),
    ("Video", &[Kind::Video]),
    ("Engine files", &[Kind::Engine]),
    (
        "Other",
        &[
            Kind::Other,
            Kind::Material,
            Kind::Document,
            Kind::Archive,
            Kind::Code,
        ],
    ),
];

/// the selection's mark, the library and the number of repos
type PointersKey = ((usize, u64), usize, usize);

/// sidebar sections, in order
pub const SECTIONS: [&str; 4] = ["Favourites", "Folders", "Collections", "Tags"];

/// what the grid is showing
#[derive(Clone, Default, PartialEq)]
pub enum Place {
    #[default]
    All,
    Folder(String),
    Collection(i64),
}

pub struct Rename {
    pub id: i64,
    pub name: TextEdit,
}

pub struct State {
    pub lib: Arc<Library>,
    pub lists: Arc<Lists>,
    /// search synonyms from the tag vocabulary, refreshed when it is saved
    pub synonyms: Arc<Synonyms>,
    pub query: TextEdit,
    pub show_code: bool,
    pub place: Place,
    pub chips: [bool; CHIPS.len()],
    pub tree: TreeModel<String>,
    pub hits: Vec<Arc<File>>,
    pub counts: HashMap<Kind, usize>,
    // bumped whenever hits are replaced, so the grid knows to re-read its keys
    pub hits_version: u64,
    pub selection: Selection,
    pub related: Related,
    pub loaded: bool,
    pub scanning: Option<String>,
    pub error: Option<String>,
    pub settings: Settings,
    pub intro: Intro,
    // none in a demo scene, which saves nothing
    pub(crate) data_dir: Option<PathBuf>,
    pub search: Latest<Hits>,
    pub sidebar_w: f32,
    pub details_w: f32,
    // none until the window has been measured
    pub details_open: Option<bool>,
    // the list of collections to add to is showing
    pub adding: bool,
    pub exporting: Exporting,
    pub collapsed: [bool; SECTIONS.len()],
    // of the grid column
    pub grid_w: f32,
    // index into the tile sizes
    pub tile: usize,
    // the tile the arrow keys move from
    pub cursor: Option<String>,
    // names of the tags chosen as a filter
    pub tagged: Vec<String>,
    // sorting, dragging and the rest of the grid's own state
    pub browse: Browse,
    // the list view, the extension filter, the right click menu and the scroll bar
    pub views: Views,
    pub sources: Sources,
    // places visited, and where in them we are
    pub history: Vec<Place>,
    pub at: usize,
    pub rename: Option<Rename>,
    pub confirm_delete: Option<i64>,
    pub about: Option<crate::about::Page>,
    /// the Settings window, holding the settings as they are being edited
    pub tag_settings: Option<Box<crate::tag_settings::TagSettings>>,
    // name of a new collection, to start renaming it once it shows up
    created: Option<String>,
    // set by a new query or place, not by a live update
    scroll_top: bool,
    pub indexer: Option<Indexer>,
    pub thumbs: Option<Thumbs>,
    pub previews: Option<Previews>,
    pub background: Background,
    pub queued_open: bool,
    /// the queue row waiting for its second press, as it was at the first
    pub armed_delete: Option<crate::queued::Armed>,
    /// height of the preview at the top of the details panel, changed by dragging its edge
    pub preview_h: f32,
    pub git: crate::git::Git,
    /// show only files git reports with this state
    pub git_filter: Option<crate::git::Change>,
    /// whether a selection holds lfs pointers, with what that was worked out for
    pub pointers: Cell<Option<(PointersKey, bool)>>,
    agent: Option<crate::agent::AgentLink>,
    updates: Option<Receiver<(Update, Option<TreeModel<String>>)>>,
    /// made off the ui thread for the newest library
    next_tree: Option<TreeModel<String>>,
    // wakes the window when a background check, like the AI connection test, has news
    pub(crate) waker: Option<Waker>,
}

impl Default for State {
    fn default() -> Self {
        State {
            lib: Arc::default(),
            lists: Arc::default(),
            synonyms: Arc::new(Synonyms::new(&Tagging::default().vocab_entries())),
            query: TextEdit::default(),
            show_code: false,
            place: Place::All,
            chips: [false; CHIPS.len()],
            tree: TreeModel::new(),
            hits: Vec::new(),
            counts: HashMap::new(),
            hits_version: 0,
            selection: Selection::default(),
            related: Related::default(),
            loaded: false,
            scanning: None,
            error: None,
            settings: Settings::default(),
            intro: Intro::default(),
            data_dir: None,
            search: Latest::default(),
            sidebar_w: theme::SIDEBAR_W,
            details_w: theme::DETAILS_W,
            details_open: None,
            adding: false,
            exporting: Exporting::default(),
            collapsed: [false; SECTIONS.len()],
            grid_w: 0.0,
            tile: 1,
            cursor: None,
            tagged: Vec::new(),
            browse: Browse::default(),
            views: Views::default(),
            sources: Sources::default(),
            history: vec![Place::All],
            at: 0,
            rename: None,
            confirm_delete: None,
            about: None,
            tag_settings: None,
            created: None,
            scroll_top: false,
            indexer: None,
            thumbs: None,
            previews: None,
            background: Background::default(),
            queued_open: false,
            armed_delete: None,
            preview_h: theme::PREVIEW_H,
            git: crate::git::Git::default(),
            git_filter: None,
            pointers: Cell::default(),
            agent: None,
            updates: None,
            next_tree: None,
            waker: None,
        }
    }
}

impl State {
    pub fn start(&mut self, waker: Waker) {
        self.search.set_waker(waker.clone());
        self.related.search.set_waker(waker.clone());
        // a demo scene already holds its library
        if !self.loaded {
            self.open(indexer::data_dir(), waker.clone());
            self.start_intro(waker);
        }
    }

    pub fn open(&mut self, data_dir: PathBuf, waker: Waker) {
        self.waker = Some(waker.clone());
        self.settings = Settings::load(&data_dir);
        self.synonyms = Arc::new(Synonyms::new(&Tagging::load(&data_dir).vocab_entries()));
        yoink::scan::set_ignored(self.settings.ignored_folders.clone());
        yoink::thumbs::set_max_makers(self.settings.max_thumb_makers as usize);
        theme::set_highlight(self.settings.highlight);
        self.browse.sort = saved_sort(&self.settings);
        self.data_dir = Some(data_dir.clone());
        self.git.set_waker(waker.clone());
        let (tx, rx) = mpsc::channel();
        self.updates = Some(rx);
        self.exporting.start(waker.clone());
        let wake = waker.clone();
        // without its own path there is nothing to make thumbnails with
        if let Ok(exe) = std::env::current_exe() {
            self.thumbs = Some(Thumbs::start(&data_dir, exe.clone(), move || wake()));
            self.previews = Some(Previews::new(exe, waker.clone()));
        }
        let last = Mutex::new(Arc::new(Library::default()));
        self.indexer = Some(Indexer::start(data_dir, move |update| {
            let mut tree = None;
            if let Update::Library(lib) = &update {
                let mut last = last.lock().unwrap();
                // takes a second or more with hundreds of thousands of folders
                tree = folders_differ(&last, lib).then(|| folder_tree(lib));
                *last = lib.clone();
            }
            if tx.send((update, tree)).is_ok() {
                waker();
            }
        }));
        if self.settings.agents_on {
            self.start_agent();
        }
    }

    fn start_agent(&mut self) {
        let (Some(indexer), Some(dir)) = (&self.indexer, &self.data_dir) else {
            return;
        };
        // the old link removes agent.json when dropped, so it goes first
        self.agent = None;
        match crate::agent::AgentLink::start(dir, indexer.agent_handle()) {
            Ok(link) => self.agent = Some(link),
            Err(e) => {
                self.error = Some(format!(
                    "Could not start the listener for coding agents: {e}"
                ))
            }
        }
    }

    pub fn toggle_agents_setting(&mut self) {
        self.settings.agents_on = !self.settings.agents_on;
        self.save_settings();
        if self.settings.agents_on {
            self.start_agent();
        } else {
            self.agent = None;
        }
    }

    pub fn poll(&mut self, tx: &mut Tx) -> bool {
        let mut updates = Vec::new();
        for (update, tree) in self.updates.iter().flat_map(|rx| rx.try_iter()) {
            updates.push(update);
            self.next_tree = tree.or(self.next_tree.take());
        }
        let mut changed = !updates.is_empty() | self.poll_export();
        // only the newest library counts, taking each one in would be wasted work
        let newest = updates
            .iter()
            .rposition(|u| matches!(u, Update::Library(_)));
        for (i, update) in updates.into_iter().enumerate() {
            if !matches!(update, Update::Library(_)) || Some(i) == newest {
                self.apply(update);
            }
        }
        if self.git.poll() {
            changed = true;
            if self.git.rehide(&self.settings.show_ignored) || self.git_filter.is_some() {
                self.search();
            }
        }
        if let Some(done) = self.git.downloaded() {
            changed = true;
            if let Err(e) = done {
                self.error = Some(e);
            }
        }
        self.git.sync(
            &self.lib.roots,
            &self.lib.offline,
            self.settings.git_allow_custom,
        );
        if let Some(hits) = self.search.take() {
            self.show(hits);
            if std::mem::take(&mut self.scroll_top) && !self.background.hidden() {
                // instant only here: rune debug builds assert when a live update is painted this way
                tx.instant();
                tx.scroll_to("grid-scroll", 0.0, 0.0);
            }
            changed = true;
        }
        changed |= self.related_poll(tx);
        changed |= self.poll_ai_probe();
        if let Some(thumbs) = &self.thumbs {
            changed |= thumbs.take_changed();
            if let Some(e) = thumbs.take_error() {
                self.error = Some(e);
            }
        }
        // it would load again what closing let go
        if !self.background.hidden() {
            changed |= preview::poll(self, tx);
            changed |= self.poll_intro(tx);
        }
        self.update_tooltip();
        changed
    }

    pub fn set_highlight(&mut self, highlight: Highlight) {
        self.settings.highlight = highlight;
        theme::set_highlight(highlight);
        self.save_settings();
    }

    pub fn save_settings(&mut self) {
        if let Some(dir) = &self.data_dir
            && let Err(e) = self.settings.save(dir)
        {
            self.error = Some(format!("Could not save the settings: {e}"));
        }
    }

    pub fn details_shown(&self) -> bool {
        self.details_open == Some(true)
    }

    pub fn toggle_details(&mut self) {
        self.details_open = Some(!self.details_shown());
    }

    pub fn show(&mut self, hits: Hits) {
        let mut files = hits.files;
        if let Some(wanted) = self.git_filter {
            files.retain(|f| self.git.change_for(&f.path) == Some(wanted));
        }
        self.hits = files;
        self.counts = hits.counts;
        self.views.extensions.counts = hits.extensions;
        self.hits_version += 1;
    }

    pub fn apply(&mut self, update: Update) {
        match update {
            Update::Library(lib) => self.set_library(lib),
            Update::Lists(lists) => self.set_lists(lists),
            Update::Scanning(folder) => self.scanning = folder,
            Update::Error(e) => {
                self.error = Some(e);
                self.created = None;
                self.loaded = true;
            }
        }
    }

    fn set_library(&mut self, lib: Arc<Library>) {
        let folders_changed = folders_differ(&self.lib, &lib);
        self.lib = lib;
        self.loaded = true;
        if let Some(thumbs) = &self.thumbs {
            thumbs.set_library(self.lib.clone());
        }
        if folders_changed {
            let mut tree = self
                .next_tree
                .take()
                .unwrap_or_else(|| folder_tree(&self.lib));
            keep_open(&self.tree, &mut tree, &self.lib);
            let old = std::mem::replace(&mut self.tree, tree);
            // freeing a large one is slow too
            std::thread::spawn(move || drop(old));
            match &self.place {
                Place::Folder(f) if self.tree.contains(f) => self.tree.select(f),
                Place::Folder(_) => self.set_place(Place::All),
                _ => {}
            }
        }
        let members = match self.place {
            Place::Collection(id) => self.collection(id).map(|c| c.files.clone()),
            _ => None,
        };
        self.selection.refresh(&self.lib.files, members.as_deref());
        self.search();
    }

    fn set_lists(&mut self, lists: Arc<Lists>) {
        let tags = |l: &Lists| {
            let pairs = l.tags.iter().map(|t| (t.name.clone(), t.files.clone()));
            pairs.collect::<Vec<(String, Arc<BTreeSet<String>>)>>()
        };
        let tags_changed = tags(&self.lists) != tags(&lists);
        self.lists = lists;
        // a tag that is gone cannot be unchosen in the sidebar
        let names = &self.lists.tags;
        let had_tag = !self.tagged.is_empty();
        self.tagged.retain(|t| names.iter().any(|n| &n.name == t));
        let searched =
            tags_changed && !(self.query.text.is_empty() && !had_tag && self.tagged.is_empty());
        if let Some(name) = &self.created
            && let Some(new) = self.lists.collections.iter().find(|c| &c.name == name)
        {
            let id = new.id;
            self.created = None;
            self.start_rename(id);
        }
        if self
            .rename
            .as_ref()
            .is_some_and(|r| self.collection(r.id).is_none())
        {
            self.rename = None;
        }
        match self.place {
            Place::Collection(id) if self.collection(id).is_none() => self.set_place(Place::All),
            Place::Collection(_) => self.search(),
            _ if searched || tags_changed && !self.tagged.is_empty() => self.search(),
            _ => {}
        }
    }

    pub fn toggle_code(&mut self) {
        self.show_code = !self.show_code;
        self.query_changed();
    }

    pub fn collection(&self, id: i64) -> Option<&Collection> {
        self.lists.collections.iter().find(|c| c.id == id)
    }

    pub fn wanted(&self) -> Query {
        if let Place::Collection(id) = &self.place
            && let Some(query) = self.collection(*id).and_then(|c| c.query.clone())
        {
            let mut q = query;
            q.text = [q.text.trim(), self.query.text.trim()]
                .iter()
                .filter(|s| !s.is_empty())
                .copied()
                .collect::<Vec<_>>()
                .join(" ");
            q.tagged.extend(self.tagged.iter().cloned());
            if !self.views.extensions.on.is_empty() {
                q.extensions = self.views.extensions.on.clone();
            }
            q.tags = self.lists.tags.clone();
            q.hidden_extensions = self.settings.hidden_extensions.clone();
            q.hidden = self.git.hidden.clone();
            q.sort = self.browse.sort;
            q.show_code |= self.show_code;
            q.synonyms = self.synonyms.clone();
            return q;
        }
        let (folder, only) = match &self.place {
            Place::All => (None, None),
            Place::Folder(f) => (Some(f.clone()), None),
            Place::Collection(id) => (None, self.collection(*id).map(|c| c.files.clone())),
        };
        let on = CHIPS.iter().zip(self.chips).filter(|(_, on)| *on);
        Query {
            text: self.query.text.clone(),
            folder,
            only,
            kinds: on
                .flat_map(|((_, kinds), _)| kinds.iter().copied())
                .collect(),
            show_code: self.show_code,
            tags: self.lists.tags.clone(),
            tagged: self.tagged.clone(),
            sort: self.browse.sort,
            extensions: self.views.extensions.on.clone(),
            hidden_extensions: self.settings.hidden_extensions.clone(),
            hidden: self.git.hidden.clone(),
            synonyms: self.synonyms.clone(),
        }
    }

    fn search(&self) {
        let input = (self.lib.clone(), self.wanted());
        self.search
            .request(input, |(lib, query)| lib.search(&query));
    }

    /// keeps the thumbnail makers out of the way of scrolling and typing
    pub fn hold_thumbs(&self) {
        if let Some(thumbs) = &self.thumbs {
            thumbs.hold();
        }
    }

    pub fn query_changed(&mut self) {
        self.hold_thumbs();
        self.scroll_top = true;
        self.search();
    }

    pub fn clear_query(&mut self) {
        if !self.query.text.is_empty() {
            self.query.clear();
            self.query_changed();
        }
    }

    pub fn toggle_chip(&mut self, i: usize) {
        self.chips[i] = !self.chips[i];
        self.query_changed();
    }

    /// all filters, the chosen tags too
    pub fn clear_chips(&mut self) {
        self.chips = [false; CHIPS.len()];
        self.tagged.clear();
        self.views.extensions.on.clear();
        self.git_filter = None;
        self.query_changed();
    }
    /// keeps the current search and filters as a live smart collection
    pub fn save_search(&mut self) {
        let query = self.wanted();
        if let Some(indexer) = &self.indexer {
            indexer.create_smart_collection("Saved search", query);
            self.created = Some("Saved search".to_owned());
            return;
        }
        // no index behind this window, as in the demo scenes
        let id = self
            .lists
            .collections
            .iter()
            .map(|c| c.id)
            .max()
            .unwrap_or(0)
            + 1;
        let files = Arc::default();
        let mut list = (*self.lists).clone();
        list.collections.push(yoink::indexer::Collection {
            id,
            name: "Saved search".into(),
            files,
            query: Some(yoink::library::Query {
                tags: Vec::new(),
                only: None,
                hidden_extensions: Vec::new(),
                hidden: Default::default(),
                sort: Default::default(),
                ..query
            }),
        });
        self.lists = Arc::new(list);
    }

    pub fn toggle_git_filter(&mut self, change: crate::git::Change) {
        self.git_filter = (self.git_filter != Some(change)).then_some(change);
        self.query_changed();
    }

    /// only these are ever read from disk while drawing: small, and in a repo git could check
    fn maybe_pointer(&self, file: &File) -> bool {
        let repo = |path| self.git.info(path).map(|(repo, _)| repo);
        file.size <= 1024 && !file.missing && repo(&file.path).is_some_and(|r| r.status.is_ok())
    }

    /// the real size of a file that git lfs has not downloaded yet
    pub fn pointer(&self, file: &File) -> Option<u64> {
        let maybe = self.maybe_pointer(file);
        maybe.then(|| yoink::lfs::stand_in(file.path.as_ref(), file.size))?
    }

    /// the selected files that could be lfs pointers
    pub fn small_in_repos(&self) -> impl Iterator<Item = &Arc<File>> {
        self.selection.iter().filter(|f| self.maybe_pointer(f))
    }

    pub fn download_selected(&mut self) {
        let files = self.small_in_repos().map(|f| PathBuf::from(&f.path));
        let files = files.collect();
        self.git.download(files, self.settings.git_allow_custom);
    }

    /// whether the files a repo ignores are listed
    pub fn toggle_ignored(&mut self, repo: &str) {
        let shown = &mut self.settings.show_ignored;
        match shown.iter().position(|r| r == repo) {
            Some(i) => {
                shown.remove(i);
            }
            None => shown.push(repo.to_owned()),
        }
        self.save_settings();
        self.git.rehide(&self.settings.show_ignored);
        self.query_changed();
    }

    pub fn toggle_tag(&mut self, name: &str) {
        match self.tagged.iter().position(|t| t == name) {
            Some(i) => {
                self.tagged.remove(i);
            }
            None => self.tagged.push(name.to_owned()),
        }
        self.query_changed();
    }

    pub fn set_place(&mut self, place: Place) {
        if self.history[self.at] != place {
            self.history.truncate(self.at + 1);
            self.history.push(place.clone());
            self.at += 1;
        }
        self.show_place(place);
    }

    /// back (-1) or forward (1) through the places visited
    pub fn travel(&mut self, step: isize) {
        let Some(place) = self
            .at
            .checked_add_signed(step)
            .and_then(|at| self.history.get(at).map(|p| (at, p.clone())))
        else {
            return;
        };
        self.at = place.0;
        let gone = match &place.1 {
            Place::All => false,
            Place::Folder(f) => !self.tree.contains(f),
            Place::Collection(id) => self.collection(*id).is_none(),
        };
        self.show_place(if gone { Place::All } else { place.1 });
    }

    pub fn up(&mut self) {
        let place = match &self.place {
            // above a root there is nothing in the tree
            Place::Folder(f) => parent_folder(f)
                .filter(|p| self.tree.contains(p))
                .map_or(Place::All, Place::Folder),
            _ => Place::All,
        };
        self.set_place(place);
    }

    fn show_place(&mut self, place: Place) {
        match &place {
            Place::Folder(f) => {
                self.tree.expand_to(f);
                self.tree.select(f);
            }
            _ => self.tree.clear_selection(),
        }
        if self.place != place {
            self.place = place;
            self.selection.clear();
            self.cursor = None;
            self.adding = false;
            self.query_changed();
        }
    }

    pub fn click(&mut self, path: &str, mods: Mods) {
        self.selection.click(&self.hits, path, mods.cmd, mods.shift);
        self.cursor = Some(path.to_owned());
    }

    /// an arrow key in the grid; shift stretches the selection instead of moving it
    pub fn arrow(&mut self, key: &Key, shift: bool, columns: usize, tx: &mut Tx) {
        if self.hits.is_empty() {
            return;
        }
        let at = self
            .cursor
            .as_ref()
            .and_then(|path| index_of(&self.hits, self.browse.cursor_at, path));
        let last = self.hits.len() - 1;
        let next = match (at, key) {
            (None, _) => 0,
            (Some(i), Key::Left) => i.saturating_sub(1),
            (Some(i), Key::Right) => (i + 1).min(last),
            (Some(i), Key::Up) => i.checked_sub(columns).unwrap_or(i),
            // the last row may be short
            (Some(i), Key::Down) if i / columns < last / columns => (i + columns).min(last),
            (Some(i), _) => i,
        };
        let path = self.hits[next].path.clone();
        self.browse.cursor_at = next;
        self.selection.click_at(&self.hits, next, false, shift);
        // the grid keys its tiles by path
        tx.scroll_into_view(path.as_str());
        tx.focus(path.as_str(), true);
        self.cursor = Some(path);
    }

    pub fn select_all(&mut self) {
        self.selection.all(&self.hits);
    }

    /// the selection goes first, then the search
    pub fn escape(&mut self) {
        if self.confirm_delete.take().is_some() {
        } else if self.selection.is_empty() {
            self.clear_query();
        } else {
            self.selection.clear();
            self.adding = false;
        }
    }

    pub fn reveal_selected(&mut self, tx: &mut Tx) {
        let Some(file) = self.selection.single() else {
            return;
        };
        if file.missing {
            self.error = Some("This file is missing, there is nothing to show.".into());
        } else if let Err(e) = tx.reveal_path(&file.path) {
            self.error = Some(format!("Could not open Explorer: {e}"));
        }
    }

    /// dragging a selected tile takes the whole selection, any other tile only itself
    pub fn drag_item(&self, path: &str) -> DragItem {
        // the default item offers copy only; never add move, these are the user's originals.
        // our own collections take the drop too
        let item = DragItem::new().within_app();
        if self.selection.contains(path) {
            self.selection
                .present_paths()
                .into_iter()
                .fold(item, DragItem::file)
        } else if self.hits.iter().any(|f| f.missing && f.path == path) {
            item
        } else {
            item.file(path)
        }
    }

    pub fn add_folders(&mut self, paths: Vec<PathBuf>) {
        if let Some(indexer) = &self.indexer {
            for path in paths {
                indexer.add_folder(path);
            }
        }
    }

    pub fn remove_folder(&mut self, path: &str) {
        if let Some(indexer) = &self.indexer {
            indexer.remove_folder(path);
        }
    }

    pub fn is_favourite(&self, folder: &str) -> bool {
        self.lists.favourites.iter().any(|f| f == folder)
    }

    pub fn toggle_favourite(&mut self, folder: &str) {
        if let Some(indexer) = &self.indexer {
            indexer.set_favourite(folder, !self.is_favourite(folder));
        }
    }

    /// makes a collection under an unused name and starts renaming it
    pub fn new_collection(&mut self, files: Vec<String>) {
        let taken = |name: &str| {
            let lower = name.to_lowercase();
            self.lists
                .collections
                .iter()
                .any(|c| c.name.to_lowercase() == lower)
        };
        let mut name = "New collection".to_owned();
        for n in 2.. {
            if !taken(&name) {
                break;
            }
            name = format!("New collection {n}");
        }
        if let Some(indexer) = &self.indexer {
            indexer.create_collection(&name, files);
            self.created = Some(name);
        }
    }

    pub fn start_rename(&mut self, id: i64) {
        if let Some(c) = self.collection(id) {
            let mut name = TextEdit::new(c.name.clone());
            name.set_selection(0, c.name.len());
            self.rename = Some(Rename { id, name });
        }
    }

    pub fn finish_rename(&mut self) {
        let Some(rename) = self.rename.take() else {
            return;
        };
        let name = rename.name.text.trim();
        if let Some(indexer) = &self.indexer
            && self.collection(rename.id).is_some_and(|c| c.name != name)
        {
            indexer.rename_collection(rename.id, name);
        }
    }

    pub fn delete_confirmed(&mut self) {
        if let (Some(id), Some(indexer)) = (self.confirm_delete.take(), &self.indexer) {
            indexer.delete_collection(id);
        }
    }

    pub fn add_selection_to(&mut self, id: i64) {
        self.add_to(id, self.selection.paths());
    }

    pub fn add_to(&mut self, id: i64, files: Vec<String>) {
        if let Some(indexer) = &self.indexer {
            indexer.add_to_collection(id, files);
        }
    }

    pub fn remove_selection_from(&mut self, id: i64) {
        if let Some(indexer) = &self.indexer {
            indexer.remove_from_collection(id, self.selection.paths());
            self.selection.clear();
        }
    }
}

fn folders_differ(a: &Library, b: &Library) -> bool {
    a.dirs != b.dirs || a.roots != b.roots
}

/// every folder, all closed
fn folder_tree(lib: &Library) -> TreeModel<String> {
    let order = |a: &&String, b: &&String| natural_cmp(folder_name(a), folder_name(b));
    let depth = |p: &str| p.matches('\\').count();
    let mut roots: Vec<&String> = lib.roots.iter().collect();
    roots.sort_by(order);
    // parents before children, siblings in natural order
    let mut below: Vec<&String> = lib.dirs.iter().collect();
    below.sort_by(|a, b| depth(a).cmp(&depth(b)).then_with(|| order(a, b)));

    let mut tree = TreeModel::new().key("folders");
    for root in &roots {
        tree.insert(None, root.as_str(), root_name(root, &lib.roots));
    }
    for dir in below {
        if let Some(parent) = parent_folder(dir) {
            tree.insert(Some(&parent), dir.as_str(), folder_name(dir).to_owned());
        }
    }
    tree
}

/// opens in the new tree what was open in the old one
fn keep_open(old: &TreeModel<String>, tree: &mut TreeModel<String>, lib: &Library) {
    for dir in lib.dirs.iter().filter(|d| old.is_expanded(d)) {
        tree.set_expanded(dir, true);
    }
    // several sources start closed, so that a new one is not lost below the others
    let added = lib.roots.iter().any(|r| !old.contains(r));
    if added {
        for root in &lib.roots {
            tree.set_expanded(root, lib.roots.len() == 1);
        }
    }
}

pub fn folder_name(path: &str) -> &str {
    let path = path.trim_end_matches('\\');
    path.rsplit('\\').next().unwrap_or(path)
}

// a drive root keeps its backslash
fn parent_slice(path: &str) -> Option<&str> {
    let i = path.trim_end_matches('\\').rfind('\\')?;
    let end = if path[..i].ends_with(':') { i + 1 } else { i };
    Some(&path[..end])
}

pub fn parent_folder(path: &str) -> Option<String> {
    parent_slice(path).map(str::to_owned)
}
