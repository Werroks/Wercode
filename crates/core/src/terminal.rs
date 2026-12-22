//! A terminal session: a shell running in a PTY plus the emulated screen.
//!
//! The UI never touches `alacritty_terminal` types. It asks for a [`Frame`]
//! (a plain grid of coloured cells) and sends bytes, resizes and selections.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event as AEvent, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Boundary, Column, Direction, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::term::search::RegexSearch;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{self, Color, CursorShape, NamedColor};
use anyhow::{Context as _, Result};
use portable_pty::{ChildKiller, CommandBuilder, PtySize, native_pty_system};

use crate::commands::{Commands, Shown};
use crate::shell::Shell;
use crate::theme::{Rgb, TerminalColors};

/// Things the UI needs to hear about. Called from background threads.
#[derive(Debug, Clone)]
pub enum TermEvent {
    /// Screen content changed; repaint.
    Wakeup,
    Title(String),
    /// The program rang the bell or asked for a notification (OSC 9, OSC 777):
    /// an agent waiting for an answer, a long command that finished.
    Attention,
    /// The program asked to put text on the clipboard (OSC 52).
    ClipboardStore(String),
    /// The shell reported its working directory (shell integration).
    Cwd(PathBuf),
    /// The shell exited, with its exit code if known.
    Exit(Option<u32>),
}

