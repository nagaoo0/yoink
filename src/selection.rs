use std::borrow::Borrow;
use std::collections::{BTreeSet, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use yoink::library::{File, Kind};

// a file that hashes by its path, so lookups by path cost no copies
#[derive(Clone)]
struct Picked(Arc<File>);

impl Borrow<str> for Picked {
    fn borrow(&self) -> &str {
        &self.0.path
    }
}

impl PartialEq for Picked {
    fn eq(&self, other: &Self) -> bool {
        self.0.path == other.0.path
    }
}

impl Eq for Picked {}

impl Hash for Picked {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.path.hash(state);
    }
}

// spread out, so that different sets do not add up to the same
fn mark_of(file: &Arc<File>) -> u64 {
    (Arc::as_ptr(file) as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

#[derive(Clone, Default)]
pub struct Selection {
    files: HashSet<Picked>,
    bytes: u64,
    // sum over the files picked, to notice that they are others
    mark: u64,
    // indexed by kind
    kinds: [usize; Kind::Other as usize + 1],
    // where a shift click starts from, and where it was when clicked
    anchor: Option<(usize, String)>,
}

impl Selection {
    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// changes when other files are selected
    pub fn mark(&self) -> (usize, u64) {
        (self.len(), self.mark)
    }

    pub fn count(&self, kind: Kind) -> usize {
        self.kinds[kind as usize]
    }

    /// the selected files, in no order
    pub fn iter(&self) -> impl Iterator<Item = &Arc<File>> {
        self.files.iter().map(|f| &f.0)
    }

    /// a few of the selected files, in path order
    pub fn sample(&self, n: usize) -> Vec<&Arc<File>> {
        let mut files: Vec<_> = self.files.iter().take(n).map(|f| &f.0).collect();
        files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        files
    }

    pub fn contains(&self, path: &str) -> bool {
        self.files.contains(path)
    }

    pub fn get(&self, path: &str) -> Option<&Arc<File>> {
        self.files.get(path).map(|f| &f.0)
    }

    /// the file, when exactly one is selected
    pub fn single(&self) -> Option<&Arc<File>> {
        let mut files = self.files.iter();
        match (files.next(), files.next()) {
            (Some(file), None) => Some(&file.0),
            _ => None,
        }
    }

    pub fn every(&self, test: impl Fn(&File) -> bool) -> bool {
        self.files.iter().all(|f| test(&f.0))
    }

    pub fn paths(&self) -> Vec<String> {
        let mut paths: Vec<String> = self.files.iter().map(|f| f.0.path.clone()).collect();
        paths.sort_unstable();
        paths
    }

    /// the paths of the files that exist, for dragging and copying
    pub fn present_paths(&self) -> Vec<String> {
        let there = self.files.iter().filter(|f| !f.0.missing);
        let mut paths: Vec<String> = there.map(|f| f.0.path.clone()).collect();
        paths.sort_unstable();
        paths
    }

    pub fn clear(&mut self) {
        *self = Selection::default();
    }

    /// `shown` is the grid's order, which shift ranges follow
    pub fn click(&mut self, shown: &[Arc<File>], path: &str, ctrl: bool, shift: bool) {
        if let Some(at) = shown.iter().position(|f| f.path == path) {
            self.click_at(shown, at, ctrl, shift);
        }
    }

    /// `click` for a caller that knows where the file is, which saves looking for it
    pub fn click_at(&mut self, shown: &[Arc<File>], at: usize, ctrl: bool, shift: bool) {
        let path = shown[at].path.as_str();
        let from = self
            .anchor
            .as_ref()
            .and_then(|(was, anchor)| index_of(shown, *was, anchor));
        if let (true, Some(from)) = (shift, from) {
            if !ctrl {
                self.empty();
            }
            for file in &shown[from.min(at)..=from.max(at)] {
                self.insert(file.clone());
            }
            return;
        }
        if !ctrl {
            self.empty();
            self.insert(shown[at].clone());
        } else if let Some(old) = self.files.take(path) {
            self.forget(&old.0);
        } else {
            self.insert(shown[at].clone());
        }
        self.anchor = Some((at, path.to_owned()));
    }

    pub fn all(&mut self, shown: &[Arc<File>]) {
        self.files.reserve(shown.len());
        for file in shown {
            self.insert(file.clone());
        }
    }

    /// takes out `hidden`, and selects `front` instead if any of them was selected
    pub fn fold(&mut self, hidden: &[Arc<File>], front: &Arc<File>) {
        let mut any = false;
        for file in hidden {
            if let Some(old) = self.files.take(file.path.as_str()) {
                self.forget(&old.0);
                any = true;
            }
        }
        if any {
            self.insert(front.clone());
        }
        // a shift click goes from where the hidden file was folded away
        if let Some((_, anchor)) = &mut self.anchor
            && hidden.iter().any(|f| f.path == *anchor)
        {
            anchor.clone_from(&front.path);
        }
    }

    /// takes the new sizes from a live update and drops files that are gone, except
    /// `members` of the collection being shown, which stay as missing ones
    pub fn refresh(&mut self, files: &[Arc<File>], members: Option<&BTreeSet<String>>) {
        if self.is_empty() {
            return;
        }
        let mut old = std::mem::take(&mut self.files);
        self.empty();
        for file in files {
            if old.remove(file.path.as_str()) {
                self.insert(file.clone());
            }
        }
        for gone in old {
            if members.is_some_and(|m| m.contains(&gone.0.path)) {
                let mut file = File::new(gone.0.path.clone(), 0, 0);
                file.missing = true;
                self.insert(Arc::new(file));
            }
        }
    }

    // drops the files but keeps the anchor
    fn empty(&mut self) {
        // a new set: a cleared one keeps the room of a large selection, which is slow to walk
        self.files = HashSet::new();
        self.bytes = 0;
        self.mark = 0;
        self.kinds = Default::default();
    }

    // counts out a file that was taken from the set
    fn forget(&mut self, file: &Arc<File>) {
        self.bytes -= file.size;
        self.mark = self.mark.wrapping_sub(mark_of(file));
        self.kinds[file.kind as usize] -= 1;
    }

    fn insert(&mut self, file: Arc<File>) {
        let (size, kind, mark) = (file.size, file.kind, mark_of(&file));
        if self.files.insert(Picked(file)) {
            self.bytes += size;
            self.mark = self.mark.wrapping_add(mark);
            self.kinds[kind as usize] += 1;
        }
    }
}

// `hint` is where it was last, which is right until the list changes
pub fn index_of(shown: &[Arc<File>], hint: usize, path: &str) -> Option<usize> {
    match shown.get(hint) {
        Some(file) if file.path == path => Some(hint),
        _ => shown.iter().position(|f| f.path == path),
    }
}
