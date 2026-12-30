//! the command menu: everything the window can do, found by typing

use std::borrow::Cow;
use std::rc::Rc;

use rune::{
    Color, El, GrowthSpec, Key, KeyEvent, ScrollSpec, TextEdit, Tx, col, el, row, spacer, text,
};
use rune_kit::{Kit, ScrollBar, TextInput};
use yoink::marks::{Give, Label};
use yoink::origins::OriginFilter;
use yoink::thumbs::has_maker;

use crate::about::Page;
use crate::browse::SORTS;
use crate::exporting::{self, Target};
use crate::git::Change;
use crate::marking::stars_name;
use crate::origin_view::{FILTERS, filter_label};
use crate::scrollbar::kit_style;
use crate::sources::{self, root_name};
use crate::state::{CHIPS, Place, State};
use crate::team_view;
use crate::theme::{self, HIGHLIGHTS};
use crate::toolbar::chip_there;
use crate::widgets::{hline, note};
use crate::{compare, details, preview};

type Run = Rc<dyn Fn(&mut State, &mut Tx)>;

#[derive(Clone)]
pub struct Command {
    pub name: String,
    /// the shortcut, if it has one
    pub keys: &'static str,
    pub run: Run,
}

#[derive(Default)]
pub struct Commands {
    pub open: bool,
    query: TextEdit,
    // what could be done when the menu opened
    list: Vec<Command>,
    // those matching, best first
    shown: Vec<usize>,
    picked: usize,
    version: u64,
}

// one line per command, so that adding one is adding a line
#[derive(Default)]
struct List(Vec<Command>);

impl List {
    fn add(
        &mut self,
        name: impl Into<String>,
        keys: &'static str,
        run: impl Fn(&mut State, &mut Tx) + 'static,
    ) {
        self.0.push(Command {
            name: name.into(),
            keys,
            run: Rc::new(run),
        });
    }
}

/// what can be done now. only the selection is ever walked, never the library
pub fn all(s: &State) -> Vec<Command> {
    let mut list = List::default();
    tabs(s, &mut list);
    search(s, &mut list);
    go(s, &mut list);
    view(s, &mut list);
    selected(s, &mut list);
    library(s, &mut list);
    tools(s, &mut list);
    list.0
}

fn tabs(s: &State, list: &mut List) {
    list.add("New tab", "Ctrl+T", State::new_tab);
    list.add("Duplicate tab", "", |s, _| s.duplicate_tab());
    if s.tabs.len() > 1 {
        list.add("Close tab", "Ctrl+W", |s, _| s.close_tab(s.tabs.active()));
        list.add("Close other tabs", "", |s, _| s.close_other_tabs());
        list.add("Next tab", "Ctrl+Tab", |s, _| s.step_tab(1));
        list.add("Previous tab", "Ctrl+Shift+Tab", |s, _| s.step_tab(-1));
    }
    if s.tabs.can_reopen() {
        list.add("Reopen closed tab", "Ctrl+Shift+T", |s, _| s.reopen_tab());
    }
}

fn search(s: &State, list: &mut List) {
    list.add("Search files", "Ctrl+F", |_, tx| tx.focus("search", true));
    let by_look = if matches!(s.looking.mode, crate::looking::Mode::Words) {
        "Turn off search by look"
    } else {
        "Search by look"
    };
    list.add(by_look, "", |s, _| s.toggle_look());
    if !s.query.text.is_empty() {
        list.add("Clear search", "", |s, _| s.clear_query());
    }
    if !matches!(s.place, Place::Collection(_)) && !s.look_showing() {
        list.add("Save search", "", |s, _| s.save_search());
    }
    if s.filtered() || s.git_filter.is_some() || s.similar_to().is_some() {
        list.add("Clear filters", "", |s, _| s.clear_chips());
    }
    list.add("Filter by extension", "", |s, _| {
        s.views.extensions.open = true
    });
    for (i, (label, _)) in CHIPS.iter().enumerate() {
        if chip_there(s, i) {
            let verb = if s.chips[i] {
                "Remove type filter"
            } else {
                "Filter by type"
            };
            list.add(format!("{verb}: {label}"), "", move |s, _| s.toggle_chip(i));
        }
    }
    if !s.git.repos.is_empty() {
        for (change, label) in [
            (Change::Modified, "Changed"),
            (Change::New, "New"),
            (Change::Conflicted, "Conflicted"),
        ] {
            let name = if s.git_filter == Some(change) {
                format!("Clear git filter: {label}")
            } else {
                format!("Filter by git: {label}")
            };
            list.add(name, "", move |s, _| s.toggle_git_filter(change));
        }
    }
    for tag in &s.lists.tags {
        let name = tag.name.clone();
        let verb = if s.tagged.contains(&name) {
            "Remove tag filter"
        } else {
            "Filter by tag"
        };
        list.add(format!("{verb}: {name}"), "", move |s, _| {
            s.toggle_tag(&name)
        });
    }
    mark_filters(s, list);
    licence_filters(s, list);
}

