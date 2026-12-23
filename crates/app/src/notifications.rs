//! Desktop notifications: a turn finished, a chat needs the user, or the
//! agent called the `notify` tool. GPUI posts them (D-Bus
//! org.freedesktop.Notifications on Linux, the notification center on
//! macOS, toasts on Windows) off the UI thread. Clicking one brings its
//! window forward and shows its chat.
//!
//! One more kind is about a file: a paired device left unsaved edits that
//! the desktop keeps ([`post_unsaved`]); clicking it opens the file, which
//! takes those edits up.

use std::{
    cell::RefCell,
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
};

use gpui::{AnyWindowHandle, App, Entity, Global, SharedString, SystemNotification, WeakEntity};

use crate::{
    app_settings::AppSettings,
    chat_view::ChatView,
    project_model::{ProjectEvent, ProjectModel},
};

/// The id GPUI gives the app (Windows' AppUserModelID; the app name on
/// Linux); matches the Flatpak and desktop entry id.
const APP_ID: &str = "io.github.darkharasho.SaiRs";

/// When `chat.notifications` lets a notification through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Off,
    /// Only while the window isn't focused (the default).
    Unfocused,
    Always,
}

impl Mode {
    pub fn from_setting(s: &str) -> Self {
        match s {
            "off" => Mode::Off,
            "always" => Mode::Always,
            _ => Mode::Unfocused,
        }
    }

    /// Whether to notify, given whether the chat's window is focused.
    pub fn allows(self, window_focused: bool) -> bool {
        match self {
            Mode::Off => false,
            Mode::Unfocused => !window_focused,
            Mode::Always => true,
        }
    }
}

/// What a notification is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The agent finished its turn.
    Done,
    /// The agent stopped with an error.
    Failed,
    /// An approval or a question is waiting.
    NeedsYou,
    /// The agent called the `notify` tool.
    Agent,
}

/// The notification's headline and body for a chat titled `title`.
pub fn text(kind: Kind, title: &str, message: &str) -> (String, String) {
    let title = match title.trim() {
        "" => "Chat".to_string(),
        t if t.chars().count() > 80 => format!("{}…", t.chars().take(79).collect::<String>()),
        t => t.to_string(),
    };
    let body = match kind {
        Kind::Done => "Finished".to_string(),
        Kind::Failed => "Stopped with an error".to_string(),
        Kind::NeedsYou => "Needs you".to_string(),
        Kind::Agent => message.to_string(),
    };
    let body = match (kind, message.trim()) {
        (Kind::Agent, _) | (_, "") => body,
        (_, m) => format!("{body}: {m}"),
    };
    (title, body)
}

/// Where each window's chat pane is, so a click can find it.
#[derive(Default)]
struct Registry {
    views: HashMap<u64, (AnyWindowHandle, WeakEntity<ChatView>)>,
}

thread_local! {
    static REGISTRY: RefCell<Registry> = RefCell::new(Registry::default());
}

/// Set the app's identity and handle clicks. Call once at start-up.
pub fn init(cx: &mut App) {
    cx.set_app_identity(APP_ID, "sai-rs");
    cx.on_system_notification_response(|response, cx| respond(&response.tag, cx));
}

/// Opens a file (see [`FileOpener`]).
pub type OpenFile = Rc<dyn Fn(PathBuf, &mut App)>;

/// Opens the file a notification is about (tests put their own here).
pub struct FileOpener(pub OpenFile);

impl Global for FileOpener {}

/// A notification with `tag` was clicked.
pub fn respond(tag: &str, cx: &mut App) {
    if let Some(path) = parse_file_tag(tag) {
        match cx.try_global::<FileOpener>().map(|o| o.0.clone()) {
            Some(open) => open(path, cx),
            None => crate::open_files::open_file(path, cx),
        }
        return;
    }
    let Some((window_id, chat_id)) = parse_tag(tag) else {
        return;
    };
    let Some((window, view)) = REGISTRY.with(|r| r.borrow().views.get(&window_id).cloned()) else {
        return;
    };
    let _ = window.update(cx, |_, window, _| window.activate_window());
    let _ = view.update(cx, |view, cx| view.show_chat(&chat_id, cx));
}

fn file_tag(path: &Path) -> String {
    format!("sai-rs-file:{}", path.display())
}

fn parse_file_tag(tag: &str) -> Option<PathBuf> {
    tag.strip_prefix("sai-rs-file:").map(PathBuf::from)
}

/// The headline and body for unsaved edits `device` left in `path`.
pub fn unsaved_text(device: Option<&str>, path: &Path) -> (String, String) {
    let file = crate::project_model::file_name(path);
    let title = match device {
        Some(d) => format!("Unsaved edits from {d} in {file}"),
        None => format!("Unsaved edits from a paired device in {file}"),
    };
    (title, "Click to open the file.".into())
}

