//! the licence of the selection and where it was sent, in the details, and the filter by both

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Weak};

use rune::{Cursor, El, Key, KeyEvent, TextEdit, Tx, col, icon, row, text};
use rune_kit::glyphs::{CHEVRON_DOWN, CLOSE};
use rune_kit::{Kit, Menu, MenuEntry, MenuItem, Placement, TextInput};
use yoink::indexer::{Lists, Update};
use yoink::origins::{Hint, LICENCES, Origin, OriginFilter, Records, Sell};

use crate::details::{fact, value};
use crate::format::{date_label, grouped};
use crate::related::section;
use crate::state::{State, folder_name, parent_folder};
use crate::theme;
use crate::widgets::{button, filled_button};

const ROWS: usize = 8;
const LICENCE_MENU: &str = "licence-list";
const PLACE_MENU: &str = "licence-place";
const SELL: [(Sell, &str); 4] = [
    (Sell::Yes, "Yes"),
    (Sell::Credit, "With credit"),
    (Sell::No, "No"),
    (Sell::Unknown, "Not known"),
];
pub const FILTERS: [(Sell, &str); 4] = [
    (Sell::Yes, "Can sell"),
    (Sell::Credit, "With credit"),
    (Sell::No, "Cannot sell"),
    (Sell::Unknown, "Not known"),
];

#[derive(Default)]
pub struct OriginView {
    editing: Option<Editing>,
    /// the editor's text fields
    pub licence: TextEdit,
    pub source: TextEdit,
    /// the "Add a project" field
    pub project: TextEdit,
    // the selection whose targets are all shown
    all: Option<(usize, u64)>,
    known: RefCell<Option<(Stamp, Rc<Known>)>>,
    filter_open: bool,
    sent_open: bool,
}

// what `Known` was worked out for. weak, so that the address is not used again
type Stamp = ((usize, u64), Weak<Records>);

/// what is known about all the selected files
struct Known {
    /// none if they differ
    origin: Option<Origin>,
    /// the folder or zip that says so, for all of them
    from: Option<String>,
    /// where all of them were sent, newest first
    sent: Vec<(String, i64)>,
}

pub struct Editing {
    of: (usize, u64),
    pub sell: Sell,
    /// folders that hold all the selected files, the nearest first
    pub folders: Vec<String>,
    /// what saving sets: 0 the files themselves, then one of `folders`
    pub place: usize,
    // the menu that is open
    menu: Option<&'static str>,
}

fn known(s: &State) -> Rc<Known> {
    let mut cache = s.origin_view.known.borrow_mut();
    let records = &s.lists.records;
    let mark = s.selection.mark();
    if let Some(((of, from), known)) = &*cache
        && *of == mark
        && std::ptr::eq(from.as_ptr(), Arc::as_ptr(records))
    {
        return known.clone();
    }
    let known = Rc::new(work_out(s));
    *cache = Some(((mark, Arc::downgrade(records)), known.clone()));
    known
}

// both walks stop as soon as there is nothing left to agree on
fn work_out(s: &State) -> Known {
    let records = &s.lists.records;
    let none = Origin::default();
    let of = |path: &str| match records.origin(path) {
        Some((at, origin)) => ((at != path).then(|| at.to_owned()), origin),
        None => (None, &none),
    };
    let mut known = Known {
        origin: Some(Origin::default()),
        from: None,
        sent: Vec::new(),
    };
    let mut files = s.selection.iter();
    let Some(first) = files.next().filter(|_| !records.is_empty()) else {
        return known;
    };
    let (mut from, origin) = of(&first.path);
    let mut same = true;
    let mut sent = records.sent_to(&first.path);
    for file in files {
        if same {
            let (at, other) = of(&file.path);
            same = other == origin;
            if at != from {
                from = None;
            }
        }
        if !sent.is_empty() {
            let theirs = records.sent_to(&file.path);
            sent.retain_mut(|(to, at)| {
                let other = theirs.iter().find(|t| t.0 == *to);
                other.inspect(|t| *at = (*at).max(t.1)).is_some()
            });
        }
        if !same && sent.is_empty() {
            break;
        }
    }
    sent.sort_by_key(|&(_, at)| std::cmp::Reverse(at));
    known.origin = same.then(|| origin.clone());
    known.from = from.filter(|_| same);
    known.sent = sent
        .into_iter()
        .map(|(to, at)| (to.to_owned(), at))
        .collect();
    known
}

