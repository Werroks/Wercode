//! The parts of the git panel for mending the last commit and for changes put aside.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use wercode_core::history;
use wercode_core::i18n::{t, tf};
use wercode_core::stash::{self, LastCommit, Stash};

use super::GitPanel;
use crate::panel::graph::ago_text;

/// The last commit is being mended; its message is in the field.
pub(super) struct Amending {
    commit: LastCommit,
    /// What was in the message field before.
    draft: String,
}

impl GitPanel {
    pub(super) fn is_amending(&self) -> bool {
        self.amending.is_some()
    }

    /// Puts the message of the last commit into the field, to be sent as a
    /// better version of that commit; or the user's own text back.
    pub fn toggle_amend(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if self.amending.is_some() {
            self.stop_amending(window, cx);
            return;
        }
        let root = self.root.clone();
        self.error = None;
        cx.spawn_in(window, async move |this, cx| {
            let last = cx.background_executor().spawn(async move { stash::last_commit(&root) }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                match last {
                    // Asked for twice: the first answer already stands.
                    Some(_) if this.amending.is_some() => {}
                    Some(commit) => {
                        let message = commit.message.clone();
                        let draft = this.message.read(cx).value().to_string();
                        this.amending = Some(Amending { commit, draft });
                        this.message.update(cx, |input, cx| {
                            input.set_value(message, window, cx);
                            input.focus(window, cx);
                        });
                    }
                    None => this.error = Some(t("There is no commit to amend yet.").into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn stop_amending(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Amending { draft, .. }) = self.amending.take() {
            self.message.update(cx, |input, cx| input.set_value(draft, window, cx));
            cx.notify();
        }
    }

    pub(super) fn amend(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(amending) = &self.amending else { return };
        let (hash, message) = (amending.commit.hash.clone(), self.message.read(cx).value().to_string());
        self.run(move |root| stash::amend(root, &hash, &message), Self::stop_amending, window, cx);
    }

    /// Puts all changes aside. What is written in the message field names them.
    pub fn stash(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.git.as_ref().is_none_or(|git| git.changes.is_empty()) {
            self.error = Some(t("There are no changes to put aside.").into());
            cx.notify();
            return;
        }
        // While amending, the field has the message of a commit.
        let named = !self.is_amending();
        let message = if named { self.message.read(cx).value().to_string() } else { String::new() };
        self.run(
            move |root| stash::push(root, &message),
            move |this, window, cx| {
                if named {
                    this.message.update(cx, |input, cx| input.set_value("", window, cx));
                }
            },
            window,
            cx,
        );
    }

    fn forget_stash(&mut self, stash: Stash, window: &mut Window, cx: &mut Context<Self>) {
        let title = tf("Delete \u{201c}{name}\u{201d}?", &[("name", &stash.message)]);
        let detail = t("The changes put aside there will be lost. This cannot be undone.");
        let answer = window.prompt(PromptLevel::Warning, &title, Some(detail), &[t("Delete"), t("Cancel")], cx);
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.run(move |root| stash::forget(root, &stash.hash), |_, _, _| {}, window, cx);
            });
        })
        .detach();
    }

    /// Reads again what is put aside; the status of the files does not tell.
    pub(super) fn read_stashes(&mut self, cx: &mut Context<Self>) {
        let root = self.root.clone();
        self.reading_stashes = Some(cx.spawn(async move |this, cx| {
            let stashes = cx.background_executor().spawn(async move { stash::list(&root) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.stashes != stashes {
                    this.stashes = stashes;
                    cx.notify();
                }
            });
        }));
    }

    /// The two buttons under the message field, and a warning when a remote
    /// has the commit being mended.
    pub(super) fn render_more(&self, clean: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let amending = self.amending.as_ref();
        let buttons = h_flex()
            .gap_1()
            .child(
                Button::new("git-amend")
                    .ghost()
                    .xsmall()
                    .when(amending.is_some(), |button| button.icon(IconName::Check))
                    .label(t("Amend"))
                    .tooltip(t("Change the last commit: its message, and staged files join it"))
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.toggle_amend(window, cx))),
            )
            .child(
                Button::new("git-stash")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(Lucide::Archive))
                    .label(t("Stash"))
                    .tooltip(t("Put all changes aside, new files too; the message names them"))
                    .disabled(self.busy || clean)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.stash(window, cx))),
            );
        v_flex().gap_1().child(buttons).when(amending.is_some_and(|a| a.commit.pushed), |d| {
            d.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().warning)
                    .child(t("This commit is already on the remote: amended, it can only be pushed by force.")),
            )
        })
    }

    pub(super) fn render_stashes(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.stashes.is_empty() {
            return None;
        }
        let theme = cx.theme();
        let (muted, hover) = (theme.muted_foreground, theme.list_hover);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs() as i64);
        let rows: Vec<_> = self
            .stashes
            .iter()
            .enumerate()
            .map(|(ix, stash)| {
                let (popped, forgotten) = (stash.hash.clone(), stash.clone());
                h_flex()
                    .w_full()
                    .gap_1p5()
                    .pl_3()
                    .pr_2()
                    .py_0p5()
                    .text_sm()
                    .hover(|s| s.bg(hover))
                    .child(Icon::new(Lucide::Archive).small().text_color(muted))
                    .child(div().flex_1().min_w_0().truncate().child(stash.message.clone()))
                    .child(
                        div().flex_none().text_xs().text_color(muted).child(ago_text(history::ago(stash.time, now))),
                    )
                    .child(
                        Button::new(("git-stash-pop", ix))
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(Lucide::ArchiveRestore))
                            .tooltip(t("Bring these changes back"))
                            .disabled(self.busy)
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                let hash = popped.clone();
                                this.run(move |root| stash::pop(root, &hash), |_, _, _| {}, window, cx);
                            })),
                    )
                    .child(
                        Button::new(("git-stash-forget", ix))
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(Lucide::Trash))
                            .tooltip(t("Delete these changes"))
                            .disabled(self.busy)
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.forget_stash(forgotten.clone(), window, cx)
                            })),
                    )
            })
            .collect();
        let title = div()
            .h(px(28.))
            .pl_3()
            .flex()
            .items_center()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(muted)
            .child(format!("{}  {}", t("STASHED"), rows.len()));
        Some(v_flex().w_full().child(title).children(rows).into_any_element())
    }
}

#[cfg(test)]
impl GitPanel {
    pub fn stashed(&self) -> usize {
        self.stashes.len()
    }
}
