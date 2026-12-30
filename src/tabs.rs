//! tabs: each keeps its own place, search, filters, selection and scroll

use std::collections::HashSet;

use rune::{Cx, El, TextEdit, Tx, row};
use rune_kit::glyphs::{FOLDER, PLUS};
use rune_kit::shell::{TabDragState, TabItem, TabOrientation, TabOverflow, TabStrip};
use yoink::library::Sort;
use yoink::marks::Label;
use yoink::origins::OriginFilter;

use crate::git::Change;
use crate::looking::Mode;
use crate::marking::stars_name;
use crate::origin_view::filter_label;
use crate::selection::Selection;
use crate::stacking::STACK;
use crate::state::{CHIPS, Place, State, folder_name};
use crate::theme;
use crate::widgets::icon_button;

/// how many closed tabs can be brought back
const KEPT: usize = 10;

/// what belongs to one tab. the one showing lives in the fields of State
#[derive(Clone)]
pub struct View {
    place: Place,
    query: TextEdit,
    show_code: bool,
    chips: [bool; CHIPS.len()],
    tagged: Vec<String>,
    stars: u8,
    labels: Vec<Label>,
    extensions: Vec<String>,
    git_filter: Option<Change>,
    origin_filter: Option<OriginFilter>,
    mode: Mode,
    search_sort: Option<Sort>,
    open_stacks: HashSet<u64>,
    selection: Selection,
    cursor: Option<String>,
    history: Vec<Place>,
    at: usize,
    scroll: f32,
}

impl Default for View {
    fn default() -> Self {
        View {
            place: Place::All,
            query: TextEdit::default(),
            show_code: false,
            chips: Default::default(),
            tagged: Vec::new(),
            stars: 0,
            labels: Vec::new(),
            extensions: Vec::new(),
            git_filter: None,
            origin_filter: None,
            mode: Mode::Off,
            search_sort: None,
            open_stacks: HashSet::new(),
            selection: Selection::default(),
            cursor: None,
            history: vec![Place::All],
            at: 0,
            scroll: 0.0,
        }
    }
}

impl View {
    // both stores the live tab and brings one back
    fn swap(&mut self, s: &mut State) {
        use std::mem::swap;
        swap(&mut self.place, &mut s.place);
        swap(&mut self.query, &mut s.query);
        swap(&mut self.show_code, &mut s.show_code);
        swap(&mut self.chips, &mut s.chips);
        swap(&mut self.tagged, &mut s.tagged);
        swap(&mut self.stars, &mut s.stars);
        swap(&mut self.labels, &mut s.labels);
        swap(&mut self.extensions, &mut s.views.extensions.on);
        swap(&mut self.git_filter, &mut s.git_filter);
        swap(&mut self.origin_filter, &mut s.origin_filter);
        swap(&mut self.mode, &mut s.looking.mode);
        swap(&mut self.search_sort, &mut s.browse.search_sort);
        swap(&mut self.open_stacks, &mut s.browse.open_stacks);
        swap(&mut self.selection, &mut s.selection);
        swap(&mut self.cursor, &mut s.cursor);
        swap(&mut self.history, &mut s.history);
        swap(&mut self.at, &mut s.at);
        swap(&mut self.scroll, &mut s.scroll_at);
    }
}

pub struct Tabs {
    // each with its id; the view of the active one is a placeholder
    list: Vec<(u64, View)>,
    active: usize,
    next: u64,
    drag: TabDragState,
    // the last one closed is at the end
    closed: Vec<View>,
}

impl Default for Tabs {
    fn default() -> Self {
        Tabs {
            list: vec![(0, View::default())],
            active: 0,
            next: 1,
            drag: TabDragState::new(),
            closed: Vec::new(),
        }
    }
}

impl Tabs {
    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn active(&self) -> usize {
        self.active
    }

    pub fn can_reopen(&self) -> bool {
        !self.closed.is_empty()
    }

    fn insert(&mut self, at: usize, view: View) {
        self.list.insert(at, (self.next, view));
        self.next += 1;
        if at <= self.active {
            self.active += 1;
        }
    }

    fn remember(&mut self, mut view: View) {
        view.selection.clear();
        self.closed.push(view);
        if self.closed.len() > KEPT {
            self.closed.remove(0);
        }
    }
}

impl State {
    // takes the live tab out of the window's fields
    fn store(&mut self) -> View {
        // a tab left before its hits landed is still headed where it was
        if !self.scroll_top {
            self.scroll_at = if self.hits.is_empty() {
                0.0
            } else {
                self.views.bar.offset()
            };
        }
        let mut view = View::default();
        view.swap(self);
        view
    }

