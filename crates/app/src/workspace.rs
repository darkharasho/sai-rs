//! Project windows: each holds open workspaces (a [`Host`] of Shells), a
//! registry for routing agent tool calls, and the recent-projects list.

use std::path::{Path, PathBuf};

use gpui::{
    App, AppContext, Bounds, Context, Entity, Global, PathPromptOptions, Task, TitlebarOptions,
    Window, WindowBounds, WindowDecorations, WindowHandle, WindowOptions, point, px, size,
};

use crate::host::Host;
use crate::shell::Shell;

#[derive(Default)]
pub struct Windows(pub Vec<WindowHandle<Host>>);
impl Global for Windows {}

const MAX_RECENT: usize = 20;

fn recent_path() -> PathBuf {
    crate::session::state_dir().join("recent.json")
}

/// Whether we'll treat `dir` as a project. The filesystem root is excluded: it
/// is never one, and on macOS a Finder launch leaves the process cwd at `/`, so
/// it otherwise lands in the recents on first run and sticks there. So are the
/// folders Windows starts it in (see [`launch_dir`]).
pub fn usable_root(dir: &Path) -> bool {
    dir.parent().is_some() && dir.is_dir() && !launch_dir(dir)
}

/// Whether `dir` is only where Windows starts sai-rs: a shortcut runs it in
/// its own install folder, and the login entry in the system folder.
pub fn launch_dir(dir: &Path) -> bool {
    if !cfg!(windows) {
        return false;
    }
    let exe = std::env::current_exe().ok();
    is_launch_dir(
        dir,
        exe.as_deref().and_then(Path::parent),
        std::env::var_os("SystemRoot").as_deref().map(Path::new),
    )
}

fn is_launch_dir(dir: &Path, app: Option<&Path>, system: Option<&Path>) -> bool {
    let real = |p: &Path| dunce::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let dir = real(dir);
    app.is_some_and(|a| real(a) == dir) || system.is_some_and(|s| dir.starts_with(real(s)))
}

/// Whether `dir` is one of the app's chat worktrees: a chat's own copy of
/// a project, never a project of its own to list or reopen.
fn chat_worktree(dir: &Path) -> bool {
    in_worktrees(dir, &crate::chat_worktree::worktrees_root())
}

fn in_worktrees(dir: &Path, root: &Path) -> bool {
    // Compared both as given and resolved (on Fedora Atomic /home is a link
    // to /var/home).
    let real = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    dir.starts_with(root) || dir.starts_with(&real)
}

/// Projects worth listing as recent: real folders, not chat worktrees.
fn listable(dir: &Path) -> bool {
    usable_root(dir) && !chat_worktree(dir)
}

pub fn recent() -> Vec<PathBuf> {
    std::fs::read(recent_path())
        .ok()
        .and_then(|b| serde_json::from_slice::<Vec<PathBuf>>(&b).ok())
        .map(|l| distinct(l.into_iter().filter(|p| listable(p))))
        .unwrap_or_default()
}

/// Each folder once, by its real path: one that was renamed and left as a
/// link is the folder it points to, not another project.
fn distinct(dirs: impl Iterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for d in dirs {
        let real = dunce::canonicalize(&d).unwrap_or(d);
        if !out.contains(&real) {
            out.push(real);
        }
    }
    out
}

/// Tells whether a folder is the project at `root`, however it's written
/// (a renamed home folder keeps its old name as a link). Remembers its
/// answers: chats share few folders.
pub fn same_project(root: &Path) -> impl FnMut(&Path) -> bool + use<> {
    let root = root.to_path_buf();
    let real = dunce::canonicalize(&root).unwrap_or_else(|_| root.clone());
    let mut seen = std::collections::HashMap::<PathBuf, bool>::new();
    move |p| {
        p == root
            || *seen
                .entry(p.to_path_buf())
                .or_insert_with(|| dunce::canonicalize(p).is_ok_and(|p| p == real))
    }
}

