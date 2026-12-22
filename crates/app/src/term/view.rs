//! The terminal widget: paints a [`Frame`] and feeds input back to the shell.

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use wercode_core::activity::{Activity, Quiet};
use wercode_core::terminal::{
    CursorKind, Frame, FrameCell, SelectKind, SpawnOptions, TermEvent, Terminal,
};
use wercode_core::commands::{Outcome, Shown};
use wercode_core::fs_ops;
use wercode_core::links::{self, Link, LinkTarget};
use wercode_core::pasted;
use wercode_core::theme::Rgb;

use super::mouse::{self, Kind as MouseKind};
use super::{CopyCommandOutput, Find, NextCommand, PreviousCommand, SendBackTab, SendTab, input};
use crate::theme::{AppState, hsla};
use wercode_core::i18n::{t, tf};

const PADDING: f32 = 8.0;
const BLINK_INTERVAL: Duration = Duration::from_millis(530);
/// How often the output scrolls under a selection dragged past an edge.
const AUTOSCROLL_TICK: Duration = Duration::from_millis(50);
/// The most lines it scrolls at a time, however far past the edge the pointer is.
const AUTOSCROLL_MAX: i32 = 10;

/// Where the grid was last painted, for turning pointer positions into cells.
#[derive(Clone, Copy, Default)]
struct Metrics {
    origin: Point<Pixels>,
    cell_w: Pixels,
    line_h: Pixels,
    /// The cursor's cell (row, column) in the last frame, if it shows.
    cursor: Option<(usize, usize)>,
}

pub enum TerminalViewEvent {
    TitleChanged,
    /// The shell exited, with its exit code if known.
    Exited(Option<u32>),
    /// The user clicked a file path in the output.
    OpenPath { path: PathBuf, line: Option<u32>, col: Option<u32> },
    /// The program wants to be looked at: it rang the bell, asked for a
    /// notification, or went quiet after working a while.
    Attention,
}

/// The field for finding text in the output.
struct FindBar {
    input: Entity<InputState>,
    /// The last look found nothing.
    missed: bool,
    _subscription: Subscription,
}

pub struct TerminalView {
    term: Option<Arc<Terminal>>,
    focus: FocusHandle,
    metrics: Rc<Cell<Metrics>>,
    /// Short name of the shell program, shown in the tab.
    shell_name: SharedString,
    /// The shell is PowerShell, whose command lines differ from the others'.
    powershell: bool,
    title: SharedString,
    error: Option<SharedString>,
    exit_code: Option<Option<u32>>,
    selecting: bool,
    scroll_remainder: f32,
    /// The link under the pointer while the open-link modifier is held: (row, link).
    hover: Option<(usize, Link)>,
    /// Button being reported to a program that asked for mouse events.
    reported_button: Option<u8>,
    last_reported_cell: Option<(usize, usize)>,
    blink_on: bool,
    focused: bool,
    _blink: Task<()>,
    dirty: Arc<AtomicBool>,
    _events: Option<Task<()>>,
    /// The field for finding text in the output, while it is open.
    find: Option<FindBar>,
    /// The shell asked for when it was opened; `None` is the settings' one.
    chosen_shell: Option<String>,
    /// What an input method (Chinese, Japanese, Korean) is composing and
    /// has not handed over yet. It is drawn at the cursor; the shell gets
    /// only the finished text.
    marked: Option<String>,
    /// `marked` as last drawn, for placing the input method's window.
    marked_line: Rc<RefCell<Option<ShapedLine>>>,
    /// When the output last went on and stopped.
    activity: Activity,
    /// A wait for the output to stop is running.
    watching_quiet: bool,
    /// Where the pointer is while a selection is dragged past the top or the
    /// bottom of the grid.
    drag_out: Option<Point<Pixels>>,
    /// The output is scrolling under such a selection.
    autoscrolling: bool,
}

impl EventEmitter<TerminalViewEvent> for TerminalView {}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TerminalView {
    /// A terminal running `shell` (a setting such as "pwsh" or a path), or
    /// the shell in the settings when it is `None`.
    pub fn with_shell(cwd: Option<PathBuf>, chosen: Option<String>, cx: &mut Context<Self>) -> Self {
        let settings = cx.global::<AppState>().settings.clone();
        let shell = match &chosen {
            Some(setting) => wercode_core::shell::resolve(setting, &[]),
            None => wercode_core::shell::resolve(&settings.shell, &settings.shell_args),
        };
        let title: SharedString = shell
            .program
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "shell".into())
            .into();

        let dirty = Arc::new(AtomicBool::new(false));
        let (tx, mut rx) = mpsc::unbounded::<TermEvent>();
        let notify = {
            let dirty = dirty.clone();
            move |event: TermEvent| {
                // Many wakeups between two frames collapse into one message.
                if matches!(event, TermEvent::Wakeup) && dirty.swap(true, Ordering::AcqRel) {
                    return;
                }
                let _ = tx.unbounded_send(event);
            }
        };

        let powershell = shell.is_powershell();
        let shell = if settings.shell_integration {
            wercode_core::shell::with_integration(shell)
        } else {
            shell
        };
        let spawned = Terminal::spawn(
            SpawnOptions { shell, cwd, cols: 80, rows: 24, scrollback: settings.scrollback },
            notify,
        );
        let (term, error) = match spawned {
            Ok(t) => (Some(Arc::new(t)), None),
            Err(e) => (None, Some(SharedString::from(format!("{e:#}")))),
        };

        let events = cx.spawn(async move |this, cx| {
            while let Some(event) = rx.next().await {
                if this.update(cx, |this, cx| this.on_term_event(event, cx)).is_err() {
                    break;
                }
            }
        });

