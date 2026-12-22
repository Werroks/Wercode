//! This run of Wercode: the drafts of unsaved edits, shared by every window,
//! and whether the last run crashed.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::*;
use wercode_core::session::{Draft, Session, Slot};

struct Running {
    session: Arc<Session>,
    /// The last run crashed, and the user has not been told yet.
    crashed: bool,
}

impl Global for Running {}

/// Tests that do not call this keep no drafts.
pub fn init(session: Session, cx: &mut App) {
    let session = Arc::new(session);
    let ending = session.clone();
    cx.on_app_quit(move |_| {
        ending.finish();
        async {}
    })
    .detach();
    cx.set_global(Running { crashed: session.crashed(), session });
}

/// A place for the draft of a file that has just been edited.
pub fn slot(cx: &App) -> Option<Slot> {
    cx.try_global::<Running>().map(|running| running.session.slot())
}

/// The edits of a file the last run did not get to save.
pub fn take(path: &Path, cx: &App) -> Option<(Draft, Slot)> {
    cx.try_global::<Running>()?.session.take(path)
}

/// The project's files with such edits that are not open yet.
pub fn waiting(root: &Path, cx: &App) -> Vec<PathBuf> {
    cx.try_global::<Running>().map(|running| running.session.waiting(root)).unwrap_or_default()
}

pub fn crashed(cx: &App) -> bool {
    cx.try_global::<Running>().is_some_and(|running| running.crashed)
}

pub fn crash_told(cx: &mut App) {
    if crashed(cx) {
        cx.global_mut::<Running>().crashed = false;
        cx.refresh_windows();
    }
}