pub fn remember(root: &Path) {
    if !listable(root) {
        return;
    }
    let mut list = recent();
    list.retain(|p| p != root);
    list.insert(0, root.to_path_buf());
    list.truncate(MAX_RECENT);
    if let Ok(json) = serde_json::to_vec_pretty(&list) {
        let _ = sai_settings::write_atomic(&recent_path(), &json);
    }
}

/// Open `root` in a new window. `init` runs once its shell exists.
pub fn open(
    root: PathBuf,
    init: impl FnOnce(&mut Shell, &mut Window, &mut Context<Shell>) + 'static,
    cx: &mut App,
) -> Task<gpui::Result<WindowHandle<Host>>> {
    let root = std::fs::canonicalize(&root).unwrap_or(root);
    remember(&root);
    let custom = crate::titlebar::custom();
    let bounds = Bounds::centered(None, size(px(1360.), px(820.)), cx);
    let title = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "sai-rs".into());
    let opening = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some(format!("{title} — sai-rs").into()),
                appears_transparent: custom,
                traffic_light_position: custom.then(|| point(px(12.), px(10.))),
            }),
            window_decorations: Some(if custom {
                WindowDecorations::Client
            } else {
                WindowDecorations::Server
            }),
            // Wayland compositors find the window's icon through the desktop
            // entry named like its app id: the Flatpak's, else sai-rs.desktop.
            app_id: Some(
                if sai_host::flatpak() {
                    sai_host::APP_ID
                } else {
                    "sai-rs"
                }
                .into(),
            ),
            // X11 only (_NET_WM_ICON); GPUI's Wayland backend ignores it.
            #[cfg(target_os = "linux")]
            icon: crate::desktop_entry::window_icon(),
            ..Default::default()
        },
        move |window, cx| {
            // `ui.theme = "system"` follows the OS as it changes.
            window
                .observe_window_appearance(|_, cx| crate::app_settings::apply_theme(cx))
                .detach();
            cx.new(|cx| {
                let host = Host::new(root, window, cx);
                host.active_shell()
                    .clone()
                    .update(cx, |shell, cx| init(shell, window, cx));
                host
            })
        },
    );
    cx.spawn(async move |cx| {
        let handle = opening.await?;
        cx.update(|cx| cx.default_global::<Windows>().0.push(handle));
        Ok(handle)
    })
}

/// Reopen last launch's windows that aren't on screen yet. The window holding
/// the project we launched on is filled in by [`Host::restore_saved`] instead.
pub fn restore_windows(cx: &mut App) {
    let Some(saved) = cx.try_global::<crate::host::SavedAtLaunch>() else {
        return;
    };
    for win in saved.0.clone() {
        if win.workspaces.iter().any(|d| find_open(d, cx).is_some()) {
            continue;
        }
        let Some(first) = win.workspaces.first().cloned() else {
            continue;
        };
        let opening = open(first, |_, _, _| {}, cx);
        cx.spawn(async move |cx| {
            let handle = opening.await?;
            handle.update(cx, |host, window, cx| {
                host.fill(&win.workspaces, win.active, window, cx)
            })?;
            gpui::Result::<()>::Ok(())
        })
        .detach();
    }
}

/// The window and workspace index where `dir` is open, if anywhere.
pub fn find_open(dir: &Path, cx: &mut App) -> Option<(WindowHandle<Host>, usize)> {
    let all = cx.default_global::<Windows>().0.clone();
    all.into_iter().find_map(|w| {
        w.read(cx)
            .ok()
            .and_then(|h| h.position(dir, cx))
            .map(|ix| (w, ix))
    })
}

/// `~/…` for paths under home.
pub fn display_path(p: &Path) -> String {
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        // Home may be a symlink (e.g. /home -> /var/home on Fedora Atomic).
        let real = std::fs::canonicalize(&home).unwrap_or_else(|_| home.clone());
        for h in [&home, &real] {
            if let Ok(rest) = p.strip_prefix(h) {
                return format!("~/{}", rest.display());
            }
        }
    }
    p.display().to_string()
}

