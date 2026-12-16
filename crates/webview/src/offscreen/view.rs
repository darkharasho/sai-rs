//! A WebKitGTK page rendered into a `gtk::OffscreenWindow`, drawn by GPUI as
//! an image, with GPUI mouse input forwarded as synthesized GDK events.
//!
//! Used on native Wayland, where a WebKitGTK view can't be parented to the
//! GPUI window's surface. Everything here runs on GPUI's main thread, which
//! also pumps GTK (see `ensure_platform`).
use super::{frame, gdk_events, input};
use crate::WebContent;
use gpui::{
    Bounds, CursorStyle, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    RenderImage, ScrollEvent,
};
use gtk::prelude::*;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use webkit2gtk::{HitTestResultExt, LoadEvent, WebView, WebViewExt};

/// The integer scale GTK renders at: `GDK_SCALE` (set at startup on
/// Wayland), else 1.
pub fn gtk_scale() -> i32 {
    std::env::var("GDK_SCALE")
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok())
        .filter(|s| *s >= 1)
        .unwrap_or(1)
}

pub struct OffscreenView {
    win: gtk::OffscreenWindow,
    webview: WebView,
    /// Set by `damage-event`: the page painted since the last copy.
    dirty: Rc<Cell<bool>>,
    /// From `mouse-target-changed`.
    cursor: Rc<Cell<CursorStyle>>,
    frame: Option<Arc<RenderImage>>,
    /// The page's bounds in window coordinates.
    bounds: Option<Bounds<Pixels>>,
    /// The offscreen window's logical size.
    size: (i32, i32),
    scale: i32,
    visible: bool,
    /// The pointer is over the page (an enter was sent, no leave yet).
    inside: bool,
    /// Buttons pressed on the page and not yet released.
    pressed: Vec<MouseButton>,
}

impl OffscreenView {
    pub fn new(
        content: &WebContent,
        nav_tx: async_channel::Sender<String>,
    ) -> Result<Self, String> {
        // `ensure_platform` (lib.rs) has started GTK; guard anyway so a
        // misuse is an error rather than a GTK abort.
        if !gtk::is_initialized_main_thread() {
            return Err("GTK is not initialized".into());
        }
        let win = gtk::OffscreenWindow::new();
        let webview = WebView::new();
        win.add(&webview);
        win.set_default_size(400, 300);
        win.show_all();

        let dirty = Rc::new(Cell::new(true));
        let d = dirty.clone();
        win.connect_damage_event(move |_, _| {
            d.set(true);
            false // Let GTK carry on handling the damage.
        });

        let cursor = Rc::new(Cell::new(CursorStyle::Arrow));
        let c = cursor.clone();
        webview.connect_mouse_target_changed(move |_, hit, _| {
            c.set(if hit.context_is_link() {
                CursorStyle::PointingHand
            } else if hit.context_is_editable() {
                CursorStyle::IBeam
            } else {
                CursorStyle::Arrow
            });
        });

        // Report the page's own navigations, as wry's page-load handler does
        // (on commit), plus in-page URL changes (history.pushState).
        let tx = nav_tx.clone();
        webview.connect_load_changed(move |wv, ev| {
            if ev == LoadEvent::Committed
                && let Some(uri) = wv.uri()
            {
                let _ = tx.try_send(uri.to_string());
            }
        });
        webview.connect_uri_notify(move |wv| {
            if let Some(uri) = wv.uri() {
                let _ = nav_tx.try_send(uri.to_string());
            }
        });

        match content {
            WebContent::Url(u) => webview.load_uri(u),
            WebContent::Html(h) => webview.load_html(h, None),
        }

        Ok(Self {
            win,
            webview,
            dirty,
            cursor,
            frame: None,
            bounds: None,
            size: (0, 0),
            scale: gtk_scale(),
            visible: true,
            inside: false,
            pressed: Vec::new(),
        })
    }

    /// Copy a new frame if the page painted and is showing. True when there
    /// is a new frame.
    pub fn pump(&mut self) -> bool {
        if !self.visible || !self.dirty.get() {
            return false;
        }
        match frame::grab(&self.win, self.size, self.scale) {
            Some(f) => {
                self.dirty.set(false);
                self.frame = Some(f);
                true
            }
            None => false,
        }
    }

    pub fn frame(&self) -> Option<Arc<RenderImage>> {
        self.frame.clone()
    }

    pub fn set_bounds(&mut self, b: Bounds<Pixels>) {
        self.bounds = Some(b);
        let size = (
            f32::from(b.size.width).round() as i32,
            f32::from(b.size.height).round() as i32,
        );
        if size != self.size {
            self.size = size;
            if size.0 >= 1 && size.1 >= 1 {
                self.win.set_size_request(size.0, size.1);
                self.win.resize(size.0, size.1);
            }
            self.dirty.set(true);
        }
    }

    pub fn set_visible(&mut self, v: bool) {
        if self.visible == v {
            return;
        }
        if !v && self.inside {
            self.leave(None);
        }
        self.visible = v;
        if v {
            self.dirty.set(true); // Copy a fresh frame when shown again.
        }
    }

