use std::cell::Cell;
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};

use rune::{DragItem, Key, Latest, Mods, TextEdit, Tx, Waker};
use rune_kit::{TreeModel, natural_cmp};
use yoink::indexer::{self, Collection, Indexer, Lists, Update};
use yoink::library::{File, Hits, Kind, Library, Query, SortBy, Synonyms};
use yoink::marks::Label;
use yoink::origins::OriginFilter;
use yoink::packed;
use yoink::stacks;
use yoink::tagging::Tagging;
use yoink::thumbs::Thumbs;

use crate::browse::{Browse, saved_sort};
use crate::exporting::Exporting;
use crate::grid;
use crate::intro::Intro;
use crate::list::Views;
use crate::looking::Looking;
use crate::origin_view::OriginView;
use crate::preview::{self, Previews};
use crate::related::Related;
use crate::selection::{Selection, index_of};
use crate::settings::Settings;
use crate::sources::{Sources, root_name};
use crate::team_view::TeamView;
use crate::theme::{self, Highlight};
use crate::tray::Background;
use crate::undo::{Target, Undo};
use crate::update::{self, Updates};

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
    pub selection: Selection,
    pub related: Related,
    pub loaded: bool,
    pub scanning: Option<String>,
    pub error: Option<String>,
    pub settings: Settings,
    pub intro: Intro,
    pub tour: crate::tour::Tour,
    pub update: Updates,
    // none in a demo scene, which saves nothing
    pub(crate) data_dir: Option<PathBuf>,
    pub search: Latest<Result<Hits, String>>,
    pub looking: Looking,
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
    // what was last typed in the grid to jump to a name, and when
    typed: (String, f64),
    // names of the tags chosen as a filter
    pub tagged: Vec<String>,
    /// the rating filter, at least this many stars, and the labels chosen
    pub stars: u8,
    pub labels: Vec<Label>,
    /// which stars and labels any file has, for the chips
    pub used: crate::marking::Used,
    /// show only files with this licence state, or that were sent to one place
    pub origin_filter: Option<OriginFilter>,
    pub origin_view: OriginView,
    // sorting, dragging and the rest of the grid's own state
    pub browse: Browse,
    // the list view, the extension filter, the right click menu and the scroll bar
    pub views: Views,
    pub undo: Undo,
    pub sources: Sources,
    pub team: TeamView,
    // places visited, and where in them we are
    pub history: Vec<Place>,
    pub at: usize,
    pub rename: Option<Rename>,
    pub tabs: crate::tabs::Tabs,
    pub commands: crate::commands::Commands,
    pub confirm_delete: Option<i64>,
    pub about: Option<crate::about::Page>,
    /// the Settings window, holding the settings as they are being edited
    pub tag_settings: Option<Box<crate::tag_settings::TagSettings>>,
    // name of a new collection, to start renaming it once it shows up
    created: Option<String>,
    // set by a new query or place, not by a live update
    pub(crate) scroll_top: bool,
    /// and where to scroll to once its hits land
    pub scroll_at: f32,
    // before the indexer: a move still tags its files while this is dropped
    pub inbox: crate::inbox_view::Inbox,
    pub indexer: Option<Indexer>,
    pub thumbs: Option<Thumbs>,
    pub previews: Option<Previews>,
    pub background: Background,
    pub queued_open: bool,
    pub duplicates: crate::duplicates_view::Duplicates,
    pub health: crate::health_view::Health,
    pub quick: crate::quick::Quick,
    pub materials: crate::material_view::Materials,
    pub compare: Option<crate::compare::Compare>,
    /// reads for the Compare window instead of this program, for tests
    pub compare_exe: Option<PathBuf>,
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
    /// why a drag did not start, for the next poll
    drag_refused: Cell<Option<String>>,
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
            selection: Selection::default(),
            related: Related::default(),
            loaded: false,
            scanning: None,
            error: None,
            settings: Settings::default(),
            intro: Intro::default(),
            tour: Default::default(),
            update: Updates::default(),
            data_dir: None,
            search: Latest::default(),
            looking: Looking::default(),
            sidebar_w: theme::SIDEBAR_W,
            details_w: theme::DETAILS_W,
            details_open: None,
            adding: false,
            exporting: Exporting::default(),
            collapsed: [false; SECTIONS.len()],
            grid_w: 0.0,
            tile: 1,
            cursor: None,
            typed: (String::new(), 0.0),
            tagged: Vec::new(),
            stars: 0,
            labels: Vec::new(),
            used: Default::default(),
            origin_filter: None,
            origin_view: OriginView::default(),
            browse: Browse::default(),
            views: Views::default(),
            undo: Undo::default(),
            sources: Sources::default(),
            team: TeamView::default(),
            history: vec![Place::All],
            at: 0,
            rename: None,
            tabs: Default::default(),
            commands: Default::default(),
            confirm_delete: None,
            about: None,
            tag_settings: None,
            created: None,
            scroll_top: false,
            scroll_at: 0.0,
            indexer: None,
            thumbs: None,
            previews: None,
            background: Background::default(),
            queued_open: false,
            inbox: Default::default(),
            duplicates: Default::default(),
            health: Default::default(),
            quick: Default::default(),
            materials: Default::default(),
            compare: None,
            compare_exe: None,
            armed_delete: None,
            preview_h: theme::PREVIEW_H,
            git: crate::git::Git::default(),
            git_filter: None,
            pointers: Cell::default(),
            agent: None,
            updates: None,
            next_tree: None,
            waker: None,
            drag_refused: Cell::default(),
        }
    }
}

