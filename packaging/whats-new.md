Wercode is the terminal-first code editor: your terminal in the middle of the window, with the files of your project, git, an editor and code checks around it. One native program written in Rust, for Windows, macOS and Linux. All it can do is in the [README](https://github.com/Werroks/Wercode#readme).

## What's new in 1.0.1

**What changed since a moment you marked**
- Press Ctrl+Shift+H before giving an agent a task. **Since the Mark**, in the tab with all changes, then shows only what changed after it, apart from what you had not committed yet. Commits the agent makes do not get in the way.
- Take back one piece, a file or everything since the mark, and undo that if you did not mean it. Your branches, history and staged files are not touched by the mark.

**Nothing typed is lost**
- Edits you have not saved come back after a crash or a power cut: the file opens with them, and you choose to keep or discard them.
- After a crash, a strip at the top opens the log. A mistake in `settings.toml` is shown there too, with its line.

**Commands in the terminal**
- Each command is marked at the left edge. Point at the mark to see how the command ended and how long it took, click it to copy the output, press Ctrl+Shift+PageUp or PageDown to go from one to the next. It works in PowerShell, bash, zsh and fish; in cmd only the prompts are marked.

**Git**
- **Amend** changes the last commit: its message, and staged files join it. If the commit is already on the remote, Wercode says so.
- **Stash** puts all changes aside, new files too; the list under the changes brings them back.

**Files**
- The button with an eye above the file tree shows what `.gitignore` leaves out, such as `.env`.

**Fixed**
- Text typed while a file was being saved counted as saved.
- The git panel could go back to an older state for a moment.
- In some languages a button of the "What's new" card ran over its edge.
