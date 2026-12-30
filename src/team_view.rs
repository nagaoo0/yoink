//! sharing a library folder: its menu entry, the dialog, and what the window shows of a team

use std::collections::HashSet;
use std::path::Path;

use rune::{El, Icon, TextEdit, Tx, col, icon, row, spacer, text};
use rune_kit::{Kit, TextInput};
use serde::Deserialize;
use yoink::indexer::{Collection, Lists};
use yoink::team::{State as Share, TeamFolder};

use crate::format::date_label;
use crate::preview;
use crate::state::{State, folder_name};
use crate::theme;
use crate::widgets::filled_button;

static PEOPLE: Icon = Icon {
    name: "yoink-people",
    view: 14.0,
    body: r#"<path d="M5 2a2.5 2.5 0 110 5 2.5 2.5 0 010-5zM0.5 12c0-5 9-5 9 0zM10 3a2 2 0 110 4 2 2 0 010-4zM10.5 8.3c2 0 3 1.4 3 3.7h-2.8c0-1.5-.4-2.7-1.2-3.5z" fill="currentColor"/>"#,
};

/// what the window reads of team.json, which the indexer writes
#[derive(Default, Deserialize)]
#[serde(default)]
struct Saved {
    name: String,
    declined: Vec<String>,
}

#[derive(Default)]
pub struct TeamView {
    /// what the others call you, as last typed
    pub name: String,
    pub dialog: Option<Ask>,
    /// folders said no to, which can still be joined from their menu
    declined: Vec<String>,
    /// offers the dialog has opened for
    asked: HashSet<String>,
}

pub struct Ask {
    root: String,
    pub name: TextEdit,
    pub join: bool,
}

impl TeamView {
    pub fn load(data_dir: &Path) -> TeamView {
        let saved: Saved = yoink::jsonfile::load(&data_dir.join("team.json"));
        TeamView {
            name: saved.name,
            declined: saved.declined,
            ..TeamView::default()
        }
    }
}

fn folder<'a>(lists: &'a Lists, path: &str) -> Option<&'a TeamFolder> {
    lists.team.iter().find(|f| f.path == path)
}

/// whether this PC shares the folder
pub fn joined(lists: &Lists, path: &str) -> bool {
    folder(lists, path).is_some_and(|f| f.state != Share::Offered)
}

/// what the menu of a source folder says about the team, and does
pub fn action(s: &State, root: &str) -> (&'static str, fn(&mut State, &str)) {
    if joined(&s.lists, root) {
        ("Stop sharing", State::stop_sharing)
    } else if folder(&s.lists, root).is_some() || s.team.declined.iter().any(|d| d == root) {
        ("Join team", |s, root| s.ask_team(root, true))
    } else {
        ("Share with team", |s, root| s.ask_team(root, false))
    }
}

impl State {
    pub fn ask_team(&mut self, root: &str, join: bool) {
        let name = if self.team.name.is_empty() {
            std::env::var("USERNAME").unwrap_or_default()
        } else {
            self.team.name.clone()
        };
        self.team.dialog = Some(Ask {
            root: root.to_owned(),
            name: TextEdit::new(name),
            join,
        });
    }

    pub fn confirm_team(&mut self) {
        let Some(ask) = &self.team.dialog else { return };
        let name = ask.name.text.trim().to_owned();
        if name.is_empty() {
            return;
        }
        let root = ask.root.clone();
        if let Some(indexer) = &self.indexer {
            indexer.share_folder(&root, &name);
        }
        self.team.declined.retain(|d| *d != root);
        self.team.name = name;
        self.team.dialog = None;
    }

    /// saying no to joining is remembered
    pub fn cancel_team(&mut self) {
        let Some(ask) = self.team.dialog.take() else {
            return;
        };
        if ask.join {
            if let Some(indexer) = &self.indexer {
                indexer.decline_team(&ask.root);
            }
            self.team.declined.push(ask.root);
        }
    }

    /// also says no to it, or the join dialog would open for what was just left
    fn stop_sharing(&mut self, root: &str) {
        if let Some(indexer) = &self.indexer {
            indexer.leave_team(root);
            indexer.decline_team(root);
            self.team.declined.push(root.to_owned());
        }
    }

    /// opens the join dialog for a folder newly offered, once nothing else is up
    pub fn poll_team(&mut self) -> bool {
        let busy = !self.loaded
            || self.tour.due
            || self.tour.step.is_some()
            || self.intro.on()
            || self.sources.menu.is_some()
            || self.exporting.menu
            || self.rename.is_some()
            || preview::is_open(self)
            || crate::ui::dialog_open(self);
        if busy {
            return false;
        }
        let new = |f: &&TeamFolder| f.state == Share::Offered && !self.team.asked.contains(&f.path);
        let Some(root) = self.lists.team.iter().find(new).map(|f| f.path.clone()) else {
            return false;
        };
        self.team.asked.insert(root.clone());
        self.ask_team(&root, true);
        true
    }

    /// a teammate may have deleted a collection that something here still points at
    pub(crate) fn drop_gone_collections(&mut self, new: &Lists) {
        let there = |id| new.collections.iter().any(|c| c.id == id);
        let ids = self.lists.collections.iter().map(|c| c.id);
        for id in ids.filter(|&id| !there(id)).collect::<Vec<_>>() {
            self.forget_collection(id);
            if self.confirm_delete == Some(id) {
                self.confirm_delete = None;
            }
        }
    }
}