// as in the toolbar's menu, which is there once anything is known
fn licence_filters(s: &State, list: &mut List) {
    let records = &s.lists.records;
    if records.is_empty() && s.origin_filter.is_none() {
        return;
    }
    let sells = FILTERS.iter().map(|(sell, _)| OriginFilter::Sell(*sell));
    let targets = records.targets().into_iter().map(str::to_owned);
    for filter in sells.chain(targets.map(OriginFilter::SentTo)) {
        let verb = if s.origin_filter.as_ref() == Some(&filter) {
            "Remove licence filter"
        } else {
            "Filter by licence"
        };
        list.add(
            format!("{verb}: {}", filter_label(&filter)),
            "",
            move |s, _| s.filter_by_origin(filter.clone()),
        );
    }
}

// the same star or label again takes its filter off
fn mark_filters(s: &State, list: &mut List) {
    for n in 1..=5 {
        if s.stars == n {
            list.add("Remove rating filter", "", move |s, _| s.filter_stars(n));
        } else if s.used.stars {
            let name = format!("Filter by rating: {} or more", stars_name(n));
            list.add(name, "", move |s, _| s.filter_stars(n));
        }
    }
    for label in Label::ALL {
        let verb = if s.labels.contains(&label) {
            "Remove label filter"
        } else if s.used.labels[label as usize] {
            "Filter by label"
        } else {
            continue;
        };
        list.add(format!("{verb}: {}", label.name()), "", move |s, _| {
            s.filter_label(label)
        });
    }
}

fn go(s: &State, list: &mut List) {
    if s.at > 0 {
        list.add("Back", "", |s, _| s.travel(-1));
    }
    if s.at + 1 < s.history.len() {
        list.add("Forward", "", |s, _| s.travel(1));
    }
    if s.place != Place::All {
        list.add("Up", "", |s, _| s.up());
        list.add("All files", "", |s, _| s.set_place(Place::All));
    }
    let indexed = |f: &&String| s.lib.dirs.binary_search(f).is_ok();
    let favourites: Vec<String> = s.lists.favourites.iter().filter(indexed).cloned().collect();
    for (kind, folders) in [("Source", &s.lib.roots), ("Favourite", &favourites)] {
        for folder in folders {
            let place = Place::Folder(folder.clone());
            if s.place != place {
                // told apart from namesakes, as sources are in the tree
                let name = format!("{kind}: {}", root_name(folder, folders));
                list.add(name, "", move |s, _| s.set_place(place.clone()));
            }
        }
    }
    for c in &s.lists.collections {
        let place = Place::Collection(c.id);
        if s.place != place {
            list.add(format!("Collection: {}", c.name), "", move |s, _| {
                s.set_place(place.clone())
            });
        }
    }
}

