// No console window next to the app on Windows release builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod assets;
mod bookmarks;
mod minimap;
mod vim;
mod changes;
mod symbols;
mod diff;
mod editor;
mod keymap;
mod lsp;
mod notices;
mod panel;
mod session;
mod settings;
mod term;
mod theme;
mod update;
mod whats_new;
mod workspace;

use std::path::PathBuf;

use gpui_kit::*;
use wercode_core::state::State;

/// The folder to open: the first argument; without one, the project that was
/// open last time. With neither, the welcome screen.
fn project_root(state: &State) -> Option<PathBuf> {
    let path = std::env::args_os().nth(1).map(PathBuf::from).or_else(|| state.last_project())?;
    Some(workspace::normalize(&path))
}

/// Where the window was last time, unless that place is no longer on any screen.
fn window_bounds(state: &State, cx: &App) -> Option<WindowBounds> {
    let [x, y, width, height] = state.window?;
    let bounds = Bounds::new(point(px(x), px(y)), size(px(width.max(640.)), px(height.max(400.))));
    if !cx.displays().iter().any(|display| display.bounds().intersects(&bounds)) {
        return None;
    }
    Some(if state.maximized { WindowBounds::Maximized(bounds) } else { WindowBounds::Windowed(bounds) })
}

/// Opens a window in a test and waits for it: windows open asynchronously.
#[cfg(test)]
pub fn test_window<V: Render>(
    cx: &mut TestAppContext,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
) -> (AnyWindowHandle, Entity<V>) {
    let opening = cx.update(|cx| gpui_kit::open_window(WindowOptions::default(), cx, build));
    let opened = std::rc::Rc::new(std::cell::RefCell::new(None));
    let slot = opened.clone();
    cx.foreground_executor().spawn(async move { *slot.borrow_mut() = Some(opening.await) }).detach();
    cx.run_until_parked();
    opened.take().expect("the test window opened").expect("the test window opens")
}

fn main() {
    // SAFETY: first thing in `main`; no other thread has started yet.
    unsafe { wercode_core::environment::drop_leftovers() };
    if let Some(path) = wercode_core::logfile::log_path()
        && let Err(e) = wercode_core::logfile::start(&path, env!("CARGO_PKG_VERSION"))
    {
        eprintln!("no log: {e}");
    }
    let session = wercode_core::session::sessions_dir().and_then(|dir| match wercode_core::session::Session::start(&dir) {
        Ok(session) => Some(session),
        Err(e) => {
            log::error!("unsaved edits will not survive a crash: {e}");
            None
        }
    });
    wercode_core::logfile::catch_panics(session.as_ref().map(|session| session.crash_mark()));
    let state = wercode_core::state::load();
    let root = project_root(&state);
    let (settings, mistake) = wercode_core::config::load();

    gpui_kit::application().with_assets(assets::AppAssets).run(move |cx| {
        gpui_kit::init(cx);
        theme::apply(settings, cx);
        theme::set_settings_path(wercode_core::config::settings_path(), cx);
        theme::set_mistake(mistake, cx);
        if let Some(session) = session {
            session::init(session, cx);
        }
        update::init(cx);
        lsp::init(cx);
        term::init(cx);
        editor::init(cx);
        workspace::init(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let bounds = window_bounds(&state, cx);
        workspace::open_window(root, state, wercode_core::state::state_path(), bounds, cx);
        cx.activate(true);
    });
}
