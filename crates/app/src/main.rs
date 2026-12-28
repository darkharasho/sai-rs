// Release builds on Windows are GUI programs: no console window comes up
// with the app (and closing one can't kill it). Child processes get
// CREATE_NO_WINDOW from `sai_host::command`. Debug builds keep the console
// for eprintln! output.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod account;
mod actions;
mod app_settings;
mod autostart;
mod canvas_view;
mod chat_core;
mod chat_view;
mod chat_worktree;
mod crash;
#[cfg(target_os = "linux")]
mod desktop_entry;
mod diff_view;
mod editor_view;
mod file_refs;
mod file_tree;
mod follow;
mod follow_view;
mod git_panel;
mod host;
mod http;
mod image_view;
mod instance;
mod link_host;
mod notifications;
mod onboarding;
mod open_files;
mod palette;
mod pause;
mod plugins_panel;
mod project_model;
mod prompt;
mod provider_auth;
mod reply_layout;
mod resume;
mod search_panel;
mod session;
mod settings_pane;
mod shell;
mod swarm;
mod terminal_view;
mod titlebar;
mod tray;
mod unattended;
mod updater;
// Drives offscreen (native Wayland) panes; uses Linux-only webview APIs.
#[cfg(all(debug_assertions, target_os = "linux"))]
mod web_selftest;
mod workspace;

use std::{borrow::Cow, path::PathBuf};

use gpui::{App, AppContext, AssetSource, QuitMode, SharedString};
use gpui_platform::application;
use sai_theme::{FONTS, Theme};
use sai_webview::WebContent;

