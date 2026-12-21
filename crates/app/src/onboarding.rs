//! The sign-in screen shown before the workspace on first launch: GitHub
//! (settings sync, or "local only" to skip it), then the chat providers
//! (or "continue without chat": the editor opens with chat off until one
//! is signed in). Passing it once is remembered, so later launches open
//! the editor straight away and never wait on the sign-in checks.

use gpui::{
    AnyElement, App, Div, Global, KeyDownEvent, MouseButton, SharedString, Window, div, prelude::*,
    px,
};
use sai_chat::{ProviderKind, auth::AuthStatus};
use sai_theme::{FONT_MONO, FONT_SANS, Theme};
use sai_ui::{Tone, keycap, label};

use crate::{
    account::{GithubState, SignIn},
    provider_auth::{
        CancelSignIn, OpenSignInPage, PasteSignInCode, ProviderAuth, RefreshSignIns, sign_in_action,
    },
    titlebar,
};

gpui::actions!(
    onboarding,
    [
        /// Keep settings on this machine instead of syncing them via GitHub.
        UseLocalSettings,
        /// Open the editor with chat off until a provider is signed in.
        ContinueWithoutChat
    ]
);

/// Set once the screen has been passed; it doesn't come back mid-session.
#[derive(Default)]
pub struct Onboarding {
    pub passed: bool,
    /// The user chose to keep settings local (no GitHub sign-in).
    local_only: bool,
    /// The user did something on the screen, so it waits for Continue
    /// instead of vanishing when the last check comes in.
    acted: bool,
}

impl Global for Onboarding {}

/// Marks the "local settings only" choice, so it's asked once.
fn local_only_marker() -> std::path::PathBuf {
    sai_settings::data_dir().join("github-skipped")
}

/// Marks the screen as passed (signed in, or "continue without chat").
fn passed_marker() -> std::path::PathBuf {
    sai_settings::data_dir().join("onboarded")
}

fn touch(path: &std::path::Path) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, b"");
}

pub fn init(cx: &mut App) {
    // SAI_RS_SKIP_SIGNIN is for development and screenshots only.
    let passed = std::env::var_os("SAI_RS_SKIP_SIGNIN").is_some() || passed_marker().exists();
    let local_only = local_only_marker().exists();
    cx.set_global(Onboarding {
        passed,
        local_only,
        acted: false,
    });
    cx.on_action(|_: &UseLocalSettings, cx| {
        touch(&local_only_marker());
        cx.global_mut::<Onboarding>().local_only = true;
        cx.refresh_windows();
    });
    cx.on_action(|_: &ContinueWithoutChat, cx| {
        if github_done(cx) {
            pass(cx);
        }
    });
}

fn local_only(cx: &App) -> bool {
    cx.try_global::<Onboarding>().is_some_and(|o| o.local_only)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    /// Show the sign-in screen.
    Needed,
    Open,
}

fn github_done(cx: &App) -> bool {
    local_only(cx)
        || cx
            .try_global::<GithubState>()
            .is_some_and(|g| g.account.is_some())
}

fn any_provider(cx: &App) -> bool {
    cx.try_global::<ProviderAuth>()
        .is_some_and(ProviderAuth::any_signed_in)
}

pub fn gate(cx: &mut App) -> Gate {
    let Some(o) = cx.try_global::<Onboarding>() else {
        return Gate::Open;
    };
    if o.passed {
        return Gate::Open;
    }
    let untouched = !o.acted && cx.try_global::<ProviderAuth>().is_none_or(|a| !a.touched());
    if untouched && github_done(cx) && any_provider(cx) {
        // Everything was already signed in at launch: go straight in.
        pass(cx);
        return Gate::Open;
    }
    Gate::Needed
}

/// Leave the screen for good (this launch and the next ones).
fn pass(cx: &mut App) {
    touch(&passed_marker());
    cx.global_mut::<Onboarding>().passed = true;
    cx.refresh_windows();
}

fn acted(cx: &mut App) {
    if cx.has_global::<Onboarding>() {
        cx.global_mut::<Onboarding>().acted = true;
    }
}

fn continue_(cx: &mut App) {
    if github_done(cx) && any_provider(cx) {
        pass(cx);
    }
}