fn view(s: &State, list: &mut List) {
    let grid = !s.settings.list;
    let (name, to_list) = if grid {
        ("List view", true)
    } else {
        ("Grid view", false)
    };
    list.add(name, "", move |s, tx| s.set_list(to_list, tx));
    if grid {
        for (i, name) in ["Small tiles", "Medium tiles", "Large tiles"]
            .into_iter()
            .enumerate()
        {
            if s.tile != i {
                list.add(name, "", move |s, _| s.tile = i);
            }
        }
    }
    for &(by, label) in SORTS {
        list.add(format!("Sort by {label}"), "", move |s, _| s.sort_by(by));
    }
    let descending = !s.sort().descending;
    let name = if descending {
        "Sort descending"
    } else {
        "Sort ascending"
    };
    list.add(name, "", move |s, _| {
        let by = s.sort().by;
        s.set_sort(yoink::library::Sort { by, descending });
    });
    let stacks = if s.settings.stacks_off {
        "Turn stacks on"
    } else {
        "Turn stacks off"
    };
    list.add(stacks, "", |s, _| s.toggle_stacking());
    let code = if s.show_code {
        "Hide code files"
    } else {
        "Show code files"
    };
    list.add(code, "", |s, _| s.toggle_code());
    let details = if s.details_shown() {
        "Hide details panel"
    } else {
        "Show details panel"
    };
    list.add(details, "Ctrl+I", |s, _| s.toggle_details());
    for highlight in HIGHLIGHTS {
        if highlight != s.settings.highlight {
            list.add(highlight.label(), "", move |s, _| {
                s.set_highlight(highlight)
            });
        }
    }
}

// what is done with the selected files
fn selected(s: &State, list: &mut List) {
    if !s.hits.is_empty() && s.selection.len() < s.hits.len() {
        list.add("Select all", "Ctrl+A", |s, _| s.select_all());
    }
    let single = s.selection.single();
    let cursor = s.cursor.as_ref();
    let under = cursor.and_then(|path| s.hits.iter().find(|f| &f.path == path));
    if let Some(file) = single.or(under) {
        // not through the space key's way, which leaves text fields alone
        let file = file.clone();
        list.add("Open preview", "Space", move |s, _| {
            preview::open(s, file.clone());
        });
    }
    if s.selection.is_empty() {
        return;
    }
    list.add("Clear selection", "Esc", |s, _| {
        s.selection.clear();
        s.adding = false;
    });
    if compare::offered(s).is_some() {
        list.add("Compare", "", |s, _| s.open_compare());
    }
    if let Some(file) = single {
        if s.holds_files(&file.path) {
            let zip = Place::Folder(file.path.clone());
            let name = format!("Look inside {}", yoink::packed::format(&file.path));
            list.add(name, "Enter", move |s, _| s.set_place(zip.clone()));
        }
        if has_maker(&file.path) {
            let file = file.clone();
            list.add("Find similar", "", move |s, _| s.find_similar(file.clone()));
        }
        if s.browse.stacks.get(file).is_some() {
            let name = if s.in_open_stack(file) {
                "Close stack"
            } else {
                "Open stack"
            };
            let file = file.clone();
            list.add(name, "", move |s, _| s.toggle_stack(&file));
        }
        if !file.missing {
            list.add("Show in Explorer", "Enter", State::reveal_selected);
            let file = file.clone();
            list.add("Show in its folder", "", move |s, _| {
                s.show_in_folder(&file)
            });
        }
    }
    if s.selected_stacks().next().is_some() {
        list.add("Select whole stack", "", |s, _| s.select_whole_stacks());
    }
    if !s.selection.every(|f| f.missing) {
        let name = if single.is_some() {
            "Copy path"
        } else {
            "Copy paths"
        };
        list.add(name, "", State::copy_paths);
        export(s, list);
    }
    marks(list);
    list.add("Set licence", "", |s, tx| {
        s.details_open = Some(true);
        s.edit_licence();
        tx.focus("licence-text", true);
    });
    let pointer = match single {
        Some(file) => s.pointer(file).is_some(),
        None => details::any_pointer(s),
    };
    if pointer && !s.git.downloading() {
        list.add("Download Git LFS files", "", |s, _| s.download_selected());
    }
    for c in &s.lists.collections {
        let id = c.id;
        if s.place != Place::Collection(id) {
            list.add(format!("Add to collection: {}", c.name), "", move |s, _| {
                s.add_selection_to(id)
            });
        }
    }
    list.add("New collection from selection", "", |s, _| {
        s.collapsed[2] = false;
        s.new_collection(s.selection.paths());
    });
    if let Place::Collection(id) = s.place
        && s.collection(id).is_some_and(|c| c.query.is_none())
    {
        list.add("Remove from this collection", "", move |s, _| {
            s.remove_selection_from(id)
        });
    }
}

