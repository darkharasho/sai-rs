//! Sign-in state for the chat providers. Each CLI keeps its own login;
//! this runs their login commands from the app so nobody needs a terminal.

use std::collections::HashMap;

use gpui::{App, AsyncApp, BorrowAppContext, Global, SharedString, actions};
use sai_chat::{
    ProviderKind,
    auth::{self, AuthStatus, Login, LoginEvent},
};

actions!(
    provider_auth,
    [
        /// Sign in to Claude in the browser.
        SignInClaude,
        /// Sign in to Codex (ChatGPT) in the browser.
        SignInCodex,
        /// Sign in to Antigravity (Google) in the browser.
        SignInAntigravity,
        SignOutClaude,
        SignOutCodex,
        SignOutAntigravity,
        /// Give the pending sign-in the code copied from the browser.
        PasteSignInCode,
        /// Open the pending sign-in page again.
        OpenSignInPage,
        CancelSignIn,
        /// Check which providers are signed in.
        RefreshSignIns
    ]
);

pub struct PendingLogin {
    pub kind: ProviderKind,
    pub url: Option<String>,
    login: Login,
}

#[derive(Default)]
pub struct ProviderAuth {
    pub status: HashMap<ProviderKind, AuthStatus>,
    pub pending: Option<PendingLogin>,
    /// Last thing worth telling the user, per provider.
    pub message: HashMap<ProviderKind, SharedString>,
}

impl Global for ProviderAuth {}

impl ProviderAuth {
    pub fn status(&self, kind: ProviderKind) -> Option<&AuthStatus> {
        self.status.get(&kind)
    }

    pub fn pending_for(&self, kind: ProviderKind) -> Option<&PendingLogin> {
        self.pending.as_ref().filter(|p| p.kind == kind)
    }

    pub fn any_signed_in(&self) -> bool {
        ProviderKind::ALL
            .iter()
            .any(|k| self.status(*k).is_some_and(AuthStatus::signed_in))
    }

    /// Every CLI has answered at least once.
    pub fn all_checked(&self) -> bool {
        ProviderKind::ALL.iter().all(|k| self.status(*k).is_some())
    }

    /// Whether chat can run: `Some(true)` once any provider is signed in,
    /// `Some(false)` once every CLI has answered and none is, `None` while
    /// still checking.
    pub fn chat_ready(&self) -> Option<bool> {
        if self.any_signed_in() {
            Some(true)
        } else {
            self.all_checked().then_some(false)
        }
    }

    /// The user started, finished or cancelled a sign-in this session.
    pub fn touched(&self) -> bool {
        self.pending.is_some() || !self.message.is_empty()
    }
}

/// `chat_ready` for the app's sign-in state (`None` before it exists).
pub fn chat_ready(cx: &App) -> Option<bool> {
    cx.try_global::<ProviderAuth>()
        .and_then(ProviderAuth::chat_ready)
}

fn update(cx: &mut App, f: impl FnOnce(&mut ProviderAuth)) {
    cx.update_global::<ProviderAuth, _>(|s, _| f(s));
    cx.refresh_windows();
}

pub fn init(cx: &mut App) {
    cx.set_global(ProviderAuth::default());
    cx.on_action(|_: &SignInClaude, cx| sign_in(ProviderKind::Claude, cx));
    cx.on_action(|_: &SignInCodex, cx| sign_in(ProviderKind::Codex, cx));
    cx.on_action(|_: &SignInAntigravity, cx| sign_in(ProviderKind::Antigravity, cx));
    cx.on_action(|_: &SignOutClaude, cx| sign_out(ProviderKind::Claude, cx));
    cx.on_action(|_: &SignOutCodex, cx| sign_out(ProviderKind::Codex, cx));
    cx.on_action(|_: &SignOutAntigravity, cx| sign_out(ProviderKind::Antigravity, cx));
    cx.on_action(|_: &PasteSignInCode, cx| paste_code(cx));
    cx.on_action(|_: &OpenSignInPage, cx| {
        if let Some(url) = cx
            .global::<ProviderAuth>()
            .pending
            .as_ref()
            .and_then(|p| p.url.clone())
        {
            sai_webview::open_url(&url, cx);
        }
    });
    cx.on_action(|_: &CancelSignIn, cx| {
        let kind = cx.global::<ProviderAuth>().pending.as_ref().map(|p| p.kind);
        update(cx, |s| s.pending = None); // Dropping the login kills the CLI.
        if let Some(kind) = kind {
            update(cx, |s| {
                s.message.insert(kind, "Sign-in cancelled".into());
            });
        }
    });
    cx.on_action(|_: &RefreshSignIns, cx| {
        for kind in ProviderKind::ALL {
            refresh(kind, cx);
        }
    });
    for kind in ProviderKind::ALL {
        refresh(kind, cx);
    }
}

pub fn sign_in_action(kind: ProviderKind) -> Box<dyn gpui::Action> {
    match kind {
        ProviderKind::Claude => Box::new(SignInClaude),
        ProviderKind::Codex => Box::new(SignInCodex),
        ProviderKind::Antigravity => Box::new(SignInAntigravity),
    }
}