fn button(t: &Theme, id: SharedString, text: &'static str, tone: Tone) -> gpui::Stateful<Div> {
    sai_ui::button(t, id, text, tone)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

fn action_button(
    t: &Theme,
    id: impl Into<SharedString>,
    text: &'static str,
    key: Option<&'static str>,
    primary: bool,
    action: Box<dyn gpui::Action>,
) -> AnyElement {
    button(
        t,
        id.into(),
        text,
        if primary { Tone::Primary } else { Tone::Normal },
    )
    .children(key.map(|k| cap(t, k, primary)))
    .on_click(move |_, window, cx| {
        acted(cx);
        window.dispatch_action(action.boxed_clone(), cx)
    })
    .into_any_element()
}

/// A keycap for a button; on a primary (amber) button it's outlined in ink,
/// since the usual keycap vanishes there.
fn cap(t: &Theme, k: &'static str, primary: bool) -> AnyElement {
    if primary {
        div()
            .px(px(4.))
            .border_1()
            .border_color(t.accent_ink)
            .font_family(FONT_MONO)
            .text_size(px(9.5))
            .text_color(t.accent_ink)
            .line_height(px(14.))
            .child(k)
            .into_any_element()
    } else {
        keycap(t, k).into_any_element()
    }
}

fn step_header(
    t: &Theme,
    n: &str,
    title: &str,
    done: bool,
    active: bool,
    need: &'static str,
) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(10.))
        .font_family(FONT_MONO)
        .text_size(px(11.))
        .child(
            div()
                .text_color(if active { t.accent } else { t.faint })
                .child(format!("{n}/")),
        )
        .child(
            div()
                .text_color(if active { t.fg } else { t.faint })
                .child(title.to_uppercase()),
        )
        .child(div().flex_1().h(px(1.)).bg(t.line))
        .child(if done {
            div().text_color(t.green).child("DONE")
        } else if active {
            div().text_color(t.accent).child(need)
        } else {
            div().text_color(t.faint).child("LOCKED")
        })
}

fn row(t: &Theme) -> Div {
    div()
        .min_h(px(40.))
        .px(px(12.))
        .py(px(8.))
        .flex()
        .items_center()
        .gap(px(12.))
        .border_1()
        .border_color(t.line)
        .bg(t.surface)
}

fn dot(color: gpui::Rgba) -> Div {
    div()
        .font_family(FONT_MONO)
        .text_size(px(11.))
        .text_color(color)
        .child("●")
}

fn github_step(t: &Theme, cx: &App) -> Div {
    let gh = cx.try_global::<GithubState>();
    let login = gh.and_then(|g| g.account.as_ref().map(|a| a.login.clone()));
    let pending = gh.and_then(|g| g.pending.clone());
    let status = gh.and_then(|g| g.status.clone());
    let local = login.is_none() && pending.is_none() && local_only(cx);
    let mut r = row(t).child(dot(if login.is_some() || local {
        t.green
    } else if pending.is_some() {
        t.accent
    } else {
        t.red
    }));
    r = r.child(
        div()
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(label(t, "GitHub", t.fg))
            .child(
                div()
                    .text_size(px(12.))
                    .font_family(FONT_SANS)
                    .text_color(t.muted)
                    .child(match (&login, &pending) {
                        (Some(l), _) => SharedString::from(format!(
                            "Signed in as @{l}. Settings sync to your private sai-rs-config repo."
                        )),
                        (None, Some(_)) => status.unwrap_or_else(|| "Waiting for GitHub…".into()),
                        (None, None) if local => SharedString::from(
                            "Settings stay on this machine. Sign in from Settings → Account to sync them.",
                        ),
                        (None, None) => status
                            .filter(|s| s.contains("failed") || s.contains("expired"))
                            .unwrap_or_else(|| {
                                "Keeps your settings in a private sai-rs-config repo.".into()
                            }),
                    }),
            ),
    );
    if let Some(code) = pending.filter(|_| login.is_none()) {
        let uri = code.verification_uri.clone();
        r = r
            .child(
                div()
                    .px(px(10.))
                    .h(px(28.))
                    .flex()
                    .items_center()
                    .border_1()
                    .border_color(t.accent)
                    .font_family(FONT_MONO)
                    .text_size(px(15.))
                    .text_color(t.fg)
                    .child(code.user_code.clone()),
            )
            .child(
                button(t, "gh-open".into(), "Open page", Tone::Normal).on_click(move |_, _, cx| {
                    acted(cx);
                    sai_webview::open_url(&uri, cx)
                }),
            );
    } else if login.is_none() && !local {
        r = r
            .child(action_button(
                t,
                "gh-local",
                "Local only",
                Some("L"),
                false,
                Box::new(UseLocalSettings),
            ))
            .child(action_button(
                t,
                "gh-sign-in",
                "Sign in",
                Some("G"),
                true,
                Box::new(SignIn),
            ));
    }
    div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(step_header(
            t,
            "01",
            "GitHub",
            login.is_some() || local,
            true,
            "REQUIRED",
        ))
        .child(r)
}

