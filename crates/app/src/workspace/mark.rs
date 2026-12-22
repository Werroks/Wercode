//! Marking a moment and seeing what changed after it: the commands and the
//! flag in the status bar.

use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex};
use gpui_kit::*;
use gpui_kit::assets::IconName as Lucide;
use wercode_core::changes::Side;
use wercode_core::history;
use wercode_core::i18n::{t, tf};
use wercode_core::mark;

use super::Workspace;
use crate::panel::graph::ago_text;

impl Workspace {
    /// Finds the moment marked in an earlier run.
    pub(super) fn read_mark(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.project.as_ref().map(|p| p.root.clone()) else { return };
        cx.spawn(async move |this, cx| {
            let dir = root.clone();
            let found = cx.background_executor().spawn(async move { mark::get(&dir) }).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(project) = this.project.as_mut().filter(|p| p.root == root && p.mark.is_none()) {
                    project.mark = found.map(|mark| mark.time);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Marks this moment. The keyboard stays where it is, so a task can be
    /// given to an agent right away; the flag in the status bar shows it is done.
    pub(super) fn mark_moment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette = None;
        cx.notify();
        let Some(root) = self.project.as_ref().map(|p| p.root.clone()) else { return };
        cx.spawn_in(window, async move |this, cx| {
            let dir = root.clone();
            let marked = cx.background_executor().spawn(async move { mark::set(&dir) }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(project) = this.project.as_mut().filter(|p| p.root == root) else { return };
                match marked {
                    Ok(mark) => {
                        project.mark = Some(mark.time);
                        project.terminals.update(cx, |area, cx| area.refresh_diffs(cx));
                    }
                    Err(error) => {
                        log::error!("could not mark this moment: {error}");
                        this.open_all_changes(Side::Since, None, window, cx);
                        let view = this.project.as_ref().and_then(|p| p.terminals.read(cx).active_changes());
                        if let Some(view) = view {
                            view.update(cx, |view, cx| view.fail(error, cx));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The flag: when the moment was marked; a click shows what changed since.
    pub(super) fn render_mark(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let time = self.project.as_ref()?.mark?;
        let hover = cx.theme().secondary_hover;
        let ago = ago_text(history::ago(time, now()));
        Some(
            h_flex()
                .id("status-mark")
                .test_support()
                .gap_1()
                .px_1()
                .rounded_sm()
                .hover(|s| s.bg(hover))
                .tooltip(move |window, cx| {
                    let text = tf("Marked {ago}. Click to see what changed since.", &[("ago", &ago)]);
                    gpui_kit::component::tooltip::Tooltip::new(text).build(window, cx)
                })
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.open_all_changes(Side::Since, None, window, cx)
                }))
                .child(Icon::new(Lucide::Flag).xsmall())
                .child(t("Mark"))
                .into_any_element(),
        )
    }
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_secs() as i64)
}
