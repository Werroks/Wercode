//! What one running Wercode keeps on disk in case it ends badly: the edits
//! that are not saved yet, and the report of a crash.
//!
//! Every process has a folder of its own, with a file it holds locked. The
//! system lets go of the lock however the process ends, so a folder whose
//! lock is free belongs to a Wercode that is gone, and what it left can be
//! taken over. The drafts of one that still runs are left alone.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::document::Format;

const LOCK: &str = "lock";
const CRASH: &str = "crash";
const DRAFT: &str = "draft";

/// The text of a file with edits that are not in the file yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Draft {
    pub path: PathBuf,
    pub text: String,
    pub format: Format,
    /// When the file the edits were made on was last written, to tell
    /// whether another program has changed it since.
    pub modified: Option<SystemTime>,
}

/// Where the draft of one open file is written.
#[derive(Debug, Clone)]
pub struct Slot {
    file: PathBuf,
    /// Counts how often the draft was thrown away: one still being written
    /// at that moment must not come back.
    cleared: Arc<Mutex<u64>>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Slot {
    /// What `write` is given along with a text taken now.
    pub fn turn(&self) -> u64 {
        *locked(&self.cleared)
    }

    /// Writes the draft, unless it was thrown away since `turn`. Blocks.
    pub fn write(&self, turn: u64, draft: &Draft) -> io::Result<()> {
        let cleared = locked(&self.cleared);
        if *cleared != turn {
            return Ok(());
        }
        // Through a second file: a crash halfway must not cost the last good draft.
        let half = self.file.with_extension("half");
        std::fs::write(&half, serde_json::to_vec(draft)?)?;
        std::fs::rename(&half, &self.file)
    }

    /// Throws the draft away: the edits are saved, or not wanted.
    pub fn clear(&self) {
        *locked(&self.cleared) += 1;
        let _ = std::fs::remove_file(&self.file);
    }
}

struct Found {
    draft: Draft,
    slot: Slot,
    written: SystemTime,
}

pub struct Session {
    dir: PathBuf,
    next: AtomicU64,
    /// Drafts of a Wercode that is gone, until their files are opened.
    found: Mutex<Vec<Found>>,
    crashed: bool,
    lock: File,
}

impl Session {
    /// Makes this process its folder inside `base`, and takes over what
    /// those that are gone left there.
    pub fn start(base: &Path) -> io::Result<Session> {
        make_private(base)?;
        // One Wercode at a time looks through the folders. Let go of at the end.
        let turn = open_lock(&base.join(LOCK))?;
        turn.lock()?;

        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let dir = base.join(format!("{}-{now}", std::process::id()));
        std::fs::create_dir(&dir)?;
        let lock = open_lock(&dir.join(LOCK))?;
        lock.lock()?;
        let mut session =
            Session { dir, next: AtomicU64::new(0), found: Mutex::default(), crashed: false, lock };

        for entry in std::fs::read_dir(base)?.flatten() {
            let left = entry.path();
            if left == session.dir || !left.is_dir() {
                continue;
            }
            match open_lock(&left.join(LOCK)) {
                Ok(lock) if lock.try_lock().is_ok() => {}
                _ => continue,
            }
            session.crashed |= left.join(CRASH).exists();
            if session.take_over(&left) {
                let _ = std::fs::remove_dir_all(&left);
            }
        }
        locked(&session.found).sort_by_key(|found| std::cmp::Reverse(found.written));
        Ok(session)
    }

    /// Moves the drafts in `left` here. False if one could not be moved: the
    /// folder then stays for the next start.
    fn take_over(&self, left: &Path) -> bool {
        let Ok(entries) = std::fs::read_dir(left) else { return false };
        let mut all = true;
        for entry in entries.flatten() {
            let file = entry.path();
            if file.extension().is_none_or(|e| e != DRAFT) {
                continue;
            }
            let written = entry.metadata().and_then(|m| m.modified()).unwrap_or(UNIX_EPOCH);
            // One that cannot be read is damaged and of no use to anybody.
            let Ok(bytes) = std::fs::read(&file) else {
                all = false;
                continue;
            };
            let Ok(draft) = serde_json::from_slice::<Draft>(&bytes) else { continue };
            let slot = self.slot();
            if std::fs::rename(&file, &slot.file).is_ok() {
                locked(&self.found).push(Found { draft, slot, written });
            } else {
                all = false;
            }
        }
        all
    }

    /// A place for the draft of a file that has just been edited.
    pub fn slot(&self) -> Slot {
        let number = self.next.fetch_add(1, Ordering::Relaxed);
        Slot { file: self.dir.join(format!("{number}.{DRAFT}")), cleared: Arc::default() }
    }

