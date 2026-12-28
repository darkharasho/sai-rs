//! The status bar.

use gpui::{App, SharedString, div, prelude::*, px};
use sai_theme::{Theme, space};
use sai_ui::TypeExt;
use sai_ui::{Icon, icon};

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
            .map(|b| SharedString::from(b.to_string()));
        let seg = |s: SharedString| {
            div()
                .h_full()
                .px(px(space::M))
                .flex()
                .items_center()
                .border_r_1()
                .border_color(t.line)
                .child(s)
        };
        let problem = AppSettings::problem(cx);
        div()
            .flex_none()
            .h(px(t.ty.row()))
            .flex()
            .items_center()
            .bg(t.surface)
            .border_t_1()
            .border_color(t.line)
            .caption(t)
            .text_color(t.muted)
            .children(problem.map(|p| {
                div()
                    .id("settings-problem")
                    .h_full()
                    .px(px(space::M))
                    .flex()
                    .items_center()
                    .text_color(t.red)
                    .cursor_pointer()
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(OpenSettings), cx))
                    .child(p)
            }))
            .children(branch.map(|b| {
                seg(b)
                    .gap(px(space::XS))
                    .flex_row_reverse()
                    .child(icon(t, Icon::Branch))
            }))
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
                    .map(|n| div().px(px(space::M)).text_color(t.accent).child(n)),
            )
            .child(div().flex_1())
            .children(crate::pause::chip(cx).map(|text| {
                div()
                    .id("pause-chip")
                    .h_full()
                    .px(px(space::M))
                    .flex()
                    .items_center()
                    .border_l_1()
                    .border_color(t.line)
                    .text_color(t.accent)
                    .cursor_pointer()
                    .hover(|s| s.bg(t.raised))
                    .on_click(|_, _, cx| cx.defer(crate::pause::ask))
                    .child(text)
            }))
            .children(
                cx.try_global::<crate::updater::UpdateState>()
                    .and_then(|u| {
                        let restart = u.installed.is_some();
                        u.chip().map(|chip| {
                            div()
                                .id("update-chip")
                                .h_full()
                                .px(px(space::M))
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
            .children(link_chip(&crate::link_host::peers(cx)).map(|(text, tip)| {
                div()
                    .id("link-chip")
                    .h_full()
                    .px(px(space::M))
                    .flex()
                    .items_center()
                    .border_l_1()
                    .border_color(t.line)
                    .text_color(t.accent)
                    .cursor_pointer()
                    .hover(|s| s.bg(t.raised))
                    .tooltip(sai_ui::Tooltip::text(tip, None))
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(OpenDevices), cx))
                    .gap(px(space::XS))
                    .child(icon(t, Icon::Swap))
                    .child(text)
            }))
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

/// The connected-devices chip: `2` after an icon (devices, not connections: one
/// device on the LAN and the relay at once is one) and a tooltip naming each
/// device once with its paths, or nothing with no device connected.
fn link_chip(peers: &[(sai_link::Peer, sai_link::Path)]) -> Option<(SharedString, String)> {
    if peers.is_empty() {
        return None;
    }
    // Device key → (name, paths), in order of first connection.
    let mut devices: Vec<([u8; 32], &str, Vec<sai_link::Path>)> = Vec::new();
    for (p, path) in peers {
        match devices.iter_mut().find(|(k, _, _)| *k == p.public) {
            Some((_, _, paths)) => {
                if !paths.contains(path) {
                    paths.push(*path);
                }
            }
            None => devices.push((p.public, &p.name, vec![*path])),
        }
    }
    let tip = devices
        .iter()
        .map(|(_, name, paths)| {
            let paths: Vec<&str> = paths
                .iter()
                .map(|p| crate::settings_pane::devices::path_text(*p))
                .collect();
            format!("{name} · {}", paths.join(", "))
        })
        .collect::<Vec<_>>()
        .join("\n");
    Some((devices.len().to_string().into(), tip))
}

#[cfg(test)]
mod tests {
    use sai_link::{Path, Peer, PeerKind};

    use super::*;

    fn peer(name: &str, conn: u64) -> Peer {
        Peer {
            public: [conn as u8; 32],
            name: name.into(),
            kind: PeerKind::Phone,
            conn,
        }
    }

    #[test]
    fn chip_hidden_without_peers() {
        assert_eq!(link_chip(&[]), None);
        let (text, tip) = link_chip(&[
            (peer("Pixel 9", 1), Path::Lan),
            (peer("iPad", 2), Path::Relay),
        ])
        .unwrap();
        assert_eq!(text.as_ref(), "2");
        assert_eq!(tip, "Pixel 9 · LAN\niPad · relay");
    }

    #[test]
    fn chip_counts_devices_not_connections() {
        let mut again = peer("Pixel 9", 3);
        again.public = peer("Pixel 9", 1).public;
        let mut third = peer("Pixel 9", 4);
        third.public = again.public;
        let (text, tip) = link_chip(&[
            (peer("Pixel 9", 1), Path::Lan),
            (peer("iPad", 2), Path::Relay),
            (again, Path::Relay),
            (third, Path::Relay),
        ])
        .unwrap();
        assert_eq!(text.as_ref(), "2");
        assert_eq!(tip, "Pixel 9 · LAN, relay\niPad · relay");
    }

    #[gpui::test]
    fn chip_hidden_with_link_off(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| assert!(link_chip(&crate::link_host::peers(cx)).is_none()));
    }
}
