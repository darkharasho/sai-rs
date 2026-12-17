//! The status bar.

use gpui::{App, SharedString, div, prelude::*, px};
use sai_theme::{FONT_MONO, Theme};

use crate::{actions::*, app_settings::AppSettings};

use super::{Shell, Tab};

impl Shell {
    pub(super) fn status_bar(&self, t: &Theme, cx: &App) -> impl IntoElement {
        let editor = match self.tabs.get(self.active) {
            Some(Tab::Editor(e)) => Some(e.read(cx)),
            _ => None,
        };
        let pos = editor.map(|e| SharedString::from(e.position_label()));
        let lang = editor.map(|e| SharedString::from(e.language()));
        let note = editor.and_then(|e| e.status.clone());
        let branch = self
            .git
            .read(cx)
            .branch()
            .map(|b| SharedString::from(format!("⎇ {b}")));
        let seg = |s: SharedString| {
            div()
                .h_full()
                .px(px(10.))
                .flex()
                .items_center()
                .border_r_1()
                .border_color(t.line)
                .child(s)
        };
        let problem = AppSettings::problem(cx);
        div()
            .flex_none()
            .h(px(22.))
            .flex()
            .items_center()
            .bg(t.surface)
            .border_t_1()
            .border_color(t.line)
            .font_family(FONT_MONO)
            .text_size(px(10.5))
            .text_color(t.muted)
            .children(problem.map(|p| {
                div()
                    .id("settings-problem")
                    .h_full()
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .text_color(t.red)
                    .cursor_pointer()
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(OpenSettings), cx))
                    .child(p)
            }))
            .children(branch.map(seg))
            .children(
                // The newest message wins: a notice lasts a few seconds, the
                // editor's status until the next keystroke.
                self.notice
                    .clone()
                    .or(note)
                    .or_else(|| {
                        cx.try_global::<crate::account::GithubState>()
                            .and_then(|g| g.status.clone())
                    })
                    .or_else(|| {
                        cx.try_global::<crate::updater::UpdateState>()
                            .and_then(|u| u.status.clone())
                    })
                    .map(|n| div().px(px(10.)).text_color(t.accent).child(n)),
            )
            .child(div().flex_1())
            .children(
                cx.try_global::<crate::updater::UpdateState>()
                    .and_then(|u| {
                        let restart = u.installed.is_some();
                        u.chip().map(|chip| {
                            div()
                                .id("update-chip")
                                .h_full()
                                .px(px(10.))
                                .flex()
                                .items_center()
                                .border_l_1()
                                .border_color(t.line)
                                .text_color(t.accent)
                                .cursor_pointer()
                                .hover(|s| s.bg(t.raised))
                                .on_click(move |_, window, cx| {
                                    if restart {
                                        window.dispatch_action(
                                            Box::new(crate::updater::RestartToUpdate),
                                            cx,
                                        )
                                    } else {
                                        window.dispatch_action(
                                            Box::new(crate::updater::InstallUpdate),
                                            cx,
                                        )
                                    }
                                })
                                .child(chip)
                        })
                    }),
            )
            .children(pos.map(seg))
            .children(lang.map(seg))
            .child(seg(self.backend.clone()))
            .child({
                let version = seg(SharedString::from(env!("CARGO_PKG_VERSION")));
                // A Flatpak is updated by `flatpak update`, so there's nothing to check.
                if sai_host::flatpak() {
                    version.into_any_element()
                } else {
                    version
                        .id("version")
                        .cursor_pointer()
                        .hover(|s| s.bg(t.raised))
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(crate::updater::CheckForUpdates), cx)
                        })
                        .into_any_element()
                }
            })
    }
}
