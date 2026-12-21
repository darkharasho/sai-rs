//! What the chat pane shows while no provider is signed in: which CLIs
//! were found, a sign-in button for each, and what works without chat.
//! Once one signs in, the composer comes back.

use gpui::{AnyElement, App, MouseButton, SharedString, Window, div, prelude::*, px};
use sai_chat::{ProviderKind, auth::AuthStatus};
use sai_theme::{FONT_MONO, FONT_SANS, Theme};
use sai_ui::{Tone, keycap, label, small_button};

use crate::{
    actions::{QuickOpen, ShowGit, ShowSearch, ShowTerminal},
    provider_auth::{
        CancelSignIn, OpenSignInPage, PasteSignInCode, ProviderAuth, RefreshSignIns, sign_in_action,
    },
};

use super::ChatView;

fn action_button(
    t: &Theme,
    id: impl Into<SharedString>,
    text: &'static str,
    tone: Tone,
    action: Box<dyn gpui::Action>,
) -> AnyElement {
    small_button(t, id.into(), text, tone)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx))
        .into_any_element()
}

/// The status line and dot colour for one provider.
fn status(t: &Theme, kind: ProviderKind, auth: &ProviderAuth) -> (gpui::Rgba, SharedString) {
    let message = auth.message.get(&kind).cloned();
    if auth.pending_for(kind).is_some() {
        return (
            t.accent,
            message.unwrap_or_else(|| "Finish signing in in your browser".into()),
        );
    }
    match auth.status(kind) {
        Some(AuthStatus::SignedIn { .. }) => (t.green, "Signed in".into()),
        Some(AuthStatus::SignedOut) => (
            t.red,
            message
                .filter(|m| m.contains("failed") || m.contains("nvalid") || m.contains("cancel"))
                .unwrap_or_else(|| format!("Found {}, not signed in", kind.binary()).into()),
        ),
        Some(AuthStatus::Missing) => (
            t.faint,
            format!("{} not found. {}", kind.binary(), kind.install_hint()).into(),
        ),
        Some(AuthStatus::Unknown(e)) => (t.yellow, format!("Couldn't check: {e}").into()),
        None => (t.faint, "Checking…".into()),
    }
}

impl ChatView {
    /// No provider is signed in, and this chat has no session running, so
    /// there's nothing a composer could send to.
    pub(super) fn chat_off(&self, cx: &App) -> bool {
        self.chat.session.is_none() && crate::provider_auth::chat_ready(cx) == Some(false)
    }

    /// The sign-in panel shown in place of the composer.
    pub(super) fn no_provider(&self, t: &Theme, window: &Window, cx: &App) -> AnyElement {
        let Some(auth) = cx.try_global::<ProviderAuth>() else {
            return div().into_any_element();
        };
        // One amber button: the first provider that's installed.
        let first = ProviderKind::ALL.into_iter().find(|k| {
            matches!(
                auth.status(*k),
                Some(AuthStatus::SignedOut | AuthStatus::Unknown(_))
            )
        });
        let rows = ProviderKind::ALL.into_iter().map(|kind| {
            let (color, text) = status(t, kind, auth);
            let id = kind.id();
            let mut r = div()
                .min_h(px(30.))
                .px(px(10.))
                .py(px(5.))
                .flex()
                .items_center()
                .gap(px(10.))
                .border_t_1()
                .border_color(t.line)
                .child(
                    div()
                        .flex_none()
                        .font_family(FONT_MONO)
                        .text_size(px(11.))
                        .text_color(color)
                        .child("●"),
                )
                .child(
                    div()
                        .flex_none()
                        .w(px(84.))
                        .child(label(t, kind.label(), t.fg)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .font_family(FONT_SANS)
                        .text_size(px(12.))
                        .text_color(t.muted)
                        .child(text),
                );
            if let Some(p) = auth.pending_for(kind) {
                if p.url.is_some() {
                    r = r.child(action_button(
                        t,
                        format!("np-open-{id}"),
                        "Open page",
                        Tone::Normal,
                        Box::new(OpenSignInPage),
                    ));
                }
                if matches!(kind, ProviderKind::Claude | ProviderKind::Antigravity) {
                    r = r.child(action_button(
                        t,
                        format!("np-paste-{id}"),
                        "Paste code",
                        Tone::Normal,
                        Box::new(PasteSignInCode),
                    ));
                }
                r = r.child(action_button(
                    t,
                    format!("np-cancel-{id}"),
                    "Cancel",
                    Tone::Normal,
                    Box::new(CancelSignIn),
                ));
            } else if matches!(
                auth.status(kind),
                Some(AuthStatus::SignedOut | AuthStatus::Unknown(_))
            ) {
                let tone = if first == Some(kind) && auth.pending.is_none() {
                    Tone::Primary
                } else {
                    Tone::Normal
                };
                r = r.child(action_button(
                    t,
                    format!("np-sign-in-{id}"),
                    "Sign in",
                    tone,
                    sign_in_action(kind),
                ));
            }
            r
        });
        let recheck = ProviderKind::ALL.iter().any(|k| {
            matches!(
                auth.status(*k),
                Some(AuthStatus::Missing | AuthStatus::Unknown(_))
            )
        });
        let hint = |action: &dyn gpui::Action, what: &'static str| {
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(keycap(t, crate::actions::keys_for(window, action, cx)))
                .child(div().text_color(t.faint).child(what))
        };
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .border_1()
                    .border_color(t.line)
                    .bg(t.surface)
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .h(px(28.))
                            .px(px(10.))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(label(t, "Chat is off", t.accent))
                            .child(label(t, "· no provider signed in", t.faint))
                            .child(div().flex_1())
                            .when(recheck, |d| {
                                d.child(action_button(
                                    t,
                                    "np-recheck",
                                    "Check again",
                                    Tone::Normal,
                                    Box::new(RefreshSignIns),
                                ))
                            }),
                    )
                    .children(rows),
            )
            .child(
                div()
                    .font_family(FONT_SANS)
                    .text_size(px(12.))
                    .text_color(t.muted)
                    .child(
                        "Files, git, search and the terminal work without chat. \
                         Each provider signs in with its own CLI; sai-rs never sees the token.",
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x(px(14.))
                    .gap_y(px(6.))
                    .font_family(FONT_MONO)
                    .text_size(px(11.))
                    .child(hint(&QuickOpen, "open file"))
                    .child(hint(&ShowSearch, "search"))
                    .child(hint(&ShowGit, "git"))
                    .child(hint(&ShowTerminal, "terminal")),
            )
            .into_any_element()
    }
}
