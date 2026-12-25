//! The system tray icon (`ui.tray`): closing the last window leaves sai-rs
//! running, chats working and paired devices connected. Clicking the icon
//! (or **Show sai-rs** in its menu) brings the windows back; **Quit** in
//! the menu quits.
//!
//! GPUI can't hide a window on every platform, so "to the tray" means the
//! windows close (their workspaces are saved, as on quit) and reopen from
//! the saved list. Running chats are handed to a background holder first
//! (`resume::hold_live`), so closing a window doesn't stop them.
//!
//! While the icon is up, a second launch shows this copy instead of
//! starting another ([`crate::instance`]).
//!
//! Linux uses the StatusNotifierItem D-Bus protocol (KDE, and GNOME with
//! its AppIndicator extension, as Ubuntu ships it). Where no tray host is
//! running the icon fails to appear, and closing the last window quits as
//! before.

use gpui::{App, Global, QuitMode};
use tray_icon::{
    Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem},
};

use crate::{app_settings::AppSettings, host::Host, instance};

enum Msg {
    Show,
    Quit,
    /// A second launch's arguments.
    Launch(Vec<String>),
}

/// The live icon, and the listener for second launches.
struct Tray {
    _icon: TrayIcon,
    _instance: Option<instance::Server>,
}

/// Set while the icon is up.
struct TrayState(Option<Tray>);

impl Global for TrayState {}

/// Where menu and click events go, set up once (tray-icon keeps the first
/// handler it's given).
struct Wiring {
    tx: async_channel::Sender<Msg>,
    show: MenuId,
    quit: MenuId,
}

impl Global for Wiring {}

fn icon() -> Option<Icon> {
    let png = include_bytes!("../../../assets/icons/icon_64.png");
    let img = image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .ok()?
        .into_rgba8();
    let (w, h) = img.dimensions();
    Icon::from_rgba(img.into_raw(), w, h).ok()
}

/// Follow `ui.tray`: put the icon up or take it down as it changes.
pub fn init(cx: &mut App) {
    cx.set_global(TrayState(None));
    apply(cx);
    cx.observe_global::<AppSettings>(apply).detach();
}

/// Whether the icon is up (closing the last window keeps sai-rs running).
pub fn active(cx: &App) -> bool {
    cx.try_global::<TrayState>().is_some_and(|t| t.0.is_some())
}

/// Whether `ui.tray` is on (the icon may still be coming up).
pub fn wanted(cx: &App) -> bool {
    cx.try_global::<AppSettings>()
        .is_some_and(|s| s.file.settings.ui.tray)
}

fn apply(cx: &mut App) {
    let want = wanted(cx);
    if want == active(cx) {
        return;
    }
    if want {
        match build(cx) {
            Ok(tray) => {
                cx.set_global(TrayState(Some(tray)));
                cx.set_quit_mode(QuitMode::Explicit);
            }
            Err(e) => eprintln!("sai-rs: no tray icon: {e}"),
        }
    } else {
        shutdown(cx);
    }
}

/// Take the icon down (quitting, or `ui.tray` turned off). Closing the
/// last window quits again.
pub fn shutdown(cx: &mut App) {
    if let Some(t) = cx.try_global::<TrayState>()
        && t.0.is_some()
    {
        cx.set_global(TrayState(None));
        cx.set_quit_mode(QuitMode::LastWindowClosed);
    }
}