        // The cursor blinks only in the focused terminal, so idle and
        // background terminals cost no repaints.
        let blink = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(BLINK_INTERVAL).await;
                let alive = this.update(cx, |this, cx| {
                    this.blink_on = !this.blink_on;
                    if this.focused && cx.global::<AppState>().settings.cursor_blink {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });

        Self {
            term,
            focus: cx.focus_handle(),
            metrics: Rc::new(Cell::new(Metrics::default())),
            shell_name: title.clone(),
            powershell,
            title,
            error,
            exit_code: None,
            selecting: false,
            scroll_remainder: 0.0,
            hover: None,
            reported_button: None,
            last_reported_cell: None,
            blink_on: true,
            focused: false,
            _blink: blink,
            dirty,
            _events: Some(events),
            find: None,
            chosen_shell: chosen,
            marked: None,
            marked_line: Rc::new(RefCell::new(None)),
            activity: Activity::default(),
            watching_quiet: false,
            drag_out: None,
            autoscrolling: false,
        }
    }

    /// The name for this terminal's tab: the program's title, or the shell
    /// name when the title is only the path of the shell executable.
    pub fn label(&self) -> SharedString {
        let title = self.title.as_ref();
        let is_exe_path = (title.contains('\\') || title.contains('/'))
            && Path::new(title).extension().is_some_and(|e| e.eq_ignore_ascii_case("exe"));
        let name = if title.trim().is_empty() || is_exe_path {
            self.shell_name.clone()
        } else {
            self.title.clone()
        };
        // Tell tabs apart by where their shell is.
        match self.cwd().and_then(|d| d.file_name().map(|n| n.to_string_lossy().into_owned())) {
            Some(dir) if name == self.shell_name => format!("{name} \u{b7} {dir}").into(),
            _ => name,
        }
    }

    /// Columns and rows of the grid, as last laid out.
    #[cfg(test)]
    pub fn grid_size(&self) -> Option<(usize, usize)> {
        self.term.as_ref().map(|t| t.size())
    }

    /// Every row on screen run together, so a wrapped line reads as one.
    #[cfg(test)]
    pub fn screen_text(&self) -> String {
        let Some(term) = &self.term else { return String::new() };
        (0..term.size().1).flat_map(|row| term.row_text(row)).collect()
    }

    /// The shell's working directory, when known.
    pub fn cwd(&self) -> Option<PathBuf> {
        self.term.as_ref().and_then(|t| t.cwd())
    }

    pub fn has_exited(&self) -> bool {
        self.term.is_none() || self.exit_code.is_some()
    }

    /// True when closing this terminal would kill a program the shell is running.
    pub fn is_busy(&self) -> bool {
        !self.has_exited() && self.term.as_ref().is_some_and(|t| t.has_running_children())
    }

    fn send(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        let Some(term) = &self.term else { return };
        if self.exit_code.is_some() {
            return;
        }
        term.clear_selection();
        term.scroll_to_bottom();
        term.write(bytes);
        self.blink_on = true;
        cx.notify();
    }

    /// Types text into the shell as if pasted (used for inserting file paths).
    pub fn insert_text(&self, text: &str) {
        if let Some(term) = &self.term {
            term.paste(text);
        }
    }

    /// Types a command into the shell and presses Enter.
    pub fn is_powershell(&self) -> bool {
        self.powershell
    }

    pub fn run(&self, command: &str) {
        if let Some(term) = &self.term {
            term.write(format!("{command}\r").as_bytes());
        }
    }