    pub fn load_url(&self, url: &str) {
        self.webview.load_uri(url);
    }

    pub fn eval(&self, js: &str) {
        self.webview.evaluate_javascript(
            js,
            None,
            None,
            None::<&webkit2gtk::gio::Cancellable>,
            |_| {},
        );
    }

    pub fn reload(&self) {
        self.webview.reload();
    }

    pub fn title(&self) -> Option<String> {
        self.webview.title().map(|t| t.to_string())
    }

    pub fn cursor(&self) -> CursorStyle {
        self.cursor.get()
    }

    /// The page's GDK window, which synthesized pointer events target.
    fn gdk_window(&self) -> Option<gdk::Window> {
        self.webview.window()
    }

    /// Coordinates relative to the page, whether or not they're inside it.
    fn relative(&self, p: gpui::Point<Pixels>) -> Option<(f64, f64)> {
        let b = self.bounds?;
        Some((
            f32::from(p.x - b.origin.x) as f64,
            f32::from(p.y - b.origin.y) as f64,
        ))
    }

    pub fn mouse_down(&mut self, e: &MouseDownEvent) {
        let (Some(b), Some(win)) = (self.bounds, self.gdk_window()) else {
            return;
        };
        let Some((x, y)) = input::local_point(b, e.position) else {
            return;
        };
        if !self.visible {
            return;
        }
        if !self.inside {
            self.inside = true;
            gdk_events::send_crossing(&win, x, y, true);
        }
        // The state on a press holds the buttons already down, not this one.
        let state = input::gdk_state(&e.modifiers, &self.pressed);
        let button = input::button_number(e.button);
        // Like a real GDK stream: every press is a plain press, and the second
        // and third of a multi-click are followed by a 2/3-button press.
        gdk_events::send_button(&win, x, y, button, input::PressKind::Single, true, state);
        let kind = input::press_kind(e.click_count);
        if kind != input::PressKind::Single {
            gdk_events::send_button(&win, x, y, button, kind, true, state);
        }
        if !self.pressed.contains(&e.button) {
            self.pressed.push(e.button);
        }
    }

    /// Releases are delivered for buttons pressed on the page even when the
    /// pointer has left it, so drags end cleanly.
    pub fn mouse_up(&mut self, e: &MouseUpEvent) {
        if !self.pressed.contains(&e.button) {
            return;
        }
        let (Some((x, y)), Some(win)) = (self.relative(e.position), self.gdk_window()) else {
            self.pressed.retain(|b| *b != e.button);
            return;
        };
        // The state on a release still holds the released button.
        let state = input::gdk_state(&e.modifiers, &self.pressed);
        self.pressed.retain(|b| *b != e.button);
        gdk_events::send_button(
            &win,
            x,
            y,
            input::button_number(e.button),
            input::PressKind::Single,
            false,
            state,
        );
    }

    /// Takes every move in the window: inside the page it sends motion (with
    /// an enter first); the first move outside sends one leave. While a
    /// button pressed on the page is held, motion keeps going (drags).
    pub fn mouse_move(&mut self, e: &MouseMoveEvent) {
        if !self.visible {
            return;
        }
        let (Some(b), Some(win)) = (self.bounds, self.gdk_window()) else {
            return;
        };
        let state = input::gdk_state(&e.modifiers, &self.pressed);
        match input::local_point(b, e.position) {
            Some((x, y)) => {
                if !self.inside {
                    self.inside = true;
                    gdk_events::send_crossing(&win, x, y, true);
                }
                gdk_events::send_motion(&win, x, y, state);
            }
            None => {
                let Some((x, y)) = self.relative(e.position) else {
                    return;
                };
                if !self.pressed.is_empty() {
                    gdk_events::send_motion(&win, x, y, state);
                } else if self.inside {
                    self.leave(Some((x, y)));
                }
            }
        }
    }

    fn leave(&mut self, at: Option<(f64, f64)>) {
        self.inside = false;
        if let Some(win) = self.gdk_window() {
            let (x, y) = at.unwrap_or((-1., -1.));
            gdk_events::send_crossing(&win, x, y, false);
        }
    }

    pub fn scroll(&mut self, e: &ScrollEvent) {
        if !self.visible {
            return;
        }
        let (Some(b), Some(win)) = (self.bounds, self.gdk_window()) else {
            return;
        };
        let Some((x, y)) = input::local_point(b, e.position) else {
            return;
        };
        let (dx, dy) = input::scroll_steps(&e.delta);
        let state = input::gdk_state(&e.modifiers, &self.pressed);
        gdk_events::send_scroll(&win, x, y, dx, dy, state);
    }
}

impl Drop for OffscreenView {
    fn drop(&mut self) {
        // SAFETY: the offscreen window is a toplevel we own; nothing else
        // holds widget pointers into it, and the handlers connected above
        // only capture reference-counted cells.
        unsafe { self.win.destroy() };
    }
}