// up to and with the library folder
fn folders_above(s: &State) -> Vec<String> {
    let mut files = s.selection.iter();
    let Some(first) = files.next() else {
        return Vec::new();
    };
    let mut folders = Vec::new();
    let mut at = parent_folder(&first.path);
    while let Some(folder) = at {
        let root = s.lib.roots.contains(&folder);
        at = (!root).then(|| parent_folder(&folder)).flatten();
        folders.push(folder);
    }
    for file in files {
        let holds = |folder: &String| {
            let below = file.path.strip_prefix(folder.trim_end_matches('\\'));
            below.is_some_and(|rest| rest.starts_with('\\'))
        };
        let n = folders.iter().take_while(|f| !holds(f)).count();
        folders.drain(..n);
        if folders.is_empty() {
            break;
        }
    }
    folders
}

impl State {
    /// the open editor, if it is about what is selected now
    pub fn licence_editor(&self) -> Option<&Editing> {
        let editing = self.origin_view.editing.as_ref();
        editing.filter(|e| e.of == self.selection.mark())
    }

    pub fn edit_licence(&mut self) {
        let known = known(self);
        let origin = known.origin.clone().unwrap_or_default();
        let folders = folders_above(self);
        let from = known.from.as_ref();
        let place = from.and_then(|from| folders.iter().position(|f| f == from));
        self.origin_view.licence = TextEdit::new(origin.licence);
        self.origin_view.source = TextEdit::new(origin.source);
        self.origin_view.editing = Some(Editing {
            of: self.selection.mark(),
            sell: origin.sell,
            folders,
            place: place.map_or(0, |i| i + 1),
            menu: None,
        });
    }

    /// whether there was an editor to close
    pub fn cancel_licence(&mut self) -> bool {
        let open = self.licence_editor().is_some();
        self.origin_view.editing = None;
        open
    }

    /// drops an editor whose selection is gone, so that it does not come back with it
    pub fn drop_stale_editor(&mut self) {
        if self.licence_editor().is_none() {
            self.origin_view.editing = None;
        }
    }

    pub fn save_licence(&mut self) {
        if self.licence_editor().is_none() {
            return;
        }
        let Some(editing) = self.origin_view.editing.take() else {
            return;
        };
        let mut paths = self.selection.paths();
        if editing.place > 0 {
            // before the files, which then lose any entry of their own
            paths.insert(0, editing.folders[editing.place - 1].clone());
        }
        let origin = Origin {
            source: self.origin_view.source.text.trim().to_owned(),
            licence: self.origin_view.licence.text.trim().to_owned(),
            sell: editing.sell,
        };
        self.set_origin(paths, origin);
    }

    fn set_origin(&mut self, paths: Vec<String>, origin: Origin) {
        match &self.indexer {
            Some(indexer) => indexer.set_origin(paths, origin),
            None => self.keep_records(|r| {
                paths.iter().for_each(|p| r.set_origin(p, origin.clone()));
            }),
        }
    }

    /// notes that files went to a place just now
    pub fn add_sent(&mut self, files: Vec<String>, to: &str) {
        let now = std::time::UNIX_EPOCH.elapsed();
        let now = now.map_or(0, |d| d.as_secs() as i64);
        match &self.indexer {
            Some(indexer) => indexer.add_sent(files, to, now),
            None => self.keep_records(|r| files.iter().for_each(|f| r.add_sent(f, to, now))),
        }
    }

    fn forget_sent(&mut self, to: &str) {
        let files = self.selection.paths();
        match &self.indexer {
            Some(indexer) => indexer.forget_sent(files, to),
            None => self.keep_records(|r| files.iter().for_each(|f| r.forget_sent(f, to))),
        }
    }

