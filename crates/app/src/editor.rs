//! A file open for editing in a tab next to the terminals.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use futures::FutureExt as _;
use futures::channel::oneshot;
use gpui_kit::base::input::{
    CodeActionProvider, CompletionProvider, DefinitionProvider, Diagnostic, DiagnosticSeverity, HoverProvider,
    InlayHintProvider, Rope, RopeExt as _,
};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::assets::IconName;
use gpui_kit::base::input::{
    LineDecoration, LineDecorationCollection, LineDecorationProvider, OverviewRulerDecoration,
    OverviewRulerDecorationCollection, OverviewRulerLane, TextDecoration, TextDecorationCollection,
};
use gpui_kit::component::input::{
    Editor, EditorState, GutterDecoration, GutterDecorationCollection, Input, InputEvent, InputState, Position,
    SelectAll,
};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::*;
use gpui_kit::prelude::FluentBuilder as _;
use wercode_core::document::{self, Document, Format, LoadError};
use wercode_core::changes::{self as merge, Keep, Region};
use wercode_core::git;
use wercode_core::session::{Draft, Slot};
use wercode_core::vim::{Command as VimCommand, Mode as VimMode, Outcome as VimOutcome, Vim};
use wercode_core::i18n::{t, tf};
use wercode_core::linediff::{self, Kind};
use wercode_core::lsp::{Action as ServerAction, Edit, Hint, Problem, Servers, Severity, Symbol, Value, path_from_uri, uri_from_path};

use crate::bookmarks::{self, NextBookmark, PreviousBookmark, ToggleBookmark};
use crate::lsp::CheckerEvent;
use crate::theme::AppState;

actions!(
    editor,
    [
        Save,
        /// Renames the name under the cursor wherever the project uses it.
        RenameSymbol,
        /// Chooses another file to show to the right of this one, in the same tab.
        SplitEditorRight,
        /// Chooses another file to show below this one, in the same tab.
        SplitEditorDown
    ]
);

/// How long the outline of the file and its notes wait after a change.
const OUTLINE_PAUSE: Duration = Duration::from_millis(250);
/// How long a quick fix waits for the servers to say what they offer.
const ACTIONS_WAIT: Duration = Duration::from_secs(5);

/// How often an open file is checked for changes made by other programs.
const DISK_POLL: Duration = Duration::from_secs(1);
/// Typing reaches the language servers this long after the last key.
const TYPING_PAUSE: Duration = Duration::from_millis(300);
/// How long saving waits for a language server to format the file.
const FORMAT_WAIT: Duration = Duration::from_secs(2);
/// The indent asked of a formatter that has no rule of its own.
const FORMAT_INDENT: u32 = 4;
/// Unsaved edits are written to a draft this long after the first of them,
/// so a crash takes no more than that.
const DRAFT_PAUSE: Duration = Duration::from_secs(2);

/// The shortcut for saving is bound with the others, in `keymap`.
pub fn init(_: &mut App) {}

pub enum EditorEvent {
    /// The name or the unsaved mark may have changed.
    Changed,
    /// Another file is wanted in a tab, at a 1-based line and column: the
    /// one where a name of this file is defined.
    Open { path: PathBuf, at: (u32, u32) },
}

/// Asks the language servers about the code of one file: what is under the
/// pointer, and where a name is defined.
struct Asker {
    servers: Servers,
    path: PathBuf,
    view: WeakEntity<EditorView>,
    /// What the servers offered last time they were asked for quick fixes.
    offered: Rc<RefCell<Vec<ServerAction>>>,
    /// The notes the servers gave last, as the editor shows them in the lines.
    hints: Rc<RefCell<Vec<Hint>>>,
}

impl Asker {
    /// The line and column of a place in the text. The servers get the text
    /// first, in case typing has not paused yet: they answer about what
    /// they have.
    fn place(&self, text: &Rope, offset: usize) -> Position {
        self.servers.change(&self.path, text.to_string());
        text.offset_to_position(offset)
    }
}

fn range(start: (u32, u32), end: (u32, u32)) -> lsp_types::Range {
    lsp_types::Range::new(Position::new(start.0, start.1), Position::new(end.0, end.1))
}

impl HoverProvider for Asker {
    fn hover(
        &self,
        text: &Rope,
        offset: usize,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<Option<lsp_types::Hover>>> {
        let at = self.place(text, offset);
        let (sender, answer) = oneshot::channel();
        self.servers.hover(&self.path, at.line, at.character, move |hover| {
            let _ = sender.send(hover);
        });
        cx.background_executor().spawn(async move {
            // A server that stopped meanwhile has nothing to say.
            let Some(hover) = answer.await.ok().flatten() else { return Ok(None) };
            let contents = lsp_types::MarkupContent { kind: lsp_types::MarkupKind::Markdown, value: hover.text };
            Ok(Some(lsp_types::Hover {
                contents: lsp_types::HoverContents::Markup(contents),
                range: hover.range.map(|(start, end)| range(start, end)),
            }))
        })
    }
}

/// The notes the servers want shown in the code, such as the type of a
/// variable or the name of an argument: the editor draws them between the
/// characters, in grey, without making them part of the text.
impl InlayHintProvider for Asker {
    fn inlay_hints(
        &self,
        text: &Rope,
        _: std::ops::Range<usize>,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<Vec<lsp_types::InlayHint>>> {
        if !cx.try_global::<AppState>().is_none_or(|state| state.settings.inlay_hints) {
            self.hints.borrow_mut().clear();
            return Task::ready(Ok(Vec::new()));
        }
        // The servers get the text first: typing may not have paused yet.
        self.servers.change(&self.path, text.to_string());
        let last = (text.lines_len() as u32).saturating_sub(1);
        let (sender, answer) = oneshot::channel();
        self.servers.hints(&self.path, 0, last, move |found| {
            let _ = sender.send(found);
        });
        let shown = self.hints.clone();
        cx.foreground_executor().spawn(async move {
            let hints: Vec<Hint> =
                answer.await.unwrap_or_default().into_iter().filter(|hint| !hint.label.trim().is_empty()).collect();
            let found = hints.iter().map(inlay_hint).collect();
            *shown.borrow_mut() = hints;
            Ok(found)
        })
    }
}

/// A note of the servers as the editor takes it.
fn inlay_hint(hint: &Hint) -> lsp_types::InlayHint {
    lsp_types::InlayHint {
        position: Position::new(hint.line, hint.column),
        label: lsp_types::InlayHintLabel::String(hint.label.clone()),
        kind: match hint.kind {
            Some(1) => Some(lsp_types::InlayHintKind::TYPE),
            Some(2) => Some(lsp_types::InlayHintKind::PARAMETER),
            _ => None,
        },
        text_edits: None,
        tooltip: None,
        padding_left: None,
        padding_right: None,
        data: None,
    }
}

impl DefinitionProvider for Asker {
    fn definitions(
        &self,
        text: &Rope,
        offset: usize,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<Vec<lsp_types::LocationLink>>> {
        let at = self.place(text, offset);
        let (sender, answer) = oneshot::channel();
        self.servers.definition(&self.path, at.line, at.character, move |found| {
            let _ = sender.send(found);
        });
        cx.background_executor().spawn(async move {
            let found = answer.await.unwrap_or_default();
            let links = found.into_iter().filter_map(|target| {
                let name = range((target.line, target.column), (target.end_line, target.end_column));
                Some(lsp_types::LocationLink {
                    origin_selection_range: None,
                    target_uri: uri_from_path(&target.path).parse().ok()?,
                    target_range: name,
                    target_selection_range: name,
                })
            });
            Ok(links.collect())
        })
    }
}

impl CompletionProvider for Asker {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _: lsp_types::CompletionContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<lsp_types::CompletionResponse>> {
        let at = self.place(text, offset);
        // The letters of the name typed so far, up to the cursor.
        let typed = match offset.checked_sub(1).and_then(|before| text.word_range(before)) {
            Some(word) if word.start < offset => text.slice(word.start..offset).to_string(),
            _ => String::new(),
        };
        let (sender, answer) = oneshot::channel();
        self.servers.completion(&self.path, at.line, at.character, move |list| {
            let _ = sender.send(list);
        });
        cx.background_executor().spawn(async move {
            let items = match answer.await.unwrap_or(Value::Null) {
                Value::Null => Vec::new(),
                list => match serde_json::from_value(list)? {
                    lsp_types::CompletionResponse::Array(items) => items,
                    lsp_types::CompletionResponse::List(list) => list.items,
                },
            };
            Ok(lsp_types::CompletionResponse::Array(matching(items, &typed)))
        })
    }

    /// Letters of a name, and the marks after which names follow.
    fn is_completion_trigger(&self, _: usize, new_text: &str, _: &mut App) -> bool {
        new_text.chars().last().is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | ':'))
    }
}

impl CodeActionProvider for Asker {
    fn id(&self) -> SharedString {
        "language-servers".into()
    }