    /// The newest draft left of a file, which from now on is the caller's to
    /// clear. Older ones of the same file are thrown away.
    pub fn take(&self, path: &Path) -> Option<(Draft, Slot)> {
        let mut found = locked(&self.found);
        let (mine, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut *found).into_iter().partition(|f| f.draft.path == path);
        *found = rest;
        let mut mine = mine.into_iter();
        let newest = mine.next()?;
        mine.for_each(|older| older.slot.clear());
        Some((newest.draft, newest.slot))
    }

    /// The files inside `root` that a draft was left of and nobody opened yet.
    pub fn waiting(&self, root: &Path) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> =
            locked(&self.found).iter().map(|f| f.draft.path.clone()).filter(|path| path.starts_with(root)).collect();
        paths.sort();
        paths.dedup();
        paths
    }

    /// A Wercode that is gone wrote a crash report and never got to its end.
    pub fn crashed(&self) -> bool {
        self.crashed
    }

    /// The file whose presence tells the next Wercode that this one crashed.
    pub fn crash_mark(&self) -> PathBuf {
        self.dir.join(CRASH)
    }

    /// Wercode quits as it should: whatever failed on the way did not bring
    /// it down. Drafts still here are kept for the next start.
    pub fn finish(&self) {
        let _ = std::fs::remove_file(self.crash_mark());
    }
}

impl Drop for Session {
    /// Closing the file is not enough on Unix: a program being started at that
    /// very moment has a copy of it, and the lock would last until it runs.
    fn drop(&mut self) {
        let _ = self.lock.unlock();
    }
}

fn open_lock(path: &Path) -> io::Result<File> {
    OpenOptions::new().create(true).truncate(false).write(true).open(path)
}

/// Drafts can hold secrets, such as an edited `.env`: only the user may look.
fn make_private(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Where the sessions of this user live.
pub fn sessions_dir() -> Option<PathBuf> {
    crate::config::data_dir().map(|dir| dir.join("sessions"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(path: &Path, text: &str) -> Draft {
        Draft { path: path.into(), text: text.into(), format: Format { crlf: true, bom: false }, modified: Some(UNIX_EPOCH) }
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("wercode-session-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_draft_is_found_only_once_its_session_is_gone() {
        let base = temp("drafts");
        let file = Path::new("/p/notes.txt");
        let first = Session::start(&base).unwrap();
        let slot = first.slot();
        slot.write(slot.turn(), &draft(file, "one")).unwrap();
        slot.write(slot.turn(), &draft(file, "two")).unwrap();

        let second = Session::start(&base).unwrap();
        assert!(second.take(file).is_none(), "the first one still runs");
        // What a program started at this moment holds for an instant on Unix.
        let copy = first.lock.try_clone().unwrap();
        drop(first);

        let third = Session::start(&base).unwrap();
        assert!(!third.crashed());
        assert_eq!(third.waiting(Path::new("/p")), [file]);
        assert!(third.waiting(Path::new("/other")).is_empty());
        let (found, slot) = third.take(file).unwrap();
        assert_eq!(found, draft(file, "two"));
        assert!(third.take(file).is_none());

        // Not cleared: it outlives this session as well.
        drop(third);
        let fourth = Session::start(&base).unwrap();
        assert!(fourth.take(file).is_some());
        drop((slot, second, fourth, copy));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_draft_thrown_away_does_not_come_back() {
        let base = temp("cleared");
        let file = Path::new("/p/notes.txt");
        let session = Session::start(&base).unwrap();
        let slot = session.slot();
        let turn = slot.turn();
        slot.write(turn, &draft(file, "one")).unwrap();
        slot.clear();
        // Written by a thread that took the text before.
        slot.write(turn, &draft(file, "one")).unwrap();
        drop(session);
        assert!(Session::start(&base).unwrap().take(file).is_none());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_crash_is_told_once_and_a_clean_end_is_not_one() {
        let base = temp("crash");
        let session = Session::start(&base).unwrap();
        std::fs::write(session.crash_mark(), "").unwrap();
        drop(session);
        let session = Session::start(&base).unwrap();
        assert!(session.crashed());
        drop(session);
        let session = Session::start(&base).unwrap();
        assert!(!session.crashed());
        std::fs::write(session.crash_mark(), "").unwrap();
        session.finish();
        drop(session);
        assert!(!Session::start(&base).unwrap().crashed());
        let _ = std::fs::remove_dir_all(&base);
    }
}
