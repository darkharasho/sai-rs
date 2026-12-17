//! GitHub account state: device-flow sign-in and settings sync.

use std::time::Duration;

use gpui::{App, BorrowAppContext, ClipboardItem, Global, SharedString, Task, actions};
use sai_github::{Account, DeviceCode, Poll};

use crate::app_settings::AppSettings;

actions!(
    github,
    [
        /// Sign in to GitHub to sync settings across machines.
        SignIn,
        SignOut,
        /// Sync settings.toml with your private sai-rs-config repo.
        SyncSettings
    ]
);

#[derive(Default)]
pub struct GithubState {
    pub account: Option<Account>,
    /// Device-flow code waiting for the user to enter it.
    pub pending: Option<DeviceCode>,
    pub status: Option<SharedString>,
    pub syncing: bool,
    /// Settings changed while a sync ran; sync again when it's done.
    again: bool,
    /// The pending sync after a settings change; a newer change replaces it.
    debounce: Option<Task<()>>,
}

impl Global for GithubState {}

fn set_status(cx: &mut App, s: impl Into<SharedString>) {
    let s = s.into();
    cx.update_global::<GithubState, _>(|g, _| g.status = Some(s));
    cx.refresh_windows();
}

pub fn init(cx: &mut App) {
    let account = sai_github::load_account();
    let signed_in = account.is_some();
    cx.set_global(GithubState {
        account,
        ..Default::default()
    });
    cx.on_action(|_: &SignIn, cx| sign_in(cx));
    cx.on_action(|_: &SignOut, cx| {
        let _ = sai_github::sign_out();
        cx.update_global::<GithubState, _>(|g, _| {
            g.account = None;
            g.pending = None;
        });
        set_status(cx, "Signed out");
    });
    cx.on_action(|_: &SyncSettings, cx| sync_now(cx));
    if signed_in {
        sync_now(cx);
    }
    // Push local edits a few seconds after settings.toml stops changing.
    cx.observe_global::<AppSettings>(|cx| {
        if cx.global::<GithubState>().account.is_none() {
            return;
        }
        let task = cx.spawn(async move |cx| {
            cx.background_executor().timer(Duration::from_secs(3)).await;
            cx.update(sync_now);
        });
        cx.update_global::<GithubState, _>(|g, _| g.debounce = Some(task));
    })
    .detach();
}

fn sign_in(cx: &mut App) {
    if cx.global::<GithubState>().pending.is_some() {
        return;
    }
    set_status(cx, "Contacting GitHub…");
    cx.spawn(async move |cx| {
        let code = cx
            .background_executor()
            .spawn(async { sai_github::start_device_flow() })
            .await;
        let code = match code {
            Ok(c) => c,
            Err(e) => {
                cx.update(|cx| set_status(cx, format!("Sign-in failed: {e}")));
                return;
            }
        };
        cx.update(|cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(code.user_code.clone()));
            sai_webview::open_url(&code.verification_uri, cx);
            cx.update_global::<GithubState, _>(|g, _| g.pending = Some(code.clone()));
            set_status(
                cx,
                format!(
                    "Enter {} at github.com/login/device (copied)",
                    code.user_code
                ),
            );
        });
        let mut interval = code.interval.max(5);
        let deadline = std::time::Instant::now() + Duration::from_secs(code.expires_in);
        loop {
            cx.background_executor()
                .timer(Duration::from_secs(interval))
                .await;
            if std::time::Instant::now() > deadline {
                cx.update(|cx| {
                    cx.update_global::<GithubState, _>(|g, _| g.pending = None);
                    set_status(cx, "Sign-in code expired");
                });
                return;
            }
            let c = code.clone();
            let poll = cx
                .background_executor()
                .spawn(async move { sai_github::poll_device_flow(&c) })
                .await;
            match poll {
                Ok(Poll::Pending) | Err(_) => continue,
                Ok(Poll::SlowDown) => interval += 5,
                Ok(Poll::Failed(e)) => {
                    cx.update(|cx| {
                        cx.update_global::<GithubState, _>(|g, _| g.pending = None);
                        set_status(cx, format!("Sign-in failed: {e}"));
                    });
                    return;
                }
                Ok(Poll::Token(token)) => {
                    let acct = cx
                        .background_executor()
                        .spawn(async move { sai_github::account_for(token) })
                        .await;
                    cx.update(|cx| {
                        cx.update_global::<GithubState, _>(|g, _| g.pending = None);
                        match acct {
                            Ok(a) => {
                                let _ = sai_github::save_account(&a);
                                let login = a.login.clone();
                                cx.update_global::<GithubState, _>(|g, _| g.account = Some(a));
                                set_status(cx, format!("Signed in as {login}"));
                                sync_now(cx);
                            }
                            Err(e) => set_status(cx, format!("Sign-in failed: {e}")),
                        }
                    });
                    return;
                }
            }
        }
    })
    .detach();
}

pub fn sync_now(cx: &mut App) {
    let g = cx.global::<GithubState>();
    let Some(mut account) = g.account.clone() else {
        set_status(cx, "Sign in to GitHub to sync settings");
        return;
    };
    if g.syncing {
        // Don't drop this change: run once more after the current sync.
        cx.update_global::<GithubState, _>(|g, _| g.again = true);
        return;
    }
    let path = cx.global::<AppSettings>().file.path.clone();
    cx.update_global::<GithubState, _>(|g, _| g.syncing = true);
    cx.spawn(async move |cx| {
        let res = cx
            .background_executor()
            .spawn(async move {
                let r = sai_github::sync(&mut account, &path);
                (r, account)
            })
            .await;
        cx.update(|cx| {
            let (r, account) = res;
            if let Err(e) = &r
                && e.kind() == std::io::ErrorKind::PermissionDenied
            {
                // A dead token: sign out so the sign-in screen offers a fresh one.
                let _ = sai_github::sign_out();
                cx.update_global::<GithubState, _>(|g, _| {
                    g.syncing = false;
                    g.again = false;
                    g.account = None;
                });
                set_status(cx, "GitHub sign-in expired. Sign in again.");
                return;
            }
            let _ = sai_github::save_account(&account);
            let again = cx.update_global::<GithubState, _>(|g, _| {
                g.syncing = false;
                g.account = Some(account);
                std::mem::take(&mut g.again)
            });
            match r {
                Ok(msg) => set_status(cx, msg),
                Err(e) => set_status(cx, format!("Sync failed: {e}")),
            }
            if again {
                sync_now(cx);
            }
        });
    })
    .detach();
}