    fn code_actions(
        &self,
        state: Entity<EditorState>,
        range: std::ops::Range<usize>,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<Vec<lsp_types::CodeAction>>> {
        let text = state.read(cx).text().clone();
        self.servers.change(&self.path, text.to_string());
        let (start, end) = (text.offset_to_position(range.start), text.offset_to_position(range.end));
        let (sender, answer) = oneshot::channel();
        self.servers.code_actions(&self.path, (start.line, start.character), (end.line, end.character), move |found| {
            let _ = sender.send(found);
        });
        let offered = self.offered.clone();
        cx.spawn(async move |cx| {
            let late = cx.background_executor().timer(ACTIONS_WAIT);
            let mut found = futures::select_biased! {
                found = answer.fuse() => found.unwrap_or_default(),
                _ = late.fuse() => Vec::new(),
            };
            // The fixes the servers think best come first.
            found.sort_by_key(|action| !action.preferred);
            let items = found
                .iter()
                .enumerate()
                .map(|(index, action)| lsp_types::CodeAction {
                    title: action.title.clone(),
                    kind: action.kind.clone().map(lsp_types::CodeActionKind::from),
                    is_preferred: Some(action.preferred),
                    data: Some(serde_json::json!(index)),
                    ..Default::default()
                })
                .collect();
            *offered.borrow_mut() = found;
            Ok(items)
        })
    }

    fn perform_code_action(
        &self,
        _: Entity<EditorState>,
        action: lsp_types::CodeAction,
        _: bool,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<()>> {
        let index = action.data.as_ref().and_then(Value::as_u64).map(|index| index as usize);
        let Some(chosen) = index.and_then(|index| self.offered.borrow().get(index).cloned()) else {
            return Task::ready(Ok(()));
        };
        let (sender, answer) = oneshot::channel();
        self.servers.perform(&chosen, move |result| {
            let _ = sender.send(result);
        });
        let view = self.view.clone();
        cx.spawn(async move |cx| {
            match answer.await {
                Ok(Ok(files)) => cx.update(|cx| crate::lsp::apply_file_edits(files, cx)),
                Ok(Err(error)) => {
                    let _ = view.update(cx, |this, cx| {
                        this.error = Some(error);
                        cx.notify();
                    });
                }
                Err(_) => {}
            }
            Ok(())
        })
    }
}

/// The suggestions that fit what has been typed, best first. Servers send
/// everything that could stand at the place and leave the choosing to the
/// editor: a name fits when it has the typed letters in their order, and
/// one that starts with them comes before one that only has them inside.
fn matching(mut items: Vec<lsp_types::CompletionItem>, typed: &str) -> Vec<lsp_types::CompletionItem> {
    let typed = typed.to_lowercase();
    let name = |item: &lsp_types::CompletionItem| item.filter_text.as_deref().unwrap_or(&item.label).to_lowercase();
    items.retain(|item| {
        let name = name(item);
        let mut letters = name.chars();
        typed.chars().all(|wanted| letters.any(|letter| letter == wanted))
    });
    // Among equals, the order the server asks for.
    items.sort_by_cached_key(|item| {
        (!name(item).starts_with(&typed), item.sort_text.clone().unwrap_or_else(|| item.label.clone()))
    });
    items
}

/// Lets the editor ask the language servers about the file at `path`. A
/// definition in the same file moves the cursor there; one in another file
/// is asked for with [`EditorEvent::Open`].
fn connect(
    state: &Entity<EditorState>,
    servers: &Servers,
    path: &Path,
    view: WeakEntity<EditorView>,
    hints: Rc<RefCell<Vec<Hint>>>,
    cx: &mut App,
) {
    let asker = Rc::new(Asker {
        servers: servers.clone(),
        path: path.to_path_buf(),
        view: view.clone(),
        offered: Rc::default(),
        hints,
    });
    let own = path.to_path_buf();
    state.update(cx, |state, _| {
        let lsp = state.lsp_mut();
        lsp.hover_provider = Some(asker.clone());
        lsp.completion_provider = Some(asker.clone());
        lsp.code_action_providers = vec![asker.clone()];
        lsp.inlay_hint_provider = Some(asker.clone());
        lsp.definition_provider = Some(asker);
        lsp.show_document = Some(Rc::new(move |place, _, cx| {
            // Not a file (a web page): the editor opens it in the browser.
            let Some(path) = path_from_uri(place.uri.as_str()) else { return false };
            if path == own {
                return false;
            }
            let at = place.selection.map_or((1, 1), |range| (range.start.line + 1, range.start.character + 1));
            view.update(cx, |_, cx| cx.emit(EditorEvent::Open { path, at })).is_ok()
        }));
    });
}

pub struct EditorView {
    path: PathBuf,
    /// The project the file was opened from; language servers work in it.
    root: PathBuf,
    state: Entity<EditorState>,
    focus: FocusHandle,
    format: Format,
    /// Modification time of the file as last read or written here.
    modified: Option<SystemTime>,
    loaded: bool,
    dirty: bool,
    /// Another program wrote the file while there are unsaved edits here.
    changed_on_disk: bool,
    /// Where the unsaved edits are kept in case Wercode does not get to the end.
    draft: Option<Slot>,
    draft_task: Option<Task<()>>,
    /// The unsaved edits are from the last run, and the user has not said
    /// what to do with them.
    recovered: bool,
    /// Why the file is not shown: too large, not text, unreadable.
    problem: Option<String>,
    /// The file is a picture: shown as one, never edited.
    picture_kind: Option<ImageFormat>,
    picture: Option<Arc<Image>>,
    error: Option<String>,
    /// Where to put the cursor once the text has arrived (0-based line, column).
    pending_position: Option<(u32, u32)>,
    /// The language servers, unless checking is not set up (in some tests).
    servers: Option<Servers>,
    /// The servers have been told the file is open.
    opened: bool,
    /// Sends the text to the servers once typing pauses.
    send_task: Option<Task<()>>,
    /// The file as the last commit has it; `None` outside a repository and
    /// for a file git does not know.
    committed: Option<Arc<String>>,
    /// The marks next to the line numbers: lines added, changed and removed
    /// since that commit.
    marks: GutterDecorationCollection,
    /// Works the marks out again once typing pauses.
    marks_task: Option<Task<()>>,
    /// What the marks stand for: the runs of lines that differ from the commit.
    changes: Vec<linediff::Change>,
    /// The line the cursor is on, and who last changed it, once git has said.
    blamed: Option<(u32, Option<git::Blame>)>,
    blame_task: Option<Task<()>>,
    /// The named things in the file, the way they nest, for the path above
    /// the code.
    symbols: Vec<Symbol>,
    /// The notes the servers want shown in the code, as last shown.
    hints: Rc<RefCell<Vec<Hint>>>,
    /// One range per bookmark, over its line: the editor moves it with the
    /// text, and deletes it with its line.
    bookmark_anchors: TextDecorationCollection,
    /// The lines marked now, 0-based, in order: what the gutter shows.
    bookmark_rows: Rc<RefCell<Vec<usize>>>,
    /// The marks on the scrollbar.
    bookmark_ruler: OverviewRulerDecorationCollection,
    _bookmark_lines: LineDecorationCollection,
    /// The merge conflicts in the text, as its lines, while it has markers.
    conflicts: Rc<RefCell<Vec<Region>>>,
    /// Where the editor's box was last drawn, in the window: the buttons
    /// of the conflicts are placed from there.
    conflict_origin: Rc<Cell<Point<Pixels>>>,
    /// Reads the conflicts again once typing pauses.
    conflicts_task: Option<Task<()>>,
    _conflict_lines: LineDecorationCollection,
    /// The picture of the file beside it is shown (`minimap` in the settings).
    minimap_shown: bool,
    /// Vim's keys, while `vim_mode` is on in the settings.
    vim: Option<Vim>,
    /// The selection Vim made last, to tell when the mouse makes another.
    vim_selection: Option<std::ops::Range<usize>>,
    /// What the last `:` command said, until the next key.
    vim_message: Option<SharedString>,
    /// A drag in that picture, between frames.
    minimap_drag: Rc<Cell<Option<crate::minimap::Drag>>>,
    /// Whether the notes were wanted when the settings last changed.
    hints_wanted: bool,
    _settings: Option<Subscription>,
    outline_task: Option<Task<()>>,
    /// The field for a new name, while a name is being renamed.
    renaming: Option<Renaming>,
    _cursor: Subscription,
    _subscription: Subscription,
    _checks: Option<Subscription>,
    /// A server started or finished its work: the outline may be ready now.
    _status: Option<Subscription>,
    _watch: Task<()>,
}

/// A rename being typed: the field, where the name starts, and the old name.
struct Renaming {
    input: Entity<InputState>,
    place: (u32, u32),
    old: String,
    error: Option<String>,
    _subscription: Subscription,
}

impl EventEmitter<EditorEvent> for EditorView {}

impl Focusable for EditorView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if self.problem.is_some() || self.picture_kind.is_some() { self.focus.clone() } else { self.state.focus_handle(cx) }
    }
}

impl EditorView {
    pub fn new(path: PathBuf, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let picture_kind = picture_format(&path);
        let is_picture = picture_kind.is_some();
        let language = document::language(&path);
        let state = cx.new(|cx| EditorState::new(window, cx).language(language));
        let marks = state.update(cx, |state, cx| state.create_gutter_decorations_collection(Vec::new(), cx));
        let bookmark_rows: Rc<RefCell<Vec<usize>>> = Rc::default();
        let conflicts: Rc<RefCell<Vec<Region>>> = Rc::default();
        let conflict_lines = state.update(cx, |state, cx| {
            state.create_line_decorations_collection(Rc::new(ConflictLines { conflicts: conflicts.clone() }), cx)
        });
        let (bookmark_anchors, bookmark_ruler, bookmark_lines) = state.update(cx, |state, cx| {
            let provider = Rc::new(BookmarkLines { rows: bookmark_rows.clone() });
            (
                state.create_decorations_collection(Vec::new(), cx),
                state.create_overview_ruler_decorations_collection(Vec::new(), cx),
                state.create_line_decorations_collection(provider, cx),
            )
        });
        let subscription = cx.subscribe(&state, |this, _, event: &InputEvent, cx| {
            if !matches!(event, InputEvent::Change) || !this.loaded {
                return;
            }
            this.text_changed(cx);
            this.mark_later(cx);
            this.conflicts_later(cx);
            this.draft_later(cx);
            if !this.dirty {
                this.dirty = true;
                cx.emit(EditorEvent::Changed);
                cx.notify();
            }
        });
        // The editor says so whenever the cursor moves, among other things.
        let cursor = cx.observe(&state, |this, _, cx| this.cursor_moved(cx));
        let checker = crate::lsp::checker(cx);
        let checks = checker.as_ref().map(|checker| {
            cx.subscribe_in(checker, window, |this, _, event: &CheckerEvent, window, cx| match event {
                CheckerEvent::Problems(path) if *path == this.path => {
                    this.show_problems(cx);
                    // A server that reports is ready to say what is in the file.
                    this.refresh_outline(cx);
                    this.refresh_hints(cx);
                }
                CheckerEvent::Edits(path, edits) if *path == this.path => this.apply(edits.clone(), window, cx),
                _ => {}
            })
        });
        let status = checker.as_ref().filter(|_| !is_picture).map(|checker| {
            cx.observe(checker, |this, _, cx| {
                this.refresh_outline(cx);
                this.refresh_hints(cx);
            })
        });
        // The notes come and go with their switch in the settings.
        let hints_wanted = cx.try_global::<AppState>().is_none_or(|state| state.settings.inlay_hints);
        let settings = cx.has_global::<AppState>().then(|| {
            cx.observe_global::<AppState>(|this: &mut Self, cx| {
                let minimap = cx.global::<AppState>().settings.minimap;
                let vim = cx.global::<AppState>().settings.vim_mode;
                if vim != this.vim.is_some() {
                    this.vim = vim.then(Vim::new);
                    this.vim_selection = None;
                    this.vim_message = None;
                    cx.notify();
                }
                if minimap != this.minimap_shown {
                    this.minimap_shown = minimap;
                    cx.notify();
                }
                let wanted = cx.global::<AppState>().settings.inlay_hints;
                if wanted != this.hints_wanted {
                    this.hints_wanted = wanted;
                    this.refresh_hints(cx);
                }
            })
        });
        let hints: Rc<RefCell<Vec<Hint>>> = Rc::default();
        // A picture has no code for the servers to check.
        let servers = checker.filter(|_| !is_picture).map(|checker| checker.read(cx).servers().clone());
        if let Some(servers) = &servers {
            connect(&state, servers, &path, cx.weak_entity(), hints.clone(), cx);
        }
        let watch = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(DISK_POLL).await;
                let Ok(path) = this.read_with(cx, |this, _| this.path.clone()) else { break };
                let on_disk = cx.background_executor().spawn(async move { document::modified(&path) }).await;
                if this.update_in(cx, |this, window, cx| this.disk_changed(on_disk, window, cx)).is_err() {
                    break;
                }
            }
        });
        let mut this = Self {
            path,
            root,
            state,
            focus: cx.focus_handle(),
            format: Format::default(),
            modified: None,
            loaded: false,
            dirty: false,
            changed_on_disk: false,
            draft: None,
            draft_task: None,
            recovered: false,
            problem: None,
            picture_kind,
            picture: None,
            error: None,
            pending_position: None,
            servers,
            opened: false,
            send_task: None,
            committed: None,
            marks,
            marks_task: None,
            changes: Vec::new(),
            blamed: None,
            blame_task: None,
            symbols: Vec::new(),
            hints,
            hints_wanted,
            _settings: settings,
            bookmark_anchors,
            bookmark_rows,
            bookmark_ruler,
            _bookmark_lines: bookmark_lines,
            conflicts,
            conflict_origin: Rc::default(),
            conflicts_task: None,
            _conflict_lines: conflict_lines,
            minimap_shown: cx.try_global::<AppState>().is_some_and(|state| state.settings.minimap),
            minimap_drag: Rc::default(),
            vim: cx.try_global::<AppState>().is_some_and(|state| state.settings.vim_mode).then(Vim::new),
            vim_selection: None,
            vim_message: None,
            outline_task: None,
            renaming: None,
            _cursor: cursor,
            _subscription: subscription,
            _checks: checks,
            _status: status,
            _watch: watch,
        };
        this.reload(window, cx);
        this
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The text as it is in the editor, saved or not.
    pub fn value(&self, cx: &App) -> String {
        self.state.read(cx).value().to_string()
    }

    /// The file was renamed or moved; this tab now belongs to its new path.
    pub fn set_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if let Some(servers) = self.servers.as_ref().filter(|_| self.opened) {
            servers.close(&self.path);
            servers.open(&self.root, &path, self.state.read(cx).value().to_string());
        }
        if let Some(servers) = &self.servers {
            connect(&self.state, servers, &path, cx.weak_entity(), self.hints.clone(), cx);
        }
        bookmarks::moved(&self.path, &path, cx);
        self.path = path;
        if self.dirty {
            self.draft_later(cx);
        }
        self.show_problems(cx);
        cx.emit(EditorEvent::Changed);
        cx.notify();
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn file_name(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    /// Moves the cursor to a 1-based line and column, as written in compiler output.
    pub fn go_to(&mut self, line: u32, col: Option<u32>, window: &mut Window, cx: &mut Context<Self>) {
        let position = (line.saturating_sub(1), col.unwrap_or(1).saturating_sub(1));
        if self.loaded {
            self.state.update(cx, |state, cx| {
                state.set_cursor_position(Position::new(position.0, position.1), window, cx)
            });
        } else {
            self.pending_position = Some(position);
        }
    }

    /// Reads the merge conflicts of the text once typing pauses: the
    /// markers of one may be half typed meanwhile.
    fn conflicts_later(&mut self, cx: &mut Context<Self>) {
        self.conflicts_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TYPING_PAUSE).await;
            let _ = this.update(cx, |this, cx| this.refresh_conflicts(cx));
        }));
    }

    fn refresh_conflicts(&mut self, cx: &mut Context<Self>) {
        let found = merge::conflicts_in(&self.state.read(cx).value());
        if *self.conflicts.borrow() != found {
            *self.conflicts.borrow_mut() = found;
            cx.notify();
        }
    }

    /// Keeps one side of conflict `ix`, or both, as one edit that undo takes back.
    pub fn resolve_conflict(&mut self, ix: usize, keep: Keep, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.state.read(cx).value().to_string();
        let Some(region) = merge::conflicts_in(&text).into_iter().nth(ix) else { return self.refresh_conflicts(cx) };
        let lines: Vec<&str> = text.split_inclusive('\n').collect();
        let kept: String = match keep {
            Keep::Ours => lines[region.ours.clone()].concat(),
            Keep::Theirs => lines[region.theirs.clone()].concat(),
            Keep::Both => lines[region.ours.clone()].concat() + &lines[region.theirs.clone()].concat(),
        };
        // The last marker may end the file without a line break.
        let rope = self.state.read(cx).text().clone();
        let end = if region.whole.end < rope.lines_len() {
            (region.whole.end as u32, 0)
        } else {
            let position = rope.offset_to_position(rope.len());
            (position.line, position.character)
        };
        self.apply(vec![Edit { start: (region.whole.start as u32, 0), end, text: kept }], window, cx);
        self.refresh_conflicts(cx);
    }

    /// Above each conflict on screen, the buttons that keep one side of it.
    fn render_conflict_buttons(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let conflicts = self.conflicts.borrow();
        if conflicts.is_empty() {
            return Vec::new();
        }
        let state = self.state.read(cx);
        let origin = self.conflict_origin.get();
        let bottom = state.input_bounds().bottom();
        // The box is measured as it is drawn; once it moves, the buttons
        // are placed again in the next frame.
        let measure = {
            let origin = self.conflict_origin.clone();
            canvas(
                move |bounds, window, _| {
                    if origin.get() != bounds.origin {
                        origin.set(bounds.origin);
                        window.on_next_frame(|window, _| window.refresh());
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full()
        };
        let mut shown = vec![measure.into_any_element()];
        for (ix, region) in conflicts.iter().enumerate() {
            // Only a line on screen has bounds.
            let Some(row) = state.row_bounds(region.whole.start) else { continue };
            if row.origin.y < origin.y || row.bottom() > bottom {
                continue;
            }
            let (y, line_height) = (row.origin.y - origin.y, row.size.height);
            let button = |id: &'static str, label: &'static str, keep: Keep| {
                Button::new(SharedString::from(format!("{id}-{ix}"))).xsmall().ghost().label(label).on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.resolve_conflict(ix, keep, window, cx);
                }))
            };
            shown.push(
                h_flex()
                    .id(("conflict-buttons", ix))
                    .absolute()
                    .top(y)
                    .right(px(24.))
                    .h(line_height)
                    .gap_1()
                    .px_1()
                    .rounded_sm()
                    .bg(cx.theme().background)
                    .child(button("conflict-ours", t("Accept Current"), Keep::Ours))
                    .child(button("conflict-theirs", t("Accept Incoming"), Keep::Theirs))
                    .child(button("conflict-both", t("Accept Both"), Keep::Both))
                    .into_any_element(),
            );
        }
        shown
    }

    /// Whether Vim reads the keys: it is on, and the keyboard is in the text.
    fn vim_active(&self, window: &Window, cx: &App) -> bool {
        self.vim.is_some()
            && self.loaded
            && self.problem.is_none()
            && self.picture_kind.is_none()
            && self.state.focus_handle(cx).is_focused(window)
    }

    /// A key that types no command of the editor's: Vim reads it outside
    /// Insert mode, and the text never sees it.
    fn vim_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.vim_active(window, cx) {
            return;
        }
        let Some(vim) = &self.vim else { return };
        if vim.mode == VimMode::Insert && vim.command_line.is_none() {
            return;
        }
        let literal = vim.command_line.is_some() || matches!(vim.pending().chars().last(), Some('f' | 'F' | 't' | 'T' | 'r'));
        let Some(key) = crate::vim::key_name(&event.keystroke, literal) else { return };
        if self.vim_press(&key, window, cx) {
            cx.stop_propagation();
        }
    }

    /// A key the editor has a command for (Escape, Enter, Backspace, the
    /// arrows, Ctrl+R): Vim gets it first, outside Insert mode.
    fn vim_action(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.vim_active(window, cx) {
            return;
        }
        let Some(vim) = &self.vim else { return };
        let typing = vim.mode == VimMode::Insert && vim.command_line.is_none();
        let visual = matches!(vim.mode, VimMode::Visual | VimMode::VisualLine);
        // In Normal mode the arrows move the caret as they always do.
        if (typing && key != "escape") || (matches!(key, "left" | "right" | "up" | "down") && !visual) {
            return;
        }
        if self.vim_press(key, window, cx) {
            cx.stop_propagation();
        }
    }

    /// Gives Vim a key, and does what it says; whether it took the key.
    fn vim_press(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let state = self.state.read(cx);
        let text = state.value().to_string();
        let selected = state.selected_range();
        let cursor = state.cursor();
        let shown = state.line_height().map_or(40, |height| (f32::from(state.input_bounds().size.height) / f32::from(height)) as usize);
        let Some(vim) = self.vim.as_mut() else { return false };
        vim.view_lines = shown.max(2);
        match vim.mode {
            // Selected with the mouse, or by the editor: Visual mode over it.
            VimMode::Normal if !selected.is_empty() && vim.command_line.is_none() => {
                let last = crate::vim::char_before(&text, selected.end);
                if cursor == selected.start { vim.select(last, selected.start) } else { vim.select(selected.start, last) }
            }
            VimMode::Visual | VimMode::VisualLine if self.vim_selection.as_ref() != Some(&selected) => {
                vim.reset();
                if !selected.is_empty() {
                    let last = crate::vim::char_before(&text, selected.end);
                    vim.select(selected.start, last);
                }
            }
            _ => {}
        }
        self.vim_message = None;
        let out = vim.press(key, &text, cursor);
        let taken = out.taken;
        self.vim_apply(out, window, cx);
        cx.notify();
        taken
    }

    fn vim_apply(&mut self, out: VimOutcome, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((range, new)) = out.edit {
            let text = self.state.read(cx).text().clone();
            let (start, end) = (text.offset_to_position(range.start), text.offset_to_position(range.end));
            self.apply(vec![Edit { start: (start.line, start.character), end: (end.line, end.character), text: new }], window, cx);
        }
        if let Some((range, reversed)) = out.selection {
            self.state.update(cx, |state, cx| state.set_selected_range_with_direction(range.clone(), reversed, cx));
            self.vim_selection = Some(range);
        } else if let Some(at) = out.cursor {
            self.state.update(cx, |state, cx| state.set_selected_range(at..at, cx));
            self.vim_selection = None;
        }
        let close = |window: &mut Window, cx: &mut App| window.dispatch_action(Box::new(crate::term::CloseTab), cx);
        match out.command {
            None => {}
            Some(VimCommand::Undo) => window.dispatch_action(Box::new(gpui_kit::component::input::Undo), cx),
            Some(VimCommand::Redo) => window.dispatch_action(Box::new(gpui_kit::component::input::Redo), cx),
            Some(VimCommand::Search) => window.dispatch_action(Box::new(gpui_kit::component::input::Search), cx),
            Some(VimCommand::Save) => self.save(|_, _| {}, window, cx),
            Some(VimCommand::SaveAndClose) => self.save(close, window, cx),
            Some(VimCommand::Close) => close(window, cx),
            Some(VimCommand::Unknown(said)) => {
                self.vim_message = Some(tf("Not an editor command: {command}", &[("command", &said)]).into());
            }
        }
    }

    /// The mode of Vim in the corner of the editor, with a command being
    /// typed; and the block cursor of Normal mode.
    fn render_vim(&self, cx: &App) -> Vec<AnyElement> {
        let Some(vim) = &self.vim else { return Vec::new() };
        let theme = cx.theme();
        let mut shown = Vec::new();
        if vim.mode == VimMode::Normal && vim.command_line.is_none() {
            shown.push(crate::vim::block_cursor(&self.state, theme.foreground.opacity(0.4)).into_any_element());
        }
        let (said, color) = match (&self.vim_message, &vim.command_line) {
            (Some(message), _) => (message.to_string(), theme.danger),
            (None, Some(line)) => (format!(":{line}"), theme.foreground),
            (None, None) => {
                let pending = vim.pending();
                let name = crate::vim::mode_name(vim.mode);
                (if pending.is_empty() { name.to_string() } else { format!("{name}  {pending}") }, theme.muted_foreground)
            }
        };
        shown.push(
            div()
                .id("vim-mode")
                .absolute()
                .bottom(px(14.))
                .right(px(18.))
                .px_2()
                .rounded_sm()
                .text_xs()
                .bg(theme.secondary)
                .text_color(color)
                .child(said)
                .into_any_element(),
        );
        shown
    }

    /// Marks these lines (0-based), and only these.
    fn place_bookmarks(&mut self, lines: &[u32], cx: &mut Context<Self>) {
        let text = self.state.read(cx).text().clone();
        let anchors = lines.iter().filter_map(|&line| line_range(&text, line as usize)).map(|range| {
            TextDecoration::new(range, HighlightStyle::default())
        });
        self.bookmark_anchors.set(anchors.collect(), cx);
        self.sync_bookmarks(cx);
    }

    /// Reads where the marks are now that the text may have changed, and
    /// shows them there.
    fn sync_bookmarks(&mut self, cx: &mut Context<Self>) {
        let text = self.state.read(cx).text().clone();
        let mut rows: Vec<usize> =
            self.bookmark_anchors.get_ranges(cx).into_iter().map(|range| text.offset_to_point(range.start).row).collect();
        rows.sort_unstable();
        rows.dedup();
        if *self.bookmark_rows.borrow() == rows {
            return;
        }
        let accent = cx.theme().blue;
        let ruler = rows.iter().filter_map(|&row| line_range(&text, row)).map(|range| {
            OverviewRulerDecoration::new(range).with_lane(OverviewRulerLane::Center).with_color(accent)
        });
        self.bookmark_ruler.set(ruler.collect(), cx);
        *self.bookmark_rows.borrow_mut() = rows.clone();
        bookmarks::set(&self.path, rows.into_iter().map(|row| row as u32).collect(), cx);
        cx.notify();
    }

    /// Marks the line of the cursor, or takes its mark away.
    pub fn toggle_bookmark(&mut self, cx: &mut Context<Self>) {
        if !self.loaded || self.problem.is_some() || self.picture_kind.is_some() {
            return;
        }
        let line = self.state.read(cx).cursor_position().line;
        let mut lines: Vec<u32> = self.bookmark_rows.borrow().iter().map(|&row| row as u32).collect();
        match lines.iter().position(|&marked| marked == line) {
            Some(at) => drop(lines.remove(at)),
            None => lines.push(line),
        }
        self.place_bookmarks(&lines, cx);
    }

    /// Moves the cursor to the next marked line, or the one before.
    pub fn go_to_bookmark(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let line = self.state.read(cx).cursor_position().line;
        let marked: Vec<u32> = self.bookmark_rows.borrow().iter().map(|&row| row as u32).collect();
        if let Some(next) = bookmarks::next_after(&marked, line, back) {
            self.go_to(next + 1, Some(1), window, cx);
        }
    }

    /// Reads the file from disk, replacing what is in the editor.
    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.path.clone();
        if let Some(format) = self.picture_kind {
            cx.spawn_in(window, async move |this, cx| {
                let read = cx.background_executor().spawn(async move { document::load_picture(&path) }).await;
                let _ = this.update(cx, |this, cx| {
                    match read {
                        Ok((bytes, modified)) => {
                            this.picture = Some(Arc::new(Image::from_bytes(format, bytes)));
                            this.modified = modified;
                            this.problem = None;
                        }
                        Err(error) => this.problem = Some(error.message()),
                    }
                    cx.emit(EditorEvent::Changed);
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_executor().spawn(async move { document::load(&path) }).await;
            let _ = this.update_in(cx, |this, window, cx| this.show(result, window, cx));
        })
        .detach();
    }

    /// Writes the unsaved edits to a draft in a moment, unless that is
    /// already on its way.
    fn draft_later(&mut self, cx: &mut Context<Self>) {
        if self.draft_task.is_some() {
            return;
        }
        if self.draft.is_none() {
            self.draft = crate::session::slot(cx);
        }
        let Some(slot) = self.draft.clone() else { return };
        self.draft_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DRAFT_PAUSE).await;
            let taken = this.update(cx, |this, cx| {
                this.draft_task = None;
                let draft = Draft { path: this.path.clone(), text: this.value(cx), format: this.format, modified: this.modified };
                this.dirty.then(|| (slot.turn(), draft))
            });
            let Ok(Some((turn, draft))) = taken else { return };
            cx.background_executor()
                .spawn(async move {
                    if let Err(e) = slot.write(turn, &draft) {
                        log::error!("could not keep a draft of {}: {e}", draft.path.display());
                    }
                })
                .detach();
        }));
    }

    /// The unsaved edits are saved, or not wanted any more.
    pub fn forget_draft(&mut self) {
        self.draft_task = None;
        self.recovered = false;
        if let Some(slot) = self.draft.take() {
            slot.clear();
        }
    }

    fn show(&mut self, mut result: Result<Document, LoadError>, window: &mut Window, cx: &mut Context<Self>) {
        // What was not saved last time comes back when the file is first opened;
        // read again, the file replaces what was edited here.
        self.forget_draft();
        let left = if self.loaded { None } else { crate::session::take(&self.path, cx) };
        let mut outdated = false;
        if let Some((draft, slot)) = left {
            // The file itself may be gone; the edits are not.
            if matches!(result, Err(LoadError::Io(_))) {
                result = Ok(Document { text: String::new(), format: draft.format, modified: None });
            }
            match &mut result {
                Ok(doc) if doc.text != draft.text => {
                    outdated = doc.modified.is_some() && doc.modified != draft.modified;
                    doc.text = draft.text;
                    self.recovered = true;
                    self.draft = Some(slot);
                }
                Ok(_) => slot.clear(),
                // Not text any more: the draft waits for the next start.
                Err(_) => {}
            }
        }
        match result {
            Ok(doc) => {
                let first = !self.loaded;
                // A file read again keeps its marks on the same lines.
                let marked: Vec<u32> = if first {
                    bookmarks::of(&self.path, cx)
                } else {
                    self.bookmark_rows.borrow().iter().map(|&row| row as u32).collect()
                };
                self.format = doc.format;
                self.modified = doc.modified;
                self.problem = None;
                let position = self.pending_position.take();
                self.state.update(cx, |state, cx| {
                    // A file rewritten by another program keeps its place on screen.
                    let (cursor, scroll) = (state.cursor_position(), state.scroll_offset());
                    state.set_value(doc.text, window, cx);
                    if let Some((line, col)) = position {
                        state.set_cursor_position(Position::new(line, col), window, cx);
                        // The editor can only scroll to a line it has laid out, and
                        // the new text is laid out when the next frame is drawn.
                        cx.on_next_frame(window, move |state, window, cx| {
                            state.set_cursor_position(Position::new(line, col), window, cx);
                        });
                    } else if !first {
                        let had_focus = state.focus_handle(cx).is_focused(window);
                        let before = window.focused(cx);
                        state.set_cursor_position(cursor, window, cx);
                        state.set_scroll_offset(scroll, cx);
                        // Putting the cursor back must not pull the keyboard out of a terminal.
                        if !had_focus && let Some(before) = before {
                            before.focus(window, cx);
                        }
                    }
                });
                self.loaded = true;
                self.place_bookmarks(&marked, cx);
                self.refresh_conflicts(cx);
                self.read_committed(cx);
                if let Some(servers) = &self.servers {
                    // The editor's own copy: its lines are what the servers count in.
                    let text = self.state.read(cx).value().to_string();
                    if self.opened {
                        servers.change(&self.path, text);
                    } else {
                        servers.open(&self.root, &self.path, text);
                        self.opened = true;
                    }
                }
                self.show_problems(cx);
                self.refresh_outline(cx);
                self.refresh_hints(cx);
            }
            Err(error) => {
                self.modified = document::modified(&self.path);
                self.problem = Some(error.message());
            }
        }
        self.dirty = self.recovered;
        self.changed_on_disk = outdated;
        self.error = None;
        cx.emit(EditorEvent::Changed);
        cx.notify();
    }

    /// Called with the file's current modification time once a second.
    fn disk_changed(&mut self, on_disk: Option<SystemTime>, window: &mut Window, cx: &mut Context<Self>) {
        if on_disk == self.modified || on_disk.is_none() {
            return;
        }
        // Remember it either way, so the same change is reported once.
        self.modified = on_disk;
        if self.dirty {
            self.changed_on_disk = true;
            cx.notify();
        } else {
            self.reload(window, cx);
        }
    }

    /// Saves the file: writes the text to disk, after a language server has
    /// laid it out if the settings ask for that. `then` runs once it is there.
    pub fn save(
        &mut self,
        then: impl FnOnce(&mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.loaded || self.problem.is_some() || self.picture_kind.is_some() {
            return;
        }
        let wanted = cx.try_global::<AppState>().is_some_and(|state| state.settings.format_on_save);
        let Some(servers) = self.servers.clone().filter(|_| wanted && self.opened) else {
            return self.write(then, window, cx);
        };
        let before = self.state.read(cx).value().to_string();
        servers.change(&self.path, before.clone());
        let (sender, answer) = oneshot::channel();
        servers.format(&self.path, FORMAT_INDENT, move |edits| {
            let _ = sender.send(edits);
        });
        cx.spawn_in(window, async move |this, cx| {
            // A server that is slow or gone must not keep the file from being saved.
            let late = cx.background_executor().timer(FORMAT_WAIT);
            let edits = futures::select_biased! {
                edits = answer.fuse() => edits.unwrap_or_default(),
                _ = late.fuse() => Vec::new(),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                // The edits are for the text as it was when the server was asked.
                if this.state.read(cx).value().as_ref() == before {
                    this.apply(edits, window, cx);
                }
                this.write(then, window, cx);
            });
        })
        .detach();
    }

    /// Changes the text as a language server said to.
    fn apply(&mut self, mut edits: Vec<Edit>, window: &mut Window, cx: &mut Context<Self>) {
        if edits.is_empty() {
            return;
        }
        // From the end of the file up, so one edit does not move the places of the next.
        edits.sort_by(|a, b| b.start.cmp(&a.start));
        let edits: Vec<lsp_types::TextEdit> =
            edits.into_iter().map(|edit| lsp_types::TextEdit { range: range(edit.start, edit.end), new_text: edit.text }).collect();
        self.state.update(cx, |state, cx| state.apply_lsp_edits(&edits, window, cx));
    }

    /// Writes the text to disk. `then` runs once it is there.
    fn write(
        &mut self,
        then: impl FnOnce(&mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = self.state.read(cx).value().to_string();
        let (path, format) = (self.path.clone(), self.format);
        let written = text.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_executor().spawn(async move { document::save(&path, &text, format) }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(modified) => {
                        this.modified = modified;
                        this.forget_draft();
                        // What was typed while the file was being written is not in it.
                        this.dirty = this.value(cx) != written;
                        if this.dirty {
                            this.draft_later(cx);
                        }
                        this.changed_on_disk = false;
                        this.error = None;
                        this.send_text(cx);
                        this.read_committed(cx);
                        // The lines on disk are the lines here again.
                        this.blamed = None;
                        this.cursor_moved(cx);
                        if let Some(servers) = this.servers.as_ref().filter(|_| this.opened) {
                            servers.saved(&this.path);
                        }
                        // The settings file itself: what was written takes effect now.
                        let settings = cx.try_global::<AppState>().and_then(|state| state.settings_path.clone());
                        // A scheme of the user's: its colours show at once too.
                        let scheme = wercode_core::theme::user_dir().is_some_and(|dir| this.path.parent() == Some(dir.as_path()));
                        if settings.as_deref() == Some(this.path.as_path()) || scheme {
                            cx.defer(crate::theme::reload_settings);
                        }
                        then(window, cx);
                    }
                    Err(e) => this.error = Some(tf("Could not save {name}: {error}", &[("name", &this.file_name()), ("error", &e)])),
                }
                cx.emit(EditorEvent::Changed);
                cx.notify();
            });
        })
        .detach();
    }

    /// Git has a new commit, or another branch: the marks are counted from it.
    pub fn git_changed(&mut self, cx: &mut Context<Self>) {
        if self.loaded {
            self.read_committed(cx);
            self.blamed = None;
            self.cursor_moved(cx);
        }
    }

    /// Who last changed the line the cursor is on, for the status bar.
    /// Nothing while there are unsaved edits: git knows the file on disk,
    /// and its lines may be other lines by now.
    pub fn blame(&self) -> Option<&git::Blame> {
        if self.dirty {
            return None;
        }
        self.blamed.as_ref()?.1.as_ref()
    }

    /// Asks git about the line the cursor is on, once the cursor rests there.
    fn cursor_moved(&mut self, cx: &mut Context<Self>) {
        if !self.loaded || self.problem.is_some() {
            return;
        }
        // The buttons of the conflicts follow the text as it scrolls, and
        // the mode of Vim shows what is selected.
        if !self.conflicts.borrow().is_empty() || self.vim.is_some() {
            cx.notify();
        }
        // The editor tells of every edit here too: the marks may have moved.
        self.sync_bookmarks(cx);
        let line = self.state.read(cx).cursor_position().line;
        if self.blamed.as_ref().is_some_and(|(known, _)| *known == line) {
            return;
        }
        let had = self.blame().is_some();
        self.blamed = Some((line, None));
        if had {
            cx.emit(EditorEvent::Changed);
        }
        let path = self.path.clone();
        self.blame_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TYPING_PAUSE).await;
            let blame = cx.background_executor().spawn(async move { git::blame_line(&path, line) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.blamed.as_ref().is_some_and(|(known, _)| *known == line) && blame.is_some() {
                    this.blamed = Some((line, blame));
                    cx.emit(EditorEvent::Changed);
                }
            });
        }));
    }

    /// Reads the file as the last commit has it, then marks what differs.
    fn read_committed(&mut self, cx: &mut Context<Self>) {
        let path = self.path.clone();
        cx.spawn(async move |this, cx| {
            let committed = cx.background_executor().spawn(async move { git::committed_text(&path) }).await;
            let _ = this.update(cx, |this, cx| {
                this.committed = committed.map(Arc::new);
                this.mark_changes(cx);
            });
        })
        .detach();
    }

    /// Marks the changed lines again once typing pauses.
    fn mark_later(&mut self, cx: &mut Context<Self>) {
        if self.committed.is_none() {
            return;
        }
        self.marks_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TYPING_PAUSE).await;
            let _ = this.update(cx, |this, cx| this.mark_changes(cx));
        }));
    }

    /// Marks the lines that differ from the last commit next to their
    /// numbers: new ones, changed ones, and where lines were taken out.
    fn mark_changes(&mut self, cx: &mut Context<Self>) {
        self.marks_task = None;
        let Some(committed) = self.committed.clone() else {
            self.marks.clear(cx);
            self.changes.clear();
            return;
        };
        let text = self.state.read(cx).text().clone();
        let theme = cx.theme();
        let (added, modified, deleted) = (theme.success, theme.warning, theme.danger);
        let marks = self.marks.clone();
        self.marks_task = Some(cx.spawn(async move |this, cx| {
            let compared = text.clone();
            let changes = cx
                .background_executor()
                .spawn(async move { linediff::changes(&committed, &compared.to_string()) })
                .await;
            // Where a line starts; past the last line, the end of the text.
            let offset = |line: u32| {
                let line = line as usize;
                if line < text.lines_len() { text.line_start_offset(line) } else { text.len() }
            };
            let decorations = changes
                .iter()
                .map(|change| {
                    let color = match change.kind {
                        Kind::Added => added,
                        Kind::Modified => modified,
                        Kind::Deleted => deleted,
                    };
                    GutterDecoration::new(offset(change.start)..offset(change.end)).with_color(color)
                })
                .collect();
            let _ = this.update(cx, |this, cx| {
                this.changes = changes;
                marks.set(decorations, cx);
            });
        }));
    }

    /// Sends the text to the language servers once typing pauses.
    fn text_changed(&mut self, cx: &mut Context<Self>) {
        if self.servers.is_none() || !self.opened {
            return;
        }
        self.send_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TYPING_PAUSE).await;
            let _ = this.update(cx, |this, cx| this.send_text(cx));
        }));
    }

    fn send_text(&mut self, cx: &mut Context<Self>) {
        self.send_task = None;
        let Some(servers) = self.servers.as_ref().filter(|_| self.opened) else { return };
        servers.change(&self.path, self.state.read(cx).value().to_string());
        // The editor drops the underlines with each edit. The last ones stand
        // until the servers answer: one with nothing new to say says nothing.
        self.show_problems(cx);
        self.refresh_outline(cx);
    }

    /// Asks the servers what named things the file has.
    fn refresh_outline(&mut self, cx: &mut Context<Self>) {
        let Some(servers) = self.servers.clone().filter(|_| self.opened) else { return };
        let path = self.path.clone();
        self.outline_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(OUTLINE_PAUSE).await;
            let (sender, symbols) = oneshot::channel();
            servers.symbols(&path, move |found| {
                let _ = sender.send(found);
            });
            let symbols = symbols.await.unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                this.symbols = symbols;
                cx.notify();
            });
        }));
    }

    /// Has the editor ask the servers for their notes again. It asks by
    /// itself whenever the text changes; this is for when a server has just
    /// become ready, or the notes were switched on or off.
    fn refresh_hints(&mut self, cx: &mut Context<Self>) {
        if self.servers.is_some() && self.opened {
            self.state.update(cx, |state, cx| state.refresh(cx));
        }
    }

    /// Opens the field for a new name of the name under the cursor.
    fn start_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.servers.is_none() || !self.loaded || self.problem.is_some() || self.picture_kind.is_some() {
            return;
        }
        let state = self.state.read(cx);
        let text = state.text().clone();
        let offset = text.position_to_offset(&state.cursor_position());
        let word = text
            .word_range(offset)
            .filter(|word| word.start < word.end)
            .or_else(|| offset.checked_sub(1).and_then(|before| text.word_range(before)))
            .filter(|word| word.start < word.end);
        let Some(word) = word else {
            self.error = Some(t("Put the cursor on a name to rename it.").into());
            cx.notify();
            return;
        };
        let old = text.slice(word.clone()).to_string();
        let at = text.offset_to_position(word.start);
        let input = cx.new(|cx| InputState::new(window, cx).default_value(old.clone()));
        let subscription = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { .. } => this.finish_rename(window, cx),
            InputEvent::Blur => this.cancel_rename(window, cx),
            _ => {}
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        window.dispatch_action(Box::new(SelectAll), cx);
        self.error = None;
        self.renaming = Some(Renaming { input, place: (at.line, at.character), old, error: None, _subscription: subscription });
        cx.notify();
    }

    /// Asks the servers to rename, and makes the changes they send.
    fn finish_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(renaming), Some(servers)) = (&self.renaming, self.servers.clone()) else { return };
        let name = renaming.input.read(cx).value().trim().to_string();
        if name.is_empty() || name == renaming.old {
            return self.cancel_rename(window, cx);
        }
        servers.change(&self.path, self.state.read(cx).value().to_string());
        let (line, column) = renaming.place;
        let (sender, answer) = oneshot::channel();
        servers.rename(&self.path, line, column, &name, move |result| {
            let _ = sender.send(result);
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = answer.await.unwrap_or(Ok(Vec::new()));
            let _ = this.update_in(cx, |this, window, cx| {
                let error = match result {
                    Ok(files) if !files.is_empty() => {
                        this.cancel_rename(window, cx);
                        crate::lsp::apply_file_edits(files, cx);
                        return;
                    }
                    Ok(_) => t("The language server found nothing to rename here.").to_string(),
                    Err(error) => error,
                };
                if let Some(renaming) = &mut this.renaming {
                    renaming.error = Some(error);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn cancel_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.renaming.take().is_some() {
            self.state.update(cx, |state, cx| state.focus(window, cx));
            cx.notify();
        }
    }

    /// Underlines what the language servers say about the file.
    fn show_problems(&mut self, cx: &mut Context<Self>) {
        let Some(servers) = &self.servers else { return };
        if !self.loaded {
            return;
        }
        let problems = servers.problems(&self.path);
        self.state.update(cx, |state, cx| {
            let text = state.text().clone();
            if let Some(set) = state.diagnostics_mut() {
                set.reset(&text);
                set.extend(problems.iter().map(diagnostic));
            }
            cx.notify();
        });
    }

    /// The path of the file and the named things the cursor is inside,
    /// above the code: `src › main.rs › impl Point › fn len`.
    fn render_crumbs(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.loaded || self.problem.is_some() || self.picture_kind.is_some() {
            return None;
        }
        let theme = cx.theme();
        let (muted, foreground) = (theme.muted_foreground, theme.foreground);
        let relative = self.path.strip_prefix(&self.root).unwrap_or(&self.path);
        let mut parts: Vec<String> = relative.iter().map(|part| part.to_string_lossy().into_owned()).collect();
        if parts.len() > 4 {
            parts.drain(..parts.len() - 4);
            parts.insert(0, "\u{2026}".into());
        }
        let line = self.state.read(cx).cursor_position().line;
        let chain: Vec<String> = symbol_chain(&self.symbols, line).into_iter().map(|symbol| symbol.name.clone()).collect();
        let separator = || div().flex_none().text_color(muted).child("\u{203A}");
        let mut row = h_flex().id("editor-crumbs").flex_none().w_full().h(px(22.)).px_3().gap_1().text_xs().overflow_hidden();
        for (index, part) in parts.into_iter().enumerate() {
            if index > 0 {
                row = row.child(separator());
            }
            row = row.child(div().flex_none().text_color(muted).child(part));
        }
        if !chain.is_empty() {
            let symbols = h_flex()
                .id("editor-crumbs-symbols")
                .gap_1()
                .min_w_0()
                .cursor_pointer()
                .hover(|style| style.text_color(foreground))
                .children(chain.into_iter().enumerate().flat_map(|(index, name)| {
                    let mark = (index > 0).then(|| separator().into_any_element());
                    mark.into_iter().chain(std::iter::once(div().flex_none().truncate().child(name).into_any_element()))
                }))
                .on_click(|_, window, cx| window.dispatch_action(Box::new(crate::symbols::GoToSymbol), cx));
            row = row.child(separator()).child(symbols);
        }
        Some(row.into_any_element())
    }

    /// The field for a new name, while renaming.
    fn render_rename(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let renaming = self.renaming.as_ref()?;
        let theme = cx.theme();
        Some(
            h_flex()
                .id("editor-rename")
                .flex_none()
                .w_full()
                .px_3()
                .py_1()
                .gap_2()
                .text_sm()
                .border_b_1()
                .border_color(theme.border)
                .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" {
                        cx.stop_propagation();
                        this.cancel_rename(window, cx);
                    }
                }))
                .child(div().flex_none().child(tf("Rename {name} to", &[("name", &renaming.old)])))
                .child(div().w(px(260.)).child(Input::new(&renaming.input).small()))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(if renaming.error.is_some() { theme.danger } else { theme.muted_foreground })
                        .child(renaming.error.clone().unwrap_or_else(|| {
                            t("Enter renames it in every file of the project; Esc cancels.").to_string()
                        })),
                )
                .into_any_element(),
        )
    }

    fn render_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme();
        let bar = || {
            h_flex().flex_none().w_full().px_3().py_1().gap_2().text_sm().border_b_1().border_color(theme.border)
        };
        if let Some(error) = &self.error {
            return Some(bar().id("editor-error").text_color(theme.danger).child(error.clone()).into_any_element());
        }
        if self.recovered && !self.changed_on_disk {
            return Some(
                bar()
                    .id("editor-recovered")
                    .test_support()
                    .text_color(theme.warning)
                    .child(div().flex_1().min_w_0().child(t("Changes that were not saved last time are back.")))
                    .child(Button::new("editor-recovered-discard").small().label(t("Discard")).on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| this.reload(window, cx),
                    )))
                    .child(Button::new("editor-recovered-keep").small().ghost().label(t("Keep")).on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            this.recovered = false;
                            cx.notify();
                        },
                    )))
                    .into_any_element(),
            );
        }
        if !self.changed_on_disk {
            return None;
        }
        Some(
            bar()
                .id("editor-changed")
                .text_color(theme.warning)
                .child(div().flex_1().min_w_0().child(t("This file was changed on disk by another program.")))
                .child(Button::new("editor-reload").small().label(t("Reload from Disk")).on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| this.reload(window, cx),
                )))
                .child(Button::new("editor-keep").small().ghost().label(t("Keep My Changes")).on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| {
                        this.changed_on_disk = false;
                        this.recovered = false;
                        cx.notify();
                    },
                )))
                .into_any_element(),
        )
    }
}