fn marks(list: &mut List) {
    let mut give = |name: String, keys, give| {
        list.add(name, keys, move |s, _| {
            s.give_mark(give, s.selection.paths())
        });
    };
    let keys = ["Ctrl+1", "Ctrl+2", "Ctrl+3", "Ctrl+4", "Ctrl+5"];
    for (n, keys) in (1..).zip(keys) {
        give(format!("Rate {}", stars_name(n)), keys, Give::Stars(n));
    }
    give("No rating".into(), "Ctrl+0", Give::Stars(0));
    // purple has no key
    let keys = ["Ctrl+6", "Ctrl+7", "Ctrl+8", "Ctrl+9", ""];
    for (label, keys) in Label::ALL.into_iter().zip(keys) {
        give(
            format!("Label {}", label.name()),
            keys,
            Give::Label(Some(label)),
        );
    }
    give("No label".into(), "", Give::Label(None));
}

fn export(s: &State, list: &mut List) {
    list.add("Export", "Ctrl+E", State::export_last);
    let (presets, targets) = exporting::targets(s);
    let folder = ("Folder...".to_owned(), String::new(), Target::Folder);
    for (name, _, target) in presets.into_iter().chain(targets).chain([folder]) {
        list.add(format!("Export to {name}"), "", move |s, tx| {
            s.export_to(target.clone(), tx)
        });
    }
    let materials = s.selected_materials().len();
    if materials > 0 {
        let what = if materials == 1 {
            "material"
        } else {
            "materials"
        };
        let blender = (!s.exporting.blenders.is_empty()).then_some(Target::Blender);
        let unreal = ("Unreal", Target::Unreal);
        let blender = blender.map(|target| ("Blender", target));
        for (to, target) in blender.into_iter().chain([unreal]) {
            let name = format!("Send {what} to {to}");
            list.add(name, "", move |s, _| {
                let materials = s.selected_materials().to_vec();
                s.send_materials(target.clone(), materials);
            });
        }
    }
}

fn library(s: &State, list: &mut List) {
    list.add("Add folder", "", |_, tx| sources::pick_folders(tx));
    if let Place::Folder(folder) = &s.place {
        let name = if s.is_favourite(folder) {
            "Remove from Favourites"
        } else {
            "Add to Favourites"
        };
        let starred = folder.clone();
        list.add(name, "", move |s, _| s.toggle_favourite(&starred));
        if s.lib.roots.contains(folder) {
            let (label, act) = team_view::action(s, folder);
            let root = folder.clone();
            list.add(label, "", move |s, _| act(s, &root));
            let root = folder.clone();
            list.add("Rescan this source", "", move |s, _| s.rescan_folder(&root));
            let root = folder.clone();
            list.add("Remove from Yoink (keeps files)", "", move |s, _| {
                s.ask_remove(&root)
            });
        }
        let folder = folder.clone();
        list.add("Show this folder in Explorer", "", move |s, tx| {
            s.show_folder(&folder, tx)
        });
    }
    list.add("New collection", "", |s, _| {
        s.collapsed[2] = false;
        s.new_collection(Vec::new());
    });
    if let Place::Collection(id) = s.place
        && s.collection(id).is_some()
    {
        list.add("Rename this collection", "", move |s, _| {
            s.collapsed[2] = false;
            s.start_rename(id);
        });
        list.add("Delete this collection", "", move |s, _| {
            // a teammate may have deleted it while the menu was open
            s.confirm_delete = s.collection(id).map(|c| c.id);
        });
        if s.collection(id).is_some_and(|c| team_view::can_share(s, c)) {
            list.add("Share this collection with team", "", move |s, _| {
                team_view::share_collection(s, id)
            });
        }
    }
    if s.undo.any() {
        list.add("Undo", "Ctrl+Z", |s, _| s.take_back());
    }
}