    // there is no index behind this window, as in the demo scenes
    fn keep_records(&mut self, change: impl FnOnce(&mut Records)) {
        let mut lists = Lists::clone(&self.lists);
        change(Arc::make_mut(&mut lists.records));
        self.apply(Update::Lists(Arc::new(lists)));
    }

    fn add_project(&mut self) {
        let name = self.origin_view.project.text.trim().to_owned();
        if !name.is_empty() && !self.selection.is_empty() {
            self.add_sent(self.selection.paths(), &name);
            self.origin_view.project.clear();
        }
    }

    /// picking the one that is on turns it off
    pub fn filter_by_origin(&mut self, filter: OriginFilter) {
        let on = self.origin_filter.as_ref() == Some(&filter);
        self.origin_filter = (!on).then_some(filter);
        self.close_origin_filter();
        self.query_changed();
    }

    fn close_origin_filter(&mut self) {
        self.origin_view.filter_open = false;
        self.origin_view.sent_open = false;
    }
}

fn line(words: String) -> El {
    text(words).w_full().wrap().wrap_anywhere()
}

fn quiet(words: String) -> El {
    line(words).font(theme::CAPTION).color(theme::text_dim())
}

// a button as wide as the panel, whose words may be long
fn wide(key: &str, label: String) -> El {
    button(key, &label).w_full().fill(theme::control()).child(
        text(label.clone())
            .shrink()
            .min_w(0.0)
            .truncate_middle()
            .help_when_truncated(label)
            .font(theme::LABEL)
            .color(theme::text()),
    )
}

fn holds(origin: Option<&Origin>) -> El {
    let words = match origin.map(|o| o.sell) {
        None => "These files differ",
        Some(Sell::Yes) => "You can sell work made with this",
        Some(Sell::Credit) => "You can sell work made with this if you credit the author",
        Some(Sell::No) => "Not for work you sell",
        Some(Sell::Unknown) => "Not known whether you can sell work made with this",
    };
    let color = match origin.map(|o| o.sell) {
        Some(Sell::No) => theme::danger(),
        _ => theme::text(),
    };
    line(words.to_owned()).font(theme::LABEL).color(color)
}

// only a web address can be opened, anything else is just words
fn source(source: &str) -> El {
    let web = source.starts_with("http://") || source.starts_with("https://");
    if !web {
        return value(source.to_owned());
    }
    let url = source.to_owned();
    col()
        .key("source-link")
        .role("link")
        .label(format!("Open {source}"))
        .help("Open in the browser")
        .w_full()
        .radius(theme::RADIUS)
        .hover_fill(theme::hover())
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .focus_ring(theme::MARK_W, theme::MARK_W, theme::focus())
        .child(value(source.to_owned()).color(theme::accent_hover()))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            if let Err(e) = tx.open_url(&url) {
                s.error = Some(format!("Could not open {url}: {e}"));
            }
        })
}

/// the "Licence" section of the details
pub fn licence(s: &State) -> El {
    let part = section("Licence");
    if let Some(editing) = s.licence_editor() {
        return editor(s, part, editing);
    }
    let known = known(s);
    let mut part = part.child(holds(known.origin.as_ref()));
    if let Some(origin) = &known.origin {
        if !origin.licence.is_empty() {
            part = part.child(fact("Licence", value(origin.licence.clone())));
        }
        if !origin.source.is_empty() {
            part = part.child(fact("Source", source(&origin.source)));
        }
    }
    if let Some(from) = &known.from {
        let words = format!("Set for the folder {}", folder_name(from));
        part = part.child(quiet(words));
    }
    let nothing = known.origin.as_ref().is_some_and(Origin::is_empty);
    if let Some(file) = s.selection.single().filter(|_| nothing)
        && let Some(hint) = s.related.hint(file, &s.lib)
    {
        part = found(part, hint, &file.path);
    }
    let set = if nothing {
        "Set licence"
    } else {
        "Change licence"
    };
    part.child(filled_button("set-licence", set).on_press(State::edit_licence))
}