fn provider_step(t: &Theme, unlocked: bool, cx: &App) -> Div {
    let auth = cx.try_global::<ProviderAuth>();
    let any = any_provider(cx);
    let mut col = div().flex().flex_col().gap(px(10.)).child(step_header(
        t,
        "02",
        "AI provider · for chat",
        any,
        unlocked,
        "OPTIONAL",
    ));
    let mut rows = div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .when(!unlocked, |d| d.opacity(0.45));
    for (i, kind) in ProviderKind::ALL.into_iter().enumerate() {
        let status = auth.and_then(|a| a.status(kind).cloned());
        let pending = auth
            .and_then(|a| a.pending_for(kind))
            .map(|p| p.url.is_some());
        let message = auth.and_then(|a| a.message.get(&kind).cloned());
        let (color, text): (gpui::Rgba, SharedString) = match (&status, pending) {
            (_, Some(_)) => (
                t.accent,
                message.unwrap_or_else(|| "Finish signing in in your browser".into()),
            ),
            (Some(AuthStatus::SignedIn { method }), _) => (
                t.green,
                match method {
                    Some(m) => format!("Signed in ({m})").into(),
                    None => "Signed in".into(),
                },
            ),
            (Some(AuthStatus::SignedOut), _) => (
                t.red,
                message
                    .filter(|m| m.contains("failed") || m.contains("nvalid"))
                    .unwrap_or_else(|| "Not signed in".into()),
            ),
            (Some(AuthStatus::Missing), _) => (t.faint, kind.install_hint().into()),
            (Some(AuthStatus::Unknown(e)), _) => (t.yellow, format!("Couldn't check: {e}").into()),
            (None, _) => (t.faint, "Checking…".into()),
        };
        let what = match kind {
            ProviderKind::Claude => "Claude subscription or Console account",
            ProviderKind::Codex => "ChatGPT account",
            ProviderKind::Antigravity => "Google account",
        };
        let key = ["1", "2", "3"][i];
        let mut r = row(t).child(dot(color)).child(
            div()
                .flex_1()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .items_baseline()
                        .child(label(t, kind.label(), t.fg))
                        .child(
                            div()
                                .font_family(FONT_MONO)
                                .text_size(px(10.))
                                .text_color(t.faint)
                                .child(what),
                        ),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .font_family(FONT_SANS)
                        .text_color(t.muted)
                        .child(text),
                ),
        );
        if unlocked {
            match (&status, pending) {
                (_, Some(has_url)) => {
                    if has_url {
                        r = r.child(action_button(
                            t,
                            format!("open-{key}"),
                            "Open page",
                            None,
                            false,
                            Box::new(OpenSignInPage),
                        ));
                    }
                    if matches!(kind, ProviderKind::Claude | ProviderKind::Antigravity) {
                        r = r.child(action_button(
                            t,
                            "paste",
                            "Paste code",
                            None,
                            false,
                            Box::new(PasteSignInCode),
                        ));
                    }
                    r = r.child(action_button(
                        t,
                        "cancel",
                        "Cancel",
                        None,
                        false,
                        Box::new(CancelSignIn),
                    ));
                }
                (Some(AuthStatus::SignedOut | AuthStatus::Unknown(_)), None) => {
                    r = r.child(action_button(
                        t,
                        format!("sign-in-{key}"),
                        "Sign in",
                        Some(key),
                        !any,
                        sign_in_action(kind),
                    ));
                }
                _ => {}
            }
        }
        rows = rows.child(r);
    }
    col = col.child(rows);
    // After installing a CLI, look again without restarting.
    let needs_recheck = auth.is_some_and(|a| {
        ProviderKind::ALL.iter().any(|k| {
            matches!(
                a.status(*k),
                Some(AuthStatus::Missing | AuthStatus::Unknown(_))
            )
        })
    });
    if unlocked && needs_recheck && !any {
        col = col.child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .flex_1()
                        .font_family(FONT_SANS)
                        .text_size(px(12.))
                        .text_color(t.faint)
                        .child("Installed a CLI just now?"),
                )
                .child(action_button(
                    t,
                    "recheck",
                    "Check again",
                    None,
                    false,
                    Box::new(RefreshSignIns),
                )),
        );
    }
    col
}

