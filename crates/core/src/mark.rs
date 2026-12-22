//! What changed since a moment the user marked, such as before giving an
//! agent a task: its edits alone, apart from what was uncommitted before.
//!
//! The mark is the folder as a tree of git, new files too, made through an
//! index of its own: the user's index, branches and history stay untouched.
//! A ref that belongs to the worktree keeps it, and a tag under that ref says when.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::changes::{self, Changes, FilePatch, Undo};
use crate::git::{self, git, output, run};
use crate::i18n::{t, tf};

const REF: &str = "refs/worktree/wercode-mark";
/// More new files than this are counted instead of shown.
const MAX_NEW_FILES: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mark {
    tree: String,
    /// Seconds since 1970.
    pub time: i64,
}

fn word(out: Vec<u8>) -> String {
    String::from_utf8_lossy(&out).trim().to_string()
}

fn failed() -> String {
    t("git could not take a picture of the folder.").to_string()
}

/// A copy of the user's index to add files to, gone when dropped.
struct ScratchIndex(PathBuf);

impl Drop for ScratchIndex {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Writes the folder as it is now into git's store: the tree's id.
fn snapshot(top: &Path) -> Result<String, String> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let index = output(git(top).args(["rev-parse", "--git-path", "index"])).map(word).ok_or_else(failed)?;
    let index = top.join(index);
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    let scratch = ScratchIndex(index.with_file_name(format!("wercode-index-{}-{number}", std::process::id())));
    // A copy knows which files have not changed, so git need not read them all.
    // Its time must be that of the original: by it git tells which files it cannot be sure of.
    if let Ok(meta) = std::fs::metadata(&index) {
        std::fs::copy(&index, &scratch.0).map_err(|e| e.to_string())?;
        let time = meta.modified().map_err(|e| e.to_string())?;
        let file = std::fs::File::options().write(true).open(&scratch.0).map_err(|e| e.to_string())?;
        file.set_modified(time).map_err(|e| e.to_string())?;
    }
    let with_index = |args: &[&str]| {
        let mut cmd = git(top);
        cmd.env("GIT_INDEX_FILE", &scratch.0).args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
        cmd.output().map_err(|e| tf("Could not run git: {error}", &[("error", &e)]))
    };
    // A file nobody can read, or named so that Windows cannot, must not spoil the rest.
    let added = with_index(&["-c", "core.safecrlf=false", "add", "--all", "--ignore-errors"])?;
    if !added.status.success() {
        log::warn!("some files are missing from the mark: {}", String::from_utf8_lossy(&added.stderr).trim());
    }
    let tree = with_index(&["write-tree"])?;
    if tree.status.success() { Ok(word(tree.stdout)) } else { Err(failed()) }
}

fn top_of(dir: &Path) -> Result<PathBuf, String> {
    git::top(dir).ok_or_else(|| t("This folder is not a git repository.").to_string())
}

/// Marks this moment, in place of the one marked before.
pub fn set(dir: &Path) -> Result<Mark, String> {
    let top = top_of(dir)?;
    let tree = snapshot(&top)?;
    let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let text = format!("object {tree}\ntype tree\ntag wercode-mark\ntagger Wercode <wercode@localhost> {time} +0000\n\nMark\n");
    let mut child = git(&top)
        .arg("mktag")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| tf("Could not run git: {error}", &[("error", &e)]))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(failed());
    }
    run(&top, &["update-ref", REF, &word(out.stdout)], &[])?;
    Ok(Mark { tree, time })
}

/// The moment marked in this worktree, if one is.
pub fn get(dir: &Path) -> Option<Mark> {
    let text = word(output(git(dir).args(["cat-file", "tag", REF]))?);
    let field = |name: &str| text.lines().find_map(|line| line.strip_prefix(name));
    Some(Mark {
        tree: field("object ")?.to_string(),
        time: field("tagger ")?.rsplit(' ').nth(1)?.parse().ok()?,
    })
}

fn compare(top: &Path, from: &str, to: &str, more: &[&str]) -> Result<Vec<u8>, String> {
    let mut cmd = git(top);
    // As in `changes::read`: the user's settings must not change the patch.
    // Files over a megabyte are named without their text.
    cmd.args(["-c", "core.quotepath=false", "-c", "core.bigFileThreshold=1m"])
        .args(["diff", "--no-color", "--no-ext-diff", "--no-textconv", "--no-renames"])
        .args(["--src-prefix=a/", "--dst-prefix=b/", from, to])
        .args(more);
    output(&mut cmd).ok_or_else(|| t("git could not list the changes.").into())
}

/// Everything different from the marked moment, committed since or not.
/// Without a mark the list is empty and `since` unset.
pub fn read(dir: &Path) -> Result<Changes, String> {
    let top = top_of(dir)?;
    let Some(mark) = get(&top) else { return Ok(Changes { top, ..Default::default() }) };
    let patch = compare(&top, &mark.tree, &snapshot(&top)?, &[])?;
    let (mut files, _) = changes::parse(&top, &patch);
    let (mut new, mut hidden) = (0, 0);
    files.retain_mut(|file| {
        // A file that was not there goes to the trash whole, as one git does not know.
        file.untracked = file.header.split(|b| *b == b'\n').any(|line| line.starts_with(b"new file mode"));
        new += usize::from(file.untracked);
        let shown = !file.untracked || new <= MAX_NEW_FILES;
        hidden += usize::from(!shown);
        shown
    });
    Ok(Changes { top, files, hidden, since: Some(mark.time), ..Default::default() })
}