fn tools(s: &State, list: &mut List) {
    list.add("Find duplicates", "", |s, _| s.open_duplicates());
    list.add("Check models", "", |s, _| s.open_health());
    list.add("Downloads inbox", "", |s, _| s.open_inbox());
    if !s.lists.queued.is_empty() {
        list.add("Queued for deletion", "", |s, _| s.open_queued());
    }
    list.add("Quick search", "", |s, _| s.open_quick());
    let thumbnails = if s.background.paused() {
        "Resume thumbnails"
    } else {
        "Pause thumbnails"
    };
    if s.thumbs.is_some() {
        list.add(thumbnails, "", |s, _| s.toggle_pause());
    }
    list.add("Add program to export to", "", |_, tx| {
        exporting::pick_program(tx)
    });
    list.add("New export preset", "", |s, _| s.edit_preset(None));
    list.add("Settings", "", |s, _| s.open_tag_settings());
    list.add("About Yoink", "", |s, _| s.about = Some(Page::About));
    list.add("Take the tour", "", |s, _| s.start_tour());
    // what it found is said in the About panel
    list.add("Check for updates", "", |s, _| {
        s.about = Some(Page::About);
        s.check_now();
    });
    if s.update.ready() {
        list.add("Update and restart", "", |s, _| s.start_download());
    }
    if s.data_dir.is_some() {
        list.add("Open data folder", "", State::open_data_folder);
    }
    list.add("Quit Yoink", "", State::quit);
}

/// the commands with every typed word in their name: those starting with the text
/// first, then those with words starting with the typed ones
pub fn matching(list: &[Command], typed: &str) -> Vec<usize> {
    let typed = typed.trim().to_lowercase();
    let words: Vec<&str> = typed.split_whitespace().collect();
    let mut found: Vec<(u8, usize)> = list
        .iter()
        .enumerate()
        .filter_map(|(i, command)| {
            let name = command.name.to_lowercase();
            if !words.iter().all(|w| name.contains(w)) {
                return None;
            }
            let starts = |w: &&str| {
                let mut parts = name.split(|c: char| c.is_whitespace() || c == ':');
                parts.any(|p| p.starts_with(*w))
            };
            let rank = if name.starts_with(&typed) {
                0
            } else if words.iter().all(starts) {
                1
            } else {
                2
            };
            Some((rank, i))
        })
        .collect();
    found.sort_unstable();
    found.into_iter().map(|(_, i)| i).collect()
}

impl State {
    pub fn open_commands(&mut self) {
        // nothing is left open behind it
        self.browse.sort_open = false;
        self.views.extensions.open = false;
        self.exporting.menu = false;
        self.sources.menu = None;
        self.commands = Commands {
            open: true,
            list: all(self),
            ..Commands::default()
        };
        self.match_commands();
    }

    pub fn close_commands(&mut self) {
        self.commands = Commands::default();
    }

    fn match_commands(&mut self) {
        let c = &mut self.commands;
        c.shown = matching(&c.list, &c.query.text);
        c.picked = 0;
        c.version += 1;
    }

    // the menu goes first, so that what the command opens or focuses is not behind it
    fn run_command(&mut self, row: usize, tx: &mut Tx) {
        let Some(&at) = self.commands.shown.get(row) else {
            return;
        };
        let run = self.commands.list[at].run.clone();
        self.close_commands();
        tx.instant();
        run(self, tx);
    }

