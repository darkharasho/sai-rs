mod actions;
mod app_settings;
mod canvas_view;
mod chat_view;
mod diff_view;
mod editor_view;
mod file_tree;
mod git_panel;
mod palette;
mod search_panel;
mod shell;
mod terminal_view;
mod titlebar;

use std::borrow::Cow;

use gpui::{
    App, AppContext, Bounds, QuitMode, TaskExt, TitlebarOptions, WindowBounds, WindowDecorations, WindowOptions, point, px,
    size,
};
use gpui_platform::application;
use sai_theme::{FONTS, Theme};
use sai_webview::WebContent;
use shell::Shell;

pub const WEB_SPIKE_HTML: &str = include_str!("../assets/web-spike.html");

enum Mode {
    Web,
    Open { path: String, bench: bool },
    Placeholder,
}

/// Resident memory in MiB (Linux only; 0 elsewhere).
fn rss_mib() -> f64 {
    std::fs::read_to_string("/proc/self/statm")
        .ok()
        .and_then(|s| s.split_whitespace().nth(1)?.parse::<f64>().ok())
        .map(|pages| pages * 4096. / (1024. * 1024.))
        .unwrap_or(0.)
}

/// The running bridge, for chat sessions to hand to provider CLIs.
pub struct Bridge(pub sai_bridge::BridgeInfo);
impl gpui::Global for Bridge {}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("mcp-bridge") {
        if let Err(e) = sai_bridge::run_client() {
            eprintln!("sai-rs mcp-bridge: {e}");
            std::process::exit(1);
        }
        return;
    }
    let settings = sai_settings::SettingsFile::load_default();

    // Must happen before GPUI or GTK start any threads.
    let want_x11 = std::env::var_os("SAI_RS_X11").is_some_and(|v| v == "1")
        || settings.settings.webview.backend == sai_settings::WebviewBackend::X11;
    let forced_x11 = want_x11 && sai_webview::prefer_x11_for_webviews();
    let custom_titlebar = settings.settings.ui.custom_titlebar;
    titlebar::set_custom(custom_titlebar);

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = match args.first().map(String::as_str) {
        Some("web") => Mode::Web,
        Some("open") if args.len() > 1 => Mode::Open {
            path: args[1].clone(),
            bench: args.iter().any(|a| a == "--bench"),
        },
        _ => Mode::Placeholder,
    };
    let process_start = std::time::Instant::now();

    application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx: &mut App| {
            cx.text_system()
                .add_fonts(FONTS.iter().map(|f| Cow::Borrowed(*f)).collect())
                .expect("bundled fonts load");
            cx.set_global(Theme::dark());
            sai_webview::init(cx);
            app_settings::init(settings, cx);
            let bridge = sai_bridge::serve().ok();
            cx.on_action(|_: &actions::Quit, cx| cx.quit());

            let bounds = Bounds::centered(None, size(px(1360.), px(820.)), cx);
            let opening = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions {
                        title: Some("sai-rs".into()),
                        appears_transparent: custom_titlebar,
                        traffic_light_position: custom_titlebar.then(|| point(px(12.), px(10.))),
                    }),
                    window_decorations: Some(if custom_titlebar {
                        WindowDecorations::Client
                    } else {
                        WindowDecorations::Server
                    }),
                    app_id: Some("dev.darkharasho.sai-rs".into()),
                    ..Default::default()
                },
                move |window, cx| {
                    cx.new(|cx| {
                        let mut shell = Shell::new(window, cx);
                        shell.backend = if forced_x11 { "x11" } else { "native" }.into();
                        match mode {
                            Mode::Web => shell.open_web(
                                WebContent::Html(WEB_SPIKE_HTML.into()),
                                "Web demo",
                                window,
                                cx,
                            ),
                            Mode::Open { path, bench } => {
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
                                        let editor = cx.new(|cx| editor_view::Editor::new(buffer, bench, cx));
                                        shell.add_editor(editor, window, cx);
                                    }
                                    Err(e) => eprintln!("can't open {path}: {e}"),
                                }
                            }
                            Mode::Placeholder => {}
                        }
                        shell
                    })
                },
            );
            // Route agent tool calls to the window.
            if let Some((info, calls)) = bridge {
                cx.set_global(Bridge(info));
                cx.spawn(async move |cx| {
                    let Ok(window) = opening.await else { return };
                    while let Ok(call) = calls.recv().await {
                        let result = window
                            .update(cx, |shell, window, cx| shell.handle_tool(&call, window, cx))
                            .unwrap_or_else(|_| sai_bridge::ToolResult::err("window closed"));
                        let _ = call.reply.send(result).await;
                    }
                })
                .detach();
            } else {
                opening.detach_and_log_err(cx);
            }
            cx.activate(true);
        });
}
