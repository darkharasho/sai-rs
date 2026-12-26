//! Workspace actions and the keymap (defaults + user overrides from settings).

use std::rc::Rc;

use gpui::{Action, App, KeyBinding, KeyBindingContextPredicate, NoAction, actions};
use sai_settings::KeymapEntry;

actions!(
    workspace,
    [
        /// Search and run any command.
        CommandPalette,
        ToggleSidebar,
        /// Show or hide the editor/terminal pane right of chat.
        ToggleRightPane,
        FocusChat,
        /// Start a new chat (the current one stays in history).
        NewChat,
        ShowChats,
        ShowFiles,
        ShowGit,
        ShowSearch,
        /// Open or focus a terminal tab.
        ShowTerminal,
        /// Claude Code plugins: installed and on offer.
        ShowPlugins,
        NewTerminal,
        /// Open or close the settings pane.
        OpenSettings,
        /// Open settings.toml (created from a commented template the first time).
        OpenSettingsFile,
        /// Settings › Devices: pair phones and other computers, or revoke them.
        OpenDevices,
        ReloadSettings,
        /// Find and open a file in the project.
        QuickOpen,
        /// Open a folder as a workspace in this window.
        OpenFolder,
        /// Switch workspace: open ones, recent projects, or a folder.
        OpenRecent,
        /// Next open workspace in this window.
        NextWorkspace,
        /// Previous open workspace in this window.
        PrevWorkspace,
        /// Close this workspace (the window, if it's the last one).
        CloseWorkspace,
        /// Add another folder to this window's workspace.
        AddFolderToWorkspace,
        /// Remove an added folder from this window's workspace.
        RemoveFolderFromWorkspace,
        /// Bring back a chat deleted in the last 30 days.
        RestoreDeletedChat,
        /// Switch to another local git branch.
        SwitchBranch,
        NewWindow,
        CloseTab,
        NextTab,
        PrevTab,
        /// Focus the active editor tab.
        FocusEditor,
        /// Show (or hide) a live view of the files the agent reads and edits.
        FollowAgent,
        /// Show the embedded web pane demo.
        OpenWebDemo,
        /// Open the config folder in the file manager.
        RevealConfigDir,
        Quit,
    ]
);

actions!(palette, [SelectPrev, SelectNext, Dismiss]);

/// Open a file or toggle a folder in the tree (dispatched by tree rows).
#[derive(Clone, PartialEq, Debug, gpui::Action)]
#[action(namespace = workspace, no_json)]
pub struct OpenPath {
    pub path: String,
    pub is_dir: bool,
}

/// Key hint for `action`: its binding where focus is, else its default.
/// (With nothing bound in reach, GPUI returns the action's name.)
pub fn keys_for(window: &gpui::Window, action: &dyn Action, cx: &App) -> String {
    let text = window.keystroke_text_for(action, cx);
    if !text.contains("::") {
        return text;
    }
    let primary = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    defaults()
        .into_iter()
        .filter(|(_, a, _)| a.name() == action.name())
        .last()
        .map(|(keys, _, _)| {
            let keys = keys.replace("secondary", primary);
            match keys.rsplit_once('-') {
                Some((mods, key)) => format!("{mods}-{}", key.to_uppercase()),
                None => keys.to_uppercase(),
            }
        })
        .unwrap_or_default()
}