/// Pick the workspace a tool call belongs to: the one whose chat made it
/// (`route` is that chat's id), else the active window's, else the newest.
pub fn target(route: Option<u64>, cx: &mut App) -> Option<(WindowHandle<Host>, Entity<Shell>)> {
    let all = cx.default_global::<Windows>().0.clone();
    let list: Vec<_> = all
        .into_iter()
        .filter(|w| w.is_active(cx).is_some())
        .collect();
    cx.default_global::<Windows>().0 = list.clone();
    if let Some(id) = route {
        for w in &list {
            let found = w.read(cx).ok().and_then(|h| {
                h.shells()
                    .iter()
                    .find(|s| s.read(cx).chat_view().entity_id().as_u64() == id)
                    .cloned()
            });
            if let Some(shell) = found {
                return Some((*w, shell));
            }
        }
    }
    let w = cx
        .active_window()
        .and_then(|w| w.downcast::<Host>())
        .or_else(|| list.last().copied())?;
    let shell = w.read(cx).ok()?.active_shell().clone();
    Some((w, shell))
}

/// Pick a folder and open it as a workspace in `into` (a new window if
/// there's none).
pub fn prompt_open_folder(into: Option<WindowHandle<Host>>, cx: &mut App) {
    let picked = cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some("Open".into()),
    });
    cx.spawn(async move |cx| {
        if let Ok(Ok(Some(paths))) = picked.await
            && let Some(dir) = paths.into_iter().next()
        {
            cx.update(|cx| {
                let switched = into.is_some_and(|w| {
                    w.update(cx, |host, window, cx| host.open(dir.clone(), window, cx))
                        .is_ok()
                });
                if !switched {
                    open(dir, |_, _, _| {}, cx).detach();
                }
            });
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_renamed_folder_is_one_project() {
        let d = tempfile::tempdir().unwrap();
        let base = dunce::canonicalize(d.path()).unwrap();
        let (new, old) = (base.join("new"), base.join("old"));
        std::fs::create_dir_all(new.join("app")).unwrap();
        std::os::unix::fs::symlink("new", &old).unwrap();
        let list = [old.join("app"), new.join("app"), old.clone()];
        assert_eq!(
            distinct(list.into_iter()),
            [new.join("app"), new.clone()],
            "in order, each once"
        );
        let mut same = same_project(&new.join("app"));
        assert!(same(&old.join("app")) && same(&new.join("app")));
        assert!(!same(&new) && !same(&base.join("gone")));
    }

    #[test]
    fn folders_the_app_is_started_in_are_not_projects() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = |n: &str| {
            let d = tmp.path().join(n);
            std::fs::create_dir_all(&d).unwrap();
            d
        };
        let (app, system) = (dir("Programs/sai-rs"), dir("Windows"));
        let is = |d: &Path| is_launch_dir(d, Some(&app), Some(&system));
        assert!(is(&app));
        // However it's written: Windows has a second form for resolved paths.
        assert!(is(&std::fs::canonicalize(&app).unwrap()));
        assert!(is(&dir("Windows/System32")));
        assert!(!is(&dir("src/sai-rs")));
        assert!(!is(&dir("Programs/sai-rs/project")));
        assert!(!is_launch_dir(&app, None, None));
    }

    #[test]
    fn chat_worktrees_are_not_projects() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("worktrees");
        let wt = root.join("sai-rs-9ebe324f7772de1f").join("08c156ce-19e6");
        std::fs::create_dir_all(&wt).unwrap();
        assert!(in_worktrees(&wt, &root));
        // Resolved paths match too (a linked /home).
        let real = std::fs::canonicalize(&wt).unwrap();
        assert!(in_worktrees(&real, &root));
        assert!(!in_worktrees(tmp.path(), &root));
        assert!(!in_worktrees(&tmp.path().join("worktrees-not"), &root));
    }
}