/// Takes a file back to the marked moment.
pub fn discard_file(top: &Path, file: &FilePatch) -> Result<Option<Undo>, String> {
    if file.untracked || !file.hunks.is_empty() {
        return changes::discard_file(top, file);
    }
    // No lines to take back: git compares the bytes instead.
    let name = file.path.to_string_lossy().into_owned();
    take_back(top, &["--binary", "--", &name])
}

/// Takes the whole folder back to the marked moment. Commits made since stay.
pub fn discard_all(top: &Path) -> Result<Option<Undo>, String> {
    take_back(top, &["--binary"])
}

fn take_back(top: &Path, what: &[&str]) -> Result<Option<Undo>, String> {
    let mark = get(top).ok_or_else(|| t("This change is gone.").to_string())?;
    let patch = compare(top, &mark.tree, &snapshot(top)?, what)?;
    if patch.is_empty() {
        return Ok(None);
    }
    changes::apply(top, &patch, false, true)?;
    Ok(Some(Undo::Patch(patch)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_changed_after_the_mark_is_listed_and_taken_back() {
        let dir = std::env::temp_dir().join(format!("wercode-mark-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run_git = |args: &[&str]| assert!(git(&dir).args(args).status().unwrap().success(), "{args:?}");
        let said = |args: &[&str]| word(output(git(&dir).args(args)).unwrap());
        run_git(&["init", "-q", "-b", "trunk"]);
        for (key, value) in [("user.name", "Test"), ("user.email", "test@example.com"), ("commit.gpgsign", "false")] {
            run_git(&["config", key, value]);
        }
        let write = |name: &str, text: &[u8]| std::fs::write(dir.join(name), text).unwrap();
        let text = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap().replace("\r\n", "\n");
        let names = |changes: &Changes| -> Vec<String> {
            changes.files.iter().map(|f| f.path.file_name().unwrap().to_string_lossy().into_owned()).collect()
        };
        let lines: String = (1..=30).map(|n| format!("line {n}\n")).collect();
        write("a.txt", lines.as_bytes());
        write("pic.bin", b"\0one");
        write("gone.txt", b"gone\n");
        write(".gitignore", b"secret\n");
        git::stage(&dir, &[]).unwrap();
        git::commit(&dir, "First").unwrap();

        // The user's own unfinished work: a staged edit, another on top, a new file.
        let mine = lines.replace("line 2\n", "mine\n");
        write("a.txt", mine.as_bytes());
        git::stage(&dir, &[]).unwrap();
        write("mine.txt", b"mine\n");
        write("secret", b"1");
        assert_eq!((get(&dir), read(&dir).unwrap().since), (None, None));
        let before = (said(&["status", "--porcelain"]), said(&["log", "--all", "--format=%s"]));
        let mark = set(&dir).unwrap();
        assert_eq!(get(&dir), Some(mark.clone()));
        assert!(mark.time > 1_600_000_000);
        assert_eq!((said(&["status", "--porcelain"]), said(&["log", "--all", "--format=%s"])), before);
        let read_now = || read(&dir).unwrap();
        assert_eq!((read_now().files, read_now().since), (vec![], Some(mark.time)));

        // An agent works: edits, a new file, a binary one, a deletion, and a commit in between.
        let theirs = mine.replace("line 28\n", "theirs\n");
        write("a.txt", theirs.as_bytes());
        write("mine.txt", b"mine\nand theirs\n");
        git::stage(&dir, &[]).unwrap();
        git::commit(&dir, "By the agent").unwrap();
        write("pic.bin", b"\0two");
        write("new.txt", b"new\n");
        write("secret", b"2");
        std::fs::remove_file(dir.join("gone.txt")).unwrap();
        let all = read_now();
        assert_eq!(names(&all), ["a.txt", "gone.txt", "mine.txt", "new.txt", "pic.bin"]);
        assert_eq!((all.files[0].hunks.len(), all.files[0].additions()), (1, 1), "not the user's edit");
        assert!(all.files[3].untracked && !all.files[2].untracked && all.files[4].binary);

        // One piece, a binary file; both come back with Undo.
        let top = all.top.clone();
        let undo = changes::discard_hunk(&top, &all.files[0], 0).unwrap().unwrap();
        assert_eq!(text("a.txt"), mine);
        changes::undo(&top, &undo).unwrap();
        assert_eq!(text("a.txt"), theirs);
        let undo = discard_file(&top, &all.files[4]).unwrap().unwrap();
        assert_eq!(std::fs::read(dir.join("pic.bin")).unwrap(), b"\0one");
        changes::undo(&top, &undo).unwrap();
        assert_eq!(std::fs::read(dir.join("pic.bin")).unwrap(), b"\0two");

        // The whole folder goes back to the mark, and forth again.
        let undo = discard_all(&top).unwrap().unwrap();
        assert_eq!((text("a.txt"), text("mine.txt"), text("gone.txt")), (mine.clone(), "mine\n".into(), "gone\n".into()));
        assert!(!dir.join("new.txt").exists());
        assert_eq!(std::fs::read(dir.join("secret")).unwrap(), b"2", "ignored files are left alone");
        assert_eq!(read_now().files, []);
        assert_eq!(discard_all(&top).unwrap(), None);
        changes::undo(&top, &undo).unwrap();
        assert_eq!(read_now(), all);

        // A new mark starts over; nothing of ours is left lying in the git folder.
        assert_eq!(set(&dir).map(|_| read_now().files), Ok(vec![]));
        let left = std::fs::read_dir(dir.join(".git")).unwrap().filter_map(Result::ok);
        assert_eq!(left.filter(|e| e.file_name().to_string_lossy().starts_with("wercode-index")).count(), 0);
        run_git(&["gc", "-q", "--prune=now"]);
        write("a.txt", b"short\n");
        assert_eq!(names(&read_now()), ["a.txt"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
