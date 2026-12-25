//! Checks GitHub releases for a newer sai-rs and installs it on request.

use std::time::Duration;

use gpui::{App, BorrowAppContext, Global, PromptLevel, SharedString, actions};
use sai_github::update::{self, Release};

use crate::app_settings::AppSettings;

actions!(
    update,
    [
        /// Look for a newer sai-rs release now.
        CheckForUpdates,
        /// Download and install the available update.
        InstallUpdate,
        /// Restart into the installed update.
        RestartToUpdate
    ]
);

const EVERY: Duration = Duration::from_secs(6 * 60 * 60);

#[derive(Default)]
pub struct UpdateState {
    pub available: Option<Release>,
    /// Program to start once an update is installed.
    pub installed: Option<std::path::PathBuf>,
    pub busy: bool,
    pub status: Option<SharedString>,
}

impl Global for UpdateState {}

impl UpdateState {
    /// Short label for the status bar, if there's anything to act on.
    pub fn chip(&self) -> Option<SharedString> {
        if self.installed.is_some() {
            Some("restart to update".into())
        } else if self.busy && self.available.is_some() {
            Some("updating…".into())
        } else {
            self.available
                .as_ref()
                .map(|r| format!("update {} available", r.version).into())
        }
    }
}

fn set(cx: &mut App, f: impl FnOnce(&mut UpdateState)) {
    cx.update_global::<UpdateState, _>(|s, _| f(s));
    cx.refresh_windows();
}

pub fn init(cx: &mut App) {
    cx.set_global(UpdateState::default());
    // A Flatpak is read-only and updated by `flatpak update`.
    if sai_host::flatpak() {
        return;
    }
    update::cleanup();
    cx.on_action(|_: &CheckForUpdates, cx| check(true, cx));
    cx.on_action(|_: &InstallUpdate, cx| install(cx));
    cx.on_action(|_: &RestartToUpdate, cx| restart(cx));
    // Debug builds don't check on their own; the action still works.
    if cfg!(debug_assertions) && std::env::var_os("SAI_RS_UPDATE_FROM").is_none() {
        return;
    }
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_secs(5)).await;
        loop {
            cx.update(|cx| {
                if cx.global::<AppSettings>().file.settings.update.check {
                    check(false, cx);
                }
            });
            cx.background_executor().timer(EVERY).await;
        }
    })
    .detach();
}

/// `manual` reports "up to date" and errors; background checks stay quiet.
pub fn check(manual: bool, cx: &mut App) {
    let s = cx.global::<UpdateState>();
    if s.busy || s.installed.is_some() {
        return;
    }
    set(cx, |s| {
        s.busy = true;
        if manual {
            s.status = Some("Checking for updates…".into());
        }
    });
    cx.spawn(async move |cx| {
        let res = cx
            .background_executor()
            .spawn(async { update::check(env!("CARGO_PKG_VERSION")) })
            .await;
        let found = matches!(res, Ok(Some(_)));
        cx.update(|cx| {
            set(cx, |s| {
                s.busy = false;
                match res {
                    Ok(Some(r)) => {
                        s.status = Some(format!("sai-rs {} is available", r.version).into());
                        s.available = Some(r);
                    }
                    Ok(None) if manual => s.status = Some("sai-rs is up to date".into()),
                    Err(e) if manual => s.status = Some(format!("Update check failed: {e}").into()),
                    _ => {}
                }
            })
        });
        // "Up to date" and errors are answers to a click; let them fade.
        if manual && !found {
            let shown = cx.update(|cx| cx.global::<UpdateState>().status.clone());
            cx.background_executor().timer(Duration::from_secs(6)).await;
            cx.update(|cx| {
                if cx.global::<UpdateState>().status == shown {
                    set(cx, |s| s.status = None);
                }
            });
        }
    })
    .detach();
}

fn install(cx: &mut App) {
    let s = cx.global::<UpdateState>();
    if s.busy || s.installed.is_some() {
        return;
    }
    let Some(release) = s.available.clone() else {
        check(true, cx);
        return;
    };
    set(cx, |s| {
        s.busy = true;
        s.status = Some(format!("Downloading sai-rs {}…", release.version).into());
    });
    cx.spawn(async move |cx| {
        let version = release.version.clone();
        let page = release.url.clone();
        let res = cx
            .background_executor()
            .spawn(async move { update::install(&release) })
            .await;
        cx.update(|cx| {
            if let Err(e) = &res {
                eprintln!("sai-rs: update to {version} failed: {e}");
                show_failure(&e.to_string(), page, cx);
            }
            set(cx, |s| {
                s.busy = false;
                match res {
                    Ok(program) => {
                        s.installed = Some(program);
                        s.status =
                            Some(format!("sai-rs {version} installed; restart to use it").into());
                    }
                    Err(e) => s.status = Some(format!("Update failed: {e}").into()),
                }
            })
        });
    })
    .detach();
}

/// Say why an update the user asked for didn't install. The status bar
/// alone isn't enough: other messages there come before it.
fn show_failure(why: &str, page: String, cx: &mut App) {
    let Some(window) = cx
        .active_window()
        .or_else(|| cx.windows().into_iter().next())
    else {
        return;
    };
    let Ok(answer) = window.update(cx, |_, window, cx| {
        window.prompt(
            PromptLevel::Warning,
            "sai-rs couldn't update",
            Some(why),
            &["Open Download Page", "Close"],
            cx,
        )
    }) else {
        return;
    };
    cx.spawn(async move |cx| {
        if answer.await == Ok(0) {
            cx.update(|cx| cx.open_url(&page));
        }
    })
    .detach();
}

fn restart(cx: &mut App) {
    if cx.global::<UpdateState>().installed.is_none() {
        install(cx);
        return;
    }
    // Unsaved files and running chats get asked about first.
    crate::host::quit(cx, restart_now);
}

/// Passed when restarting into an update: reopen last time's workspaces
/// even though a project is named (the one to show).
pub const REOPEN: &str = "--reopen";

fn restart_now(cx: &mut App) {
    let Some(program) = cx.global::<UpdateState>().installed.clone() else {
        return;
    };
    // Reopen the project that's in front.
    let root = cx
        .active_window()
        .and_then(|w| w.downcast::<crate::host::Host>())
        .and_then(|w| {
            w.read(cx)
                .ok()
                .map(|h| h.active_shell().read(cx).root.clone())
        });
    let mut cmd = std::process::Command::new(&program);
    // The new version picks its own GTK scale and backend.
    sai_host::restore_env(&mut cmd, sai_host::child_env());
    if let Some(root) = root {
        cmd.arg(root);
    }
    // And the other workspaces behind it.
    cmd.arg(REOPEN);
    match cmd.spawn() {
        Ok(_) => cx.quit(),
        Err(e) => set(cx, |s| {
            s.status = Some(format!("Couldn't start the new version: {e}").into())
        }),
    }
}