pub struct SpawnOptions {
    pub shell: Shell,
    pub cwd: Option<PathBuf>,
    pub cols: u16,
    pub rows: u16,
    pub scrollback: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorKind {
    Block,
    Bar,
    Underline,
    Hollow,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameCell {
    pub c: char,
    pub fg: Rgb,
    pub bg: Rgb,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    /// Second half of a double-width character: draw nothing here.
    pub spacer: bool,
}

/// What is on screen right now, ready to paint.
#[derive(Debug, Clone)]
pub struct Frame {
    pub cols: usize,
    pub rows: usize,
    /// `rows * cols` cells, row by row.
    pub cells: Vec<FrameCell>,
    /// (row, col, shape) when the cursor is visible in the viewport.
    pub cursor: Option<(usize, usize, CursorKind)>,
    /// How many lines the view is scrolled back from the bottom.
    pub display_offset: usize,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Modes {
    pub app_cursor: bool,
    pub alt_screen: bool,
    pub bracketed_paste: bool,
    /// The program wants mouse events (any of the modes below).
    pub mouse_report: bool,
    /// Report motion while a button is held.
    pub mouse_drag: bool,
    /// Report all motion.
    pub mouse_motion: bool,
    /// Use the SGR encoding (`ESC [ < ...`) rather than the legacy one.
    pub mouse_sgr: bool,
    /// The Windows console takes key presses in its own encoding
    /// ([`crate::osc::Win32InputScanner`]).
    pub win32_input: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectKind {
    Cell,
    Word,
    Line,
}

#[derive(Clone, Copy)]
struct Size {
    cols: usize,
    rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

type Notify = Arc<dyn Fn(TermEvent) + Send + Sync>;
type Writer = Arc<Mutex<Box<dyn Write + Send>>>;

struct Listener {
    writer: Writer,
    notify: Notify,
}

impl EventListener for Listener {
    fn send_event(&self, event: AEvent) {
        match event {
            AEvent::PtyWrite(text) => {
                if let Ok(mut w) = self.writer.lock() {
                    let _ = w.write_all(text.as_bytes());
                    let _ = w.flush();
                }
            }
            AEvent::Title(t) => (self.notify)(TermEvent::Title(t)),
            AEvent::Bell => (self.notify)(TermEvent::Attention),
            AEvent::ClipboardStore(_, text) => (self.notify)(TermEvent::ClipboardStore(text)),
            AEvent::Wakeup => (self.notify)(TermEvent::Wakeup),
            _ => {}
        }
    }
}

pub struct Terminal {
    term: Arc<Mutex<Term<Listener>>>,
    writer: Writer,
    /// Sizes for the PTY; applied by a helper thread once resizing settles.
    pty_resize: Mutex<mpsc::Sender<PtySize>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    size: Mutex<Size>,
    pid: Option<u32>,
    cwd: Arc<Mutex<Option<PathBuf>>>,
    /// The Windows console asked for key presses in its own encoding.
    win32_input: Arc<AtomicBool>,
    /// Where the commands are. Locked only after `term`.
    commands: Arc<Mutex<Commands>>,
}

/// How long the window must stop changing size before the PTY is told.
/// Resizing a ConPTY on every frame of a drag makes the shell redraw in a storm.
const PTY_RESIZE_DELAY: Duration = Duration::from_millis(60);

impl Terminal {
    /// Starts the shell. `notify` is called from background threads, so it
    /// must only do something cheap such as sending on a channel.
    pub fn spawn(
        opts: SpawnOptions,
        notify: impl Fn(TermEvent) + Send + Sync + 'static,
    ) -> Result<Terminal> {
        let notify: Notify = Arc::new(notify);
        let cols = opts.cols.max(2);
        let rows = opts.rows.max(1);

        let pair = native_pty_system()
            .openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })
            .context("failed to open a pseudo-terminal")?;

        let mut cmd = CommandBuilder::new(&opts.shell.program);
        cmd.args(&opts.shell.args);
        if let Some(cwd) = opts.cwd.as_ref().filter(|p| p.is_dir()) {
            cmd.cwd(cwd);
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        cmd.env("TERM_PROGRAM", "wercode");
        // Replaces the version of an editor whose terminal started Wercode.
        cmd.env("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION"));
        for (name, value) in &opts.shell.env {
            cmd.env(name, value);
        }

        let mut child = pair
            .slave
            .spawn_command(cmd)
            .with_context(|| format!("failed to start {}", opts.shell.program.display()))?;
        drop(pair.slave);

        let killer = child.clone_killer();
        let pid = child.process_id();
        let cwd = Arc::new(Mutex::new(opts.cwd.clone().filter(|p| p.is_dir())));
        let win32_input = Arc::new(AtomicBool::new(false));
        let mut reader = pair.master.try_clone_reader().context("pty reader")?;
        let writer: Writer = Arc::new(Mutex::new(pair.master.take_writer().context("pty writer")?));

        let size = Size { cols: cols as usize, rows: rows as usize };
        let config = Config { scrolling_history: opts.scrollback, ..Config::default() };
        let listener = Listener { writer: writer.clone(), notify: notify.clone() };
        let term = Arc::new(Mutex::new(Term::new(config, &size, listener)));

        let commands: Arc<Mutex<Commands>> = Arc::default();

        // PTY -> emulator. One lock per chunk keeps the UI responsive under heavy output.
        {
            let term = term.clone();
            let notify = notify.clone();
            let cwd = cwd.clone();
            let win32_input = win32_input.clone();
            let commands = commands.clone();
            std::thread::Builder::new()
                .name("pty-reader".into())
                .spawn(move || {
                    let mut parser: ansi::Processor = ansi::Processor::new();
                    let mut osc = crate::osc::OscScanner::default();
                    let mut win32 = crate::osc::Win32InputScanner::default();
                    let mut buf = vec![0u8; 64 * 1024];
                    loop {
                        match reader.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                let found = osc.feed(&buf[..n]);
                                if let Ok(mut term) = term.lock() {
                                    // The emulator goes exactly as far as each mark.
                                    let mut from = 0;
                                    for &(to, mark) in &found.marks {
                                        parser.advance(&mut *term, &buf[from..to]);
                                        from = to;
                                        if let Ok(mut commands) = commands.lock() {
                                            commands.mark(mark, &mut term, Instant::now());
                                        }
                                    }
                                    parser.advance(&mut *term, &buf[from..n]);
                                    if let Ok(mut commands) = commands.lock() {
                                        commands.after_output(&mut term, Instant::now());
                                    }
                                }
                                if let Some(on) = win32.feed(&buf[..n]) {
                                    win32_input.store(on, Ordering::Release);
                                }
                                if let Some(dir) = found.cwd {
                                    if let Ok(mut cwd) = cwd.lock() {
                                        *cwd = Some(dir.clone());
                                    }
                                    notify(TermEvent::Cwd(dir));
                                }
                                if found.notification {
                                    notify(TermEvent::Attention);
                                }
                                notify(TermEvent::Wakeup);
                            }
                        }
                    }
                })
                .context("pty reader thread")?;
        }

        // Exit watcher. On Windows the reader does not reliably see EOF.
        {
            let notify = notify.clone();
            std::thread::Builder::new()
                .name("pty-wait".into())
                .spawn(move || {
                    let code = child.wait().ok().map(|s| s.exit_code());
                    notify(TermEvent::Exit(code));
                })
                .context("pty wait thread")?;
        }

        // PTY resizer. It owns the master end, so the PTY closes when the
        // `Terminal` (and with it the sender) is dropped.
        let (resize_tx, resize_rx) = mpsc::channel::<PtySize>();
        {
            let master = pair.master;
            std::thread::Builder::new()
                .name("pty-resize".into())
                .spawn(move || {
                    while let Ok(mut wanted) = resize_rx.recv() {
                        loop {
                            match resize_rx.recv_timeout(PTY_RESIZE_DELAY) {
                                Ok(newer) => wanted = newer,
                                Err(mpsc::RecvTimeoutError::Timeout) => break,
                                Err(mpsc::RecvTimeoutError::Disconnected) => return,
                            }
                        }
                        let _ = master.resize(wanted);
                    }
                })
                .context("pty resize thread")?;
        }

        Ok(Terminal {
            term,
            writer,
            pty_resize: Mutex::new(resize_tx),
            killer: Mutex::new(killer),
            size: Mutex::new(size),
            pid,
            cwd,
            win32_input,
            commands,
        })
    }

    /// Sends raw bytes to the shell.
    pub fn write(&self, bytes: &[u8]) {
        if let Ok(mut commands) = self.commands.lock() {
            commands.forget_choice();
        }
        if let Ok(mut w) = self.writer.lock() {
            let _ = w.write_all(bytes);
            let _ = w.flush();
        }
    }

    /// Pastes text, wrapped in bracketed-paste markers when the program asked for them.
    pub fn paste(&self, text: &str) {
        if self.modes().bracketed_paste {
            // Strip the end marker so pasted text cannot break out of the paste.
            let clean = text.replace("\x1b[201~", "");
            self.write(format!("\x1b[200~{clean}\x1b[201~").as_bytes());
        } else {
            self.write(text.replace("\r\n", "\r").replace('\n', "\r").as_bytes());
        }
    }

    pub fn size(&self) -> (usize, usize) {
        let s = self.size.lock().unwrap();
        (s.cols, s.rows)
    }

    /// Resizes screen and PTY. Does nothing when the size is unchanged.
    pub fn resize(&self, cols: u16, rows: u16) {
        let new = Size { cols: cols.max(2) as usize, rows: rows.max(1) as usize };
        {
            let mut size = self.size.lock().unwrap();
            if size.cols == new.cols && size.rows == new.rows {
                return;
            }
            *size = new;
        }
        if let Ok(mut term) = self.term.lock() {
            if let Ok(mut commands) = self.commands.lock() {
                commands.before_resize(&term, Instant::now());
            }
            term.resize(new);
        }
        if let Ok(tx) = self.pty_resize.lock() {
            let _ = tx.send(PtySize {
                rows: new.rows as u16,
                cols: new.cols as u16,
                pixel_width: 0,
                pixel_height: 0,
            });
        }
    }

    /// The shell's working directory: what the OS says where that is cheap to
    /// ask, else what shell integration last reported, else where it started.
    pub fn cwd(&self) -> Option<PathBuf> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(dir) = self.pid.and_then(crate::process::cwd_of) {
            return Some(dir);
        }
        self.cwd.lock().ok().and_then(|c| c.clone())
    }

