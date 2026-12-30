//! tells which files that went are which that came, after a move nothing reported as one

use std::collections::{HashMap, HashSet, VecDeque};
use std::iter::once;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::library::File;
use crate::moves::Entry;

/// long enough to delete the original after a copy to another drive
const KEEP: Duration = Duration::from_secs(10 * 60);
/// of each, so that deleting or copying a whole drive does not fill the memory
const MOST: usize = 50_000;

/// files that went and paths that came lately and are in no pair, oldest first
#[derive(Default)]
pub(crate) struct Recent {
    pub went: VecDeque<(Instant, Arc<File>)>,
    pub came: VecDeque<(Instant, String)>,
    /// something changed since they were last compared
    pub added: bool,
}

impl Recent {
    pub fn add(&mut self, went: Vec<Arc<File>>, came: Vec<String>) {
        self.added |= !went.is_empty() || !came.is_empty();
        let now = Instant::now();
        self.went.extend(went.into_iter().map(|file| (now, file)));
        self.came.extend(came.into_iter().map(|path| (now, path)));
        self.went.drain(..self.went.len().saturating_sub(MOST));
        self.came.drain(..self.came.len().saturating_sub(MOST));
    }

    pub fn forget_old(&mut self) {
        self.went.retain(|w| w.0.elapsed() < KEEP);
        self.came.retain(|c| c.0.elapsed() < KEEP);
    }

    pub fn forget(&mut self, paired: &[Entry]) {
        let from: HashSet<&str> = paired.iter().map(|e| e.from.as_str()).collect();
        let to: HashSet<&str> = paired.iter().map(|e| e.to.as_str()).collect();
        self.went.retain(|w| !from.contains(w.1.path.as_str()));
        self.came.retain(|c| !to.contains(c.1.as_str()));
    }
}

/// size, time and the end of a path
type Tails<'a> = HashMap<(u64, i64, &'a str), Option<usize>>;

/// the path, and what follows each of its separators
fn tails(path: &str) -> impl Iterator<Item = &str> {
    once(path).chain(path.match_indices('\\').map(|(i, _)| &path[i + 1..]))
}

/// the one file with each tail, None where there are more
fn by_tail(files: &[Arc<File>]) -> Tails<'_> {
    let mut found = Tails::new();
    for (i, file) in files.iter().enumerate() {
        for tail in tails(&file.path) {
            found
                .entry((file.size, file.modified, tail))
                .and_modify(|one| *one = None)
                .or_insert(Some(i));
        }
    }
    found
}

/// the one file that shares the longest tail, and so at least the name
fn best(file: &File, among: &Tails) -> Option<usize> {
    let mut found =
        tails(&file.path).filter_map(|tail| among.get(&(file.size, file.modified, tail)));
    *found.next()?
}

fn alike(file: &File) -> (u64, i64, &str) {
    (file.size, file.modified, file.extension())
}