impl Drop for EditorView {
    fn drop(&mut self) {
        if let Some(servers) = self.servers.as_ref().filter(|_| self.opened) {
            servers.close(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::matching;

    #[test]
    fn suggestions_follow_what_is_typed() {
        let item = |label: &str, sort: &str| lsp_types::CompletionItem {
            label: label.into(),
            sort_text: Some(sort.into()),
            ..Default::default()
        };
        let all = || vec![item("self::", "a"), item("transform", "b"), item("forecast", "d"), item("For", "c")];
        let labels = |typed: &str| matching(all(), typed).into_iter().map(|i| i.label).collect::<Vec<_>>();
        assert_eq!(labels("for"), ["For", "forecast", "transform"]);
        assert_eq!(labels(""), ["self::", "transform", "For", "forecast"]);
        assert!(labels("xyz").is_empty());
    }
}

/// The named things that hold `line`, from the outermost in.
fn symbol_chain(symbols: &[Symbol], line: u32) -> Vec<&Symbol> {
    let mut chain = Vec::new();
    let mut level = symbols;
    while let Some(inside) = level.iter().find(|s| s.start.0 <= line && line <= s.end.0) {
        chain.push(inside);
        level = &inside.children;
    }
    chain
}

/// The bytes of a line with its line break, for a mark on it to stand on;
/// `None` for an empty last line, which has none.
fn line_range(text: &Rope, line: usize) -> Option<std::ops::Range<usize>> {
    if line >= text.lines_len() {
        return None;
    }
    let start = text.line_start_offset(line);
    let end = if line + 1 < text.lines_len() { text.line_start_offset(line + 1) } else { text.len() };
    (start < end).then_some(start..end)
}

/// The two sides of each merge conflict, in the colours of what they are:
/// the side of this branch, and the change coming in; their markers darker.
struct ConflictLines {
    conflicts: Rc<RefCell<Vec<Region>>>,
}

impl LineDecorationProvider for ConflictLines {
    fn line_decorations(&self, rows: std::ops::Range<usize>, cx: &App) -> Vec<LineDecoration> {
        let theme = cx.theme();
        let (ours, theirs) = (theme.green, theme.blue);
        let mut found = Vec::new();
        for region in self.conflicts.borrow().iter() {
            if region.whole.end <= rows.start || region.whole.start >= rows.end {
                continue;
            }
            for row in region.whole.clone().filter(|row| rows.contains(row)) {
                let color = if region.ours.contains(&row) {
                    ours.opacity(0.12)
                } else if region.theirs.contains(&row) {
                    theirs.opacity(0.12)
                } else if row == region.whole.start {
                    ours.opacity(0.28)
                } else if row + 1 == region.whole.end {
                    theirs.opacity(0.28)
                } else {
                    theme.muted.opacity(0.5)
                };
                found.push(LineDecoration::new(row).with_background(color));
            }
        }
        found
    }
}

/// The bookmark next to the number of each marked line.
struct BookmarkLines {
    rows: Rc<RefCell<Vec<usize>>>,
}

impl LineDecorationProvider for BookmarkLines {
    fn line_decorations(&self, rows: std::ops::Range<usize>, cx: &App) -> Vec<LineDecoration> {
        let color = cx.theme().blue;
        let icon = IconName::Bookmark.path();
        self.rows
            .borrow()
            .iter()
            .filter(|&&row| rows.contains(&row))
            .map(|&row| LineDecoration::new(row).with_gutter_icon(icon.clone(), color))
            .collect()
    }

    fn has_gutter_icons(&self) -> bool {
        !self.rows.borrow().is_empty()
    }
}

/// How GPUI reads a picture file, for the files a tab shows as pictures.
fn picture_format(path: &Path) -> Option<ImageFormat> {
    Some(match document::picture_kind(path)? {
        "png" => ImageFormat::Png,
        "jpeg" => ImageFormat::Jpeg,
        "gif" => ImageFormat::Gif,
        "webp" => ImageFormat::Webp,
        "bmp" => ImageFormat::Bmp,
        "ico" => ImageFormat::Ico,
        _ => ImageFormat::Tiff,
    })
}

/// A problem as the editor shows it: a wavy line, and the message when the
/// pointer rests on it.
fn diagnostic(problem: &Problem) -> Diagnostic {
    let (mut start, mut end) = ((problem.line, problem.column), (problem.end_line, problem.end_column));
    // A problem at a point, such as a missing semicolon, still needs a
    // character to underline: the one before it, or at a line start the next.
    if start == end {
        if start.1 > 0 {
            start.1 -= 1;
        } else {
            end.1 += 1;
        }
    }
    let message = match &problem.code {
        Some(code) => format!("{} ({code})", problem.message),
        None => problem.message.clone(),
    };
    let severity = match problem.severity {
        Severity::Error => DiagnosticSeverity::Error,
        Severity::Warning => DiagnosticSeverity::Warning,
        Severity::Info => DiagnosticSeverity::Info,
        Severity::Hint => DiagnosticSeverity::Hint,
    };
    let diagnostic = Diagnostic::new(Position::new(start.0, start.1)..Position::new(end.0, end.1), message)
        .with_severity(severity);
    match &problem.source {
        Some(source) => diagnostic.with_source(source.clone()),
        None => diagnostic,
    }
}

impl Render for EditorView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let conflict_buttons = self.render_conflict_buttons(cx);
        let vim = self.render_vim(cx);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let body = match &self.problem {
            Some(problem) => {
                let path = self.path.clone();
                v_flex()
                    .id("editor-problem")
                    .track_focus(&self.focus)
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .child(div().text_sm().text_color(muted).child(problem.clone()))
                    .child(
                        Button::new("editor-open-outside")
                            .small()
                            .label(t("Open in the Default App"))
                            .on_click(move |_, _, cx| cx.open_with_system(&path)),
                    )
                    .into_any_element()
            }
            None if self.picture_kind.is_some() => div()
                .id("editor-picture")
                .track_focus(&self.focus)
                .size_full()
                .p_4()
                .flex()
                .items_center()
                .justify_center()
                .children(
                    self.picture
                        .clone()
                        .map(|picture| img(picture).max_w_full().max_h_full().object_fit(ObjectFit::ScaleDown)),
                )
                .into_any_element(),
            None => h_flex()
                .size_full()
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .child(Editor::new(&self.state).bordered(false).h(relative(1.)))
                        .children(conflict_buttons)
                        .children(vim),
                )
                .when(self.minimap_shown, |row| {
                    row.child(crate::minimap::minimap(&self.state, self.bookmark_rows.clone(), self.minimap_drag.clone()))
                })
                .into_any_element(),
        };
        v_flex()
            .id("editor-view")
            .key_context("EditorView")
            .size_full()
            .bg(theme.background)
            .on_action(cx.listener(|this, _: &Save, window, cx| this.save(|_, _| {}, window, cx)))
            // Vim reads keys before the editor does.
            .capture_key_down(cx.listener(Self::vim_key_down))
            .capture_action(cx.listener(|this, _: &gpui_kit::component::input::Escape, window, cx| this.vim_action("escape", window, cx)))
            .capture_action(cx.listener(|this, _: &gpui_kit::component::input::Enter, window, cx| this.vim_action("enter", window, cx)))
            .capture_action(cx.listener(|this, _: &gpui_kit::component::input::Backspace, window, cx| this.vim_action("backspace", window, cx)))
            .capture_action(cx.listener(|this, _: &gpui_kit::component::input::Delete, window, cx| this.vim_action("delete", window, cx)))
            .capture_action(cx.listener(|this, _: &gpui_kit::component::input::IndentInline, window, cx| this.vim_action("tab", window, cx)))
            .capture_action(cx.listener(|this, _: &gpui_kit::component::input::MoveLeft, window, cx| this.vim_action("left", window, cx)))
            .capture_action(cx.listener(|this, _: &gpui_kit::component::input::MoveRight, window, cx| this.vim_action("right", window, cx)))
            .capture_action(cx.listener(|this, _: &gpui_kit::component::input::MoveUp, window, cx| this.vim_action("up", window, cx)))
            .capture_action(cx.listener(|this, _: &gpui_kit::component::input::MoveDown, window, cx| this.vim_action("down", window, cx)))
            .capture_action(cx.listener(|this, _: &crate::symbols::GoToSymbol, window, cx| this.vim_action("ctrl-r", window, cx)))
            .on_action(cx.listener(|this, _: &RenameSymbol, window, cx| this.start_rename(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleBookmark, _, cx| this.toggle_bookmark(cx)))
            .on_action(cx.listener(|this, _: &NextBookmark, window, cx| this.go_to_bookmark(false, window, cx)))
            .on_action(cx.listener(|this, _: &PreviousBookmark, window, cx| this.go_to_bookmark(true, window, cx)))
            .children(self.render_crumbs(cx))
            .children(self.render_rename(cx))
            .children(self.render_bar(cx))
            .child(div().flex_1().min_h_0().w_full().child(body))
    }
}

#[cfg(test)]
impl EditorView {
    pub fn text(&self, cx: &App) -> String {
        self.state.read(cx).value().to_string()
    }