// what was noticed beside the file, saved only when asked
fn found(part: El, hint: &Hint, path: &str) -> El {
    let said = [&hint.origin.licence, &hint.origin.source];
    let said: Vec<&str> = said
        .into_iter()
        .filter(|w| !w.is_empty())
        .map(String::as_str)
        .collect();
    let (label, path) = match &hint.folder {
        Some(folder) => (
            format!("Use for folder {}", folder_name(folder)),
            folder.clone(),
        ),
        None => ("Use for this file".to_owned(), path.to_owned()),
    };
    let origin = hint.origin.clone();
    let button = wide("use-hint", label)
        .on_press(move |s: &mut State| s.set_origin(vec![path.clone()], origin.clone()));
    part.child(quiet(format!("Found: {}", said.join(", "))))
        .child(button)
}

fn change(s: &mut State, change: impl FnOnce(&mut Editing)) {
    if let Some(editing) = &mut s.origin_view.editing {
        change(editing);
    }
}

fn field(
    key: &'static str,
    name: &str,
    hint: &str,
    edit: &TextEdit,
    get: fn(&mut State) -> &mut TextEdit,
) -> El {
    TextInput::new(edit)
        .label(name.to_owned())
        .placeholder(hint.to_owned())
        .width(None)
        .on_edit(get)
        .on_submit(|s: &mut State, _| s.save_licence())
        .on_key_preview(|s: &mut State, ev: &KeyEvent, _| {
            ev.key == Key::Escape && s.cancel_licence()
        })
        .build(&theme::kit())
        .key(key)
        .w_full()
}

fn caption(words: &str) -> El {
    quiet(words.to_owned())
}

// a button showing the choice, which opens the menu
fn picker(editing: &Editing, menu: &'static str, name: &str, shown: String) -> El {
    let label = format!("{name}: {shown}");
    let trigger = button(menu, &label)
        .w_full()
        .fill(theme::control())
        .child(
            text(shown.clone())
                .w(0.0)
                .grow(1.0)
                .truncate_middle()
                .help_when_truncated(shown)
                .font(theme::LABEL)
                .color(theme::text()),
        )
        .child(icon(&CHEVRON_DOWN, theme::ICON_SMALL).color(theme::text_dim()))
        .on_press(move |s: &mut State| change(s, |e| e.menu = Some(menu)));
    Menu::new(menu)
        .trigger(trigger)
        .open(editing.menu == Some(menu))
        .build_trigger(&theme::kit())
}

fn place_label(s: &State, editing: &Editing, place: usize) -> String {
    match (place, s.selection.len()) {
        (0, 1) => "This file".to_owned(),
        (0, n) => format!("These {} files", grouped(n)),
        (i, _) => format!("Folder {}", folder_name(&editing.folders[i - 1])),
    }
}

fn editor(s: &State, part: El, editing: &Editing) -> El {
    let typed = &s.origin_view.licence;
    let listed = LICENCES.iter().any(|(l, _)| *l == typed.text);
    let shown = if listed {
        typed.text.clone()
    } else {
        "Choose a licence".to_owned()
    };
    let mut sell = row()
        .key("sell")
        .role("radiogroup")
        .label("Sell work made with it")
        .w_full()
        .flex_wrap()
        .gap(theme::GAP_TIGHT);
    for (choice, words) in SELL {
        let on = editing.sell == choice;
        let name = format!("Sell: {words}");
        sell = sell.child(
            crate::toolbar::chip(name.clone(), &name, on)
                .role("radio")
                .child(text(words).font(theme::LABEL).color(if on {
                    theme::window()
                } else {
                    theme::text()
                }))
                .on_press(move |s: &mut State| change(s, |e| e.sell = choice)),
        );
    }
    let place = place_label(s, editing, editing.place);
    part.child(picker(editing, LICENCE_MENU, "Licence", shown))
        .child(field(
            "licence-text",
            "Licence name",
            "Any other licence",
            typed,
            |s| &mut s.origin_view.licence,
        ))
        .child(caption("Source"))
        .child(field(
            "licence-source",
            "Source",
            "Web address, shop or author",
            &s.origin_view.source,
            |s| &mut s.origin_view.source,
        ))
        .child(caption("Sell work made with it"))
        .child(sell)
        .child(caption("Use for"))
        .child(picker(editing, PLACE_MENU, "Use for", place))
        .child(
            row()
                .w_full()
                .gap(theme::GAP)
                .child(
                    filled_button("save-licence", "Save")
                        .grow(1.0)
                        .on_press(State::save_licence),
                )
                .child(
                    filled_button("cancel-licence", "Cancel")
                        .grow(1.0)
                        .on_press(|s: &mut State| {
                            s.cancel_licence();
                        }),
                ),
        )
}

