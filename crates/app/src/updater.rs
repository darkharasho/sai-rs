//! Checks GitHub releases for a newer sai-rs and installs it on request.

use std::{io, path::PathBuf, process::Command, sync::Arc, time::Duration};

use gpui::{App, BorrowAppContext, Global, PromptLevel, SharedString, Task, actions};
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
        RestartToUpdate,
        /// Restart sai-rs; working chats can pause first and carry on after.
        RestartApp
    ]
);

const EVERY: Duration = Duration::from_secs(6 * 60 * 60);

#[derive(Default)]
pub struct UpdateState {
    pub available: Option<Release>,
    /// Program to start once an update is installed.
    pub installed: Option<PathBuf>,
    pub installed_version: Option<String>,
    pub busy: bool,
    pub status: Option<SharedString>,
}

impl Global for UpdateState {}

type Check = dyn Fn() -> io::Result<Option<Release>> + Send + Sync;
type Install = dyn Fn(&Release) -> io::Result<PathBuf> + Send + Sync;
type Start = dyn Fn(&mut Command) -> io::Result<()> + Send + Sync;

/// What reaches outside: GitHub, the installed copy and the new process.
/// Tests put in their own.
#[derive(Clone)]
pub struct Backend {
    pub check: Arc<Check>,
    pub install: Arc<Install>,
    pub start: Arc<Start>,
}

impl Global for Backend {}

impl Default for Backend {
    fn default() -> Self {
        Self {
            check: Arc::new(|| update::check(env!("CARGO_PKG_VERSION"))),
            install: Arc::new(update::install),
            start: Arc::new(|c| c.spawn().map(drop)),
        }
    }
}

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
    cx.set_global(Backend::default());
    // A Flatpak is read-only and updated by `flatpak update`.
    if sai_host::flatpak() {
        return;
    }
    cx.on_action(|_: &RestartApp, cx| restart_app(cx));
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

/// Look for a newer release and keep it as [`UpdateState::available`].
/// The caller makes sure nothing is underway.
pub fn look(cx: &mut App) -> Task<Result<Option<Release>, String>> {
    set(cx, |s| s.busy = true);
    let check = cx.global::<Backend>().check.clone();
    cx.spawn(async move |cx| {
        let res = cx
            .background_executor()
            .spawn(async move { check() })
            .await
            .map_err(|e| e.to_string());
        cx.update(|cx| {
            set(cx, |s| {
                s.busy = false;
                if let Ok(Some(r)) = &res {
                    s.status = Some(format!("sai-rs {} is available", r.version).into());
                    s.available = Some(r.clone());
                }
            })
        });
        res
    })
}

/// Download and install `release`; it runs once sai-rs restarts. The
/// caller makes sure nothing is underway.
pub fn fetch(release: Release, cx: &mut App) -> Task<Result<(), String>> {
    set(cx, |s| {
        s.busy = true;
        s.status = Some(format!("Downloading sai-rs {}…", release.version).into());
    });
    let install = cx.global::<Backend>().install.clone();
    cx.spawn(async move |cx| {
        let version = release.version.clone();
        let res = cx
            .background_executor()
            .spawn(async move { install(&release) })
            .await
            .map_err(|e| e.to_string());
        cx.update(|cx| {
            set(cx, |s| {
                s.busy = false;
                match &res {
                    Ok(program) => {
                        s.installed = Some(program.clone());
                        s.status =
                            Some(format!("sai-rs {version} installed; restart to use it").into());
                        s.installed_version = Some(version);
                    }
                    Err(e) => s.status = Some(format!("Update failed: {e}").into()),
                }
            })
        });
        res.map(drop)
    })
}

/// `manual` reports "up to date" and errors; background checks stay quiet.
pub fn check(manual: bool, cx: &mut App) {
    let s = cx.global::<UpdateState>();
    if s.busy || s.installed.is_some() {
        return;
    }
    if manual {
        set(cx, |s| s.status = Some("Checking for updates…".into()));
    }
    let look = look(cx);
    cx.spawn(async move |cx| {
        let res = look.await;
        let found = matches!(res, Ok(Some(_)));
        cx.update(|cx| {
            set(cx, |s| match res {
                Ok(None) if manual => s.status = Some("sai-rs is up to date".into()),
                Err(e) if manual => s.status = Some(format!("Update check failed: {e}").into()),
                _ => {}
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
    let version = release.version.clone();
    let page = release.url.clone();
    let fetch = fetch(release, cx);
    cx.spawn(async move |cx| {
        if let Err(e) = fetch.await {
            eprintln!("sai-rs: update to {version} failed: {e}");
            cx.update(|cx| show_failure(&e, page, cx));
        }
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
    restart_app(cx);
}

/// Restart, into the installed update if there's one. Unsaved files get
/// asked about first, and working chats can pause.
fn restart_app(cx: &mut App) {
    crate::host::quit_as("Restart", cx, |cx| {
        if restart_now(cx).is_err() {
            // Still here: paused chats go back to work.
            crate::resume::unfreeze(cx);
            crate::pause::call_off(cx);
        }
    });
}

/// Restart into the installed update with nobody there: the caller saw
/// nothing would be lost, and nothing is asked.
pub fn restart_unasked(cx: &mut App) -> Result<(), String> {
    crate::host::quit_unasked(cx, restart_now)
}

/// Passed when restarting into an update: reopen last time's workspaces
/// even though a project is named (the one to show).
pub const REOPEN: &str = "--reopen";

fn restart_now(cx: &mut App) -> Result<(), String> {
    let program = match cx.global::<UpdateState>().installed.clone() {
        Some(p) => p,
        None => match update::current_program() {
            Ok(p) => p,
            Err(e) => {
                let e = format!("Couldn't restart: {e}");
                set(cx, |s| s.status = Some(e.clone().into()));
                return Err(e);
            }
        },
    };
    let host = cx
        .active_window()
        .into_iter()
        .chain(cx.windows())
        .find_map(|w| w.downcast::<crate::host::Host>());
    // Reopen the project that's in front.
    let root = host.and_then(|w| {
        w.read(cx)
            .ok()
            .map(|h| h.active_shell().read(cx).root.clone())
    });
    let mut cmd = Command::new(&program);
    // The new version picks its own GTK scale and backend.
    sai_host::restore_env(&mut cmd, sai_host::child_env());
    if let Some(root) = root {
        cmd.arg(root);
    }
    // And the other workspaces behind it; or stay in the tray.
    cmd.arg(if host.is_some() {
        REOPEN
    } else {
        crate::autostart::BACKGROUND
    });
    let start = cx.global::<Backend>().start.clone();
    match start(&mut cmd) {
        Ok(()) => {
            cx.quit();
            Ok(())
        }
        Err(e) => {
            let e = format!("Couldn't start the new version: {e}");
            set(cx, |s| s.status = Some(e.clone().into()));
            Err(e)
        }
    }
}
