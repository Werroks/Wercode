//! Strips under the title bar for what the user should know before going on:
//! a mistake in the settings file, a crash of the last run.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex};
use gpui_kit::*;
use wercode_core::config::Mistake;
use wercode_core::i18n::{t, tf};

use crate::theme::AppState;
use crate::workspace::Workspace;

actions!(
    notices,
    [
        /// Shows the file with what went wrong.
        OpenLog
    ]
);

fn sentence(mistake: &Mistake) -> String {
    let file = mistake.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    match &mistake.line {
        Some(line) => tf(
            "{file} has a mistake on line {line} and is not in use: {error}",
            &[("file", &file), ("line", line), ("error", &mistake.error)],
        ),
        None => tf("{file} could not be read and is not in use: {error}", &[("file", &file), ("error", &mistake.error)]),
    }
}

impl Workspace {
    pub(crate) fn render_notices(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme();
        let strip = |id: &'static str, color: Hsla, text: String| {
            h_flex()
                .id(id)
                .test_support()
                .flex_none()
                .w_full()
                .px_3()
                .py_1()
                .gap_2()
                .text_sm()
                .border_b_1()
                .border_color(theme.border)
                .bg(theme.popover)
                .child(div().flex_1().min_w_0().text_color(color).child(text))
        };
        let (warning, danger) = (theme.warning, theme.danger);
        let mut notices = Vec::new();
        if let Some(mistake) = cx.try_global::<AppState>().and_then(|state| state.mistake.clone()) {
            let path = mistake.path.clone();
            let at = mistake.line.map(|line| (line, 1));
            notices.push(
                strip("notice-settings", danger, sentence(&mistake))
                    .child(Button::new("notice-settings-open").small().label(t("Open File")).on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| this.show_own_file(path.clone(), at, window, cx),
                    )))
                    .child(
                        Button::new("notice-settings-close").ghost().xsmall().icon(IconName::Close).tooltip(t("Close")).on_click(
                            |_: &ClickEvent, _, cx| crate::theme::set_mistake(None, cx),
                        ),
                    )
                    .into_any_element(),
            );
        }
        if crate::session::crashed(cx) {
            notices.push(
                strip(
                    "notice-crash",
                    warning,
                    t("Wercode closed unexpectedly last time. The log on this computer says what happened.").into(),
                )
                .child(Button::new("notice-crash-open").small().label(t("Open Log")).on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| {
                        this.open_log(window, cx);
                        crate::session::crash_told(cx);
                    },
                )))
                .child(
                    Button::new("notice-crash-close").ghost().xsmall().icon(IconName::Close).tooltip(t("Close")).on_click(
                        |_: &ClickEvent, _, cx| crate::session::crash_told(cx),
                    ),
                )
                .into_any_element(),
            );
        }
        notices
    }

    pub(crate) fn open_log(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = wercode_core::logfile::log_path().filter(|path| path.is_file()) {
            // What happened last is at the end.
            let lines = std::fs::read(&path).map_or(1, |text| text.iter().filter(|b| **b == b'\n').count().max(1));
            self.show_own_file(path, Some((lines as u32, 1)), window, cx);
        }
    }
}