fn menu(s: &State, editing: &Editing, id: &'static str) -> Menu {
    let mut menu = Menu::new(id)
        .label(if id == LICENCE_MENU {
            "Licence"
        } else {
            "Use for"
        })
        .placement(Placement::BottomStart)
        .min_width(theme::MENU_W)
        .open(true)
        .on_close(|s: &mut State| change(s, |e| e.menu = None));
    if id == LICENCE_MENU {
        for (i, (licence, sell)) in LICENCES.into_iter().enumerate() {
            let item = MenuItem::new(licence)
                .key(format!("licence-{i}"))
                .radio(s.origin_view.licence.text == licence)
                .on_select(move |s: &mut State| {
                    s.origin_view.licence = TextEdit::new(licence);
                    change(s, |e| {
                        e.sell = sell;
                        e.menu = None;
                    });
                });
            menu = menu.item(item);
        }
    } else {
        for place in 0..=editing.folders.len() {
            let item = MenuItem::new(place_label(s, editing, place))
                .key(format!("use-for-{place}"))
                .radio(editing.place == place)
                .on_select(move |s: &mut State| {
                    change(s, |e| {
                        e.place = place;
                        e.menu = None;
                    });
                });
            menu = menu.item(item);
        }
    }
    menu
}

/// the editor's open menu, which lies over the whole window
pub fn overlay(s: &State) -> Vec<El> {
    let mut layer = Vec::new();
    if s.details_shown()
        && let Some(editing) = s.licence_editor()
        && let Some(id) = editing.menu
    {
        menu(s, editing, id).build_overlay(&theme::kit(), &mut layer);
    }
    layer
}

/// the "Sent to" section of the details
pub fn sent(s: &State) -> El {
    let known = known(s);
    let all = s.origin_view.all == Some(s.selection.mark());
    let shown = if all { known.sent.len() } else { ROWS };
    let mut part = section("Sent to");
    for (to, at) in known.sent.iter().take(shown) {
        part = part.child(sent_row(to, *at));
    }
    if known.sent.len() > shown {
        let mark = s.selection.mark();
        let words = format!("Show all {}", known.sent.len());
        part = part.child(
            filled_button("show-all-sent", &words)
                .on_press(move |s: &mut State| s.origin_view.all = Some(mark)),
        );
    }
    let field = TextInput::new(&s.origin_view.project)
        .label("Add a project")
        .placeholder("Add a project")
        .width(None)
        .on_edit(|s: &mut State| &mut s.origin_view.project)
        .on_submit(|s: &mut State, _| s.add_project())
        .on_key_preview(|s: &mut State, ev: &KeyEvent, _| {
            let clear = ev.key == Key::Escape && !s.origin_view.project.text.is_empty();
            if clear {
                s.origin_view.project.clear();
            }
            clear
        })
        .build(&theme::kit())
        .key("add-project")
        .w_full();
    part.child(field)
}