    fn on_term_event(&mut self, event: TermEvent, cx: &mut Context<Self>) {
        match event {
            TermEvent::Wakeup => {
                self.dirty.store(false, Ordering::Release);
                self.activity.output(cx.background_executor().now());
                self.watch_for_quiet(cx);
                cx.notify();
            }
            TermEvent::Title(t) => {
                self.title = t.into();
                cx.emit(TerminalViewEvent::TitleChanged);
                cx.notify();
            }
            TermEvent::Attention => cx.emit(TerminalViewEvent::Attention),
            TermEvent::ClipboardStore(text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            TermEvent::Cwd(_) => {
                // The tab label shows the directory.
                cx.emit(TerminalViewEvent::TitleChanged);
            }
            TermEvent::Exit(code) => {
                self.exit_code = Some(code);
                cx.emit(TerminalViewEvent::Exited(code));
                cx.notify();
            }
        }
    }

    /// Waits for the output to stop, and asks to be looked at if it stops
    /// after going on long enough to be work.
    fn watch_for_quiet(&mut self, cx: &mut Context<Self>) {
        if self.watching_quiet {
            return;
        }
        self.watching_quiet = true;
        cx.spawn(async move |this, cx| {
            loop {
                let Ok(quiet) = this.update(cx, |this, cx| this.activity.check(cx.background_executor().now()))
                else {
                    return;
                };
                match quiet {
                    Quiet::Wait(left) => cx.background_executor().timer(left).await,
                    Quiet::Finished | Quiet::Nothing => {
                        let _ = this.update(cx, |this, cx| {
                            this.watching_quiet = false;
                            if quiet == Quiet::Finished && this.exit_code.is_none() {
                                cx.emit(TerminalViewEvent::Attention);
                            }
                        });
                        return;
                    }
                }
            }
        })
        .detach();
    }

    /// The pointer moved anywhere in the window. A selection follows it even
    /// out of the terminal; past the top or the bottom of the grid the output
    /// scrolls under it until the pointer comes back or the button is let go.
    fn drag_selection(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        if !self.selecting {
            return;
        }
        if let Some(term) = &self.term
            && let Some((row, col, right)) = self.cell_at(position)
        {
            term.select_update(row, col, right);
            cx.notify();
        }
        self.drag_out = (self.past_edge(position) != 0).then_some(position);
        if self.drag_out.is_none() || self.autoscrolling {
            return;
        }
        self.autoscrolling = true;
        cx.spawn(async move |this, cx| {
            loop {
                let Ok(going) = this.update(cx, |this, cx| this.autoscroll(cx)) else { return };
                if !going {
                    break;
                }
                cx.background_executor().timer(AUTOSCROLL_TICK).await;
            }
            let _ = this.update(cx, |this, _| this.autoscrolling = false);
        })
        .detach();
    }

    /// Lines the pointer is above (positive) or below (negative) the grid.
    fn past_edge(&self, position: Point<Pixels>) -> i32 {
        let m = self.metrics.get();
        let Some(term) = &self.term else { return 0 };
        if m.line_h <= px(0.) {
            return 0;
        }
        let top = m.origin.y;
        let bottom = top + m.line_h * term.size().1 as f32;
        let lines = |distance: Pixels| ((distance / m.line_h).ceil() as i32).clamp(1, AUTOSCROLL_MAX);
        if position.y < top {
            lines(top - position.y)
        } else if position.y >= bottom {
            -lines(position.y - bottom + px(1.))
        } else {
            0
        }
    }

    /// One step of scrolling under a selection dragged past an edge. False
    /// once there is nothing more to do.
    fn autoscroll(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(position) = self.drag_out.filter(|_| self.selecting) else { return false };
        let Some(term) = self.term.clone() else { return false };
        let lines = self.past_edge(position);
        if lines == 0 {
            return false;
        }
        term.scroll_lines(lines);
        if let Some((row, col, right)) = self.cell_at(position) {
            term.select_update(row, col, right);
        }
        cx.notify();
        true
    }

    /// The middle of a cell on screen, where a test points the mouse.
    #[cfg(test)]
    pub fn cell_center(&self, row: usize, col: usize) -> Point<Pixels> {
        let m = self.metrics.get();
        point(m.origin.x + m.cell_w * (col as f32 + 0.5), m.origin.y + m.line_h * (row as f32 + 0.5))
    }

    /// How many lines the output is scrolled back.
    #[cfg(test)]
    pub fn scrolled_back(&self) -> usize {
        self.term.as_ref().map_or(0, |t| t.display_offset())
    }

    #[cfg(test)]
    pub fn selection_text(&self) -> Option<String> {
        self.term.as_ref().and_then(|t| t.selection_text())
    }

    fn cell_at(&self, pos: Point<Pixels>) -> Option<(usize, usize, bool)> {
        let m = self.metrics.get();
        if m.cell_w <= px(0.) || m.line_h <= px(0.) {
            return None;
        }
        let (cols, rows) = self.term.as_ref()?.size();
        let x = ((pos.x - m.origin.x) / m.cell_w).max(0.0);
        let y = ((pos.y - m.origin.y) / m.line_h).max(0.0);
        let col = (x.floor() as usize).min(cols.saturating_sub(1));
        let row = (y.floor() as usize).min(rows.saturating_sub(1));
        Some((row, col, x.fract() > 0.5))
    }

    fn copy_selection(&self, cx: &mut Context<Self>) -> bool {
        let Some(text) = self.term.as_ref().and_then(|t| t.selection_text()) else {
            return false;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        true
    }

    /// Pastes what the clipboard holds: text as it is; copied files and
    /// pictures as paths, since a terminal passes only text on.
    fn paste_clipboard(&self, cx: &mut Context<Self>) {
        let Some(term) = self.term.clone() else { return };
        let Some(item) = cx.read_from_clipboard() else { return };
        let text: String = item
            .entries()
            .iter()
            .filter_map(|entry| match entry {
                ClipboardEntry::String(string) => Some(string.text().as_str()),
                _ => None,
            })
            .collect();
        if !text.is_empty() {
            term.scroll_to_bottom();
            term.paste(&text);
            return;
        }
        let cwd = self.cwd();
        for entry in item.entries() {
            match entry {
                ClipboardEntry::ExternalPaths(files) => {
                    let paths: Vec<String> =
                        files.paths().iter().map(|path| fs_ops::for_shell(path, cwd.as_deref())).collect();
                    term.scroll_to_bottom();
                    term.paste(&format!("{} ", paths.join(" ")));
                    return;
                }
                ClipboardEntry::Image(picture) => {
                    self.paste_picture(picture.bytes.clone(), picture.format.extension(), cx);
                    return;
                }
                ClipboardEntry::String(_) => {}
            }
        }
    }

    /// Saves a pasted picture to a file, away from the window's thread, and
    /// pastes its path. Claude Code and other agents attach a pasted path to
    /// a picture as the picture.
    fn paste_picture(&self, bytes: Vec<u8>, extension: &'static str, cx: &mut Context<Self>) {
        let saving = cx
            .background_executor()
            .spawn(async move { pasted::save(&bytes, extension, &pasted::folder()) });
        cx.spawn(async move |this, cx| {
            let path = match saving.await {
                Ok(path) => path,
                Err(error) => {
                    log::error!("could not save the pasted picture: {error}");
                    return;
                }
            };
            let _ = this.update(cx, |this, _| {
                let Some(term) = &this.term else { return };
                term.scroll_to_bottom();
                // The path alone is the paste, so it is read as a picture; the
                // space after it is typed, ready for the next words.
                term.paste(&fs_ops::for_shell(&path, None));
                term.write(b" ");
            });
        })
        .detach();
    }

    /// Opens the field for finding text in the output, with the selected
    /// text in it, or puts the keyboard back in it.
    /// The shell this terminal was opened with, when it is not the default.
    pub fn chosen_shell(&self) -> Option<String> {
        self.chosen_shell.clone()
    }

    pub fn step_command(&mut self, older: bool, cx: &mut Context<Self>) {
        if self.term.as_ref().is_some_and(|term| term.step_command(older)) {
            cx.notify();
        }
    }

    /// Copies what a command printed: the numbered one, else the one gone
    /// to, else the last.
    pub fn copy_output(&mut self, number: Option<u64>, cx: &mut Context<Self>) {
        if let Some(text) = self.term.as_ref().and_then(|term| term.command_output(number)) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// A bar left of each command on screen: grey, red for one that failed,
    /// coloured while it runs. The one gone to is tinted all across.
    fn render_commands(&self, line_h: Pixels, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(term) = self.term.as_ref() else { return Vec::new() };
        let ui = &cx.global::<AppState>().scheme.ui;
        let (muted, danger, accent) = (hsla(ui.border_input), hsla(ui.danger), hsla(ui.accent));
        let mut drawn = Vec::new();
        for command in term.commands() {
            let top = px(PADDING) + line_h * command.row as f32;
            if command.chosen {
                drawn.push(div().absolute().top(top).left_0().w_full().h(line_h).bg(accent.opacity(0.15)).into_any_element());
            }
            let Some(outcome) = command.outcome else { continue };
            let color = match outcome {
                Outcome::Running => accent,
                Outcome::Done(Some(code)) if code != 0 => danger,
                Outcome::Done(_) => muted,
            };
            let number = command.number;
            drawn.push(
                div()
                    .id(("command", number))
                    .test_support()
                    .absolute()
                    .top(top)
                    .left_0()
                    .w(px(PADDING))
                    .h(line_h)
                    .py(px(2.))
                    .pl(px(2.))
                    .cursor_pointer()
                    // A press here must not start a selection.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.copy_output(Some(number), cx)))
                    .tooltip(move |window, cx| {
                        Tooltip::element(move |_, _| v_flex().children(about(&command).into_iter().map(|line| div().child(line))))
                            .build(window, cx)
                    })
                    .child(div().w(px(3.)).h_full().rounded_sm().bg(color))
                    .into_any_element(),
            );
        }
        drawn
    }

    pub fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(bar) = &self.find {
            bar.input.update(cx, |input, cx| {
                input.focus(window, cx);
                input.select_all(window, cx);
            });
            return;
        }
        let selected = self.term.as_ref().and_then(|t| t.selection_text()).filter(|s| !s.contains('\n'));
        let input = cx.new(|cx| {
            let input = InputState::new(window, cx).placeholder(t("Find in this terminal"));
            match selected {
                Some(text) => input.default_value(text),
                None => input,
            }
        });
        let subscription = cx.subscribe_in(&input, window, |this, input, event: &InputEvent, _, cx| match event {
            // Each change looks again from the newest output.
            InputEvent::Change => {
                let text = input.read(cx).value().to_string();
                if let Some(term) = &this.term {
                    term.clear_selection();
                }
                this.find_next(&text, true, cx);
            }
            InputEvent::PressEnter { .. } => {
                let text = input.read(cx).value().to_string();
                this.find_next(&text, true, cx);
            }
            _ => {}
        });
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        self.find = Some(FindBar { input, missed: false, _subscription: subscription });
        cx.notify();
    }

    fn find_next(&mut self, text: &str, older: bool, cx: &mut Context<Self>) {
        let found = self.term.as_ref().is_some_and(|term| term.find(text, older));
        if let Some(bar) = &mut self.find {
            bar.missed = !found && !text.is_empty();
        }
        cx.notify();
    }

    fn step_find(&mut self, older: bool, cx: &mut Context<Self>) {
        let Some(bar) = &self.find else { return };
        let text = bar.input.read(cx).value().to_string();
        self.find_next(&text, older, cx);
    }

    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn render_find(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let bar = self.find.as_ref()?;
        let theme = cx.theme();
        Some(
            h_flex()
                .id("terminal-find")
                .test_support()
                .absolute()
                .top(px(6.))
                .right(px(14.))
                .w(px(330.))
                .gap_1()
                .p_1()
                .rounded_md()
                .border_1()
                .border_color(if bar.missed { theme.danger } else { theme.border })
                .bg(theme.popover)
                .shadow_md()
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" {
                        this.close_find(window, cx);
                        cx.stop_propagation();
                    }
                }))
                .child(div().flex_1().min_w_0().child(Input::new(&bar.input).small()))
                .when(bar.missed, |d| d.child(div().flex_none().text_xs().text_color(theme.danger).child(t("No results."))))
                .child(
                    Button::new("terminal-find-older")
                        .ghost()
                        .xsmall()
                        .icon(IconName::ArrowUp)
                        .tooltip(t("Older match (Enter)"))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.step_find(true, cx))),
                )
                .child(
                    Button::new("terminal-find-newer")
                        .ghost()
                        .xsmall()
                        .icon(IconName::ArrowDown)
                        .tooltip(t("Newer match"))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.step_find(false, cx))),
                )
                .child(
                    Button::new("terminal-find-close")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .tooltip(t("Close (Esc)"))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.close_find(window, cx))),
                )
                .into_any_element(),
        )
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(term) = self.term.clone() else { return };
        let ks = &event.keystroke;
        let m = &ks.modifiers;
        let key = ks.key.as_str();
        if std::env::var_os("WERCODE_DEBUG_KEYS").is_some() {
            eprintln!("key={:?} char={:?} mods={:?}", ks.key, ks.key_char, ks.modifiers);
        }

        // Ctrl+Shift+<key> and Alt-less app shortcuts stay with the app.
        if m.control && m.shift && !m.alt {
            match key {
                "c" => {
                    self.copy_selection(cx);
                    cx.stop_propagation();
                    return;
                }
                "v" => {
                    self.paste_clipboard(cx);
                    cx.stop_propagation();
                    return;
                }
                _ => return,
            }
        }
        if m.shift && !m.control && !m.alt {
            let (_, rows) = term.size();
            let page = rows.saturating_sub(1).max(1) as i32;
            match key {
                "pageup" => {
                    term.scroll_lines(page);
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                "pagedown" => {
                    term.scroll_lines(-page);
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                "insert" => {
                    self.paste_clipboard(cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }
        // Windows convention, same as VS Code: Ctrl+C copies when text is
        // selected and interrupts otherwise; Ctrl+V pastes.
        if cfg!(windows) && m.control && !m.shift && !m.alt {
            if key == "c" && self.copy_selection(cx) {
                term.clear_selection();
                cx.notify();
                cx.stop_propagation();
                return;
            }
            if key == "v" {
                self.paste_clipboard(cx);
                cx.stop_propagation();
                return;
            }
        }
        // Cmd belongs to the app on macOS, as in every Mac terminal: Cmd+C
        // copies, Cmd+V pastes (a screenshot as its path, for an agent), and
        // no Cmd key is typed into the shell. Plain Ctrl+V still reaches the
        // program: Claude Code and Codex read a picture from the clipboard on it.
        if m.platform && !m.control && !m.alt {
            match key {
                "c" => {
                    if self.copy_selection(cx) {
                        term.clear_selection();
                        cx.notify();
                    }
                    cx.stop_propagation();
                }
                "v" => {
                    self.paste_clipboard(cx);
                    cx.stop_propagation();
                }
                _ => {}
            }
            return;
        }

        if self.exit_code.is_some() {
            return;
        }
        let modes = term.modes();
        // A new line in the prompt of an agent: what that is depends on the
        // program reading the keys, which only matters under the Windows console.
        if key == "enter" && (m.control || m.shift) && !m.alt {
            let reader = modes.win32_input.then(|| term.key_reader());
            self.send(&input::new_line(reader), cx);
            cx.stop_propagation();
            return;
        }
        if modes.win32_input
            && m.control
            && !m.alt
            && !m.shift
            && let Some(bytes) = input::ctrl_letter(key)
            && term.old_powershell_reads()
        {
            self.send(&bytes, cx);
            cx.stop_propagation();
            return;
        }
        if let Some(mut bytes) = input::encode(ks, modes.app_cursor) {
            if bytes == [0x1b] {
                bytes = input::escape(modes.win32_input);
            }
            self.send(&bytes, cx);
            cx.stop_propagation();
        }
    }

    /// Sends a mouse report if the program asked for them and the user is not
    /// holding Shift (which keeps the mouse for selecting, as in xterm).
    fn report_mouse(
        &mut self,
        button: u8,
        kind: MouseKind,
        position: Point<Pixels>,
        modifiers: &Modifiers,
    ) -> bool {
        let Some(term) = self.term.clone() else { return false };
        let modes = term.modes();
        if !modes.mouse_report || modifiers.shift || self.exit_code.is_some() {
            return false;
        }
        let Some((row, col, _)) = self.cell_at(position) else { return false };
        if kind == MouseKind::Motion {
            let wanted = modes.mouse_motion || (modes.mouse_drag && button != mouse::NONE);
            if !wanted || self.last_reported_cell == Some((row, col)) {
                return true;
            }
        }
        self.last_reported_cell = Some((row, col));
        let mods = mouse::Mods { shift: false, alt: modifiers.alt, control: modifiers.control };
        if let Some(bytes) = mouse::encode(button, kind, col, row, mods, modes.mouse_sgr) {
            term.write(&bytes);
        }
        true
    }

    fn link_at(&self, position: Point<Pixels>) -> Option<(usize, Link)> {
        let term = self.term.as_ref()?;
        let (row, col, _) = self.cell_at(position)?;
        let cwd = term.cwd();
        let link = links::link_at(&term.row_text(row), col, cwd.as_deref())?;
        Some((row, link))
    }

    fn open_link(&mut self, link: &Link, cx: &mut Context<Self>) {
        match &link.target {
            LinkTarget::Url(url) => cx.open_url(url),
            LinkTarget::Path { path, line, col } => cx.emit(TerminalViewEvent::OpenPath {
                path: path.clone(),
                line: *line,
                col: *col,
            }),
        }
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        // Ctrl+click (Cmd+click on macOS) opens the link under the pointer.
        if event.modifiers.secondary(cx)
            && let Some((_, link)) = self.link_at(event.position)
        {
            self.open_link(&link, cx);
            return;
        }
        if self.report_mouse(mouse::LEFT, MouseKind::Press, event.position, &event.modifiers) {
            self.reported_button = Some(mouse::LEFT);
            return;
        }
        let Some(term) = self.term.clone() else { return };
        let Some((row, col, right)) = self.cell_at(event.position) else { return };
        let kind = match event.click_count {
            0 | 1 => SelectKind::Cell,
            2 => SelectKind::Word,
            _ => SelectKind::Line,
        };
        if event.modifiers.shift {
            term.select_update(row, col, right);
        } else {
            term.select_start(row, col, right, kind);
        }
        self.selecting = true;
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let held = match event.pressed_button {
            Some(MouseButton::Left) => mouse::LEFT,
            Some(MouseButton::Middle) => mouse::MIDDLE,
            Some(MouseButton::Right) => mouse::RIGHT,
            _ => mouse::NONE,
        };
        if !self.selecting
            && self.report_mouse(held, MouseKind::Motion, event.position, &event.modifiers)
        {
            self.set_hover(None, cx);
            return;
        }

        let hover = if event.modifiers.secondary(cx) && !self.selecting {
            self.link_at(event.position)
        } else {
            None
        };
        self.set_hover(hover, cx);

        if !self.selecting || event.pressed_button != Some(MouseButton::Left) {
            self.selecting = false;
            return;
        }
        let Some(term) = self.term.clone() else { return };
        if let Some((row, col, right)) = self.cell_at(event.position) {
            term.select_update(row, col, right);
            cx.notify();
        }
    }

    fn set_hover(&mut self, hover: Option<(usize, Link)>, cx: &mut Context<Self>) {
        if self.hover != hover {
            self.hover = hover;
            cx.notify();
        }
    }

    fn on_mouse_up(&mut self, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        let button = match event.button {
            MouseButton::Left => mouse::LEFT,
            MouseButton::Middle => mouse::MIDDLE,
            MouseButton::Right => mouse::RIGHT,
            _ => return,
        };
        if self.reported_button == Some(button) {
            self.reported_button = None;
            self.last_reported_cell = None;
            // Sent even with Shift held: the program saw the press.
            if let Some(term) = self.term.clone()
                && let Some((row, col, _)) = self.cell_at(event.position)
            {
                let modes = term.modes();
                let mods = mouse::Mods::default();
                if modes.mouse_report
                    && let Some(bytes) =
                        mouse::encode(button, MouseKind::Release, col, row, mods, modes.mouse_sgr)
                {
                    term.write(&bytes);
                }
            }
            return;
        }
        if button != mouse::LEFT || !self.selecting {
            return;
        }
        self.selecting = false;
        self.drag_out = None;
        let copy_on_select = cx.global::<AppState>().settings.copy_on_select;
        if copy_on_select {
            self.copy_selection(cx);
        }
    }

    /// Right click: copy the selection if there is one, otherwise paste.
    fn on_right_click(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        if self.report_mouse(mouse::RIGHT, MouseKind::Press, event.position, &event.modifiers) {
            self.reported_button = Some(mouse::RIGHT);
            return;
        }
        if self.copy_selection(cx) {
            if let Some(term) = &self.term {
                term.clear_selection();
            }
            cx.notify();
        } else {
            self.paste_clipboard(cx);
        }
    }

    fn on_middle_click(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        if self.report_mouse(mouse::MIDDLE, MouseKind::Press, event.position, &event.modifiers) {
            self.reported_button = Some(mouse::MIDDLE);
        }
    }

    fn on_modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Releasing Ctrl removes the link underline without waiting for a mouse move.
        if !event.modifiers.secondary(cx) {
            self.set_hover(None, cx);
        }
    }


    fn on_scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(term) = self.term.clone() else { return };
        let line_h = self.metrics.get().line_h;
        if line_h <= px(0.) {
            return;
        }
        let dy = event.delta.pixel_delta(line_h).y;
        self.scroll_remainder += dy / line_h;
        let lines = self.scroll_remainder.trunc() as i32;
        if lines == 0 {
            return;
        }
        self.scroll_remainder -= lines as f32;

        let modes = term.modes();
        if modes.mouse_report && !event.modifiers.shift {
            let button = if lines > 0 { mouse::WHEEL_UP } else { mouse::WHEEL_DOWN };
            if let Some((row, col, _)) = self.cell_at(event.position) {
                let mods = mouse::Mods {
                    shift: false,
                    alt: event.modifiers.alt,
                    control: event.modifiers.control,
                };
                if let Some(bytes) =
                    mouse::encode(button, MouseKind::Press, col, row, mods, modes.mouse_sgr)
                {
                    for _ in 0..lines.unsigned_abs().min(50) {
                        term.write(&bytes);
                    }
                }
            }
            return;
        }
        if modes.alt_screen {
            // Full-screen programs have no history: send arrow keys instead.
            let seq: &[u8] = match (lines > 0, modes.app_cursor) {
                (true, false) => b"\x1b[A",
                (true, true) => b"\x1bOA",
                (false, false) => b"\x1b[B",
                (false, true) => b"\x1bOB",
            };
            for _ in 0..lines.unsigned_abs().min(50) {
                term.write(seq);
            }
        } else {
            term.scroll_lines(lines);
        }
        cx.notify();
    }
}

struct Painted {
    frame: Frame,
    lines: Vec<(usize, usize, ShapedLine)>,
    metrics: Metrics,
    focused: bool,
    /// False in the "off" half of a blink.
    show_cursor: bool,
    cursor_color: Hsla,
    default_bg: Rgb,
    link_color: Hsla,
    /// Hovered link to underline: (row, first column, one past the last).
    hover: Option<(usize, usize, usize)>,
    /// Text an input method is composing, drawn over the cursor.
    marked: Option<ShapedLine>,
}

/// A position in UTF-16 code units, as input methods count, as a byte
/// offset into `text`.
fn utf16_to_byte(text: &str, utf16: usize) -> usize {
    let mut units = 0;
    for (ix, ch) in text.char_indices() {
        if units >= utf16 {
            return ix;
        }
        units += ch.len_utf16();
    }
    text.len()
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let text = self.marked.as_deref().unwrap_or("");
        let (start, end) = (utf16_to_byte(text, range.start), utf16_to_byte(text, range.end));
        let units = |s: &str| s.encode_utf16().count();
        *adjusted_range = Some(units(&text[..start])..units(&text[..end.max(start)]));
        Some(text[start..end.max(start)].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        // The caret is at the end of what is being composed.
        let end = self.marked.as_deref().map_or(0, |text| text.encode_utf16().count());
        Some(UTF16Selection { range: end..end, reversed: false })
    }

    fn marked_text_range(&self, _window: &mut Window, _cx: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_deref().filter(|text| !text.is_empty()).map(|text| 0..text.encode_utf16().count())
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.marked.take().is_some() {
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = None;
        if text.is_empty() {
            // A Japanese input method clears what it composed this way.
            cx.notify();
            return;
        }
        self.send(text.as_bytes(), cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = (!new_text.is_empty()).then(|| new_text.to_string());
        self.blink_on = true;
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let m = self.metrics.get();
        let (row, col) = m.cursor?;
        let text = self.marked.as_deref().unwrap_or("");
        let shift = self
            .marked_line
            .borrow()
            .as_ref()
            .map_or(px(0.), |line| line.x_for_index(utf16_to_byte(text, range_utf16.start)));
        let mut origin = point(m.origin.x + m.cell_w * col as f32 + shift, m.origin.y + m.line_h * row as f32);
        if cfg!(windows) {
            // Windows puts the candidate list at the middle of these bounds:
            // half a line lower, it starts under the line instead of over it.
            origin.y += m.line_h / 2.;
        }
        Some(Bounds::new(origin, size(m.cell_w, m.line_h)))
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }

    fn accepts_text_input(&self, _window: &mut Window, _cx: &mut Context<Self>) -> bool {
        self.term.is_some() && self.exit_code.is_none()
    }
}

/// How long a command took, as short as it can be said.
fn duration(took: Duration) -> String {
    let seconds = took.as_secs();
    match seconds {
        0..10 => tf("{n} s", &[("n", &format!("{:.1}", took.as_secs_f32()))]),
        10..60 => tf("{n} s", &[("n", &seconds)]),
        60..3600 => tf("{m} min {s} s", &[("m", &(seconds / 60)), ("s", &(seconds % 60))]),
        _ => tf("{h} h {m} min", &[("h", &(seconds / 3600)), ("m", &(seconds / 60 % 60))]),
    }
}

/// The lines of the note on a command.
fn about(command: &Shown) -> Vec<String> {
    let mut lines = Vec::new();
    match command.outcome {
        Some(Outcome::Running) => lines.push(t("Still running").into()),
        Some(Outcome::Done(Some(code))) if code != 0 => lines.push(tf("Failed with code {code}", &[("code", &code)])),
        _ => {}
    }
    if let Some(took) = command.took {
        lines.push(tf("Took {time}", &[("time", &duration(took))]));
    }
    lines.push(t("Click to copy the output").into());
    lines
}

fn same_style(a: &FrameCell, b: &FrameCell) -> bool {
    a.fg == b.fg && a.bold == b.bold && a.italic == b.italic && a.underline == b.underline && a.strike == b.strike
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = cx.global::<AppState>();
        let palette = state.scheme.terminal.clone();
        let muted = hsla(state.scheme.ui.text_muted);
        let danger = hsla(state.scheme.ui.danger);
        let font_family: SharedString = state.settings.font_family.clone().into();
        let font_size = px(state.settings.font_size);
        let font_weight = FontWeight(state.settings.font_weight.clamp(100.0, 900.0));
        let line_h = px((state.settings.font_size * state.settings.line_height).round());
        let focused = self.focus.is_focused(window);
        let show_cursor = self.blink_on || !state.settings.cursor_blink;
        let link_color = hsla(state.scheme.ui.accent);
        let hover = self.hover.as_ref().map(|(row, link)| (*row, link.start, link.end));
        let bg = hsla(palette.background);
        if focused && !self.focused {
            // Start a fresh blink so the cursor is visible the moment focus arrives.
            self.blink_on = true;
        }
        self.focused = focused;

        let mut root = div()
            .id("terminal")
            .track_focus(&self.focus)
            .key_context("Terminal")
            .size_full()
            .relative()
            .bg(bg)
            .p(px(PADDING))
            .map(|d| if hover.is_some() { d.cursor_pointer() } else { d.cursor_text() })
            .on_action(cx.listener(|this, _: &SendTab, _, cx| this.send(b"\t", cx)))
            .on_action(cx.listener(|this, _: &Find, window, cx| this.open_find(window, cx)))
            .on_action(cx.listener(|this, _: &PreviousCommand, _, cx| this.step_command(true, cx)))
            .on_action(cx.listener(|this, _: &NextCommand, _, cx| this.step_command(false, cx)))
            .on_action(cx.listener(|this, _: &CopyCommandOutput, _, cx| this.copy_output(None, cx)))
            .on_action(cx.listener(|this, _: &SendBackTab, _, cx| this.send(b"\x1b[Z", cx)))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_modifiers_changed(cx.listener(Self::on_modifiers_changed))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_right_click))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_middle_click))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Right, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Middle, cx.listener(Self::on_mouse_up))
            .on_scroll(cx.listener(Self::on_scroll));

        let Some(term) = self.term.clone() else {
            let message = self.error.clone().unwrap_or_else(|| t("Could not start a shell").into());
            return root.child(div().text_color(danger).child(message)).into_any_element();
        };

        let shared = self.metrics.clone();
        let marked = self.marked.clone().filter(|_| focused);
        let marked_line = self.marked_line.clone();
        let view = cx.entity();
        let focus = self.focus.clone();
        let grid = canvas(
            move |bounds, window, _cx| {
                let mut base = font(font_family.clone());
                base.weight = font_weight;
                let text_system = window.text_system().clone();
                let font_id = text_system.resolve_font(&base);
                let cell_w = text_system
                    .em_advance(font_id, font_size)
                    .unwrap_or(font_size * 0.6);
                let cols = (bounds.size.width / cell_w).floor().max(2.0) as u16;
                let rows = (bounds.size.height / line_h).floor().max(1.0) as u16;
                term.resize(cols, rows);

                let mut frame = term.frame(&palette);
                let cursor = frame.cursor.map(|(row, col, _)| (row, col));
                let metrics = Metrics { origin: bounds.origin, cell_w, line_h, cursor };
                shared.set(metrics);
                let composing = marked.as_ref().filter(|text| !text.is_empty() && cursor.is_some());
                if composing.is_some() {
                    // The composed text stands where the cursor is.
                    frame.cursor = None;
                }
                let marked = composing.map(|text| {
                    let color = hsla(palette.foreground);
                    let run = TextRun {
                        len: text.len(),
                        font: base.clone(),
                        color,
                        background_color: None,
                        underline: Some(UnderlineStyle { thickness: px(1.), color: Some(color), wavy: false }),
                        strikethrough: None,
                    };
                    text_system.shape_line(text.clone().into(), font_size, &[run], None)
                });
                *marked_line.borrow_mut() = marked.clone();
                if focused
                    && show_cursor
                    && let Some((row, col, CursorKind::Block)) = frame.cursor
                {
                    let cell = &mut frame.cells[row * frame.cols + col];
                    cell.bg = palette.cursor;
                    cell.fg = palette.background;
                }

                // One shaped line per run of identically styled cells. Fixed
                // cell width keeps the grid aligned whatever font falls back.
                let mut lines = Vec::new();
                for row in 0..frame.rows {
                    let cells = &frame.cells[row * frame.cols..(row + 1) * frame.cols];
                    let mut col = 0;
                    while col < cells.len() {
                        let start = col;
                        let first = cells[col];
                        let mut text = String::new();
                        while col < cells.len() && same_style(&cells[col], &first) {
                            let c = cells[col];
                            if c.spacer {
                                col += 1;
                                break;
                            }
                            text.push(if c.c == '\0' { ' ' } else { c.c });
                            col += 1;
                        }
                        if text.trim().is_empty() && !first.underline && !first.strike {
                            continue;
                        }
                        let mut f = base.clone();
                        if first.bold {
                            f = f.bold();
                        }
                        if first.italic {
                            f = f.italic();
                        }
                        let color = hsla(first.fg);
                        let run = TextRun {
                            len: text.len(),
                            font: f,
                            color,
                            background_color: None,
                            underline: first.underline.then(|| UnderlineStyle {
                                thickness: px(1.),
                                color: Some(color),
                                wavy: false,
                            }),
                            strikethrough: first.strike.then(|| StrikethroughStyle {
                                thickness: px(1.),
                                color: Some(color),
                            }),
                        };
                        let shaped =
                            text_system.shape_line(text.into(), font_size, &[run], Some(cell_w));
                        lines.push((row, start, shaped));
                    }
                }

                Painted {
                    frame,
                    lines,
                    metrics,
                    focused,
                    show_cursor,
                    cursor_color: hsla(palette.cursor),
                    default_bg: palette.background,
                    link_color,
                    hover,
                    marked,
                }
            },
            move |bounds, painted: Painted, window, cx| {
                // Text from an input method comes in here; a key press the
                // terminal handles itself never does.
                window.handle_input(&focus, ElementInputHandler::new(bounds, view.clone()), cx);
                // A selection is dragged on wherever the pointer goes in the window.
                let dragging = view.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble
                        && event.pressed_button == Some(MouseButton::Left)
                        && dragging.read(cx).selecting
                    {
                        dragging.update(cx, |this, cx| this.drag_selection(event.position, cx));
                    }
                });
                let Metrics { origin, cell_w, line_h, cursor: marked_at } = painted.metrics;
                let frame = &painted.frame;
                let cell_bounds = |row: usize, col: usize, span: usize| {
                    Bounds::new(
                        point(origin.x + cell_w * col as f32, origin.y + line_h * row as f32),
                        size(cell_w * span as f32, line_h),
                    )
                };

                // Backgrounds, merged into one rectangle per run.
                for row in 0..frame.rows {
                    let cells = &frame.cells[row * frame.cols..(row + 1) * frame.cols];
                    let mut col = 0;
                    while col < cells.len() {
                        let bg = cells[col].bg;
                        let start = col;
                        while col < cells.len() && cells[col].bg == bg {
                            col += 1;
                        }
                        if bg != painted.default_bg {
                            window.paint_quad(fill(cell_bounds(row, start, col - start), hsla(bg)));
                        }
                    }
                }

                for (row, col, line) in &painted.lines {
                    let at = point(origin.x + cell_w * *col as f32, origin.y + line_h * *row as f32);
                    let _ = line.paint(at, line_h, TextAlign::Left, None, window, cx);
                }

                if let Some((row, start, end)) = painted.hover
                    && row < frame.rows
                    && start < end.min(frame.cols)
                {
                    let b = cell_bounds(row, start, end.min(frame.cols) - start);
                    window.paint_quad(fill(
                        Bounds::new(
                            point(b.origin.x, b.origin.y + b.size.height - px(1.)),
                            size(b.size.width, px(1.)),
                        ),
                        painted.link_color,
                    ));
                }

                let cursor = frame.cursor.filter(|_| painted.show_cursor || !painted.focused);
                if let Some((row, col, kind)) = cursor {
                    let b = cell_bounds(row, col, 1);
                    let color = painted.cursor_color;
                    let t = px(1.);
                    if !painted.focused || kind == CursorKind::Hollow {
                        // Outline only, so it is clear the terminal is not listening.
                        window.paint_quad(fill(Bounds::new(b.origin, size(b.size.width, t)), color));
                        window.paint_quad(fill(
                            Bounds::new(point(b.origin.x, b.origin.y + b.size.height - t), size(b.size.width, t)),
                            color,
                        ));
                        window.paint_quad(fill(Bounds::new(b.origin, size(t, b.size.height)), color));
                        window.paint_quad(fill(
                            Bounds::new(point(b.origin.x + b.size.width - t, b.origin.y), size(t, b.size.height)),
                            color,
                        ));
                    } else if kind == CursorKind::Bar {
                        window.paint_quad(fill(Bounds::new(b.origin, size(px(2.), b.size.height)), color));
                    } else if kind == CursorKind::Underline {
                        window.paint_quad(fill(
                            Bounds::new(
                                point(b.origin.x, b.origin.y + b.size.height - px(2.)),
                                size(b.size.width, px(2.)),
                            ),
                            color,
                        ));
                    }
                }
                if let (Some(line), Some((row, col))) = (&painted.marked, marked_at) {
                    // What the input method is composing, over the cursor's
                    // cell, with the caret after it.
                    let at = point(origin.x + cell_w * col as f32, origin.y + line_h * row as f32);
                    let width = line.width;
                    window.paint_quad(fill(Bounds::new(at, size(width + px(2.), line_h)), hsla(painted.default_bg)));
                    let _ = line.paint(at, line_h, TextAlign::Left, None, window, cx);
                    window.paint_quad(fill(Bounds::new(point(at.x + width, at.y), size(px(2.), line_h)), painted.cursor_color));
                }
            },
        )
        .size_full();

        root = root.child(grid).children(self.render_commands(line_h, cx));
        if let Some(code) = self.exit_code {
            let text = match code {
                Some(code) => tf("Process exited with code {code}", &[("code", &code)]),
                None => t("Process exited").to_string(),
            };
            root = root.child(
                div()
                    .absolute()
                    .bottom(px(PADDING))
                    .right(px(PADDING))
                    .text_color(muted)
                    .text_sm()
                    .child(text),
            );
        }
        // The field sits next to the terminal, not in it, so what is typed
        // there never reaches the shell.
        let find = self.render_find(cx);
        div().size_full().relative().child(root).children(find).into_any_element()
    }
}

#[cfg(test)]
impl TerminalView {
    pub fn find_is_open(&self) -> bool {
        self.find.is_some()
    }

    pub fn win32_input(&self) -> bool {
        self.term.as_ref().is_some_and(|term| term.modes().win32_input)
    }

    pub fn composing(&self) -> Option<&str> {
        self.marked.as_deref()
    }
}