/// Re-check one provider in the background.
pub fn refresh(kind: ProviderKind, cx: &mut App) {
    cx.spawn(async move |cx: &mut AsyncApp| {
        let status = cx
            .background_executor()
            .spawn(async move { auth::status(kind) })
            .await;
        cx.update(|cx| {
            update(cx, |s| {
                s.status.insert(kind, status);
            })
        });
    })
    .detach();
}

fn sign_in(kind: ProviderKind, cx: &mut App) {
    if cx.global::<ProviderAuth>().pending.is_some() {
        // One login at a time; starting another replaces it.
        update(cx, |s| s.pending = None);
    }
    let (tx, rx) = async_channel::unbounded::<LoginEvent>();
    let login = match Login::start(kind, tx) {
        Ok(l) => l,
        Err(e) => {
            update(cx, |s| {
                s.message
                    .insert(kind, format!("Can't start sign-in: {e}").into());
            });
            return;
        }
    };
    update(cx, |s| {
        s.message
            .insert(kind, "Finish signing in in your browser".into());
        s.pending = Some(PendingLogin {
            kind,
            url: None,
            login,
        });
    });
    cx.spawn(async move |cx: &mut AsyncApp| {
        while let Ok(ev) = rx.recv().await {
            let done = matches!(ev, LoginEvent::Done(_));
            cx.update(|cx| {
                // Ignore a login that was cancelled or replaced.
                let current = cx.global::<ProviderAuth>().pending_for(kind).is_some();
                if !current {
                    return;
                }
                match ev {
                    LoginEvent::Url(url) => {
                        // agy runs with --no-browser, so the page is ours to open.
                        if kind == ProviderKind::Antigravity {
                            sai_webview::open_url(&url, cx);
                        }
                        update(cx, |s| {
                            if let Some(p) = s.pending.as_mut() {
                                p.url = Some(url);
                            }
                        })
                    }
                    LoginEvent::Output(line) => update(cx, |s| {
                        s.message.insert(kind, line.into());
                    }),
                    LoginEvent::Done(result) => {
                        update(cx, |s| {
                            s.pending = None;
                            let msg: SharedString = match &result {
                                Ok(()) => format!("Signed in to {}", kind.label()).into(),
                                Err(e) => format!("Sign-in failed: {e}").into(),
                            };
                            s.message.insert(kind, msg);
                        });
                        refresh(kind, cx);
                    }
                }
            });
            if done {
                break;
            }
        }
    })
    .detach();
}

fn paste_code(cx: &mut App) {
    let code = cx
        .read_from_clipboard()
        .and_then(|c| c.text())
        .unwrap_or_default();
    let code = code.trim().to_string();
    if code.is_empty() || code.contains(char::is_whitespace) {
        if let Some(kind) = cx.global::<ProviderAuth>().pending.as_ref().map(|p| p.kind) {
            update(cx, |s| {
                s.message
                    .insert(kind, "Copy the code from the browser first".into());
            });
        }
        return;
    }
    let mut result = None;
    cx.update_global::<ProviderAuth, _>(|s, _| {
        if let Some(p) = s.pending.as_mut() {
            result = Some((p.kind, p.login.submit_code(&code)));
        }
    });
    if let Some((kind, r)) = result {
        update(cx, |s| {
            let msg: SharedString = match r {
                Ok(()) => "Checking the code…".into(),
                Err(e) => format!("Couldn't pass the code on: {e}").into(),
            };
            s.message.insert(kind, msg);
        });
    }
}

fn sign_out(kind: ProviderKind, cx: &mut App) {
    cx.spawn(async move |cx: &mut AsyncApp| {
        let r = cx
            .background_executor()
            .spawn(async move { auth::sign_out(kind) })
            .await;
        cx.update(|cx| {
            update(cx, |s| {
                let msg: SharedString = match r {
                    Ok(()) => format!("Signed out of {}", kind.label()).into(),
                    Err(e) => format!("Sign-out failed: {e}").into(),
                };
                s.message.insert(kind, msg);
            });
            refresh(kind, cx);
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_is_off_only_once_every_cli_answered() {
        let mut a = ProviderAuth::default();
        assert_eq!(a.chat_ready(), None);
        a.status.insert(ProviderKind::Claude, AuthStatus::SignedOut);
        a.status.insert(ProviderKind::Codex, AuthStatus::Missing);
        assert_eq!(a.chat_ready(), None, "Antigravity hasn't answered yet");
        a.status
            .insert(ProviderKind::Antigravity, AuthStatus::Unknown("x".into()));
        assert_eq!(a.chat_ready(), Some(false));
        a.status
            .insert(ProviderKind::Codex, AuthStatus::SignedIn { method: None });
        assert_eq!(a.chat_ready(), Some(true));
    }

    #[test]
    fn a_signed_in_provider_turns_chat_on_before_the_rest_answer() {
        let mut a = ProviderAuth::default();
        a.status
            .insert(ProviderKind::Claude, AuthStatus::SignedIn { method: None });
        assert_eq!(a.chat_ready(), Some(true));
        assert!(!a.touched());
        a.message
            .insert(ProviderKind::Codex, "Sign-in cancelled".into());
        assert!(a.touched());
    }
}