/// Default bindings. `secondary` is cmd on macOS and ctrl elsewhere.
fn defaults() -> Vec<(&'static str, Box<dyn Action>, Option<&'static str>)> {
    let w = Some("Workspace");
    let mut v: Vec<(&'static str, Box<dyn Action>, Option<&'static str>)> = vec![
        // Last binding wins for display, so the main one goes second.
        ("f1", Box::new(CommandPalette), w),
        ("secondary-shift-p", Box::new(CommandPalette), w),
        ("secondary-b", Box::new(ToggleSidebar), w),
        ("secondary-j", Box::new(ToggleRightPane), w),
        ("secondary-l", Box::new(FocusChat), w),
        ("secondary-n", Box::new(NewChat), w),
        ("secondary-p", Box::new(QuickOpen), w),
        ("secondary-o", Box::new(OpenFolder), w),
        ("secondary-shift-o", Box::new(OpenRecent), w),
        ("secondary-shift-n", Box::new(NewWindow), w),
        ("secondary-alt-]", Box::new(NextWorkspace), w),
        ("secondary-alt-[", Box::new(PrevWorkspace), w),
        ("secondary-w", Box::new(CloseTab), w),
        ("ctrl-tab", Box::new(NextTab), w),
        ("ctrl-shift-tab", Box::new(PrevTab), w),
        ("ctrl-pagedown", Box::new(NextTab), w),
        ("ctrl-pageup", Box::new(PrevTab), w),
        ("secondary-e", Box::new(FocusEditor), w),
        ("escape", Box::new(crate::chat_view::StopTurn), Some("Chat")),
        (
            "secondary-c",
            Box::new(sai_ui::text_input::Copy),
            Some("Chat"),
        ),
        (
            "secondary-a",
            Box::new(sai_ui::text_input::SelectAll),
            Some("Chat"),
        ),
        (
            "secondary-shift-.",
            Box::new(crate::chat_view::CycleProvider),
            Some("Chat"),
        ),
        (
            "secondary-alt-y",
            Box::new(crate::chat_view::AllowPending),
            Some("Chat"),
        ),
        (
            "secondary-alt-n",
            Box::new(crate::chat_view::DenyPending),
            Some("Chat"),
        ),
        (
            "alt-up",
            Box::new(crate::chat_view::PrevQuestion),
            Some("Chat"),
        ),
        (
            "alt-down",
            Box::new(crate::chat_view::NextQuestion),
            Some("Chat"),
        ),
        ("secondary-shift-c", Box::new(ShowChats), w),
        ("secondary-shift-e", Box::new(ShowFiles), w),
        ("secondary-shift-g", Box::new(ShowGit), w),
        ("secondary-shift-f", Box::new(ShowSearch), w),
        ("ctrl-`", Box::new(ShowTerminal), w),
        ("secondary-shift-x", Box::new(ShowPlugins), w),
        ("ctrl-shift-`", Box::new(NewTerminal), w),
        ("secondary-,", Box::new(OpenSettings), w),
        ("secondary-q", Box::new(Quit), None),
        ("up", Box::new(SelectPrev), Some("CommandPalette")),
        ("down", Box::new(SelectNext), Some("CommandPalette")),
        ("ctrl-p", Box::new(SelectPrev), Some("CommandPalette")),
        ("ctrl-n", Box::new(SelectNext), Some("CommandPalette")),
        ("escape", Box::new(Dismiss), Some("CommandPalette")),
    ];
    for (keys, action) in crate::settings_pane::key_bindings() {
        v.push((keys, action, Some(crate::settings_pane::CONTEXT)));
    }
    for (keys, action) in sai_ui::text_input::key_bindings() {
        v.push((keys, action, Some(sai_ui::text_input::CONTEXT)));
    }
    for (keys, action) in crate::editor_view::key_bindings() {
        v.push((keys, action, Some(crate::editor_view::CONTEXT)));
    }
    for (keys, action) in crate::terminal_view::key_bindings() {
        v.push((keys, action, Some(crate::terminal_view::CONTEXT)));
    }
    for (keys, action) in crate::terminal_view::find_key_bindings() {
        v.push((keys, action, Some(crate::terminal_view::FIND_CONTEXT)));
    }
    // Shells need these ctrl keys (word delete, clear, history…). On macOS
    // the app uses cmd, so there's no clash.
    if !cfg!(target_os = "macos") {
        for keys in [
            "ctrl-a", "ctrl-b", "ctrl-e", "ctrl-l", "ctrl-n", "ctrl-p", "ctrl-q", "ctrl-w",
            "ctrl-,",
        ] {
            v.push((
                keys,
                Box::new(NoAction),
                Some(crate::terminal_view::CONTEXT),
            ));
        }
        // A focused web page (native Wayland) gets these too; the shortcuts
        // the app keeps are `sai_webview::app_kept_shortcuts`.
        for &keys in sai_webview::page_shortcut_blocks() {
            v.push((keys, Box::new(NoAction), Some(sai_webview::CONTEXT)));
        }
    }
    v
}

fn predicate(context: Option<&str>) -> Result<Option<Rc<KeyBindingContextPredicate>>, String> {
    context
        .map(|c| {
            KeyBindingContextPredicate::parse(c)
                .map(Rc::new)
                .map_err(|e| e.to_string())
        })
        .transpose()
}

/// Replace all key bindings with the defaults plus `user` entries.
/// Returns one message per user entry that couldn't be applied.
pub fn apply_keymap(user: &[KeymapEntry], cx: &mut App) -> Vec<String> {
    let mut bindings = Vec::new();
    for (keys, action, context) in defaults() {
        match KeyBinding::load(keys, action, predicate(context).unwrap(), false, None, cx) {
            Ok(b) => bindings.push(b),
            Err(e) => panic!("bad default binding {keys}: {e:?}"),
        }
    }
    let mut errors = Vec::new();
    for entry in user {
        let action: Box<dyn Action> = if entry.action.is_empty() {
            Box::new(NoAction)
        } else {
            match cx.build_action(&entry.action, None) {
                Ok(a) => a,
                Err(e) => {
                    errors.push(format!("keymap {}: {e}", entry.keys));
                    continue;
                }
            }
        };
        let ctx = match predicate(entry.context.as_deref()) {
            Ok(c) => c,
            Err(e) => {
                errors.push(format!("keymap {} context: {e}", entry.keys));
                continue;
            }
        };
        match KeyBinding::load(&entry.keys, action, ctx, false, None, cx) {
            Ok(b) => bindings.push(b),
            Err(e) => errors.push(format!("keymap {}: {e:?}", entry.keys)),
        }
    }
    cx.clear_key_bindings();
    cx.bind_keys(bindings);
    errors
}

/// `workspace::ToggleSidebar` → `Toggle Sidebar`.
pub fn humanize(name: &str) -> String {
    let short = name.rsplit("::").next().unwrap_or(name);
    let mut out = String::with_capacity(short.len() + 4);
    for (i, c) in short.chars().enumerate() {
        if i > 0 && c.is_uppercase() {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn humanize_names() {
        assert_eq!(
            super::humanize("workspace::ToggleSidebar"),
            "Toggle Sidebar"
        );
        assert_eq!(super::humanize("Quit"), "Quit");
    }

    /// Every shortcut a focused web page leaves to the app is an app-wide
    /// binding, and none of them is handed to the page.
    #[test]
    fn web_page_kept_shortcuts_are_bound() {
        let defaults = super::defaults();
        for keys in sai_webview::app_kept_shortcuts() {
            assert!(
                defaults
                    .iter()
                    .any(|(k, _, ctx)| k == keys && matches!(*ctx, None | Some("Workspace"))),
                "{keys} isn't a Workspace binding"
            );
            assert!(
                !sai_webview::page_shortcut_blocks().contains(keys),
                "{keys}"
            );
        }
    }
}
