//! sai-assist: the small window a friend runs so darkharasho can help with
//! their computer. It shows a code, asks for consent, and shows everything
//! that happens. The protocol and the work live in `sai-remote`.

// No console window on Windows.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod view;
mod widgets;

use std::borrow::Cow;

use gpui::{
    App, AppContext, AssetSource, Bounds, QuitMode, SharedString, TitlebarOptions, WindowBounds,
    WindowOptions, px, size,
};
use gpui_platform::application;
use sai_theme::{FONTS, Theme};

use view::{Assist, Demo};

const MARK: &str = include_str!("../assets/mark.svg");
const CHECK: &str = include_str!("../assets/check.svg");
const WINDOW: (f32, f32) = (440., 580.);

struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        Ok(match path {
            "mark.svg" => Some(Cow::Borrowed(MARK.as_bytes())),
            "check.svg" => Some(Cow::Borrowed(CHECK.as_bytes())),
            _ => None,
        })
    }

    fn list(&self, _path: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

/// `--demo <screen>`: show a screen with made-up data (for screenshots).
fn demo_arg() -> Option<Demo> {
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--demo" {
            return args.next().as_deref().and_then(Demo::parse);
        }
        if let Some(v) = a.strip_prefix("--demo=") {
            return Demo::parse(v);
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn window_icon() -> Option<std::sync::Arc<image::RgbaImage>> {
    let png = include_bytes!("../../../assets/icons/icon_128.png");
    image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .ok()
        .map(|i| std::sync::Arc::new(i.into_rgba8()))
}

fn main() {
    let demo = demo_arg();
    application()
        .with_assets(Assets)
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx: &mut App| {
            cx.text_system()
                .add_fonts(FONTS.iter().map(|f| Cow::Borrowed(*f)).collect())
                .expect("bundled fonts load");
            cx.set_global(Theme::dark());
            let bounds = Bounds::centered(None, size(px(WINDOW.0), px(WINDOW.1)), cx);
            let opened = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions {
                        title: Some("sai-assist".into()),
                        appears_transparent: false,
                        traffic_light_position: None,
                    }),
                    is_resizable: false,
                    window_min_size: Some(size(px(WINDOW.0), px(WINDOW.1))),
                    app_id: Some("sai-assist".into()),
                    #[cfg(target_os = "linux")]
                    icon: window_icon(),
                    ..Default::default()
                },
                move |window, cx| {
                    let view = cx.new(|cx| Assist::new(demo, cx));
                    let v = view.clone();
                    // Closing the window ends the session first, so nothing
                    // keeps running on this computer.
                    window.on_window_should_close(cx, move |_, cx| {
                        v.update(cx, |a, cx| a.should_close(cx))
                    });
                    view
                },
            );
            cx.spawn(async move |cx| {
                if let Err(e) = opened.await {
                    eprintln!("sai-assist: couldn't open a window: {e}");
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
            cx.activate(true);
        });
}
