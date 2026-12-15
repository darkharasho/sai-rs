mod editor_view;
mod shell;
mod ui;

use std::borrow::Cow;

use gpui::{
    App, AppContext, Bounds, QuitMode, TaskExt, TitlebarOptions, WindowBounds, WindowOptions, px,
    size,
};
use gpui_platform::application;
use sai_theme::{FONTS, Theme};
use sai_webview::{WebContent, WebPane};
use shell::Shell;

const WEB_SPIKE_HTML: &str = include_str!("../assets/web-spike.html");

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

fn main() {
    // Must happen before GPUI or GTK start any threads.
    let forced_x11 = std::env::var_os("SAI_RS_X11").is_some_and(|v| v == "1")
        && sai_webview::prefer_x11_for_webviews();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = match args.first().map(String::as_str) {
        Some("web") | None => Mode::Web,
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

            let bounds = Bounds::centered(None, size(px(1360.), px(820.)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions {
                        title: Some("sai-rs".into()),
                        ..Default::default()
                    }),
                    app_id: Some("dev.darkharasho.sai-rs".into()),
                    ..Default::default()
                },
                move |_, cx| {
                    let mut mode = mode;
                    let (pane, title) = match std::mem::replace(&mut mode, Mode::Placeholder) {
                        Mode::Web => (
                            Some(
                                cx.new(|_| WebPane::new(WebContent::Html(WEB_SPIKE_HTML.into())))
                                    .into(),
                            ),
                            "Web",
                        ),
                        Mode::Open { path, bench } => {
                            let t0 = std::time::Instant::now();
                            let buffer = sai_buffer::Buffer::open(&path).expect("open file");
                            println!(
                                "open: {} MiB, {} lines in {:.0} ms (rss {:.0} MiB, {:.0} ms since start)",
                                buffer.len_bytes() / (1024 * 1024),
                                buffer.line_count(),
                                t0.elapsed().as_secs_f64() * 1e3,
                                rss_mib(),
                                process_start.elapsed().as_secs_f64() * 1e3,
                            );
                            (
                                Some(cx.new(|_| editor_view::EditorView::new(buffer, bench)).into()),
                                "Editor",
                            )
                        }
                        Mode::Placeholder => (None, "Editor"),
                    };
                    cx.new(|_| {
                        let mut shell = Shell::new(pane, title);
                        shell.status =
                            if forced_x11 { "x11 (forced)" } else { "native backend" }.into();
                        shell
                    })
                },
            )
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}
