//! The title bar.

use gpui::{Context, FontWeight, MouseButton, Window, div, prelude::*, px};
use sai_theme::{FONT_MONO, Theme};
use sai_ui::{keycap, label};

use crate::{actions::*, file_tree, host::WsState, titlebar};

use super::{CommandPalette_, RAIL_W, Shell};

impl Shell {
    pub(super) fn title_bar(
        &self,
        t: &Theme,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let palette_keys = crate::actions::keys_for(window, &CommandPalette_, cx);
        let project = self
            .root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "~".into());
        let others = self.others(cx);
        let chat = self.chat.read(cx);
        let branch_chip = chat.worktree_dir().map(|_| {
            div()
                .px(px(5.))
                .h(px(16.))
                .flex()
                .items_center()
                .border_1()
                .border_color(t.line)
                .rounded(px(1.))
                .font_family(FONT_MONO)
                .text_size(px(10.))
                .text_color(t.muted)
                .child(crate::chat_worktree::branch_label(chat.chat_id()).to_uppercase())
        });
        let inset = titlebar::leading_inset();
        let bar = div()
            .id("titlebar")
            .flex_none()
            .h(px(titlebar::HEIGHT))
            .flex()
            .items_center()
            .bg(t.surface)
            .border_b_1()
            .border_color(t.line)
            .pl(inset)
            .child(
                div()
                    .w(px(RAIL_W))
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_r_1()
                    .border_color(t.line)
                    .child(titlebar::logo(t, 20.)),
            )
            .child(
                div()
                    .px(px(14.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .font_family(FONT_MONO)
                    .text_size(px(12.))
                    .text_color(t.muted)
                    .child(
                        div()
                            .text_color(t.fg)
                            .font_weight(FontWeight::BOLD)
                            .child("sai-rs"),
                    )
                    .child(div().text_color(t.faint).child("/"))
                    .child(
                        div()
                            .id("project-switcher")
                            .px(px(4.))
                            .h(px(20.))
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .cursor_pointer()
                            .hover(|d| d.bg(t.highlight).text_color(t.fg))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            // Straight to this workspace: an action would go
                            // wherever focus is, which may not reach it.
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_recent(&OpenRecent, window, cx)
                            }))
                            .child(project)
                            .child(div().text_color(t.faint).text_size(px(9.)).child("▾")),
                    )
                    // One square per other open workspace, coloured by state.
                    .when(!others.is_empty(), |d| {
                        d.child(
                            div()
                                .id("workspace-dots")
                                .h(px(20.))
                                .px(px(4.))
                                .flex()
                                .items_center()
                                .gap(px(3.))
                                .cursor_pointer()
                                .hover(|d| d.bg(t.highlight))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_recent(&OpenRecent, window, cx)
                                }))
                                .children(others.iter().take(8).map(|(_, state)| {
                                    let (fill, border) = match state {
                                        WsState::Approval => (t.red, t.red),
                                        WsState::Busy => (t.accent, t.accent),
                                        WsState::Done => (t.green, t.green),
                                        WsState::Idle => (t.surface, t.faint),
                                    };
                                    div().size(px(7.)).bg(fill).border_1().border_color(border)
                                })),
                        )
                    })
                    .when(!self.tree.folders.is_empty(), |d| {
                        d.child(
                            div()
                                .text_color(t.faint)
                                .child(format!("+{}", self.tree.folders.len())),
                        )
                    })
                    .children(branch_chip)
                    .when(self.tabs.get(self.active).is_some(), |d| {
                        d.child(div().text_color(t.faint).child("/"))
                    })
                    // A file from another workspace folder names that folder.
                    .children(
                        self.tabs
                            .get(self.active)
                            .and_then(|tab| tab.path(cx))
                            .and_then(|p| self.tree.folder_of(&p))
                            .filter(|f| *f != self.tree.root)
                            .map(|f| {
                                div()
                                    .flex()
                                    .gap(px(8.))
                                    .child(file_tree::folder_name(&f))
                                    .child(div().text_color(t.faint).child("/"))
                            }),
                    )
                    .children(self.tabs.get(self.active).map(|tab| tab.title(cx))),
            )
            .child(div().flex_1())
            .child({
                let gh = cx.try_global::<crate::account::GithubState>();
                let login = gh.and_then(|g| g.account.as_ref().map(|a| a.login.clone()));
                let pending = gh.is_some_and(|g| g.pending.is_some());
                let syncing = gh.is_some_and(|g| g.syncing);
                let text = match (&login, pending) {
                    (Some(l), _) => format!("@{l}{}", if syncing { " ⟳" } else { "" }),
                    (None, true) => "Waiting for GitHub…".into(),
                    (None, false) => "Sign in".into(),
                };
                let signed_in = login.is_some();
                div()
                    .id("account-button")
                    .mr(px(8.))
                    .px(px(8.))
                    .h(px(22.))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .hover(|d| d.bg(t.highlight))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| {
                        let action: Box<dyn gpui::Action> = if signed_in {
                            Box::new(crate::account::SyncSettings)
                        } else {
                            Box::new(crate::account::SignIn)
                        };
                        window.dispatch_action(action, cx)
                    })
                    .child(label(t, text, if signed_in { t.muted } else { t.faint }))
            })
            .child(
                div()
                    .id("palette-button")
                    .mr(px(10.))
                    .px(px(8.))
                    .h(px(22.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .border_1()
                    .border_color(t.line)
                    .hover(|d| d.bg(t.highlight))
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.command_palette(&CommandPalette_, window, cx)
                    }))
                    .child(label(t, "Commands", t.muted))
                    .child(keycap(t, palette_keys)),
            )
            .children(titlebar::window_buttons(t, window));
        titlebar::draggable(bar)
    }
}