impl State {
    pub fn start(&mut self, waker: Waker) {
        self.search.set_waker(waker.clone());
        self.quick.search.set_waker(waker.clone());
        self.related.search.set_waker(waker.clone());
        // a demo scene already holds its library
        if !self.loaded {
            self.open(indexer::data_dir(), waker.clone());
            self.start_intro(waker);
            self.tour.due = !self.settings.toured;
            update::clean_up();
        }
    }

    pub fn open(&mut self, data_dir: PathBuf, waker: Waker) {
        self.waker = Some(waker.clone());
        self.settings = Settings::load(&data_dir);
        self.synonyms = Arc::new(Synonyms::new(&Tagging::load(&data_dir).vocab_entries()));
        yoink::scan::set_ignored(self.settings.ignored_folders.clone());
        yoink::thumbs::set_max_makers(self.settings.max_thumb_makers as usize);
        theme::set_highlight(self.settings.highlight);
        packed::set_on(!self.settings.zips_off);
        self.browse.sort = saved_sort(&self.settings);
        self.data_dir = Some(data_dir.clone());
        self.looking.open(&data_dir);
        self.team = TeamView::load(&data_dir);
        self.git.set_waker(waker.clone());
        self.duplicates.set_waker(waker.clone());
        self.health.set_waker(waker.clone());
        self.inbox.set_waker(waker.clone());
        let (tx, rx) = mpsc::channel();
        self.updates = Some(rx);
        self.exporting.start(waker.clone());
        let wake = waker.clone();
        // without its own path there is nothing to make thumbnails with
        if let Ok(exe) = std::env::current_exe() {
            note_cli(&data_dir, &exe);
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
        if self.settings.inbox_on {
            self.watch_downloads();
        }
        self.update.installed = update::installed();
        self.auto_check();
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
        changed |= self.poll_looking();
        if !self.hold_files(tx)
            && let Some(found) = self.search.take()
        {
            let hits = found.unwrap_or_else(|e| {
                self.error = Some(e);
                Hits::default()
            });
            self.show(hits);
            if std::mem::take(&mut self.scroll_top) && !self.background.hidden() {
                // instant only here: rune debug builds assert when a live update is painted this way
                tx.instant();
                tx.scroll_to("grid-scroll", 0.0, self.scroll_at);
                self.reveal_tab(tx);
            }
            changed = true;
        }
        if let Some(e) = self.drag_refused.take() {
            self.error = Some(e);
            changed = true;
        }
        changed |= self.related_poll(tx);
        self.drop_stale_editor();
        changed |= self.poll_duplicates();
        changed |= self.poll_health();
        changed |= self.poll_inbox();
        changed |= self.quick_poll();
        changed |= self.poll_team();
        changed |= self.poll_ai_probe();
        changed |= self.poll_update(tx);
        if let Some(thumbs) = &self.thumbs {
            changed |= thumbs.take_changed();
            if let Some(e) = thumbs.take_error() {
                self.error = Some(e);
            }
        }
        // it would load again what closing let go
        if !self.background.hidden() {
            changed |= preview::poll(self, tx);
            changed |= self.materials.take_changed();
            changed |= self.compare.as_mut().is_some_and(|c| c.poll());
            changed |= self.poll_intro(tx);
            changed |= self.poll_tour();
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
        free_later(std::mem::replace(&mut self.hits, files));
        self.counts = hits.counts;
        self.views.extensions.counts = hits.extensions;
        self.show_stacks(hits.stacks);
    }

    pub fn apply(&mut self, update: Update) {
        match update {
            Update::Library(lib) => self.set_library(lib),
            Update::Lists(lists) => self.set_lists(lists),
            Update::Scanning(folder) => self.scanning = folder,
            Update::Error(e) => {
                self.error = Some(e);
                self.created = None;
                // an index that can't be opened looks like an empty library
                self.tour.due &= self.loaded;
                self.loaded = true;
            }
        }
    }

    fn set_library(&mut self, lib: Arc<Library>) {
        let folders_changed = folders_differ(&self.lib, &lib);
        free_later(std::mem::replace(&mut self.lib, lib));
        self.loaded = true;
        self.looking.stale = true;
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
            free_later(old);
            match &self.place {
                Place::Folder(f) if self.tree.contains(f) => self.tree.select(f),
                Place::Folder(_) => self.set_place(Place::All),
                _ => {}
            }
        }
        self.refresh_selection();
        self.check_copies();
        self.search();
    }

    pub(crate) fn refresh_selection(&mut self) {
        let members = match self.place {
            Place::Collection(id) => self.collection(id).map(|c| c.files.clone()),
            _ => None,
        };
        self.selection.refresh(&self.lib.files, members.as_deref());
    }

    /// a tag that is gone cannot be unchosen in the sidebar
    pub(crate) fn drop_gone_tags(&mut self) {
        let names = &self.lists.tags;
        self.tagged.retain(|t| names.iter().any(|n| &n.name == t));
    }

    fn set_lists(&mut self, lists: Arc<Lists>) {
        let tags = |l: &Lists| {
            let pairs = l.tags.iter().map(|t| (t.name.clone(), t.files.clone()));
            pairs.collect::<Vec<(String, Arc<BTreeSet<String>>)>>()
        };
        let tags_changed = tags(&self.lists) != tags(&lists);
        let marks_changed = !Arc::ptr_eq(&self.lists.marks, &lists.marks);
        if marks_changed {
            self.used = crate::marking::Used::of(&lists.marks);
        }
        let records_changed = !Arc::ptr_eq(&self.lists.records, &lists.records);
        self.drop_gone_collections(&lists);
        self.lists = lists;
        let had_tag = !self.tagged.is_empty();
        self.drop_gone_tags();
        let searched =
            tags_changed && !(self.query.text.is_empty() && !had_tag && self.tagged.is_empty());
        let by_mark = self.stars > 0 || !self.labels.is_empty() || self.sort().by == SortBy::Rating;
        let searched = searched || marks_changed && by_mark;
        if let Some(name) = &self.created
            && let Some(new) = self.lists.collections.iter().find(|c| &c.name == name)
        {
            let id = new.id;
            // made from a selection, which can be taken back
            let files = new.files.iter().cloned().collect();
            self.record(Target::Collection(id), true, files);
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
        let searched = searched || records_changed && self.origin_filter.is_some();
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
        let on = CHIPS.iter().zip(self.chips).filter(|(_, on)| *on);
        let kinds: Vec<Kind> = on
            .flat_map(|((_, kinds), _)| kinds.iter().copied())
            .collect();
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
            if !kinds.is_empty() {
                q.kinds = kinds;
            }
            if !self.views.extensions.on.is_empty() {
                q.extensions = self.views.extensions.on.clone();
            }
            q.origin = self.origin_filter.clone().or(q.origin);
            q.records = self.lists.records.clone();
            q.tags = self.lists.tags.clone();
            q.marks = self.lists.marks.clone();
            q.stars = q.stars.max(self.stars);
            if !self.labels.is_empty() {
                q.labels = self.labels.clone();
            }
            q.hidden_extensions = self.settings.hidden_extensions.clone();
            q.hidden = self.git.hidden.clone();
            q.sort = self.sort();
            q.show_code |= self.show_code;
            q.synonyms = self.synonyms.clone();
            return q;
        }
        let (folder, only) = match &self.place {
            Place::All => (None, None),
            Place::Folder(f) => (Some(f.clone()), None),
            Place::Collection(id) => (None, self.collection(*id).map(|c| c.files.clone())),
        };
        Query {
            text: self.query.text.clone(),
            folder,
            only,
            kinds,
            show_code: self.show_code,
            tags: self.lists.tags.clone(),
            tagged: self.tagged.clone(),
            origin: self.origin_filter.clone(),
            records: self.lists.records.clone(),
            sort: self.sort(),
            extensions: self.views.extensions.on.clone(),
            hidden_extensions: self.settings.hidden_extensions.clone(),
            hidden: self.git.hidden.clone(),
            synonyms: self.synonyms.clone(),
            marks: self.lists.marks.clone(),
            stars: self.stars,
            labels: self.labels.clone(),
        }
    }

    fn search(&self) {
        let ask = self.look_ask();
        let input = (self.lib.clone(), self.wanted());
        let stacked = self.wants_stacks();
        self.search.request(input, move |(lib, query)| {
            let mut hits = ask.search(&lib, query)?;
            if stacked {
                stacks::stack(&mut hits, &lib);
            }
            Ok(hits)
        });
    }

    /// keeps the thumbnail makers out of the way of scrolling and typing
    pub fn hold_thumbs(&self) {
        if let Some(thumbs) = &self.thumbs {
            thumbs.hold();
        }
    }

    pub fn query_changed(&mut self) {
        if !self.searching() {
            self.browse.search_sort = None;
        }
        self.hold_thumbs();
        self.scroll_top = true;
        self.scroll_at = 0.0;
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
        self.stars = 0;
        self.labels.clear();
        self.views.extensions.on.clear();
        self.git_filter = None;
        self.origin_filter = None;
        self.drop_similar();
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
            shared: false,
            query: Some(yoink::library::Query {
                tags: Vec::new(),
                only: None,
                marks: Default::default(),
                hidden_extensions: Vec::new(),
                hidden: Default::default(),
                records: Default::default(),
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
        file.size <= 1024
            && !file.missing
            && packed::zip_in(&self.lib.files, &file.path).is_none()
            && repo(&file.path).is_some_and(|r| r.status.is_ok())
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
        let gone = self.gone(&place.1);
        self.show_place(if gone { Place::All } else { place.1 });
    }

    /// whether a place visited earlier is no longer there
    pub(crate) fn gone(&self, place: &Place) -> bool {
        match place {
            Place::All => false,
            Place::Folder(f) => !self.tree.contains(f),
            Place::Collection(id) => self.collection(*id).is_none(),
        }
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

    /// opens the tree down to the place shown and selects it there
    pub(crate) fn mark_in_tree(&mut self) {
        match &self.place {
            Place::Folder(f) => {
                self.tree.expand_to(f);
                self.tree.select(f);
            }
            _ => self.tree.clear_selection(),
        }
    }

    fn show_place(&mut self, place: Place) {
        let changed = self.place != place;
        self.place = place;
        self.mark_in_tree();
        if changed {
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

    /// a navigation key in the grid; shift stretches the selection instead of moving it
    pub fn arrow(&mut self, key: &Key, shift: bool, columns: usize, tx: &mut Tx) {
        if self.hits.is_empty() {
            return;
        }
        self.typed.0.clear();
        let last = self.hits.len() - 1;
        // the rows that fit in the view
        let (_, pitch) = grid::rows(self);
        let page = ((self.views.bar.height() / pitch) as usize).max(1) * columns;
        let next = match (self.cursor_index(), key) {
            (_, Key::End) => last,
            (None, _) | (_, Key::Home) => 0,
            (Some(i), Key::Left) => i.saturating_sub(1),
            (Some(i), Key::Right) => (i + 1).min(last),
            (Some(i), Key::Up) => i.checked_sub(columns).unwrap_or(i),
            // the last row may be short
            (Some(i), Key::Down) if i / columns < last / columns => (i + columns).min(last),
            (Some(i), Key::PageUp) => i.checked_sub(page).unwrap_or(i % columns),
            (Some(i), Key::PageDown) => (i + page).min(last),
            (Some(i), _) => i,
        };
        self.move_to(next, shift, tx);
    }

    /// jumps to the next file whose name starts with what has been typed in the last second.
    /// one letter over and over steps through the files that start with it
    pub fn type_to(&mut self, typed: &str, tx: &mut Tx) {
        let now = tx.clock();
        if now - self.typed.1 > TYPING_PAUSE {
            self.typed.0.clear();
        }
        self.typed.0.push_str(&typed.to_lowercase());
        self.typed.1 = now;
        let mut letters = self.typed.0.chars();
        let Some(first) = letters.next() else { return };
        let again = letters.all(|c| c == first);
        let wanted = if again {
            &self.typed.0[..first.len_utf8()]
        } else {
            &self.typed.0
        };
        // a longer word may still fit the file it is on
        let from = self.cursor_index().map_or(0, |i| i + usize::from(again));
        let count = self.hits.len();
        let found = (from..from + count)
            .map(|i| i % count)
            .find(|&i| starts_with(self.hits[i].name(), wanted));
        if let Some(at) = found {
            self.move_to(at, false, tx);
        }
    }

    // where the arrow keys are
    fn cursor_index(&self) -> Option<usize> {
        let path = self.cursor.as_ref()?;
        index_of(&self.hits, self.browse.cursor_at, path)
    }

    pub fn scroll_to(&mut self, path: &str, tx: &mut Tx) {
        if index_of(&self.hits, self.browse.cursor_at, path).is_none() {
            self.unhide(path);
        }
        if let Some(at) = index_of(&self.hits, self.browse.cursor_at, path) {
            tx.scroll_into_view(grid::place(at));
        }
    }

    fn move_to(&mut self, at: usize, shift: bool, tx: &mut Tx) {
        let path = self.hits[at].path.clone();
        self.browse.cursor_at = at;
        self.selection.click_at(&self.hits, at, false, shift);
        // a far tile is only built once scrolled to
        tx.scroll_into_view(grid::place(at));
        tx.focus_when_shown(path.as_str(), true);
        self.cursor = Some(path);
    }

    pub fn select_all(&mut self) {
        self.selection.all(&self.hits);
    }

    /// the selection goes first, then the search
    pub fn escape(&mut self) {
        if self.confirm_delete.take().is_some() || self.cancel_licence() {
        } else if self.selection.is_empty() {
            if self.drop_similar() {
                self.query_changed();
            } else {
                self.clear_query();
            }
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
        } else if let Err(e) = tx.reveal_path(packed::container(&file.path)) {
            self.error = Some(format!("Could not open Explorer: {e}"));
        }
    }

    /// a zip opens as a folder, anything else is shown in Explorer
    pub fn open_file(&mut self, tx: &mut Tx) {
        match self.selection.single() {
            Some(file) if self.holds_files(&file.path) => {
                let zip = file.path.clone();
                self.set_place(Place::Folder(zip));
            }
            _ => self.reveal_selected(tx),
        }
    }

    /// whether this is an archive with files listed below it
    pub fn holds_files(&self, path: &str) -> bool {
        packed::is_archive(path)
            && self
                .lib
                .dirs
                .binary_search_by(|d| d.as_str().cmp(path))
                .is_ok()
    }

    /// what a drag to another program carries for these files. packed ones are unpacked
    /// now, on the window's thread, so only if that is quick
    pub fn drag_files(&self, paths: &[String]) -> Vec<PathBuf> {
        let files: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
        let listed = &self.lib.files;
        let packed: Vec<&str> = paths
            .iter()
            .filter_map(|p| packed::zip_in(listed, p))
            .collect();
        let Some(first) = packed.first() else {
            return files;
        };
        let format = packed::format(first);
        // rar and 7z unpack several times slower
        let zips = packed.iter().all(|a| packed::format(a) == "ZIP");
        let most = if zips { DRAG_BYTES } else { DRAG_BYTES / 4 };
        let too_much =
            || format!("Too much to drag out of a {format}. Use Copy to folder instead.");
        let kept = if packed.len() > DRAG_FILES {
            Err(too_much())
        } else {
            packed::keep(&files, most).map_err(|e| {
                if e.to_string() == packed::TOO_MUCH {
                    too_much()
                } else {
                    format!("Cannot drag out of the {format}: {e}")
                }
            })
        };
        kept.unwrap_or_else(|e| {
            self.drag_refused.set(Some(e));
            if let Some(wake) = &self.waker {
                wake();
            }
            Vec::new()
        })
    }

    /// dragging a selected tile takes the whole selection, any other tile only itself
    pub fn drag_item(&self, path: &str) -> DragItem {
        // the default item offers copy only; never add move, these are the user's originals.
        // our own collections take the drop too
        let item = DragItem::new().within_app();
        let paths = if self.selection.contains(path) {
            self.selection.present_paths()
        } else if self.hits.iter().any(|f| f.missing && f.path == path) {
            Vec::new()
        } else {
            vec![path.to_owned()]
        };
        self.drag_files(&paths)
            .into_iter()
            .fold(item, DragItem::file)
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
            self.forget_collection(id);
        }
    }

    pub fn add_selection_to(&mut self, id: i64) {
        self.add_to(id, self.selection.paths());
    }

    pub fn add_to(&mut self, id: i64, files: Vec<String>) {
        self.change(Target::Collection(id), true, files);
    }

    pub fn remove_selection_from(&mut self, id: i64) {
        self.change(Target::Collection(id), false, self.selection.paths());
        self.selection.clear();
    }
}

/// the most packed files a drag unpacks
const DRAG_FILES: usize = 200;
const DRAG_BYTES: u64 = 256 << 20;

// seconds without a key after which typing starts a new name
const TYPING_PAUSE: f64 = 1.0;

// freeing a large list takes a while, also on the window's thread if that lets go of it last.
// by the time this one does, the next frame has replaced what the window held
pub(crate) fn free_later(old: impl Send + 'static) {
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(1));
        drop(old);
    });
}

// tells the blender and unreal plugins where yoink-cli is
fn note_cli(data_dir: &std::path::Path, exe: &std::path::Path) {
    let cli = exe.with_file_name("yoink-cli.exe");
    let note = data_dir.join("cli-path.txt");
    if let Some(path) = cli.to_str()
        && cli.is_file()
        && std::fs::read_to_string(&note).ok().as_deref() != Some(path)
    {
        let _ = std::fs::create_dir_all(data_dir);
        let _ = std::fs::write(note, path);
    }
}

// `typed` is lower case. nothing is allocated: there may be a million names to go through
fn starts_with(name: &str, typed: &str) -> bool {
    let mut name = name.chars().flat_map(char::to_lowercase);
    typed.chars().all(|c| name.next() == Some(c))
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
    let mut below: Vec<_> = lib
        .dirs
        .iter()
        .map(|dir| (depth(dir), folder_name(dir), dir))
        .collect();
    below.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| natural_cmp(a.1, b.1)));

    let mut tree = TreeModel::new().key("folders");
    for root in &roots {
        tree.insert(None, root.as_str(), root_name(root, &lib.roots));
    }
    for (_, name, dir) in below {
        if let Some(parent) = parent_folder(dir) {
            tree.insert(Some(&parent), dir.as_str(), name.to_owned());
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