    pub fn has_picture(&self) -> bool {
        self.picture.is_some()
    }

    /// The named things the cursor is inside, from the outermost in.
    pub fn crumbs(&self, cx: &App) -> Vec<String> {
        let line = self.state.read(cx).cursor_position().line;
        symbol_chain(&self.symbols, line).iter().map(|symbol| symbol.name.clone()).collect()
    }

    /// The line of the cursor, 0-based.
    pub fn cursor_line(&self, cx: &App) -> u32 {
        self.state.read(cx).cursor_position().line
    }

    /// What is selected, as byte offsets.
    pub fn selected(&self, cx: &App) -> std::ops::Range<usize> {
        self.state.read(cx).selected_range()
    }

    /// The mode of Vim, while it is on.
    pub fn vim_mode(&self) -> Option<VimMode> {
        self.vim.as_ref().map(|vim| vim.mode)
    }

    /// Where the conflicts start, 0-based lines.
    pub fn conflict_starts(&self) -> Vec<usize> {
        self.conflicts.borrow().iter().map(|region| region.whole.start).collect()
    }

    /// The marked lines, 0-based.
    pub fn bookmarked(&self) -> Vec<usize> {
        self.bookmark_rows.borrow().clone()
    }

    pub fn hint_labels(&self) -> Vec<String> {
        self.hints.borrow().iter().map(|hint| hint.label.clone()).collect()
    }