    /// True while the shell is running something (it has child processes).
    /// Used to ask before closing a terminal that is in the middle of work.
    pub fn has_running_children(&self) -> bool {
        self.pid.is_some_and(crate::process::has_children)
    }

    /// Who reads the keys typed here, as far as a new line goes. Asks the
    /// system about the programs under the shell, so it is for a key now and
    /// then (Shift+Enter), not for every frame.
    pub fn key_reader(&self) -> crate::process::KeyReader {
        self.pid.map_or(crate::process::KeyReader::Console, crate::process::key_reader)
    }

    /// Whether Windows PowerShell 5.1 itself reads the keys
    /// ([`crate::process::old_powershell_reads`]).
    pub fn old_powershell_reads(&self) -> bool {
        self.pid.is_some_and(crate::process::old_powershell_reads)
    }

    /// The characters of one viewport row, one per column. The second half of
    /// a double-width character is `\0`.
    pub fn row_text(&self, row: usize) -> Vec<char> {
        let term = self.term.lock().unwrap();
        if row >= term.screen_lines() {
            return Vec::new();
        }
        let line = Line(row as i32 - term.grid().display_offset() as i32);
        (0..term.columns())
            .map(|col| {
                let cell = &term.grid()[line][Column(col)];
                if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                    '\0'
                } else {
                    cell.c
                }
            })
            .collect()
    }

    pub fn modes(&self) -> Modes {
        let term = self.term.lock().unwrap();
        let m = *term.mode();
        Modes {
            app_cursor: m.contains(TermMode::APP_CURSOR),
            alt_screen: m.contains(TermMode::ALT_SCREEN),
            bracketed_paste: m.contains(TermMode::BRACKETED_PASTE),
            mouse_report: m.intersects(TermMode::MOUSE_MODE),
            mouse_drag: m.contains(TermMode::MOUSE_DRAG),
            mouse_motion: m.contains(TermMode::MOUSE_MOTION),
            mouse_sgr: m.contains(TermMode::SGR_MOUSE),
            win32_input: self.win32_input.load(Ordering::Acquire),
        }
    }

    /// Scrolls the view through history. Positive is up (older output).
    pub fn scroll_lines(&self, lines: i32) {
        if let Ok(mut term) = self.term.lock() {
            term.scroll_display(Scroll::Delta(lines));
        }
    }

    /// The commands whose prompts are on screen, if the shell marks them.
    pub fn commands(&self) -> Vec<Shown> {
        let term = self.term.lock().unwrap();
        self.commands.lock().unwrap().shown(&term)
    }

    /// Goes to the command before (`older`) or after the one gone to last.
    pub fn step_command(&self, older: bool) -> bool {
        let mut term = self.term.lock().unwrap();
        self.commands.lock().unwrap().step(older, &mut term)
    }

    /// What a command printed: the numbered one, or the one gone to, or the last.
    pub fn command_output(&self, number: Option<u64>) -> Option<String> {
        let term = self.term.lock().unwrap();
        self.commands.lock().unwrap().output(number, &term)
    }

    /// How many lines the view is scrolled back from the bottom.
    pub fn display_offset(&self) -> usize {
        self.term.lock().map_or(0, |term| term.grid().display_offset())
    }

    pub fn scroll_to_bottom(&self) {
        if let Ok(mut term) = self.term.lock() {
            term.scroll_display(Scroll::Bottom);
        }
    }

    fn point(term: &Term<Listener>, row: usize, col: usize) -> Point {
        let offset = term.grid().display_offset() as i32;
        let col = col.min(term.columns().saturating_sub(1));
        Point::new(Line(row as i32 - offset), Column(col))
    }

    /// Starts a selection at a viewport cell. `right_half` says which half of
    /// the cell the pointer is in.
    pub fn select_start(&self, row: usize, col: usize, right_half: bool, kind: SelectKind) {
        let mut term = self.term.lock().unwrap();
        let point = Self::point(&term, row, col);
        let ty = match kind {
            SelectKind::Cell => SelectionType::Simple,
            SelectKind::Word => SelectionType::Semantic,
            SelectKind::Line => SelectionType::Lines,
        };
        let side = if right_half { Side::Right } else { Side::Left };
        term.selection = Some(Selection::new(ty, point, side));
    }

    pub fn select_update(&self, row: usize, col: usize, right_half: bool) {
        let mut term = self.term.lock().unwrap();
        let point = Self::point(&term, row, col);
        let side = if right_half { Side::Right } else { Side::Left };
        if let Some(sel) = term.selection.as_mut() {
            sel.update(point, side);
        }
    }

    pub fn clear_selection(&self) {
        self.term.lock().unwrap().selection = None;
    }

    /// Finds `text` in the output, screen and scrollback, going to older
    /// output (`older`) or newer from the last match, or from the bottom when
    /// there is none. The match is selected and scrolled into view. Lower-case
    /// text matches either case; a capital letter makes the case count.
    pub fn find(&self, text: &str, older: bool) -> bool {
        if text.is_empty() {
            return false;
        }
        let Ok(mut regex) = RegexSearch::new(&regex::escape(text)) else { return false };
        let mut term = self.term.lock().unwrap();
        let last = term.selection.as_ref().and_then(|s| s.to_range(&term));
        let origin = match (last, older) {
            // One cell past the last match, so it is not found again.
            (Some(range), true) => range.start.sub(&*term, Boundary::Grid, 1),
            (Some(range), false) => range.end.add(&*term, Boundary::Grid, 1),
            (None, true) => Point::new(term.bottommost_line(), term.last_column()),
            (None, false) => Point::new(term.topmost_line(), Column(0)),
        };
        let (direction, side) = if older { (Direction::Left, Side::Left) } else { (Direction::Right, Side::Right) };
        let Some(found) = term.search_next(&mut regex, origin, direction, side, None) else { return false };
        let mut selection = Selection::new(SelectionType::Simple, *found.start(), Side::Left);
        selection.update(*found.end(), Side::Right);
        term.selection = Some(selection);
        term.scroll_to_point(*found.start());
        true
    }

    /// The selected text, or `None` when nothing (or only whitespace-free emptiness) is selected.
    pub fn selection_text(&self) -> Option<String> {
        let term = self.term.lock().unwrap();
        term.selection_to_string().filter(|s| !s.is_empty())
    }

    /// Takes a snapshot of the visible screen with all colours resolved.
    pub fn frame(&self, palette: &TerminalColors) -> Frame {
        let term = self.term.lock().unwrap();
        let cols = term.columns();
        let rows = term.screen_lines();
        let content = term.renderable_content();
        let offset = content.display_offset as i32;
        let colors = content.colors;

        let blank = FrameCell {
            c: ' ',
            fg: palette.foreground,
            bg: palette.background,
            bold: false,
            italic: false,
            underline: false,
            strike: false,
            spacer: false,
        };
        let mut cells = vec![blank; cols * rows];

        for indexed in content.display_iter {
            let row = indexed.point.line.0 + offset;
            let col = indexed.point.column.0;
            if row < 0 || row as usize >= rows || col >= cols {
                continue;
            }
            let cell = indexed.cell;
            let flags = cell.flags;
            let mut fg = resolve(cell.fg, palette, colors);
            let mut bg = resolve(cell.bg, palette, colors);
            if flags.contains(Flags::DIM) {
                fg = fg.dim();
            }
            if flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if content.selection.is_some_and(|s| s.contains(indexed.point)) {
                bg = palette.selection;
                fg = palette.foreground;
            }
            if flags.contains(Flags::HIDDEN) {
                fg = bg;
            }
            cells[row as usize * cols + col] = FrameCell {
                c: cell.c,
                fg,
                bg,
                bold: flags.contains(Flags::BOLD),
                italic: flags.contains(Flags::ITALIC),
                underline: flags.intersects(Flags::ALL_UNDERLINES),
                strike: flags.contains(Flags::STRIKEOUT),
                spacer: flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER),
            };
        }

        let cursor = {
            let row = content.cursor.point.line.0 + offset;
            let col = content.cursor.point.column.0;
            let kind = match content.cursor.shape {
                CursorShape::Block => Some(CursorKind::Block),
                CursorShape::Beam => Some(CursorKind::Bar),
                CursorShape::Underline => Some(CursorKind::Underline),
                CursorShape::HollowBlock => Some(CursorKind::Hollow),
                CursorShape::Hidden => None,
            };
            match kind {
                Some(kind) if row >= 0 && (row as usize) < rows && col < cols => {
                    Some((row as usize, col, kind))
                }
                _ => None,
            }
        };

        Frame { cols, rows, cells, cursor, display_offset: content.display_offset }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        if let Ok(mut k) = self.killer.lock() {
            let _ = k.kill();
        }
    }
}

