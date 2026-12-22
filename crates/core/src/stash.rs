//! Changes put aside (`git stash`), and mending the last commit.

use std::path::Path;

use crate::git::{git, output, run};
use crate::i18n::t;

/// Changes that were put aside, new files among them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stash {
    /// Names it for good: `stash@{0}` is another one as soon as one is added.
    pub hash: String,
    pub message: String,
    /// Seconds since 1970.
    pub time: i64,
}

/// What was put aside, the latest first.
pub fn list(dir: &Path) -> Vec<Stash> {
    let raw = output(git(dir).args(["stash", "list", "--format=%H%x1f%ct%x1f%gs"])).unwrap_or_default();
    String::from_utf8_lossy(&raw)
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\u{1f}');
            Some(Stash {
                hash: parts.next()?.to_string(),
                time: parts.next()?.parse().ok()?,
                message: parts.next()?.to_string(),
            })
        })
        .collect()
}

/// Puts every change aside, staged or not and new files too; the folder is
/// then as the last commit has it.
pub fn push(dir: &Path, message: &str) -> Result<(), String> {
    let message = message.trim();
    let mut args = vec!["stash", "push", "--quiet", "--include-untracked"];
    if !message.is_empty() {
        args.extend(["-m", message]);
    }
    run(dir, &args, &[])
}

/// Brings the changes back and forgets the stash. When they collide with what
/// is in the folder git says so and keeps it.
pub fn pop(dir: &Path, hash: &str) -> Result<(), String> {
    run(dir, &["stash", "pop", "--quiet", &place(dir, hash)?], &[])
}

pub fn forget(dir: &Path, hash: &str) -> Result<(), String> {
    run(dir, &["stash", "drop", "--quiet", &place(dir, hash)?], &[])
}

/// Where in the list a stash is now; a terminal may have changed the list.
fn place(dir: &Path, hash: &str) -> Result<String, String> {
    match list(dir).iter().position(|stash| stash.hash == hash) {
        Some(ix) => Ok(format!("stash@{{{ix}}}")),
        None => Err(t("These changes are not put aside any more.").into()),
    }
}

/// The commit `amend` would replace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastCommit {
    pub hash: String,
    /// The whole message, not only its first line.
    pub message: String,
    /// A remote has it already, so replacing it parts the two histories.
    pub pushed: bool,
}

pub fn last_commit(dir: &Path) -> Option<LastCommit> {
    let raw = output(git(dir).args(["log", "-1", "--format=%H%x1f%B"]))?;
    let text = String::from_utf8_lossy(&raw);
    let (hash, message) = text.split_once('\u{1f}')?;
    let remotes = output(git(dir).args(["for-each-ref", "--count=1", "--contains", hash, "refs/remotes"]));
    Some(LastCommit {
        hash: hash.to_string(),
        message: message.trim().to_string(),
        pushed: remotes.is_some_and(|names| !names.is_empty()),
    })
}

/// Replaces the last commit with one that also has what is in the index, and
/// this message. `expected` is the commit the user was shown: another one made
/// meanwhile is left alone.
pub fn amend(dir: &Path, expected: &str, message: &str) -> Result<(), String> {
    let message = message.trim();
    if message.is_empty() {
        return Err(t("Write a commit message first.").into());
    }
    if last_commit(dir).is_none_or(|last| last.hash != expected) {
        return Err(t("There is a newer commit now. Look at it before amending.").into());
    }
    run(dir, &["commit", "--quiet", "--amend", "-m", message], &[])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git;

    #[test]
    fn changes_are_put_aside_and_the_last_commit_mended() {
        let dir = std::env::temp_dir().join(format!("wercode-stash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run_git = |args: &[&str]| assert!(git(&dir).args(args).status().unwrap().success(), "{args:?}");
        run_git(&["init", "-q", "-b", "trunk"]);
        for (key, value) in [("user.name", "Test"), ("user.email", "test@example.com"), ("commit.gpgsign", "false")] {
            run_git(&["config", key, value]);
        }
        assert_eq!((last_commit(&dir), list(&dir)), (None, vec![]));
        let (file, new) = (dir.join("a.txt"), dir.join("new.txt"));
        std::fs::write(&file, "one\n").unwrap();
        git::stage(&dir, &[]).unwrap();
        git::commit(&dir, "First\n\nWith a body").unwrap();

        // Two stashes, a new file in one of them; the older comes back by its hash.
        std::fs::write(&file, "two\n").unwrap();
        std::fs::write(&new, "new\n").unwrap();
        push(&dir, "with a new file").unwrap();
        assert!(!new.exists() && git::status(&dir).unwrap().changes.is_empty());
        let older = list(&dir)[0].clone();
        assert!(older.message.contains("with a new file") && older.time > 1_600_000_000, "{older:?}");
        std::fs::write(&file, "three\n").unwrap();
        push(&dir, "").unwrap();
        assert_eq!(list(&dir).len(), 2);
        pop(&dir, &older.hash).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap().trim_end(), "two");
        assert!(new.exists());
        assert!(pop(&dir, &older.hash).is_err(), "it is gone");
        // The other does not fit on top of these changes: it stays.
        let left = list(&dir)[0].clone();
        assert!(!pop(&dir, &left.hash).unwrap_err().is_empty());
        assert_eq!(list(&dir), [left.clone()]);
        forget(&dir, &left.hash).unwrap();
        assert_eq!(list(&dir), []);

        // Only what is staged joins the last commit.
        let last = last_commit(&dir).unwrap();
        assert_eq!((last.message.as_str(), last.pushed), ("First\n\nWith a body", false));
        git::stage(&dir, &[file.clone()]).unwrap();
        assert!(amend(&dir, &last.hash, " ").is_err());
        amend(&dir, &last.hash, "Better").unwrap();
        let mended = last_commit(&dir).unwrap();
        assert_eq!(mended.message, "Better");
        assert_ne!(mended.hash, last.hash);
        assert_eq!(git::status(&dir).unwrap().changes.len(), 1, "the new file is still only in the folder");
        assert!(amend(&dir, &last.hash, "Too late").is_err());
        assert_eq!(last_commit(&dir).unwrap(), mended);
        run_git(&["update-ref", "refs/remotes/origin/trunk", "HEAD"]);
        assert!(last_commit(&dir).unwrap().pushed);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