    pub fn is_renaming(&self) -> bool {
        self.renaming.is_some()
    }

    /// Takes the quick fix with this title at the cursor, the way choosing
    /// it in the menu that Ctrl+. opens does. True once it is done.
    pub fn fix(&self, title: &str, window: &mut Window, cx: &mut Context<Self>) -> Task<bool> {
        let state = self.state.clone();
        let provider = state.read(cx).lsp().code_action_providers[0].clone();
        let offset = {
            let state = state.read(cx);
            state.text().position_to_offset(&state.cursor_position())
        };
        let asked = provider.code_actions(state.clone(), offset..offset, window, cx);
        let title = title.to_string();
        cx.spawn_in(window, async move |_, cx| {
            let actions = asked.await.unwrap_or_default();
            let Some(action) = actions.into_iter().find(|action| action.title == title) else { return false };
            let Ok(done) = cx.update(|window, cx| provider.perform_code_action(state, action, true, window, cx)) else {
                return false;
            };
            done.await.is_ok()
        })
    }

    /// The messages of the underlined problems, from the top down.
    pub fn underlined(&self, cx: &App) -> Vec<String> {
        let state = self.state.read(cx);
        state.diagnostics().map(|set| set.iter().map(|d| d.message.to_string()).collect()).unwrap_or_default()
    }