    fn command_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        let c = &self.commands;
        let last = c.shown.len().saturating_sub(1);
        let page = (theme::COMMANDS_LIST_H / theme::ROW_H) as usize;
        // with text typed, home and end move the caret
        let empty = c.query.text.is_empty();
        let to = match ev.key {
            Key::Up => c.picked.checked_sub(1).unwrap_or(last),
            Key::Down if c.picked < last => c.picked + 1,
            Key::Down => 0,
            Key::PageUp => c.picked.saturating_sub(page),
            Key::PageDown => (c.picked + page).min(last),
            Key::Home if empty => 0,
            Key::End if empty => last,
            Key::Enter => {
                self.run_command(c.picked, tx);
                return true;
            }
            _ => return false,
        };
        self.commands.picked = to;
        if let Some(&at) = self.commands.shown.get(to) {
            tx.scroll_into_view(row_key(at));
        }
        true
    }
}

fn row_key(at: usize) -> String {
    format!("command-{at}")
}

pub fn overlay(s: &State, kit: &Kit) -> Option<El> {
    if !s.commands.open {
        return None;
    }
    let find = TextInput::new(&s.commands.query)
        .placeholder("Type a command")
        .label("Command")
        .width(None)
        .on_edit(|s: &mut State| &mut s.commands.query)
        .on_change(|s: &mut State, tx| {
            s.match_commands();
            tx.scroll_to_instant("command-rows", 0.0, 0.0);
        })
        .build(kit)
        .key("command-field")
        .h(theme::SEARCH_H)
        .on_mount(|_: &mut State, tx: &mut Tx| tx.focus("command-field", false));
    let panel = col()
        .key("commands")
        .role("dialog")
        .label("Commands")
        .modal(true, State::close_commands)
        .w(theme::COMMANDS_W)
        .padding(theme::GAP)
        .gap(theme::GAP)
        .radius(theme::RADIUS_TILE)
        .fill(theme::panel())
        .border(theme::LINE_W, theme::line_strong())
        .on_key_preview(State::command_key)
        .child(find)
        .child(hline())
        .child(rows(s, kit));
    Some(
        col()
            .key("commands-scrim")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(theme::scrim())
            .pt(theme::COMMANDS_TOP)
            .child(row().w_full().child(spacer()).child(panel).child(spacer())),
    )
}

fn rows(s: &State, kit: &Kit) -> El {
    let count = s.commands.shown.len();
    if count == 0 {
        return col()
            .w_full()
            .h(theme::COMMANDS_LIST_H)
            .child(note("No command matches".into(), ""));
    }
    let rows = col()
        .key("command-list")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows(
            count,
            theme::ROW_H,
            |s: &State, i| Cow::Owned(row_key(s.commands.shown[i])),
            command_row,
        )
        .virtual_rows_version(s.commands.version);
    col()
        .key("command-rows")
        .w_full()
        .h(theme::COMMANDS_LIST_H)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(rows)
        .scroll_bar_styled(kit_style(kit))
}

fn command_row(s: &State, i: usize) -> El {
    let command = &s.commands.list[s.commands.shown[i]];
    let on = i == s.commands.picked;
    let fill = if on {
        theme::selected()
    } else {
        Color::TRANSPARENT
    };
    let mut line = row()
        .w_full()
        .h(theme::ROW_H)
        .px(theme::GAP)
        .gap(theme::GAP)
        .center_y()
        .radius(theme::RADIUS)
        .fill(fill)
        .hover_fill(if on { fill } else { theme::hover() })
        .role("option")
        .label(command.name.clone())
        .a11y_selected(on)
        .child(
            text(command.name.clone())
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .truncate_middle()
                .font(theme::LABEL)
                .color(theme::text()),
        )
        .child(
            text(command.keys)
                .shrink_by(0.0)
                // room for the scroll bar
                .pr(theme::GAP)
                .font(theme::CAPTION)
                .color(theme::text_dim()),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| s.run_command(i, tx));
    if on {
        line = line.child(
            el().pin(Some(0.0), Some(0.0), None, Some(0.0))
                .w(theme::MARK_W)
                .fill(theme::accent())
                .a11y_hidden(),
        );
    }
    line
}

/// the demo library with the menu open over a selection
pub fn scene(s: &mut State) {
    crate::demo::demo(s);
    crate::demo::pick(s, 1);
    s.open_commands();
}