fn resolve(color: Color, palette: &TerminalColors, overrides: &Colors) -> Rgb {
    let from = |c: ansi::Rgb| Rgb(c.r, c.g, c.b);
    match color {
        Color::Spec(rgb) => from(rgb),
        Color::Indexed(i) => overrides[i as usize].map(from).unwrap_or_else(|| palette.indexed(i)),
        Color::Named(name) => {
            if let Some(rgb) = overrides[name] {
                return from(rgb);
            }
            let n = name as usize;
            match name {
                _ if n < 16 => palette.ansi[n],
                NamedColor::Foreground | NamedColor::BrightForeground => palette.foreground,
                NamedColor::Background => palette.background,
                NamedColor::Cursor => palette.cursor,
                NamedColor::DimForeground => palette.foreground.dim(),
                _ => {
                    let i = n.saturating_sub(NamedColor::DimBlack as usize);
                    palette.ansi[i.min(7)].dim()
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn text(frame: &Frame) -> String {
        frame
            .cells
            .chunks(frame.cols)
            .map(|row| row.iter().map(|c| c.c).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn runs_a_shell_and_shows_its_output() {
        let palette = crate::theme::load("black").terminal;
        let (tx, rx) = mpsc::channel();
        let term = Terminal::spawn(
            SpawnOptions {
                shell: crate::shell::resolve("auto", &[]),
                cwd: None,
                cols: 80,
                rows: 24,
                scrollback: 100,
            },
            move |e| {
                let _ = tx.send(e);
            },
        )
        .unwrap();

        // Built from two parts so the typed command itself does not match.
        term.write(b"echo wer\"\"code-ok\r");
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut seen = false;
        while Instant::now() < deadline && !seen {
            let _ = rx.recv_timeout(Duration::from_millis(200));
            seen = text(&term.frame(&palette)).contains("wercode-ok");
        }
        assert!(seen, "screen was:\n{}", text(&term.frame(&palette)));

        // Finding selects the match; lower case matches either case, a
        // capital makes the case count.
        assert!(term.find("WERCODE-ok".to_lowercase().as_str(), true));
        assert_eq!(term.selection_text().as_deref(), Some("wercode-ok"));
        assert!(!term.find("Wercode-OK", true));
        assert!(!term.find("", true));

        term.resize(100, 30);
        assert_eq!(term.size(), (100, 30));
        let f = term.frame(&palette);
        assert_eq!((f.cols, f.rows), (100, 30));
    }

    /// Starts `shell`, waits for its first report of where it is, types the
    /// `cd` line `cd` makes for the temp folder and waits for that report.
    #[cfg(windows)]
    fn reports_its_directory(shell: crate::shell::Shell, cd: impl Fn(&str) -> String) {
        let target = std::env::temp_dir();
        let target = std::fs::canonicalize(&target).unwrap_or(target);
        let (tx, rx) = mpsc::channel();
        let term = Terminal::spawn(
            SpawnOptions { shell, cwd: None, cols: 80, rows: 24, scrollback: 100 },
            move |e| {
                let _ = tx.send(e);
            },
        )
        .unwrap();
        let same = |a: &std::path::Path| {
            std::fs::canonicalize(a).map(|a| a == target).unwrap_or(false)
        };
        let deadline = Instant::now() + Duration::from_secs(90);
        // The report must not ring the bell: that would mark the tab at every prompt.
        let next = || {
            let event = rx.recv_timeout(Duration::from_millis(200));
            assert!(!matches!(event, Ok(TermEvent::Attention)), "the prompt rang the bell");
            event
        };

        // The first report comes with the first prompt. Typing before it can
        // lose the keys on a slow machine: the shell is still starting.
        let mut ready = false;
        while Instant::now() < deadline && !ready {
            ready = matches!(next(), Ok(TermEvent::Cwd(_)));
        }
        let palette = crate::theme::load("black").terminal;
        assert!(ready, "the shell never showed a prompt; screen was:\n{}", text(&term.frame(&palette)));

        // Typed without the `\\?\` prefix `canonicalize` adds: nobody types it.
        let typed = target.display().to_string();
        let typed = typed.strip_prefix(r"\\?\").unwrap_or(&typed);
        term.write(cd(typed).as_bytes());

        let mut seen = false;
        while Instant::now() < deadline && !seen {
            if let Ok(TermEvent::Cwd(dir)) = next() {
                seen = same(&dir);
            }
        }
        // And the prompt after it.
        let quiet = Instant::now() + Duration::from_secs(1);
        while Instant::now() < quiet {
            let _ = next();
        }
        assert!(
            seen,
            "no directory report; last known: {:?}; screen was:\n{}",
            term.cwd(),
            text(&term.frame(&palette))
        );
        assert!(term.cwd().is_some_and(|d| same(&d)));
    }

    /// With shell integration the shell tells us where it is after `cd`.
    #[cfg(windows)]
    #[test]
    fn powershell_reports_its_directory() {
        let shell = crate::shell::with_integration(crate::shell::resolve("auto", &[]));
        if !shell.args.iter().any(|a| a == "-NoExit") {
            return; // No PowerShell on this machine.
        }
        reports_its_directory(shell, |dir| format!("cd '{dir}'\r"));
    }

    /// Runs a command that prints two lines and one that fails, and looks
    /// for both with their output. `codes` says whether the shell tells how
    /// a command went.
    fn marks_its_commands(shell: crate::shell::Shell, print: &str, fail: &str, codes: bool) {
        use crate::commands::Outcome;
        let palette = crate::theme::load("black").terminal;
        let term = Terminal::spawn(SpawnOptions { shell, cwd: None, cols: 100, rows: 40, scrollback: 500 }, |_| {}).unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        let wait = |what: &str, ready: &dyn Fn() -> bool| {
            while !ready() {
                assert!(Instant::now() < deadline, "no {what}; screen was:\n{}\n{:?}", text(&term.frame(&palette)), term.commands());
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        wait("prompt", &|| !term.commands().is_empty());
        std::thread::sleep(Duration::from_millis(300));
        term.write(format!("{print}\r").as_bytes());
        wait("second prompt", &|| term.commands().len() >= 2);
        // The Windows console prints everything again in the new size.
        term.resize(120, 40);
        std::thread::sleep(Duration::from_millis(700));
        wait("prompts after a resize", &|| term.commands().len() >= 2);
        wait("output", &|| term.command_output(None).is_some_and(|out| out.contains("one") && !out.contains("echo")));
        term.write(format!("{fail}\r").as_bytes());
        wait("third prompt", &|| term.commands().len() >= 3);
        // Enter alone is not a command.
        term.write(b"\r");
        wait("fourth prompt", &|| term.commands().len() >= 4);
        if codes {
            let went: Vec<_> = term.commands().into_iter().filter_map(|c| c.outcome).collect();
            assert_eq!(went.len(), 2, "{went:?}");
            assert_eq!(went[0], Outcome::Done(Some(0)));
            assert!(matches!(went[1], Outcome::Done(Some(code)) if code != 0), "{went:?}");
            assert!(term.step_command(true) && term.step_command(true));
            assert!(term.command_output(None).unwrap().starts_with("one"), "{:?}", term.command_output(None));
        }
    }

    #[cfg(windows)]
    #[test]
    fn powershell_marks_its_commands() {
        for name in ["pwsh.exe", "powershell.exe"] {
            let shell = crate::shell::resolve(name, &[]);
            if crate::shell::available().iter().any(|f| f.setting.to_lowercase().ends_with(name)) {
                marks_its_commands(crate::shell::with_integration(shell), "echo one; echo two", "cmd /c exit 3", true);
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn cmd_marks_its_prompts() {
        let program = std::env::var_os("ComSpec").map(PathBuf::from).unwrap_or_else(|| "cmd.exe".into());
        let shell = crate::shell::with_integration(crate::shell::Shell { program, ..Default::default() });
        marks_its_commands(shell, "echo one& echo two", "cmd /c exit 3", false);
    }

    /// bash and zsh, wherever they are found.
    #[test]
    fn unix_shells_mark_their_commands() {
        for found in crate::shell::available() {
            // Git Bash; on macOS bash is too old to say when a command starts.
            let old = cfg!(target_os = "macos") && found.name == "bash";
            if ["Git Bash", "bash", "zsh"].contains(&found.name) {
                let shell = crate::shell::with_integration(crate::shell::resolve(&found.setting, &[]));
                marks_its_commands(shell, "echo one; echo two", "false", !old);
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn cmd_reports_its_directory() {
        let program = std::env::var_os("ComSpec").map(PathBuf::from).unwrap_or_else(|| "cmd.exe".into());
        let shell = crate::shell::with_integration(crate::shell::Shell { program, ..Default::default() });
        reports_its_directory(shell, |dir| format!("cd /d \"{dir}\"\r"));
    }

    #[cfg(windows)]
    #[test]
    fn git_bash_reports_its_directory() {
        let Some(program) = std::env::var_os("ProgramFiles")
            .map(|dir| PathBuf::from(dir).join("Git").join("bin").join("bash.exe"))
            .filter(|p| p.is_file())
        else {
            return; // No Git for Windows on this machine.
        };
        let shell = crate::shell::with_integration(crate::shell::Shell { program, ..Default::default() });
        reports_its_directory(shell, |dir| format!("cd '{}'\r", dir.replace('\\', "/")));
    }

    /// On macOS and Linux the system says where a shell is: no integration needed.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn the_system_says_where_the_shell_is() {
        let target = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        let shell = crate::shell::Shell { program: "/bin/sh".into(), ..Default::default() };
        let term = Terminal::spawn(SpawnOptions { shell, cwd: None, cols: 80, rows: 24, scrollback: 100 }, |_| {})
            .unwrap();
        term.write(format!("cd '{}'\r", target.display()).as_bytes());
        let deadline = Instant::now() + Duration::from_secs(30);
        let there = || term.cwd().and_then(|d| std::fs::canonicalize(d).ok()) == Some(target.clone());
        while Instant::now() < deadline && !there() {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(there(), "the shell is in {:?}", term.cwd());
    }
}