/// the files not taken that are the only one of their size, time and extension
fn single<'a>(
    files: &'a [Arc<File>],
    taken: &HashSet<&str>,
) -> HashMap<(u64, i64, &'a str), Option<&'a str>> {
    let mut found = HashMap::new();
    for file in files {
        // empty files are alike, and without a time there is little to go by
        if file.size > 0 && file.modified > 0 && !taken.contains(file.path.as_str()) {
            found
                .entry(alike(file))
                .and_modify(|one| *one = None)
                .or_insert(Some(file.path.as_str()));
        }
    }
    found
}

/// (from, to) for the gone and fresh files that are surely the same one. `index` is
/// gone through once, and only if a pair with another name is possible
pub(crate) fn pair<'a>(
    gone: &[Arc<File>],
    fresh: &[Arc<File>],
    index: impl Iterator<Item = &'a Arc<File>>,
) -> Vec<(String, String)> {
    // the same name first: each has to be the other's single best
    let (old_tails, new_tails) = (by_tail(gone), by_tail(fresh));
    let mut pairs = Vec::new();
    for (i, old) in gone.iter().enumerate() {
        if let Some(j) = best(old, &new_tails)
            && best(&fresh[j], &old_tails) == Some(i)
        {
            pairs.push((old.path.clone(), fresh[j].path.clone()));
        }
    }

    // then another name, where nothing else could be meant
    let taken: HashSet<&str> = pairs
        .iter()
        .flat_map(|(from, to)| [from.as_str(), to.as_str()])
        .collect();
    let new = single(fresh, &taken);
    let mut renamed: HashMap<_, _> = single(gone, &taken)
        .into_iter()
        .filter_map(|(key, old)| Some((key, (old?, (*new.get(&key)?)?))))
        .collect();
    if !renamed.is_empty() {
        let ours: HashSet<&str> = gone.iter().chain(fresh).map(|f| f.path.as_str()).collect();
        // any other file like them may be what one of the two is a copy of
        for file in index {
            if !ours.contains(file.path.as_str()) {
                renamed.remove(&alike(file));
            }
        }
    }
    let renamed: Vec<_> = renamed
        .into_values()
        .map(|(from, to)| (from.to_owned(), to.to_owned()))
        .collect();
    pairs.extend(renamed);
    pairs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(list: &[(&str, u64, i64)]) -> Vec<Arc<File>> {
        list.iter()
            .map(|&(path, size, modified)| Arc::new(File::new(path.into(), size, modified)))
            .collect()
    }

    fn paired(
        gone: &[(&str, u64, i64)],
        fresh: &[(&str, u64, i64)],
        index: &[(&str, u64, i64)],
    ) -> Vec<(String, String)> {
        let index = files(index);
        let mut pairs = pair(&files(gone), &files(fresh), index.iter());
        pairs.sort();
        pairs
    }

    fn owned(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|&(a, b)| (a.into(), b.into())).collect()
    }

    #[test]
    fn the_longest_shared_end_of_the_path_wins() {
        let gone = [
            (r"D:\pack\a\albedo.png", 1, 1),
            (r"D:\pack\b\albedo.png", 1, 1),
        ];
        let fresh = [(r"E:\x\b\albedo.png", 1, 1), (r"E:\x\a\albedo.png", 1, 1)];
        let pairs = owned(&[
            (r"D:\pack\a\albedo.png", r"E:\x\a\albedo.png"),
            (r"D:\pack\b\albedo.png", r"E:\x\b\albedo.png"),
        ]);
        assert_eq!(paired(&gone, &fresh, &[]), pairs);
    }

    #[test]
    fn a_tie_pairs_neither() {
        let one = [(r"D:\a\x.png", 1, 1)];
        let two = [(r"D:\b\x.png", 1, 1), (r"D:\c\x.png", 1, 1)];
        assert_eq!(paired(&one, &two, &[]), []);
        assert_eq!(paired(&two, &one, &[]), []);
    }

    #[test]
    fn another_name_needs_the_only_file_like_it() {
        let gone = [(r"D:\a.PNG", 5, 7)];
        let fresh = [(r"D:\b\c.png", 5, 7)];
        let pairs = owned(&[(r"D:\a.PNG", r"D:\b\c.png")]);
        let unlike = [(r"D:\d.jpg", 5, 7), (r"D:\e.png", 5, 8)];
        assert_eq!(paired(&gone, &fresh, &unlike), pairs);
        // the two themselves may still or already be in the index
        assert_eq!(paired(&gone, &fresh, &[gone[0], fresh[0]]), pairs);
        assert_eq!(paired(&gone, &fresh, &[(r"D:\d.png", 5, 7)]), []);
    }

    #[test]
    fn another_name_is_not_guessed() {
        let one = |size, modified| [(r"D:\a.png", size, modified)];
        let new = |name, size, modified| [(name, size, modified)];
        assert_eq!(paired(&one(0, 7), &new(r"D:\b.png", 0, 7), &[]), []);
        assert_eq!(paired(&one(5, 0), &new(r"D:\b.png", 5, 0), &[]), []);
        assert_eq!(paired(&one(5, 7), &new(r"D:\b.jpg", 5, 7), &[]), []);
        assert_eq!(paired(&one(5, 7), &new(r"D:\b.png", 6, 7), &[]), []);
        assert_eq!(paired(&one(5, 7), &new(r"D:\b.png", 5, 8), &[]), []);
        let gone = [(r"D:\a.png", 5, 7), (r"D:\b.png", 5, 7)];
        let fresh = [(r"D:\c.png", 5, 7), (r"D:\d.png", 5, 7)];
        assert_eq!(paired(&gone, &fresh, &[]), []);
        assert_eq!(paired(&gone, &fresh[..1], &[]), []);
        assert_eq!(paired(&gone[..1], &fresh, &[]), []);
    }

    #[test]
    fn what_has_its_pair_by_name_does_not_stand_in_the_way() {
        let gone = [(r"D:\a\x.png", 5, 7), (r"D:\y.png", 5, 7)];
        let fresh = [(r"D:\b\x.png", 5, 7), (r"D:\z.png", 5, 7)];
        let pairs = owned(&[(r"D:\a\x.png", r"D:\b\x.png"), (r"D:\y.png", r"D:\z.png")]);
        assert_eq!(paired(&gone, &fresh, &fresh), pairs);
    }
}