fn wiring(cx: &mut App) -> (MenuId, MenuId, async_channel::Sender<Msg>) {
    if let Some(w) = cx.try_global::<Wiring>() {
        return (w.show.clone(), w.quit.clone(), w.tx.clone());
    }
    let (tx, rx) = async_channel::unbounded::<Msg>();
    let show = MenuId::new("sai-rs-show");
    let quit = MenuId::new("sai-rs-quit");
    let t = tx.clone();
    TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| match e {
        TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        }
        | TrayIconEvent::DoubleClick {
            button: MouseButton::Left,
            ..
        } => {
            let _ = t.send_blocking(Msg::Show);
        }
        _ => {}
    }));
    let (t, s, q) = (tx.clone(), show.clone(), quit.clone());
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e: MenuEvent| {
        if e.id == s {
            let _ = t.send_blocking(Msg::Show);
        } else if e.id == q {
            let _ = t.send_blocking(Msg::Quit);
        }
    })));
    cx.spawn(async move |cx| {
        while let Ok(msg) = rx.recv().await {
            cx.update(|cx| match msg {
                Msg::Show => show_windows(cx),
                Msg::Quit => crate::host::quit(cx, |cx| cx.quit()),
                Msg::Launch(args) => launched(args, cx),
            });
        }
    })
    .detach();
    cx.set_global(Wiring {
        tx: tx.clone(),
        show: show.clone(),
        quit: quit.clone(),
    });
    (show, quit, tx)
}

fn build(cx: &mut App) -> Result<Tray, String> {
    let (show_id, quit_id, tx) = wiring(cx);
    let menu = Menu::new();
    let show = MenuItem::with_id(show_id, "Show sai-rs", true, None);
    let quit = MenuItem::with_id(quit_id, "Quit sai-rs", true, None);
    menu.append_items(&[&show, &PredefinedMenuItem::separator(), &quit])
        .map_err(|e| e.to_string())?;
    let mut b = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("sai-rs")
        .with_menu_on_left_click(false);
    if let Some(i) = icon() {
        b = b.with_icon(i);
    }
    let icon = b.build().map_err(|e| e.to_string())?;
    // Second launches come here while the icon is up.
    let (ltx, lrx) = async_channel::unbounded::<Vec<String>>();
    let server = instance::Server::start(ltx)
        .inspect_err(|e| eprintln!("sai-rs: single instance: {e}"))
        .ok();
    cx.spawn(async move |_| {
        while let Ok(args) = lrx.recv().await {
            if tx.send(Msg::Launch(args)).await.is_err() {
                break;
            }
        }
    })
    .detach();
    Ok(Tray {
        _icon: icon,
        _instance: server,
    })
}

fn hosts(cx: &App) -> Vec<gpui::WindowHandle<Host>> {
    cx.windows()
        .into_iter()
        .filter_map(|w| w.downcast::<Host>())
        .collect()
}

/// Bring the windows forward, reopening last time's when none are open.
pub fn show_windows(cx: &mut App) {
    let open = hosts(cx);
    if !open.is_empty() {
        for h in open {
            let _ = h.update(cx, |_, window, _| window.activate_window());
        }
        cx.activate(true);
        return;
    }
    let saved = crate::host::saved_windows();
    if saved.is_empty() {
        let root = crate::workspace::recent()
            .into_iter()
            .next()
            .or_else(|| std::env::var_os("HOME").map(std::path::PathBuf::from))
            .unwrap_or_default();
        crate::workspace::open(root, |_, _, _| {}, cx).detach();
    } else {
        cx.set_global(crate::host::SavedAtLaunch(saved));
        crate::workspace::restore_windows(cx);
    }
    cx.activate(true);
}

/// sai-rs was launched again: open what it was given, or just show.
fn launched(args: Vec<String>, cx: &mut App) {
    // The login entry again (say, a second login session): already running.
    if args.iter().any(|a| a == crate::autostart::BACKGROUND) {
        return;
    }
    let mut opened = false;
    for a in args.iter().filter(|a| !a.starts_with("--")) {
        let path = crate::open_files::path_from_url(a).unwrap_or_else(|| a.into());
        if path.is_dir() {
            crate::workspace::open(path, |_, _, _| {}, cx).detach();
            opened = true;
        } else if path.is_file() {
            crate::open_files::open_file(path, cx);
            opened = true;
        }
    }
    if opened {
        cx.activate(true);
    } else {
        show_windows(cx);
    }
}