    // makes the tab at `at` the live one, once the last has been stored or closed
    fn activate(&mut self, at: usize) {
        self.tabs.active = at;
        let mut view = std::mem::take(&mut self.tabs.list[at].1);
        view.swap(self);
        // the library and the lists may have changed since this tab was last seen
        let mut offset = self.scroll_at;
        if self.gone(&self.place) {
            self.set_place(Place::All);
            offset = 0.0;
        }
        self.drop_gone_tags();
        self.refresh_selection();
        self.mark_in_tree();
        self.adding = false;
        self.rename = None;
        self.views.menu = None;
        self.related.reveal = None;
        self.browse.cursor_at = 0;
        self.query_changed();
        // back to where it was, not to the top
        self.scroll_at = offset;
    }

    pub fn show_tab(&mut self, to: usize) {
        if to != self.tabs.active && to < self.tabs.len() {
            let view = self.store();
            self.tabs.list[self.tabs.active].1 = view;
            self.activate(to);
        }
    }

    pub fn new_tab(&mut self, tx: &mut Tx) {
        let at = self.tabs.len();
        self.tabs.insert(at, View::default());
        self.show_tab(at);
        // or the whole window slides down when the strip appears
        tx.instant();
        tx.focus("search", true);
    }

    pub fn duplicate_tab(&mut self) {
        let view = self.store();
        let (from, at) = (self.tabs.active, self.tabs.active + 1);
        self.tabs.insert(at, view.clone());
        self.tabs.list[from].1 = view;
        self.activate(at);
    }

    /// behind the current tab, which stays
    pub fn open_in_tab(&mut self, place: Place) {
        let view = View {
            history: vec![place.clone()],
            place,
            ..View::default()
        };
        self.tabs.insert(self.tabs.active + 1, view);
    }

    /// the last tab stays
    pub fn close_tab(&mut self, at: usize) {
        if self.tabs.len() < 2 || at >= self.tabs.len() {
            return;
        }
        if at == self.tabs.active {
            let view = self.store();
            self.tabs.list.remove(at);
            self.tabs.remember(view);
            self.activate(at.min(self.tabs.len() - 1));
        } else {
            let (_, view) = self.tabs.list.remove(at);
            self.tabs.remember(view);
            if at < self.tabs.active {
                self.tabs.active -= 1;
            }
        }
    }

    pub fn close_other_tabs(&mut self) {
        for at in (0..self.tabs.len()).rev() {
            if at != self.tabs.active {
                self.close_tab(at);
            }
        }
    }

    pub fn reopen_tab(&mut self) {
        if let Some(view) = self.tabs.closed.pop() {
            let at = self.tabs.active + 1;
            self.tabs.insert(at, view);
            self.show_tab(at);
        }
    }

    /// to the next (1) or previous (-1) tab, round the ends
    pub fn step_tab(&mut self, step: isize) {
        let to = (self.tabs.active as isize + step).rem_euclid(self.tabs.len() as isize);
        self.show_tab(to as usize);
    }

    pub fn move_tab(&mut self, from: usize, to: usize) {
        let tabs = &mut self.tabs;
        if from >= tabs.len() || to >= tabs.len() {
            return;
        }
        let active = tabs.list[tabs.active].0;
        let moved = tabs.list.remove(from);
        tabs.list.insert(to, moved);
        tabs.active = tabs
            .list
            .iter()
            .position(|t| t.0 == active)
            .unwrap_or_default();
    }

    /// the strip follows a tab picked by a key or a command
    pub(crate) fn reveal_tab(&self, tx: &mut Tx) {
        let (id, _) = self.tabs.list[self.tabs.active];
        tx.scroll_into_view_in("tabs-scroll", format!("t-{id}"));
    }

    fn tab_at(&self, id: &str) -> Option<usize> {
        let id: u64 = id.parse().ok()?;
        self.tabs.list.iter().position(|t| t.0 == id)
    }

    pub fn tab_title(&self, at: usize) -> String {
        if at == self.tabs.active {
            let on = &self.views.extensions.on;
            let origin = self.origin_filter.as_ref();
            let filters = filters(
                &self.chips,
                on,
                &self.tagged,
                self.stars,
                &self.labels,
                origin,
            );
            let mode = &self.looking.mode;
            return title(self, &self.place, &self.query.text, mode, &filters);
        }
        let v = &self.tabs.list[at].1;
        let origin = v.origin_filter.as_ref();
        let filters = filters(
            &v.chips,
            &v.extensions,
            &v.tagged,
            v.stars,
            &v.labels,
            origin,
        );
        title(self, &v.place, &v.query.text, &v.mode, &filters)
    }
}

