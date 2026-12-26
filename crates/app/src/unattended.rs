//! Updating with nobody there: because `update.auto` is on and this
//! computer is idle, or because a paired computer asked (`peer.update`).
//!
//! The download, checksum and swap are the update chip's ([`crate::updater`]);
//! this only decides when. It never asks anything: while something would be
//! lost it waits and looks again.

use std::{
    cell::Cell,
    path::PathBuf,
    time::{Duration, Instant},
};

use gpui::{App, Global};
use sai_github::update::is_newer;

use crate::{
    app_settings::AppSettings,
    project_model::Projects,
    updater::{self, UpdateState},
};

/// How often to look for a release while `update.auto` is on.
const CHECK_EVERY: Duration = Duration::from_secs(60 * 60);
/// How often to look whether this computer is idle.
const TICK: Duration = Duration::from_secs(60);
/// How long nobody has used sai-rs before it counts as idle.
const UNUSED: Duration = Duration::from_secs(10 * 60);
/// How long a failed update waits before it's tried again.
const RETRY: Duration = Duration::from_secs(6 * 60 * 60);

thread_local! {
    /// When someone last used sai-rs here or from a paired device (all on
    /// the UI thread). Starts at the first look, so a start counts as use.
    static USED: Cell<Option<Instant>> = const { Cell::new(None) };
    /// Agent jobs being set up for other computers.
    static PREPARING: Cell<usize> = const { Cell::new(0) };
}

/// Someone is using sai-rs.
pub fn touch() {
    USED.set(Some(Instant::now()));
}

pub fn set_preparing(jobs: usize) {
    PREPARING.set(jobs);
}

fn unused() -> bool {
    let since = USED.get().unwrap_or_else(|| {
        touch();
        Instant::now()
    });
    since.elapsed() >= unused_for()
}