#[cfg(test)]
thread_local! {
    /// Notifications posted, as (tag, title, body).
    pub static POSTED: RefCell<Vec<(String, String, String)>> = const { RefCell::new(Vec::new()) };
}

/// Tell the user a paired device left unsaved edits in `path` that the
/// desktop keeps; a click opens the file. Posted unless notifications are
/// off (whether or not a window is focused: it is about lost work).
pub fn post_unsaved(device: Option<&str>, path: &Path, cx: &App) {
    let mode = if cx.has_global::<AppSettings>() {
        Mode::from_setting(&AppSettings::get(cx).chat.notifications)
    } else {
        Mode::Unfocused
    };
    if mode == Mode::Off {
        return;
    }
    let (title, body) = unsaved_text(device, path);
    let tag = file_tag(path);
    #[cfg(test)]
    POSTED.with(|p| {
        p.borrow_mut()
            .push((tag.clone(), title.clone(), body.clone()))
    });
    cx.show_system_notification(SystemNotification {
        tag: SharedString::from(tag),
        title: title.into(),
        body: body.into(),
        actions: Vec::new(),
    });
}

/// Remember the chat pane of a window (`id` is the pane's window id).
pub fn register(id: u64, window: AnyWindowHandle, view: WeakEntity<ChatView>) {
    REGISTRY.with(|r| r.borrow_mut().views.insert(id, (window, view)));
}

/// Post the notifications a project's chats call for, in the window that
/// shows the chat, else one that holds it, else the project's most recent
/// one (none open: no notification, as there's nowhere to show the chat).
pub fn watch(model: &Entity<ProjectModel>, cx: &mut App) {
    cx.subscribe(model, |model, ev: &ProjectEvent, cx| {
        let ProjectEvent::Notify {
            kind,
            chat_id,
            title,
            message,
        } = ev
        else {
            return;
        };
        let recent = model.read(cx).recent_window();
        let views: Vec<(u64, WeakEntity<ChatView>)> = REGISTRY.with(|r| {
            r.borrow()
                .views
                .iter()
                .map(|(id, (_, v))| (*id, v.clone()))
                .collect()
        });
        let best = views
            .into_iter()
            .filter_map(|(id, v)| {
                let v = v.upgrade()?;
                let v = v.read(cx);
                if v.project_model() != &model {
                    return None;
                }
                let rank = (v.holds_chat(chat_id), Some(id) == recent);
                Some((rank, id, v.window_active()))
            })
            .max_by_key(|(rank, ..)| *rank);
        if let Some((_, window_id, focused)) = best {
            post(*kind, window_id, chat_id, title, message, focused, cx);
        }
    })
    .detach();
}

fn tag(window_id: u64, chat_id: &str) -> String {
    format!("sai-rs:{window_id}:{chat_id}")
}

fn parse_tag(tag: &str) -> Option<(u64, String)> {
    let rest = tag.strip_prefix("sai-rs:")?;
    let (window, chat) = rest.split_once(':')?;
    Some((window.parse().ok()?, chat.to_string()))
}

/// Post a notification about chat `chat_id` (titled `title`) in the window
/// whose chat pane is `window_id`, if the setting allows it.
pub fn post(
    kind: Kind,
    window_id: u64,
    chat_id: &str,
    title: &str,
    message: &str,
    window_focused: bool,
    cx: &App,
) {
    let mode = Mode::from_setting(&AppSettings::get(cx).chat.notifications);
    if !mode.allows(window_focused) {
        return;
    }
    let (title, body) = text(kind, title, message);
    cx.show_system_notification(SystemNotification {
        // One per chat: a newer one replaces it where the platform can.
        tag: SharedString::from(tag(window_id, chat_id)),
        title: title.into(),
        body: body.into(),
        actions: Vec::new(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes() {
        assert_eq!(Mode::from_setting("bogus"), Mode::Unfocused);
        assert!(!Mode::Off.allows(false));
        assert!(Mode::Unfocused.allows(false));
        assert!(!Mode::Unfocused.allows(true));
        assert!(Mode::Always.allows(true));
    }

    #[test]
    fn texts_name_the_chat() {
        assert_eq!(
            text(Kind::Done, "Fix the parser", ""),
            ("Fix the parser".into(), "Finished".into())
        );
        assert_eq!(
            text(Kind::NeedsYou, "", "Allow Bash?"),
            ("Chat".into(), "Needs you: Allow Bash?".into())
        );
        assert_eq!(
            text(Kind::Agent, "t", "Build passed"),
            ("t".into(), "Build passed".into())
        );
        let long = "x".repeat(200);
        assert_eq!(text(Kind::Done, &long, "").0.chars().count(), 80);
    }

    #[test]
    fn tags_round_trip() {
        let t = tag(42, "c-1:2");
        assert_eq!(parse_tag(&t), Some((42, "c-1:2".into())));
        assert_eq!(parse_tag("other"), None);
    }
}
