//! Settings as a GPUI global, reloaded when settings.toml changes on disk.

use std::time::Duration;

use gpui::{App, BorrowAppContext, Global, WindowAppearance};
use sai_settings::{Settings, SettingsFile};
use sai_theme::Theme;

use crate::actions;

pub struct AppSettings {
    pub file: SettingsFile,
    pub keymap_errors: Vec<String>,
}

impl Global for AppSettings {}

impl AppSettings {
    pub fn get(cx: &App) -> &Settings {
        &cx.global::<AppSettings>().file.settings
    }

    /// First problem worth showing in the status bar, if any.
    pub fn problem(cx: &App) -> Option<String> {
        let s = cx.global::<AppSettings>();
        s.file
            .error
            .as_ref()
            .map(|e| format!("settings.toml: {}", e.lines().next().unwrap_or(e)))
            .or_else(|| s.keymap_errors.first().cloned())
    }
}

pub fn init(file: SettingsFile, cx: &mut App) {
    let keymap_errors = actions::apply_keymap(&file.settings.keymap, cx);
    cx.set_global(AppSettings {
        file,
        keymap_errors,
    });
    apply_theme(cx);

    // Polling the mtime once a second is cheap and works the same on every
    // platform and filesystem, unlike native watchers.
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            // Only borrow mutably on a real change: `global_mut` notifies
            // observers, which would reset the layout every second.
            let changed = cx.update(|cx| {
                let changed = cx.global::<AppSettings>().file.changed_on_disk();
                if changed {
                    cx.global_mut::<AppSettings>().file.reload();
                    reapply(cx);
                }
                changed
            });
            if changed {
                cx.update(|cx| cx.refresh_windows());
            }
        }
    })
    .detach();
}

/// Re-apply settings after a reload (keymap) and notify observers.
pub fn reapply(cx: &mut App) {
    let keymap = cx.global::<AppSettings>().file.settings.keymap.clone();
    let errors = actions::apply_keymap(&keymap, cx);
    cx.update_global::<AppSettings, _>(|s, _| s.keymap_errors = errors);
    apply_theme(cx);
}

/// Set the [`Theme`] global from `ui.theme` and the OS appearance, and
/// redraw if it changed. Windows call this when the OS appearance flips.
pub fn apply_theme(cx: &mut App) {
    let os_dark = matches!(
        cx.window_appearance(),
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    );
    let ui = &AppSettings::get(cx).ui;
    let theme = Theme::for_setting(&ui.theme, os_dark).with_anchor(ui.font_size);
    if cx.try_global::<Theme>().is_none_or(|t| t.differs(&theme)) {
        cx.set_global(theme);
        cx.refresh_windows();
    }
}
