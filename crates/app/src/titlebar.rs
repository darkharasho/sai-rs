//! Custom title bar and client-side window frame.
//!
//! - macOS: transparent native title bar; the traffic lights stay, we draw
//!   everything else and leave room for them on the left.
//! - Windows: GPUI hit-tests `WindowControlArea`s, so the OS handles drag,
//!   snap layouts and the caption buttons' behaviour.
//! - Linux: client-side decorations. We draw the buttons, start moves and
//!   resizes ourselves. If the compositor insists on server decorations
//!   (`Decorations::Server`) we skip our buttons.

use gpui::{
    AnyElement, CursorStyle, Decorations, Div, MouseButton, Pixels, ResizeEdge, Stateful, Window,
    WindowControlArea, div, prelude::*, px,
};
use sai_theme::Theme;
use sai_ui::TypeExt;
use sai_ui::{Icon, icon};

pub const HEIGHT: f32 = 32.;

/// The title bar's height: [`HEIGHT`], or taller when the UI text is large.
pub fn height(t: &sai_theme::Theme) -> f32 {
    HEIGHT.max(t.ty.row() + 8.)
}

static CUSTOM: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Set once at startup from `ui.custom_titlebar`.
pub fn set_custom(on: bool) {
    CUSTOM.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn custom() -> bool {
    CUSTOM.load(std::sync::atomic::Ordering::Relaxed)
}
/// Width of the invisible resize band along each edge (Linux CSD).
const EDGE: f32 = 5.;

fn is_macos() -> bool {
    cfg!(target_os = "macos")
}

/// Space the traffic lights occupy on macOS.
pub fn leading_inset() -> Pixels {
    if is_macos() && custom() {
        px(72.)
    } else {
        px(0.)
    }
}

/// The app mark: the kanji 才 ("sai") in ink on the amber block, drawn
/// from the same PNGs as the app icon (the 2x size for crisp HiDPI).
pub fn logo(_t: &Theme, size: f32) -> Div {
    use std::sync::{Arc, LazyLock};
    static SMALL: LazyLock<Arc<gpui::Image>> = LazyLock::new(|| {
        Arc::new(gpui::Image::from_bytes(
            gpui::ImageFormat::Png,
            include_bytes!("../../../assets/icons/icon_64.png").to_vec(),
        ))
    });
    static LARGE: LazyLock<Arc<gpui::Image>> = LazyLock::new(|| {
        Arc::new(gpui::Image::from_bytes(
            gpui::ImageFormat::Png,
            include_bytes!("../../../assets/icons/icon_128.png").to_vec(),
        ))
    });
    let image = if size <= 32. {
        SMALL.clone()
    } else {
        LARGE.clone()
    };
    div()
        .flex_none()
        .size(px(size))
        .child(gpui::img(image).size(px(size)))
}

/// Makes `bar` a drag handle (double-click maximises, right-click opens the
/// window menu on Linux).
pub fn draggable(bar: Stateful<Div>) -> Stateful<Div> {
    if !custom() {
        return bar;
    }
    bar.window_control_area(WindowControlArea::Drag)
        .on_mouse_down(MouseButton::Left, |ev, window, _| {
            if cfg!(target_os = "linux") {
                if ev.click_count >= 2 {
                    window.zoom_window();
                } else {
                    window.start_window_move();
                }
            } else if ev.click_count >= 2 {
                window.titlebar_double_click();
            }
        })
        .on_mouse_down(MouseButton::Right, |ev, window, _| {
            if cfg!(target_os = "linux") {
                window.show_window_menu(ev.position);
            }
        })
}

/// Minimise / maximise / close, drawn on Windows and on Linux with
/// client-side decorations. Nothing on macOS.
pub fn window_buttons(t: &Theme, window: &Window) -> Option<AnyElement> {
    if !custom()
        || is_macos()
        || (cfg!(target_os = "linux") && window.window_decorations() == Decorations::Server)
    {
        return None;
    }
    let controls = window.window_controls();
    let maximized = window.is_maximized();
    let button = |id: &'static str, i: Icon, area: WindowControlArea, danger: bool| {
        div()
            .id(id)
            .w(px(40.))
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .body(t)
            .text_color(t.muted)
            .window_control_area(area)
            .hover(move |d| {
                if danger {
                    // Light glyph on red in both themes.
                    d.bg(t.red).text_color(if t.is_dark { t.fg } else { t.bg })
                } else {
                    d.bg(t.highlight).text_color(t.fg)
                }
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(icon(t, i))
    };
    Some(
        div()
            .flex()
            .h_full()
            .border_l_1()
            .border_color(t.line)
            .when(controls.minimize, |d| {
                d.child(
                    button("win-min", Icon::Minus, WindowControlArea::Min, false)
                        .on_click(|_, window, _| window.minimize_window()),
                )
            })
            .when(controls.maximize, |d| {
                d.child(
                    button(
                        "win-max",
                        if maximized { Icon::Restore } else { Icon::Box },
                        WindowControlArea::Max,
                        false,
                    )
                    .on_click(|_, window, _| window.zoom_window()),
                )
            })
            .child(
                button("win-close", Icon::Close, WindowControlArea::Close, true)
                    .on_click(|_, window, cx| crate::host::close_window(window, cx)),
            )
            .into_any_element(),
    )
}

/// Invisible resize bands along the window edges for Linux client-side
/// decorations. Render last so they sit above the content.
pub fn resize_edges(window: &Window) -> Option<AnyElement> {
    if !cfg!(target_os = "linux") || !custom() {
        return None;
    }
    let Decorations::Client { tiling } = window.window_decorations() else {
        return None;
    };
    if window.is_maximized() || window.is_fullscreen() {
        return None;
    }
    let band = |id: &'static str, edge: ResizeEdge, cursor: CursorStyle| {
        div().id(id).absolute().cursor(cursor).on_mouse_down(
            MouseButton::Left,
            move |_, window, cx| {
                cx.stop_propagation();
                window.start_window_resize(edge);
            },
        )
    };
    let e = px(EDGE);
    let c = px(EDGE * 3.);
    Some(
        div()
            .absolute()
            .inset_0()
            .when(!tiling.top, |d| {
                d.child(
                    band("rz-t", ResizeEdge::Top, CursorStyle::ResizeUpDown)
                        .top_0()
                        .left(c)
                        .right(c)
                        .h(e),
                )
            })
            .when(!tiling.bottom, |d| {
                d.child(
                    band("rz-b", ResizeEdge::Bottom, CursorStyle::ResizeUpDown)
                        .bottom_0()
                        .left(c)
                        .right(c)
                        .h(e),
                )
            })
            .when(!tiling.left, |d| {
                d.child(
                    band("rz-l", ResizeEdge::Left, CursorStyle::ResizeLeftRight)
                        .left_0()
                        .top(c)
                        .bottom(c)
                        .w(e),
                )
            })
            .when(!tiling.right, |d| {
                d.child(
                    band("rz-r", ResizeEdge::Right, CursorStyle::ResizeLeftRight)
                        .right_0()
                        .top(c)
                        .bottom(c)
                        .w(e),
                )
            })
            .when(!(tiling.top || tiling.left), |d| {
                d.child(
                    band(
                        "rz-tl",
                        ResizeEdge::TopLeft,
                        CursorStyle::ResizeUpLeftDownRight,
                    )
                    .top_0()
                    .left_0()
                    .size(c),
                )
            })
            .when(!(tiling.top || tiling.right), |d| {
                d.child(
                    band(
                        "rz-tr",
                        ResizeEdge::TopRight,
                        CursorStyle::ResizeUpRightDownLeft,
                    )
                    .top_0()
                    .right_0()
                    .size(c),
                )
            })
            .when(!(tiling.bottom || tiling.left), |d| {
                d.child(
                    band(
                        "rz-bl",
                        ResizeEdge::BottomLeft,
                        CursorStyle::ResizeUpRightDownLeft,
                    )
                    .bottom_0()
                    .left_0()
                    .size(c),
                )
            })
            .when(!(tiling.bottom || tiling.right), |d| {
                d.child(
                    band(
                        "rz-br",
                        ResizeEdge::BottomRight,
                        CursorStyle::ResizeUpLeftDownRight,
                    )
                    .bottom_0()
                    .right_0()
                    .size(c),
                )
            })
            .into_any_element(),
    )
}