fn sent_row(to: &str, at: i64) -> El {
    let name = to.to_owned();
    let date = date_label(at);
    let filter = OriginFilter::SentTo(name.clone());
    // a folder's whole path keeps its end
    let main = button(format!("sent-{to}"), &format!("Show files sent to {to}"))
        .w(0.0)
        .grow(1.0)
        .px(theme::GAP_TIGHT)
        .gap(theme::GAP)
        .help(format!("{to}, {date}"))
        .child(
            text(name.clone())
                .w(0.0)
                .grow(1.0)
                .truncate_middle()
                .font(theme::LABEL)
                .color(theme::text()),
        )
        // the day is enough here, the time is in the tooltip
        .child(
            text(date.split(',').next().unwrap_or_default().to_owned())
                .font(theme::CAPTION)
                .color(theme::text_dim()),
        )
        .on_press(move |s: &mut State| {
            if s.origin_filter.as_ref() != Some(&filter) {
                s.filter_by_origin(filter.clone());
            }
        });
    let remove = button(format!("forget-{to}"), &format!("Remove {to}"))
        .size(theme::BUTTON_H, theme::BUTTON_H)
        .px(0.0)
        .help("Remove")
        .child(icon(&CLOSE, theme::ICON_SMALL).color(theme::text_dim()))
        .on_press(move |s: &mut State| s.forget_sent(&name));
    row()
        .key(format!("sent-row-{to}"))
        .w_full()
        .shrink_by(0.0)
        .child(main)
        .child(remove)
}

pub fn filter_label(filter: &OriginFilter) -> String {
    match filter {
        OriginFilter::Sell(wanted) => {
            let found = FILTERS.iter().find(|(sell, _)| sell == wanted);
            found.map_or_else(String::new, |(_, words)| (*words).to_owned())
        }
        OriginFilter::SentTo(to) => format!("Sent to {to}"),
    }
}

/// the button beside the extension filter, and its menu in `layer` while it is open
pub fn filter(s: &State, kit: &Kit, layer: &mut Vec<El>) -> Option<El> {
    let records = &s.lists.records;
    if records.is_empty() && s.origin_filter.is_none() {
        return None;
    }
    let on = s.origin_filter.is_some();
    let label = s
        .origin_filter
        .as_ref()
        .map_or_else(|| "Licence".to_owned(), filter_label);
    let ink = if on { theme::window() } else { theme::text() };
    let name = if on {
        format!("Licence filter: {label}")
    } else {
        "Filter by licence".into()
    };
    let trigger = button("licence-filter", &name)
        .h(theme::CHIP_H)
        .px(theme::CHIP_PAD)
        .fill(if on { theme::text() } else { theme::control() })
        .hover_fill(if on { theme::text() } else { theme::hover() })
        .child(
            text(label.clone())
                .max_w(theme::TAG_CHIP_MAX_W)
                .truncate_middle()
                .help_when_truncated(label)
                .font(theme::LABEL)
                .color(ink),
        )
        .child(icon(&CHEVRON_DOWN, theme::ICON_SMALL).color(ink))
        .on_press(|s: &mut State| {
            if s.origin_view.filter_open {
                s.close_origin_filter();
            } else {
                s.origin_view.filter_open = true;
            }
        });
    let mut menu = Menu::new("licence-filter-menu")
        .label("Licence")
        .trigger(trigger)
        .min_width(theme::MENU_W)
        .open(s.origin_view.filter_open)
        .on_close(State::close_origin_filter);
    let item = |label: &str, filter: OriginFilter| {
        MenuItem::new(label)
            .radio(s.origin_filter.as_ref() == Some(&filter))
            .on_select(move |s: &mut State| s.filter_by_origin(filter.clone()))
    };
    // the targets take a walk over all the records
    if s.origin_view.filter_open {
        for (sell, words) in FILTERS {
            menu = menu.item(item(words, OriginFilter::Sell(sell)));
        }
        let targets: Vec<MenuEntry> = records
            .targets()
            .into_iter()
            .map(|to| MenuEntry::item(item(to, OriginFilter::SentTo(to.to_owned()))))
            .collect();
        if !targets.is_empty() {
            menu = menu.separator().item(
                MenuItem::new("Sent to")
                    .key("filter-sent")
                    .submenu(targets, s.origin_view.sent_open)
                    .on_submenu(|s: &mut State, open| s.origin_view.sent_open = open),
            );
        }
    }
    Some(menu.build(kit, layer))
}
