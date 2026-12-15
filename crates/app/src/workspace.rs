//! Project windows: one workspace (Shell) per window, a registry for routing
//! agent tool calls, and the recent-projects list.

use std::path::{Path, PathBuf};

use gpui::{
    App, AppContext, Bounds, Context, Global, PathPromptOptions, Task, TitlebarOptions, Window,
    WindowBounds, WindowDecorations, WindowHandle, WindowOptions, point, px, size,
};

use crate::shell::Shell;

#[derive(Default)]
pub struct Windows(pub Vec<WindowHandle<Shell>>);
impl Global for Windows {}

const MAX_RECENT: usize = 20;

fn recent_path() -> PathBuf {
    sai_settings::data_dir().join("recent.json")
}

pub fn recent() -> Vec<PathBuf> {
    std::fs::read(recent_path())
        .ok()
        .and_then(|b| serde_json::from_slice::<Vec<PathBuf>>(&b).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|p| p.is_dir())
        .collect()
}

pub fn remember(root: &Path) {
    let mut list = recent();
    list.retain(|p| p != root);
    list.insert(0, root.to_path_buf());
    list.truncate(MAX_RECENT);
    if let Ok(json) = serde_json::to_vec_pretty(&list) {
        let _ = sai_settings::write_atomic(&recent_path(), &json);
    }
}

/// Open `root` in a new window. `init` runs once the shell exists.
pub fn open(
    root: PathBuf,
    init: impl FnOnce(&mut Shell, &mut Window, &mut Context<Shell>) + 'static,
    cx: &mut App,
) -> Task<gpui::Result<WindowHandle<Shell>>> {
    let root = std::fs::canonicalize(&root).unwrap_or(root);
    remember(&root);
    let custom = crate::titlebar::custom();
    let bounds = Bounds::centered(None, size(px(1360.), px(820.)), cx);
    let title = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "sai-rs".into());
    let opening = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some(format!("{title} — sai-rs").into()),
                appears_transparent: custom,
                traffic_light_position: custom.then(|| point(px(12.), px(10.))),
            }),
            window_decorations: Some(if custom { WindowDecorations::Client } else { WindowDecorations::Server }),
            app_id: Some("dev.darkharasho.sai-rs".into()),
            ..Default::default()
        },
        move |window, cx| {
            cx.new(|cx| {
                let mut shell = Shell::new(root, window, cx);
                init(&mut shell, window, cx);
                shell
            })
        },
    );
    cx.spawn(async move |cx| {
        let handle = opening.await?;
        cx.update(|cx| cx.default_global::<Windows>().0.push(handle));
        Ok(handle)
    })
}

/// Pick the window a tool call belongs to: the one whose chat made it,
/// else the active one, else the newest.
pub fn target(window_id: Option<u64>, cx: &mut App) -> Option<WindowHandle<Shell>> {
    let all = cx.default_global::<Windows>().0.clone();
    let list: Vec<_> = all.into_iter().filter(|w| w.is_active(cx).is_some()).collect();
    cx.default_global::<Windows>().0 = list.clone();
    if let Some(id) = window_id
        && let Some(w) = list.iter().find(|w| w.window_id().as_u64() == id)
    {
        return Some(*w);
    }
    if let Some(active) = cx.active_window().and_then(|w| w.downcast::<Shell>()) {
        return Some(active);
    }
    list.last().copied()
}

pub fn prompt_open_folder(cx: &mut App) {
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
            cx.update(|cx| open(dir, |_, _, _| {}, cx).detach());
        }
    })
    .detach();
}