/// Keys for the sign-in screen; the workspace root installs this while
/// the gate is up (it holds focus then).
pub fn on_key(ev: &KeyDownEvent, window: &mut Window, cx: &mut App) {
    let key = ev.keystroke.key.as_str();
    let m = &ev.keystroke.modifiers;
    if m.control || m.alt || m.platform {
        return;
    }
    let skip = github_done(cx) && !any_provider(cx);
    let action: Option<Box<dyn gpui::Action>> = match key {
        "g" if !github_done(cx) => Some(Box::new(SignIn)),
        "l" if !github_done(cx) => Some(Box::new(UseLocalSettings)),
        "1" if github_done(cx) => Some(sign_in_action(ProviderKind::Claude)),
        "2" if github_done(cx) => Some(sign_in_action(ProviderKind::Codex)),
        "3" if github_done(cx) => Some(sign_in_action(ProviderKind::Antigravity)),
        "c" if skip => Some(Box::new(ContinueWithoutChat)),
        "enter" => {
            continue_(cx);
            None
        }
        _ => None,
    };
    if let Some(a) = action {
        acted(cx);
        window.dispatch_action(a, cx);
    }
}

/// The full-window sign-in screen.
pub fn render(t: &Theme, window: &mut Window, cx: &mut App) -> AnyElement {
    let gh = github_done(cx);
    let ready = gh && any_provider(cx);
    let version = env!("CARGO_PKG_VERSION");
    let _ = window;
    div()
        .id("onboarding")
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll()
        .flex()
        .justify_center()
        .bg(t.bg)
        .child(
            div()
                .w(px(560.))
                .pt(px(72.))
                .pb(px(40.))
                .flex()
                .flex_col()
                .gap(px(28.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(14.))
                        .child(titlebar::logo(t, 44.))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(
                                    div()
                                        .flex()
                                        .gap(px(8.))
                                        .items_baseline()
                                        .font_family(FONT_MONO)
                                        .child(div().text_size(px(18.)).text_color(t.fg).child("sai-rs"))
                                        .child(div().text_size(px(11.)).text_color(t.faint).child(format!("v{version}"))),
                                )
                                .child(label(t, "Sign in to start", t.muted)),
                        ),
                )
                .child(github_step(t, cx))
                .child(provider_step(t, gh, cx))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .font_family(FONT_SANS)
                                .text_size(px(12.))
                                .text_color(t.faint)
                                .child(if gh && !ready {
                                    "Files, git, search and the terminal work without chat. Sign in from the chat pane any time."
                                } else {
                                    "Each provider signs in with its own CLI; sai-rs never sees the token."
                                }),
                        )
                        .when(gh && !ready, |d| {
                            d.child(action_button(
                                t,
                                "no-chat",
                                "Continue without chat",
                                Some("C"),
                                false,
                                Box::new(ContinueWithoutChat),
                            ))
                        })
                        .child(if ready {
                            button(t, "continue".into(), "Continue", Tone::Primary)
                                .child(cap(t, "enter", true))
                                .on_click(|_, _, cx| continue_(cx))
                                .into_any_element()
                        } else {
                            button(t, "continue".into(), "Continue", Tone::Disabled).into_any_element()
                        }),
                ),
        )
        .into_any_element()
}