    /// What the language servers say about the code at a 0-based line and
    /// column, as the pointer resting there asks.
    pub fn hover_at(&self, line: u32, column: u32, window: &mut Window, cx: &mut Context<Self>) -> Task<Option<String>> {
        let state = self.state.read(cx);
        let (text, provider) = (state.text().clone(), state.lsp().hover_provider.clone().unwrap());
        let asked = provider.hover(&text, text.position_to_offset(&Position::new(line, column)), window, cx);
        cx.background_executor().spawn(async move {
            match asked.await.unwrap()?.contents {
                lsp_types::HoverContents::Markup(markup) => Some(markup.value),
                _ => None,
            }
        })
    }

    /// The labels a language server offers to complete with at a 0-based
    /// line and column.
    pub fn completions_at(&self, line: u32, column: u32, window: &mut Window, cx: &mut Context<Self>) -> Task<Vec<String>> {
        let state = self.state.read(cx);
        let (text, provider) = (state.text().clone(), state.lsp().completion_provider.clone().unwrap());
        let context = lsp_types::CompletionContext {
            trigger_kind: lsp_types::CompletionTriggerKind::INVOKED,
            trigger_character: None,
        };
        let offset = text.position_to_offset(&Position::new(line, column));
        let asked = provider.completions(&text, offset, context, window, cx);
        cx.background_executor().spawn(async move {
            let lsp_types::CompletionResponse::Array(items) = asked.await.unwrap() else { return Vec::new() };
            items.into_iter().map(|item| item.label).collect()
        })
    }

