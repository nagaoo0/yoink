//! taking back the last changes made in the window to tags and collections

use rune::{El, text};
use yoink::indexer::Indexer;

use crate::format::grouped;
use crate::state::State;
use crate::theme;

const KEPT: usize = 20;

pub enum Target {
    Tag(String),
    Collection(i64),
}

struct Change {
    target: Target,
    added: bool,
    // only those the change made a difference to
    files: Vec<String>,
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
            Target::Collection(id) => self.collection(*id).map(|c| &c.files),
        };
        let differs = |f: &&String| held.is_some_and(|h| h.contains(*f)) != add;
        let changed = files.iter().filter(differs).cloned().collect();
        send(indexer, &target, add, files);
        self.record(target, add, changed);
    }

    pub fn record(&mut self, target: Target, added: bool, files: Vec<String>) {
        if files.is_empty() {
            return;
        }
        self.undo.said = None;
        let changes = &mut self.undo.changes;
        changes.push(Change {
            target,
            added,
            files,
        });
        if changes.len() > KEPT {
            changes.remove(0);
        }
    }

    pub fn forget_collection(&mut self, id: i64) {
        let gone = |c: &Change| matches!(c.target, Target::Collection(of) if of == id);
        self.undo.changes.retain(|c| !gone(c));
    }

    pub fn take_back(&mut self) {
        let (Some(indexer), Some(change)) = (&self.indexer, self.undo.changes.pop()) else {
            return;
        };
        let n = change.files.len();
        let files = format!("{} {}", grouped(n), if n == 1 { "file" } else { "files" });
        let what = match (&change.target, change.added) {
            (Target::Tag(name), true) => format!("tag {name} on {files}"),
            (Target::Tag(name), false) => format!("removing tag {name} from {files}"),
            (&Target::Collection(id), added) => {
                let name = self.collection(id).map_or("", |c| &c.name);
                if added {
                    format!("adding {files} to {name}")
                } else {
                    format!("removing {files} from {name}")
                }
            }
        };
        self.undo.said = Some(format!("Took back: {what}"));
        send(indexer, &change.target, !change.added, change.files);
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