pub fn can_share(s: &State, c: &Collection) -> bool {
    let writable = |f: &TeamFolder| matches!(f.state, Share::On | Share::Offline);
    !c.shared && c.query.is_none() && s.lists.team.iter().any(writable)
}

pub fn share_collection(s: &mut State, id: i64) {
    if let Some(indexer) = &s.indexer {
        indexer.share_collection(id);
    }
}

pub fn mark(help: String) -> El {
    icon(&PEOPLE, theme::ICON_SMALL)
        .color(theme::text_dim())
        .key("team-mark")
        .label(help.clone())
        .help(help)
}

/// "Ana", "Ana and Ben", "Ana, Ben and Cy"
fn listed(names: &[&str]) -> String {
    match names {
        [rest @ .., last] if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => names.concat(),
    }
}

/// what the icon of a shared folder says, if this PC shares it
pub fn status(lists: &Lists, me: &str, path: &str) -> Option<String> {
    let folder = folder(lists, path)?;
    Some(match folder.state {
        Share::Offered => return None,
        Share::ViewOnly => "View only: you can't write to this folder".into(),
        Share::Offline => "Shared, not reachable now. Your changes are sent later".into(),
        Share::On => {
            let others = folder.people.iter().map(String::as_str);
            let others: Vec<&str> = others.filter(|&p| p != me).collect();
            if others.is_empty() {
                "Shared, nobody has joined yet".into()
            } else {
                format!("Shared with {}", listed(&others))
            }
        }
    })
}

fn day(time: i64, now: i64) -> String {
    let date = |t| {
        date_label(t)
            .split(',')
            .next()
            .unwrap_or_default()
            .to_owned()
    };
    let of = date(time);
    if of == date(now) {
        "today".into()
    } else if of == date(now - 86_400) {
        "yesterday".into()
    } else {
        of
    }
}

/// who last changed a file of a shared folder, for the details
pub fn changed(s: &State, path: &str) -> Option<El> {
    let (at, name) = s.lists.changed_by(path)?;
    // 1 is what was there before anyone shared it
    if at <= 1 || name.is_empty() {
        return None;
    }
    let who = if name == s.team.name { "you" } else { name };
    let now = std::time::UNIX_EPOCH.elapsed().unwrap_or_default();
    let when = day(at as i64 / 1000, now.as_secs() as i64);
    let line = text(format!("Last changed by {who}, {when}"))
        .key("changed-by")
        .w_full()
        .wrap()
        .font(theme::CAPTION)
        .color(theme::text_dim());
    Some(line)
}

pub fn dialog(s: &State, kit: &Kit) -> Option<El> {
    let ask = s.team.dialog.as_ref()?;
    let folder = folder_name(&ask.root);
    let (label, title, note, no, yes) = if ask.join {
        (
            "Join team",
            format!("Join the team in \"{folder}\"?"),
            "Someone already shares tags, links, ratings and licences here. Yours are added to theirs.",
            "Not now",
            "Join",
        )
    } else {
        (
            "Share with team",
            format!("Share \"{folder}\" with your team?"),
            "Tags, links, ratings and licences on its files become the same for everyone who joins. Anyone who can write to this folder can change them. Yoink adds a small hidden folder to it, your files stay as they are.",
            "Cancel",
            "Share",
        )
    };
    let words = |words: &str| {
        text(words.to_owned())
            .w_full()
            .wrap()
            .font(theme::BODY)
            .color(theme::text_dim())
    };
    let name = TextInput::new(&ask.name)
        .label("Your name")
        .width(None)
        .on_edit_opt(|s: &mut State| s.team.dialog.as_mut().map(|a| &mut a.name))
        .on_submit(|s: &mut State, _| s.confirm_team())
        .build(kit)
        .key("team-name");
    let dialog = col()
        .key("dialog")
        .role("dialog")
        .label(label)
        .modal(true, State::cancel_team)
        .w(theme::DIALOG_W)
        .padding(theme::GAP_WIDE)
        .gap(theme::GAP_WIDE)
        .radius(theme::RADIUS_TILE)
        .fill(theme::panel())
        .border(theme::LINE_W, theme::line())
        .child(
            text(title)
                .w_full()
                .font(theme::TITLE)
                .color(theme::text())
                .truncate_middle(),
        )
        .child(words(note))
        .child(
            col()
                .w_full()
                .gap(theme::GAP_TIGHT)
                .child(words("Your name"))
                .child(name),
        )
        .child(
            row()
                .gap(theme::GAP)
                .child(spacer())
                .child(
                    filled_button("cancel-team", no)
                        .on_press(|s: &mut State, _: &mut Tx| s.cancel_team()),
                )
                .child(
                    filled_button("confirm-team", yes)
                        .disabled(ask.name.text.trim().is_empty())
                        .on_press(State::confirm_team),
                ),
        );
    Some(
        col()
            .key("scrim")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(theme::scrim())
            .center()
            .child(dialog),
    )
}

pub fn share_scene(s: &mut State) {
    scene(s, false);
}

pub fn join_scene(s: &mut State) {
    scene(s, true);
}

fn scene(s: &mut State, join: bool) {
    crate::demo_sources::sources(s);
    s.team.name = "Mia".into();
    s.ask_team(r"D:\Work\Textures", join);
}
