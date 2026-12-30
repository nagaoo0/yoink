//! taking back the last changes made in the window to tags, collections, ratings and labels

use rune::{El, text};
use yoink::indexer::Indexer;
use yoink::marks::Give;

use crate::format::grouped;
use crate::state::State;
use crate::theme;

const KEPT: usize = 20;

pub enum Target {
    Tag(String),
    Collection(i64),
}

// both hold only the files the change made a difference to
enum Change {
    Files {
        target: Target,
        added: bool,
        files: Vec<String>,
    },
    /// what they had before a rating or a label, by value
    Marks(Vec<(Give, Vec<String>)>),
}

#[derive(Default)]
pub struct Undo {
    changes: Vec<Change>,
    /// what was last taken back, for the status bar
    pub said: Option<String>,
}

fn send(indexer: &Indexer, target: &Target, add: bool, files: Vec<String>) {
    match (target, add) {
        (Target::Tag(name), true) => indexer.tag(name, files),
        (Target::Tag(name), false) => indexer.untag(name, files),
        (&Target::Collection(id), true) => indexer.add_to_collection(id, files),
        (&Target::Collection(id), false) => indexer.remove_from_collection(id, files),
    }
}

impl Undo {
    pub fn any(&self) -> bool {
        !self.changes.is_empty()
    }
}

impl State {
    /// puts files under a tag or into a collection, or takes them out
    pub fn change(&mut self, target: Target, add: bool, files: Vec<String>) {
        let Some(indexer) = &self.indexer else {
            return;
        };
        let held = match &target {
            Target::Tag(name) => {
                let lower = name.to_lowercase();
                let mut tags = self.lists.tags.iter();
                let tag = tags.find(|t| t.name.to_lowercase() == lower);
                tag.map(|t| &t.files)
            }
            Target::Collection(id) => match self.collection(*id) {
                Some(c) => Some(&c.files),
                // deleted by a teammate while a menu still named it
                None => return,
            },
        };
        let differs = |f: &&String| held.is_some_and(|h| h.contains(*f)) != add;
        let changed = files.iter().filter(differs).cloned().collect();
        send(indexer, &target, add, files);
        self.record(target, add, changed);
    }

    pub fn record(&mut self, target: Target, added: bool, files: Vec<String>) {
        if !files.is_empty() {
            self.keep(Change::Files {
                target,
                added,
                files,
            });
        }
    }

    pub fn record_marks(&mut self, before: Vec<(Give, Vec<String>)>) {
        if !before.is_empty() {
            self.keep(Change::Marks(before));
        }
    }

    fn keep(&mut self, change: Change) {
        self.undo.said = None;
        let changes = &mut self.undo.changes;
        changes.push(change);
        if changes.len() > KEPT {
            changes.remove(0);
        }
    }

    pub fn forget_collection(&mut self, id: i64) {
        let gone = |c: &Change| matches!(c, Change::Files { target: Target::Collection(of), .. } if *of == id);
        self.undo.changes.retain(|c| !gone(c));
    }

    pub fn take_back(&mut self) {
        if self.indexer.is_none() {
            return;
        }
        let Some(change) = self.undo.changes.pop() else {
            return;
        };
        let files = |n: usize| format!("{} {}", grouped(n), if n == 1 { "file" } else { "files" });
        let what = match &change {
            Change::Files {
                target,
                added,
                files: of,
            } => {
                let files = files(of.len());
                match (target, added) {
                    (Target::Tag(name), true) => format!("tag {name} on {files}"),
                    (Target::Tag(name), false) => format!("removing tag {name} from {files}"),
                    (&Target::Collection(id), added) => {
                        let name = self.collection(id).map_or("", |c| &c.name);
                        if *added {
                            format!("adding {files} to {name}")
                        } else {
                            format!("removing {files} from {name}")
                        }
                    }
                }
            }
            Change::Marks(before) => {
                let half = match before[0].0 {
                    Give::Stars(_) => "rating",
                    Give::Label(_) => "label",
                };
                format!(
                    "{half} on {}",
                    files(before.iter().map(|(_, f)| f.len()).sum())
                )
            }
        };
        self.undo.said = Some(format!("Took back: {what}"));
        let Some(indexer) = &self.indexer else {
            return;
        };
        match change {
            Change::Files {
                target,
                added,
                files,
            } => send(indexer, &target, !added, files),
            Change::Marks(before) => {
                for (give, files) in before {
                    indexer.mark(give, files);
                }
            }
        }
    }
}

pub fn notice(s: &State) -> Option<El> {
    let said = s.undo.said.clone()?;
    Some(
        text(said.clone())
            .key("took-back")
            .shrink()
            .min_w(0.0)
            .truncate_middle()
            .help_when_truncated(said)
            .font(theme::CAPTION)
            .color(theme::text()),
    )
}