fn unused_for() -> Duration {
    // Trying it out without waiting (debug builds only).
    if cfg!(debug_assertions)
        && let Some(s) = std::env::var("SAI_RS_IDLE_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
    {
        return Duration::from_secs(s);
    }
    UNUSED
}

struct Unattended {
    checked: Option<Instant>,
    /// A paired computer asked: go ahead without `update.auto` and without
    /// waiting out [`UNUSED`].
    asked: bool,
    failed: Option<(Instant, String)>,
    /// Where the version last restarted into is kept.
    marker: PathBuf,
}

impl Global for Unattended {}

/// Whether this copy can update itself: not a Flatpak, nor a debug build
/// (unless it's trying the updater out).
pub fn possible() -> bool {
    !sai_host::flatpak()
        && (cfg!(not(debug_assertions))
            || cfg!(test)
            || std::env::var_os("SAI_RS_UPDATE_FROM").is_some())
}

pub fn init(cx: &mut App) {
    if !possible() {
        return;
    }
    init_at(sai_settings::data_local_dir().join("auto-update"), cx);
    cx.spawn(async move |cx| {
        loop {
            let tick = TICK.min(unused_for().max(Duration::from_secs(1)));
            cx.background_executor().timer(tick).await;
            cx.update(step);
        }
    })
    .detach();
}

fn init_at(marker: PathBuf, cx: &mut App) {
    touch();
    cx.set_global(Unattended {
        checked: None,
        asked: false,
        failed: None,
        marker,
    });
}

/// What a restart now would interrupt, for whoever asked for it. `None`
/// when nothing.
pub fn busy(cx: &App) -> Option<String> {
    if let Some(why) = crate::host::would_lose(cx) {
        return Some(why);
    }
    if PREPARING.get() > 0 {
        return Some("a job from another computer is being set up".into());
    }
    let running = Projects::list(cx).into_iter().any(|m| {
        m.read(cx)
            .terminals(cx)
            .iter()
            .any(|(_, t)| !t.exited(cx) && t.with(cx, |t| t.running()).unwrap_or(false))
    });
    running.then(|| "a command is running in a terminal".into())
}

/// Why the last update here that nobody was there for failed.
pub fn last_error(cx: &App) -> Option<String> {
    let u = cx.try_global::<Unattended>()?;
    u.failed.as_ref().map(|(_, e)| e.clone())
}

fn auto_on(cx: &App) -> bool {
    cx.try_global::<AppSettings>()
        .is_some_and(|s| s.file.settings.update.auto)
}

fn failed(what: String, cx: &mut App) {
    eprintln!("sai-rs: automatic update: {what}");
    let u = cx.global_mut::<Unattended>();
    u.failed = Some((Instant::now(), what));
    u.asked = false;
}

/// Do whatever comes next: look for a release, install it, or restart into
/// it. Each part that takes time comes back here when it's done, so what
/// started meanwhile is seen before the next.
fn step(cx: &mut App) {
    let on = auto_on(cx);
    let u = cx.global::<Unattended>();
    let asked = u.asked;
    if !(on || asked) || cx.global::<UpdateState>().busy {
        return;
    }
    let cooling = u.failed.as_ref().is_some_and(|(t, _)| t.elapsed() < RETRY);
    let due = u.checked.is_none_or(|t| t.elapsed() >= CHECK_EVERY);
    let restarted_for = std::fs::read_to_string(&u.marker).unwrap_or_default();
    let idle = |cx: &App| (asked || unused()) && busy(cx).is_none();

    if let Some(version) = cx.global::<UpdateState>().installed_version.clone() {
        if !cooling && idle(cx) {
            restart(&version, cx);
        }
        return;
    }
    if due && !asked {
        cx.global_mut::<Unattended>().checked = Some(Instant::now());
        let look = updater::look(cx);
        cx.spawn(async move |cx| {
            match look.await {
                Ok(_) => cx.update(step),
                // Offline, most likely: the next look tries again.
                Err(e) => eprintln!("sai-rs: automatic update check: {e}"),
            }
        })
        .detach();
        return;
    }
    let Some(release) = cx.global::<UpdateState>().available.clone() else {
        return;
    };
    // Restarted for once and still not running it: only when asked.
    let tried = !asked && !is_newer(&release.version, restarted_for.trim());
    if cooling || tried || !idle(cx) {
        return;
    }
    eprintln!("sai-rs: installing {} by itself", release.version);
    let fetch = updater::fetch(release, cx);
    cx.spawn(async move |cx| {
        let r = fetch.await;
        cx.update(|cx| match r {
            Ok(()) => step(cx),
            Err(e) => failed(e, cx),
        });
    })
    .detach();
}

fn restart(version: &str, cx: &mut App) {
    let marker = cx.global::<Unattended>().marker.clone();
    // Without it a version that doesn't take would be installed forever.
    if let Err(e) = sai_settings::write_atomic(&marker, version.as_bytes()) {
        failed(format!("couldn't write {}: {e}", marker.display()), cx);
        return;
    }
    if let Err(e) = updater::restart_unasked(cx) {
        failed(e, cx);
    }
}

/// What a paired computer's `peer.update` found.
#[derive(Debug, PartialEq)]
pub enum Found {
    Current,
    /// It's on its way in; sai-rs restarts when it is.
    Installing(String),
}

/// A paired computer asked this one to update. `reply` hears what was
/// found, or why not now, before the download starts.
pub fn asked(reply: impl FnOnce(Result<Found, String>) + 'static, cx: &mut App) {
    if !possible() || !cx.has_global::<Unattended>() {
        return reply(Err("this copy of sai-rs can't update itself".into()));
    }
    if cx.global::<Unattended>().asked || cx.global::<UpdateState>().busy {
        return reply(Err("an update is already on its way in".into()));
    }
    if let Some(why) = busy(cx) {
        return reply(Err(format!("{why}; try again when that's done")));
    }
    cx.global_mut::<Unattended>().failed = None;
    // Downloaded before and waiting for its restart.
    if let Some(v) = cx.global::<UpdateState>().installed_version.clone() {
        go(Found::Installing(v), reply, cx);
        return;
    }
    let look = updater::look(cx);
    cx.spawn(async move |cx| {
        let r = look.await;
        cx.update(|cx| match r {
            Ok(Some(r)) => go(Found::Installing(r.version), reply, cx),
            Ok(None) => reply(Ok(Found::Current)),
            Err(e) => reply(Err(format!("couldn't look for a new version: {e}"))),
        });
    })
    .detach();
}

fn go(found: Found, reply: impl FnOnce(Result<Found, String>), cx: &mut App) {
    cx.global_mut::<Unattended>().asked = true;
    reply(Ok(found));
    // The reply goes out before a restart can cut the link.
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_secs(1)).await;
        cx.update(step);
    })
    .detach();
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{
        io,
        path::Path,
        sync::{Arc, Mutex},
    };

    use gpui::TestAppContext;
    use sai_github::update::Release;

    use super::*;
    use crate::updater::Backend;

    /// What reached outside, in order.
    pub(crate) type Log = Arc<Mutex<Vec<String>>>;

    /// `found` is what GitHub has; `installs` whether installing works.
    pub(crate) fn setup(
        dir: &Path,
        found: Option<&'static str>,
        installs: bool,
        cx: &mut App,
    ) -> Log {
        let log = Log::default();
        let (a, b, c) = (log.clone(), log.clone(), log.clone());
        cx.set_global(UpdateState::default());
        cx.set_global(Backend {
            check: Arc::new(move || {
                a.lock().unwrap().push("check".into());
                Ok(found.map(|v| Release {
                    version: v.into(),
                    url: String::new(),
                    asset_name: String::new(),
                    asset_url: String::new(),
                    sums_url: String::new(),
                }))
            }),
            install: Arc::new(move |r| {
                b.lock().unwrap().push(format!("install {}", r.version));
                if installs {
                    Ok("/new/sai-rs".into())
                } else {
                    Err(io::Error::other("disk full"))
                }
            }),
            start: Arc::new(move |cmd| {
                let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy()).collect();
                c.lock().unwrap().push(format!("start {}", args.join(" ")));
                Ok(())
            }),
        });
        if !cx.has_global::<Projects>() {
            cx.set_global(Projects::default());
        }
        init_at(dir.join("auto-update"), cx);
        log
    }

    fn auto(dir: &Path, on: bool, cx: &mut App) {
        let path = dir.join("settings.toml");
        std::fs::write(&path, format!("[update]\nauto = {on}\n")).unwrap();
        cx.set_global(AppSettings {
            file: sai_settings::SettingsFile::load(path),
            keymap_errors: Vec::new(),
        });
    }

    fn away() {
        USED.set(Instant::now().checked_sub(UNUSED));
    }

    fn go(cx: &mut TestAppContext) {
        cx.update(step);
        cx.run_until_parked();
    }

    fn took(log: &Log) -> Vec<String> {
        std::mem::take(&mut *log.lock().unwrap())
    }

    #[gpui::test]
    fn installs_and_restarts_only_when_nobody_is_there(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let log = cx.update(|cx| {
            auto(dir.path(), true, cx);
            setup(dir.path(), Some("99.0.0"), true, cx)
        });
        // Just used: it finds the release and waits.
        go(cx);
        go(cx);
        assert_eq!(took(&log), ["check"]);
        away();
        go(cx);
        // No window was open, so it goes back to the tray.
        assert_eq!(took(&log), ["install 99.0.0", "start --background"]);
        // It came back on the old version: once was enough.
        cx.update(|cx| {
            cx.set_global(UpdateState::default());
            cx.global_mut::<Unattended>().checked = None;
        });
        go(cx);
        go(cx);
        assert_eq!(took(&log), ["check"]);
    }

    #[gpui::test]
    fn off_does_nothing(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let log = cx.update(|cx| {
            auto(dir.path(), false, cx);
            setup(dir.path(), Some("99.0.0"), true, cx)
        });
        away();
        go(cx);
        assert!(took(&log).is_empty());
    }

    #[gpui::test]
    fn work_started_during_the_download_holds_the_restart(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let log = cx.update(|cx| {
            auto(dir.path(), true, cx);
            setup(dir.path(), Some("99.0.0"), true, cx)
        });
        go(cx);
        away();
        cx.update(step);
        // (The install is on its way; a job arrives.)
        set_preparing(1);
        cx.run_until_parked();
        go(cx);
        assert_eq!(took(&log), ["check", "install 99.0.0"]);
        set_preparing(0);
        go(cx);
        assert_eq!(took(&log), ["start --background"]);
    }

    #[gpui::test]
    fn a_failure_is_kept_and_waits(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let log = cx.update(|cx| {
            auto(dir.path(), true, cx);
            setup(dir.path(), Some("99.0.0"), false, cx)
        });
        away();
        go(cx);
        go(cx);
        assert_eq!(took(&log), ["check", "install 99.0.0"]);
        assert_eq!(cx.update(|cx| last_error(cx)).unwrap(), "disk full");
    }
}
