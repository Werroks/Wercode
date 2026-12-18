Wercode 1.0 is ready for everyday work. It is the terminal-first code editor: your terminal in the middle of the window, with the files of your project, git, an editor and code checks around it. One native program written in Rust, for Windows, macOS and Linux. All it can do is in the [README](https://github.com/Werroks/Wercode#readme).

## What's new in 1.0.0

**A dot when the agent is done**
- A terminal tab you are not looking at gets a blue dot when the agent in it is done or waits for you: when the program rings the bell or asks for a notification (OSC 9 or OSC 777, as Codex does), or when its output ran for a few seconds and went quiet, as Claude Code's does when it stops. The dot shows in the Ctrl+Tab switcher too and goes away when you open the tab.
- If the window is in the background, its taskbar button flashes; on macOS the Dock icon bounces.

**The shell's folder everywhere**
- New tabs and splits start in the folder the shell is in, and the tab is named after it, now also in cmd, Git Bash and every shell on macOS, not only in PowerShell and on Linux.

**Terminal**
- Typing `exit` in the last terminal closes the window, as in Windows Terminal. With other tabs open, it closes only its own.
- Paths with spaces in them are links too: `C:\Program Files\…`, a quoted path with a line number after it, the folder in a PowerShell prompt. Ctrl+click opens them (Cmd+click on a Mac).
- A selection dragged past the top or the bottom of a terminal scrolls its output, the faster the further you go.

**After an update**
- The first window after Wercode updated itself tells you, once, what is new in a small card.

**Also**
- A star for Wercode on GitHub is one click away: in Settings, at the bottom of the welcome screen and in the command palette.
- The Mac build is made on one machine, so a release no longer comes without its Mac files when GitHub is short of Mac runners.
- [CONTRIBUTING.md](https://github.com/Werroks/Wercode/blob/main/CONTRIBUTING.md) tells how to report a bug or send a change, [SECURITY.md](https://github.com/Werroks/Wercode/blob/main/SECURITY.md) how to report a vulnerability privately.