fn filters(
    chips: &[bool],
    extensions: &[String],
    tagged: &[String],
    stars: u8,
    labels: &[Label],
    origin: Option<&OriginFilter>,
) -> String {
    let chips = CHIPS.iter().zip(chips).filter(|(_, on)| **on);
    let mut filters: Vec<String> = chips.map(|((label, _), _)| (*label).to_owned()).collect();
    filters.extend(extensions.iter().map(|e| format!(".{e}")));
    filters.extend(tagged.iter().cloned());
    filters.extend((stars > 0).then(|| format!("{} or more", stars_name(stars))));
    filters.extend(labels.iter().map(|l| format!("{} label", l.name())));
    filters.extend(origin.map(filter_label));
    filters.join(", ")
}

// what is searched for, else what is filtered by, else where
fn title(s: &State, place: &Place, query: &str, mode: &Mode, filters: &str) -> String {
    let name = match place {
        Place::All => None,
        Place::Folder(folder) => Some(folder_name(folder).to_owned()),
        Place::Collection(id) => s.collection(*id).map(|c| c.name.clone()),
    };
    let what = if !query.trim().is_empty() {
        query.trim().to_owned()
    } else if let Mode::Like(file) = mode {
        format!("Similar to {}", file.name())
    } else {
        filters.to_owned()
    };
    match name {
        _ if what.is_empty() => name.unwrap_or_else(|| "All files".into()),
        Some(name) => format!("{what} in {name}"),
        None => what,
    }
}

pub fn plus_button() -> El {
    icon_button("new-tab", "New tab", &PLUS, 0.0)
        .help("New tab (Ctrl+T)")
        .on_press(|s: &mut State, tx: &mut Tx| s.new_tab(tx))
}

/// the row of tabs at the top, once there is more than one
pub fn strip(s: &State, cx: &mut Cx<State>) -> Option<El> {
    if s.tabs.len() < 2 {
        return None;
    }
    let mut kit = theme::kit();
    // the kit's faint is too faint for the titles of the other tabs
    kit.c.text_faint = theme::text_dim();
    let tabs = s.tabs.list.iter().enumerate().map(|(i, (id, view))| {
        let place = if i == s.tabs.active {
            &s.place
        } else {
            &view.place
        };
        // the strip draws an empty box on a tab without one
        let icon = match place {
            Place::Collection(_) => &STACK,
            _ => &FOLDER,
        };
        TabItem::new(id.to_string(), s.tab_title(i)).icon(icon)
    });
    let active = s.tabs.list[s.tabs.active].0.to_string();
    let strip = TabStrip::new("tabs", TabOrientation::Horizontal)
        .tabs(tabs)
        .active(Some(&active))
        .viewport_width(cx.layout_size("tabs").map(|z| z[0]))
        // narrower than this a title says nothing, so the strip scrolls instead
        .overflow(TabOverflow::ShrinkThenScroll {
            min_width: theme::TAB_MIN_W,
            max_width: theme::TAB_MAX_W,
            pinned_width: theme::BUTTON_H,
            fade_width: theme::TAB_FADE_W,
        })
        .fill(theme::window())
        .drag_state(&s.tabs.drag, |s: &mut State| &mut s.tabs.drag)
        .trailing_action(plus_button())
        .trailing_width(theme::BUTTON_H)
        .on_select(|s: &mut State, id, tx| {
            tx.instant();
            if let Some(at) = s.tab_at(id) {
                s.show_tab(at);
            }
        })
        .on_close(|s: &mut State, id, tx| {
            tx.instant();
            if let Some(at) = s.tab_at(id) {
                s.close_tab(at);
            }
        })
        .on_reorder(|s: &mut State, r, _| s.move_tab(r.from, r.to))
        .build(&kit);
    Some(
        row()
            .key("tab-bar")
            .w_full()
            .h(theme::TABS_H)
            .shrink_by(0.0)
            .px(theme::GAP)
            .center_y()
            .fill(theme::window())
            .child(strip),
    )
}

/// the demo library with a few tabs, the second one showing
pub fn scene(s: &mut State) {
    crate::demo::demo(s);
    s.open_in_tab(Place::Collection(1));
    s.open_in_tab(Place::Folder(r"D:\Library\Characters\Knight".into()));
    s.show_tab(1);
    s.query = TextEdit::new("knight");
    crate::demo::refresh(s);
    crate::demo::pick(s, 1);
}
