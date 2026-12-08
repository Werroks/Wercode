//! Bookmarks: lines of files marked to come back to. A file open in a tab
//! keeps its own on the lines as they move with editing; this store holds
//! every file's, for the list across the project and for the next start.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use gpui_kit::*;

actions!(
    bookmarks,
    [
        /// Marks the line of the cursor, or takes the mark away.
        ToggleBookmark,
        /// Moves the cursor to the next marked line of the file.
        NextBookmark,
        /// Moves the cursor to the marked line before it.
        PreviousBookmark,
        /// Lists the marked lines of the project's files.
        GoToBookmark
    ]
);

/// The marked lines of every file, 0-based and in order.
#[derive(Default)]
pub struct Bookmarks {
    lines: BTreeMap<PathBuf, Vec<u32>>,
}

impl Global for Bookmarks {}

/// The marked lines of one file.
pub fn of(path: &Path, cx: &App) -> Vec<u32> {
    cx.try_global::<Bookmarks>().and_then(|marks| marks.lines.get(path).cloned()).unwrap_or_default()
}

/// Keeps the marked lines of a file. Nothing changes, and nobody is told,
/// when they are the same as before.
pub fn set(path: &Path, mut lines: Vec<u32>, cx: &mut App) {
    lines.sort_unstable();
    lines.dedup();
    if of(path, cx) == lines {
        return;
    }
    let marks = cx.default_global::<Bookmarks>();
    if lines.is_empty() {
        marks.lines.remove(path);
    } else {
        marks.lines.insert(path.to_path_buf(), lines);
    }
}

/// The file at `from` is now at `to`; its marks go with it.
pub fn moved(from: &Path, to: &Path, cx: &mut App) {
    let lines = of(from, cx);
    if !lines.is_empty() {
        set(from, Vec::new(), cx);
        set(to, lines, cx);
    }
}

/// The marked lines of the files inside `root`, to be saved with the project.
pub fn in_project(root: &Path, cx: &App) -> BTreeMap<PathBuf, Vec<u32>> {
    let Some(marks) = cx.try_global::<Bookmarks>() else { return BTreeMap::new() };
    marks.lines.iter().filter(|(path, _)| path.starts_with(root)).map(|(path, lines)| (path.clone(), lines.clone())).collect()
}

/// Puts back the marks saved with a project, unless a file of it is open
/// with marks of its own already.
pub fn restore(saved: &BTreeMap<PathBuf, Vec<u32>>, cx: &mut App) {
    for (path, lines) in saved {
        if of(path, cx).is_empty() {
            set(path, lines.clone(), cx);
        }
    }
}

/// The line after `line` that is marked, round to the first one after the
/// last; `back` goes the other way.
pub fn next_after(marked: &[u32], line: u32, back: bool) -> Option<u32> {
    if back {
        marked.iter().rev().find(|&&m| m < line).or(marked.last()).copied()
    } else {
        marked.iter().find(|&&m| m > line).or(marked.first()).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::next_after;

    #[test]
    fn the_next_mark_goes_round_the_file() {
        let marked = [3, 10, 20];
        assert_eq!(next_after(&marked, 0, false), Some(3));
        assert_eq!(next_after(&marked, 10, false), Some(20));
        assert_eq!(next_after(&marked, 25, false), Some(3));
        assert_eq!(next_after(&marked, 10, true), Some(3));
        assert_eq!(next_after(&marked, 2, true), Some(20));
        assert_eq!(next_after(&[], 2, true), None);
    }
}