    /// The runs of lines marked next to the line numbers.
    pub fn marked(&self) -> Vec<(Kind, u32, u32)> {
        self.changes.iter().map(|change| (change.kind, change.start, change.end)).collect()
    }

    /// The line and column of the cursor, 0-based.
    pub fn cursor(&self, cx: &App) -> (u32, u32) {
        let position = self.state.read(cx).cursor_position();
        (position.line, position.character)
    }

    /// Follows a definition the way the editor does once a server has
    /// named the place.
    pub fn follow(view: &Entity<Self>, path: &Path, line: u32, column: u32, window: &mut Window, cx: &mut App) -> bool {
        let show = view.read(cx).state.read(cx).lsp().show_document.clone().unwrap();
        let name = range((line, column), (line, column));
        let place = lsp_types::ShowDocumentParams {
            uri: uri_from_path(path).parse().unwrap(),
            external: Some(false),
            take_focus: Some(true),
            selection: Some(name),
        };
        show(&place, window, cx)
    }

    pub fn changed_on_disk(&self) -> bool {
        self.changed_on_disk
    }

    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    /// Whether the find bar of the editor is showing.
    pub fn is_searching(&self, cx: &App) -> bool {
        self.state.read(cx).search_session().is_active()
    }

    /// Replaces every match of `query`, as the Replace All button does.
    pub fn replace_all(&mut self, query: &str, with: &str, window: &mut Window, cx: &mut Context<Self>) -> usize {
        self.state.update(cx, |state, cx| {
            state.set_search_query(query, true, cx);
            state.replace_all_search_matches(with, window, cx)
        })
    }
}