/// Serves the bundled fonts to GPUI's SVG renderer, which looks them up by
/// these paths so SVG `<text>` (the collapsed pane's sideways label) draws in
/// Lilex instead of a system fallback.
struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        Ok(match path {
            "fonts/lilex/Lilex-Regular.ttf" => Some(Cow::Borrowed(FONTS[0])),
            "fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf" => Some(Cow::Borrowed(FONTS[3])),
            _ => None,
        })
    }

    fn list(&self, _path: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

pub const WEB_SPIKE_HTML: &str = include_str!("../assets/web-spike.html");

enum Mode {
    /// `sai-rs [dir]`: open a project.
    Project,
    /// `sai-rs web`: the embedded web pane demo.
    Web,
    /// `sai-rs open <file> [--bench]`, or `sai-rs <file>…` (a file manager
    /// passes several), or `sai-rs <dir> <file>…`.
    Open { paths: Vec<PathBuf>, bench: bool },
}

/// Resident memory in MiB (Linux only; 0 elsewhere).
fn rss_mib() -> f64 {
    std::fs::read_to_string("/proc/self/statm")
        .ok()
        .and_then(|s| s.split_whitespace().nth(1)?.parse::<f64>().ok())
        .map(|pages| pages * 4096. / (1024. * 1024.))
        .unwrap_or(0.)
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

/// No project was named and the working directory isn't one either.
fn launched_from_desktop(cwd: &std::path::Path) -> bool {
    let canon = |p: &std::path::Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    cwd.parent().is_none()
        || home().is_some_and(|h| canon(&h) == canon(cwd))
        || workspace::launch_dir(cwd)
}

/// The running bridge, for chat sessions to hand to provider CLIs.
pub struct Bridge(pub sai_bridge::BridgeInfo);
impl gpui::Global for Bridge {}

fn main() {
    crash::init();
    let settings = sai_settings::SettingsFile::load_default();

    // Must happen before GPUI or GTK start any threads.
    let want_x11 = std::env::var_os("SAI_RS_X11").is_some_and(|v| v == "1")
        || settings.settings.webview.backend == sai_settings::WebviewBackend::X11;
    let forced_x11 = want_x11 && sai_webview::prefer_x11_for_webviews();
    if !forced_x11 {
        sai_webview::prepare_wayland();
    }
    // Programs sai-rs starts (shells, agents, the browser) get the
    // environment it was started with, not what it set for its own WebKit.
    sai_host::set_child_env(sai_webview::env_changes());
    // Flatpak: find the provider CLIs on the host before a chat asks.
    sai_host::prefetch_on_host(&["claude", "codex", "agy"]);
    titlebar::set_custom(settings.settings.ui.custom_titlebar);
    #[cfg(target_os = "linux")]
    desktop_entry::ensure_installed();

    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // From the login entry: come up in the tray (when it's on), no window.
    let background = args.iter().any(|a| a == autostart::BACKGROUND);
    // A copy already running in the tray takes this launch over.
    if args.first().map(String::as_str) != Some("web") && instance::forward(&args) {
        return;
    }
    // Restarted into an update: every workspace comes back.
    let reopen = args.iter().any(|a| a == updater::REOPEN);
    args.retain(|a| a != autostart::BACKGROUND && a != updater::REOPEN);
    let cwd = std::env::current_dir().unwrap_or_default();
    let mut targets = open_files::targets(&args);
    // Launched bare from a desktop entry, or restarted into an update:
    // reopen last time's workspaces.
    let mut restore = reopen;
    let (mode, root) = match args.first().map(String::as_str) {
        Some("web") => (Mode::Web, cwd.clone()),
        Some("open") if args.len() > 1 => {
            let paths = args[1..]
                .iter()
                .filter(|a| !a.starts_with("--"))
                .map(PathBuf::from)
                .collect();
            (
                Mode::Open {
                    paths,
                    bench: args.iter().any(|a| a == "--bench"),
                },
                cwd.clone(),
            )
        }
        Some(_) if open_files::root(&targets, &cwd).is_some() => {
            let root = open_files::root(&targets, &cwd).unwrap_or(cwd.clone());
            if targets.files.is_empty() {
                (Mode::Project, root)
            } else {
                let paths = std::mem::take(&mut targets.files);
                (
                    Mode::Open {
                        paths,
                        bench: false,
                    },
                    root,
                )
            }
        }
        // Launched from a desktop entry or shortcut: reopen the last project.
        None if reopen || launched_from_desktop(&cwd) => {
            restore = true;
            // cwd isn't a project here, so fall back to home.
            let last = workspace::recent()
                .into_iter()
                .next()
                .or_else(home)
                .filter(|p| workspace::usable_root(p))
                .unwrap_or(cwd.clone());
            (Mode::Project, last)
        }
        _ => (Mode::Project, cwd.clone()),
    };
    let process_start = std::time::Instant::now();

    let app = application()
        .with_assets(Assets)
        .with_quit_mode(QuitMode::LastWindowClosed);
    // macOS hands over files opened from Finder this way, not in argv.
    let (urls_tx, urls_rx) = async_channel::unbounded::<Vec<String>>();
    app.on_open_urls(move |urls| {
        let _ = urls_tx.try_send(urls);
    });
    app.run(move |cx: &mut App| {
            cx.spawn(async move |cx| {
                while let Ok(urls) = urls_rx.recv().await {
                    cx.update(|cx| open_files::open_urls(urls, cx));
                }
            })
            .detach();
            cx.text_system()
                .add_fonts(FONTS.iter().map(|f| Cow::Borrowed(*f)).collect())
                .expect("bundled fonts load");
            cx.set_global(Theme::dark());
            // Must be read before the first window opens: opening one saves
            // over the file.
            cx.set_global(host::SavedAtLaunch(host::saved_windows()));
            cx.set_http_client(http::client());
            sai_webview::init(cx);
            app_settings::init(settings, cx);
            account::init(cx);
            updater::init(cx);
            prompt::init(cx);
            provider_auth::init(cx);
            notifications::init(cx);
            // Every open project's chats, apart from its windows.
            cx.set_global(project_model::Projects::default());
            // Serve chats to paired devices (sai link), once one is paired.
            link_host::init(cx);
            // Chats that were working when sai-rs last ended carry on.
            resume::init(cx);
            // Results of peer chats (swarm) reach the chats that asked.
            {
                let (tx, rx) = async_channel::unbounded::<swarm::watch::Delivery>();
                swarm::watch::set_notifier(tx);
                cx.spawn(async move |cx| {
                    while let Ok(d) = rx.recv().await {
                        cx.update(|cx| resume::deliver(d.project, d.chat_id, d.text, cx));
                    }
                })
                .detach();
                swarm::jobs::init(cx);
                cx.background_executor()
                    .spawn(async {
                        sai_chat::archive::purge(
                            &sai_chat::log::chats_dir(),
                            sai_chat::log::now_secs(),
                        )
                    })
                    .detach();
                let dir = link_host::link_dir(cx);
                swarm::presence::start(dir.clone());
                std::thread::Builder::new()
                    .name("peer-watch-restart".into())
                    .spawn(move || swarm::watch::restart(&dir))
                    .ok();
            }
            tray::init(cx);
            autostart::init(cx);
            unattended::init(cx);
            // Started at login with the tray on: stay there until asked.
            let hidden = background && tray::active(cx);
            onboarding::init(cx);
            cx.on_action(|_: &actions::Quit, cx| host::quit(cx, |cx| cx.quit()));
            cx.on_action(|_: &actions::OpenFolder, cx| {
                let into = cx.active_window().and_then(|w| w.downcast::<host::Host>());
                workspace::prompt_open_folder(into, cx)
            });
            cx.on_action(|_: &actions::NewWindow, cx| {
                let root = std::env::current_dir().unwrap_or_default();
                workspace::open(root, |_, _, _| {}, cx).detach();
            });

            // Agent tool calls go to the window whose chat made them.
            // Shown in the first window's status bar.
            let mut notices: Vec<String> = crash::unseen_report_notice().into_iter().collect();
            match sai_bridge::serve() {
                Err(e) => {
                    eprintln!("sai-rs: MCP bridge failed to start: {e}");
                    notices.push(format!(
                        "Agent tools (canvases, previews) are off: the MCP bridge didn't start ({e})"
                    ));
                }
                Ok((info, calls)) => {
                    cx.set_global(Bridge(info));
                    cx.background_executor()
                        .spawn(async { project_model::sweep_bridge_configs() })
                        .detach();
                    cx.spawn(async move |cx| {
                        while let Ok(call) = calls.recv().await {
                            // `peer_*` calls wait on other computers: run each on
                            // its own thread so other tool calls keep flowing.
                            if sai_bridge::is_peer(&call.name) {
                                cx.update(|cx| swarm::run_tool(call, cx));
                                continue;
                            }
                            let result = cx.update(|cx| match workspace::target(call.window, cx) {
                                Some((w, shell)) => w
                                    .update(cx, |_, window, cx| {
                                        shell.update(cx, |shell, cx| shell.handle_tool(&call, window, cx))
                                    })
                                    .unwrap_or_else(|_| sai_bridge::ToolResult::err("window closed")),
                                None => sai_bridge::ToolResult::err("no sai-rs window is open"),
                            });
                            let _ = call.reply.send(result).await;
                        }
                    })
                    .detach();
                }
            }

            if !hidden {
                let backend: gpui::SharedString = if forced_x11 { "x11" } else { "native" }.into();
                let opening = workspace::open(
                    root,
                    move |shell, window, cx| {
                        shell.backend = backend;
                        if !notices.is_empty() {
                            let message = notices.join(" · ");
                            // Shown like an agent's `notify` call.
                            let (reply, _) = async_channel::bounded(1);
                            let notice = sai_bridge::ToolCall {
                                window: None,
                                chat: None,
                                name: "notify".into(),
                                args: serde_json::json!({ "message": message }),
                                reply,
                            };
                            shell.handle_tool(&notice, window, cx);
                        }
                        match mode {
                            Mode::Web => {
                                // Linux debug builds: `SAI_RS_WEB_SELFTEST=1` drives a test page instead.
                                #[cfg(all(debug_assertions, target_os = "linux"))]
                                if std::env::var_os("SAI_RS_WEB_SELFTEST").is_some_and(|v| v == "1") {
                                    shell.open_web(WebContent::Html(web_selftest::PAGE.into()), "Selftest", window, cx);
                                    web_selftest::run(cx.entity(), window.window_handle(), cx);
                                    return;
                                }
                                shell.open_web(WebContent::Html(WEB_SPIKE_HTML.into()), "Web demo", window, cx);
                                // Debug builds: `SAI_RS_OPEN_IMAGES=a.png:b.png` also opens image
                                // tabs, for checking them headless.
                                #[cfg(debug_assertions)]
                                if let Some(paths) = std::env::var_os("SAI_RS_OPEN_IMAGES") {
                                    for p in std::env::split_paths(&paths) {
                                        shell.open_image(&p.to_string_lossy(), window, cx);
                                    }
                                }
                            }
                            Mode::Open { paths, bench: false } => {
                                for path in &paths {
                                    shell.open_file(path, window, cx);
                                }
                            }
                            Mode::Open { paths, bench: true } => {
                                let Some(path) = paths.first() else { return };
                                let path = path.display().to_string();
                                let t0 = std::time::Instant::now();
                                match sai_buffer::Buffer::open(&path) {
                                    Ok(buffer) => {
                                        println!(
                                            "open: {} MiB, {} lines in {:.0} ms (rss {:.0} MiB, {:.0} ms since start)",
                                            buffer.len_bytes() / (1024 * 1024),
                                            buffer.line_count(),
                                            t0.elapsed().as_secs_f64() * 1e3,
                                            rss_mib(),
                                            process_start.elapsed().as_secs_f64() * 1e3,
                                        );
                                        let editor = cx.new(|cx| editor_view::Editor::new(buffer, true, cx));
                                        shell.add_editor(editor, window, cx);
                                    }
                                    Err(e) => eprintln!("can't open {path}: {e}"),
                                }
                            }
                            Mode::Project => {}
                        }
                    },
                    cx,
                );
                cx.spawn(async move |cx| {
                    let host = opening.await?;
                    if restore {
                        host.update(cx, |host, window, cx| host.restore_saved(window, cx))?;
                        cx.update(workspace::restore_windows);
                    }
                    gpui::Result::<()>::Ok(())
                })
                .detach();
            }
            if !hidden {
                cx.activate(true);
            }
        });
}
