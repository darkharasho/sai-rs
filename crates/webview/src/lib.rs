//! Web content panes: an OS webview (wry) placed over a GPUI element.
//!
//! The webview is a native child of the GPUI window (WebView2 child HWND on
//! Windows, NSView subview on macOS, X11 child window on Linux). Each frame the
//! pane's element bounds are pushed to the webview, so it follows layout.
//!
//! Linux/Wayland can't parent a WebKitGTK view to a foreign Wayland surface, so
//! there the pane falls back to "open in browser" unless the app runs on X11
//! (see [`prefer_x11_for_webviews`]).

mod wayland_env;
#[cfg(target_os = "linux")]
mod offscreen;
pub use wayland_env::prepare_wayland;

#[cfg(target_os = "linux")]
use std::time::Duration;

use gpui::{
    App, Bounds, Context, Entity, IntoElement, MouseButton, ParentElement, Pixels, Render,
    SharedString, Styled, Task, Window, canvas, div, prelude::*, px,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use sai_theme::{FONT_MONO, Theme};
use sai_ui::{InputEvent, TextInput};
use wry::{
    Rect, WebView, WebViewBuilder,
    dpi::{LogicalPosition, LogicalSize},
};

/// What a pane shows.
#[derive(Clone)]
pub enum WebContent {
    Url(String),
    Html(String),
}

/// Platform setup. Call once on the main thread, before opening windows.
///
/// Cheap: the GTK/WebKit runtime on Linux starts only when the first webview
/// actually embeds, so native-Wayland sessions never load it.
pub fn init(_cx: &mut App) {}

/// Start GTK and pump its main context from GPUI's loop. Idempotent.
#[cfg(target_os = "linux")]
fn ensure_platform(cx: &mut App) -> Result<(), String> {
    use std::cell::Cell;
    thread_local!(static STARTED: Cell<bool> = const { Cell::new(false) });
    if STARTED.get() {
        return Ok(());
    }
    gtk::init().map_err(|e| format!("gtk init failed: {e}"))?;
    STARTED.set(true);
    // GPUI owns the event loop; WebKitGTK needs the GLib main context
    // pumped. ~120 Hz keeps page input and painting responsive.
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor()
                .timer(Duration::from_millis(8))
                .await;
            while gtk::events_pending() {
                gtk::main_iteration_do(false);
            }
        }
    })
    .detach();
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn ensure_platform(_cx: &mut App) -> Result<(), String> {
    Ok(())
}

/// Open pane content in the system browser. HTML is written to a temp file.
fn open_externally(content: &WebContent, cx: &mut App) {
    match content {
        WebContent::Url(u) => cx.open_url(u),
        WebContent::Html(h) => {
            let path =
                std::env::temp_dir().join(format!("sai-rs-pane-{}.html", std::process::id()));
            match std::fs::write(&path, h) {
                Ok(()) => cx.open_url(&file_url(&path)),
                Err(e) => eprintln!("sai-webview: write {}: {e}", path.display()),
            }
        }
    }
}

/// Whether web panes can embed in this session (false on native Wayland).
pub fn can_embed() -> bool {
    #[cfg(target_os = "linux")]
    {
        std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_some()
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

/// On Linux, choose X11 (XWayland) for the whole app so webviews can embed.
/// Must run at the very start of `main`, before any threads exist.
///
/// Returns true when it switched the process to X11.
pub fn prefer_x11_for_webviews() -> bool {
    #[cfg(target_os = "linux")]
    {
        let on_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
        let has_x = std::env::var_os("DISPLAY").is_some();
        if on_wayland && has_x {
            // SAFETY: called first thing in main, single-threaded.
            unsafe {
                std::env::remove_var("WAYLAND_DISPLAY");
                std::env::set_var("GDK_BACKEND", "x11");
                // WebKitGTK's DMA-BUF renderer can't allocate GBM buffers for a
                // child of a foreign XWayland window (blank page, "Failed to
                // create GBM buffer"). Fall back to its shared-memory path.
                if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
                    std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
                }
            }
            return true;
        }
    }
    false
}

enum State {
    Pending,
    Live {
        webview: Box<WebView>,
        last: Option<Bounds<Pixels>>,
    },
    Unsupported(SharedString),
}

pub struct WebPane {
    content: WebContent,
    state: State,
    visible: bool,
    /// Address bar (made on first render; it needs a context).
    address: Option<Entity<TextInput>>,
    /// The page's own navigations, from the webview's load handler.
    nav_tx: async_channel::Sender<String>,
    nav_rx: async_channel::Receiver<String>,
    _nav: Option<Task<()>>,
    _subs: Vec<gpui::Subscription>,
}

impl WebPane {
    pub fn new(content: WebContent) -> Self {
        let (nav_tx, nav_rx) = async_channel::unbounded();
        Self {
            content,
            state: State::Pending,
            visible: true,
            address: None,
            nav_tx,
            nav_rx,
            _nav: None,
            _subs: Vec::new(),
        }
    }

    /// The address bar text for the current content.
    fn shown_url(&self) -> String {
        match &self.content {
            WebContent::Url(u) => u.clone(),
            WebContent::Html(_) => String::new(),
        }
    }

    /// Go to what the user typed: a URL, a bare host, or a search.
    pub fn navigate(&mut self, input: &str, cx: &mut Context<Self>) {
        let Some(url) = normalize_url(input) else {
            return;
        };
        self.content = WebContent::Url(url.clone());
        if let State::Live { webview, .. } = &self.state {
            let _ = webview.load_url(&url);
        }
        cx.notify();
    }

    fn script(&self, js: &str) {
        if let State::Live { webview, .. } = &self.state {
            let _ = webview.evaluate_script(js);
        }
    }

    fn reload(&self) {
        if let State::Live { webview, .. } = &self.state {
            let _ = webview.reload();
        }
    }

    /// Make the address bar and the navigation listener once.
    fn ensure_chrome(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.address.is_none() {
            let url = self.shown_url();
            let input = cx.new(|cx| {
                let mut i = TextInput::new("Search or enter address", cx);
                i.set_text(url, cx);
                i
            });
            self._subs.push(cx.subscribe_in(
                &input,
                window,
                |this, input, ev: &InputEvent, window, cx| {
                    if let InputEvent::Submit = ev {
                        let text = input.read(cx).text().to_string();
                        this.navigate(&text, cx);
                        // Hand focus back so keys reach the page.
                        window.blur(cx);
                    }
                },
            ));
            self.address = Some(input);
        }
        if self._nav.is_none() {
            let rx = self.nav_rx.clone();
            self._nav = Some(cx.spawn(async move |this, cx| {
                while let Ok(url) = rx.recv().await {
                    let alive = this.update(cx, |this, cx| {
                        if url.starts_with("about:") || url.starts_with("data:") {
                            return;
                        }
                        this.content = WebContent::Url(url.clone());
                        if let Some(a) = &this.address {
                            a.update(cx, |a, cx| a.set_text(url, cx));
                        }
                        cx.notify();
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            }));
        }
    }

    /// Native webviews draw above the app, so hide them when their tab isn't
    /// showing or an overlay (palette, dialog) covers them.
    pub fn set_visible(&mut self, visible: bool) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        if let State::Live { webview, last } = &mut self.state {
            let _ = webview.set_visible(visible);
            if visible {
                *last = None; // Re-apply bounds on the next paint.
            }
        }
    }

    pub fn is_live(&self) -> bool {
        matches!(self.state, State::Live { .. })
    }

    /// Called from paint with the element's bounds in window coordinates.
    fn sync(&mut self, bounds: Bounds<Pixels>, window: &Window, cx: &mut App) {
        match &mut self.state {
            State::Pending => {
                self.state = Self::create(&self.content, bounds, self.nav_tx.clone(), window, cx);
                match &self.state {
                    State::Live { .. } => eprintln!("sai-webview: live at {bounds:?}"),
                    State::Unsupported(m) => eprintln!("sai-webview: unsupported: {m}"),
                    State::Pending => {}
                }
            }
            State::Live { webview, last } => {
                if *last != Some(bounds) {
                    if let Err(e) = webview.set_bounds(rect(bounds)) {
                        eprintln!("sai-webview: set_bounds: {e}");
                    }
                    *last = Some(bounds);
                }
            }
            State::Unsupported(_) => {}
        }
    }

    fn create(
        content: &WebContent,
        bounds: Bounds<Pixels>,
        nav: async_channel::Sender<String>,
        window: &Window,
        cx: &mut App,
    ) -> State {
        let raw = match HasWindowHandle::window_handle(window).map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Wayland(_)) => {
                return State::Unsupported(
                    "Native Wayland can't embed web panes, so this one opens in your browser. \
                     To embed instead, set webview.backend = \"x11\" in settings (or run with SAI_RS_X11=1)."
                        .into(),
                );
            }
            Err(e) => return State::Unsupported(format!("no window handle: {e}").into()),
            Ok(raw) => raw,
        };
        if let Err(e) = ensure_platform(cx) {
            return State::Unsupported(e.into());
        }
        let builder = WebViewBuilder::new()
            .with_bounds(rect(bounds))
            .with_on_page_load_handler(move |event, url| {
                if let wry::PageLoadEvent::Started = event {
                    let _ = nav.try_send(url);
                }
            });
        let builder = match content {
            WebContent::Url(u) => builder.with_url(u),
            WebContent::Html(h) => builder.with_html(h),
        };
        match builder.build_as_child(&ParentHandle(raw)) {
            Ok(webview) => State::Live {
                webview: Box::new(webview),
                last: Some(bounds),
            },
            Err(e) => State::Unsupported(format!("webview failed: {e}").into()),
        }
    }
}

/// The GPUI window's handle as wry wants it. GPUI's X11 backend reports an XCB
/// handle, but wry's WebKitGTK backend only accepts Xlib; both name the same X
/// window id, so translate. Other kinds pass through unchanged.
struct ParentHandle(RawWindowHandle);

impl HasWindowHandle for ParentHandle {
    fn window_handle(
        &self,
    ) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
        let raw = match self.0 {
            RawWindowHandle::Xcb(h) => RawWindowHandle::Xlib(
                raw_window_handle::XlibWindowHandle::new(h.window.get() as std::ffi::c_ulong),
            ),
            other => other,
        };
        // SAFETY: the handle comes from the live GPUI window that owns this
        // pane; the webview is dropped with the pane, before the window.
        Ok(unsafe { raw_window_handle::WindowHandle::borrow_raw(raw) })
    }
}

/// Turn address-bar input into a URL: full URLs pass through, bare hosts
/// get https://, anything else becomes a search.
pub fn normalize_url(input: &str) -> Option<String> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    if s.contains("://") || s.starts_with("about:") || s.starts_with("data:") {
        return Some(s.to_string());
    }
    let host = s.split('/').next().unwrap_or("");
    let looks_like_host = !s.contains(' ')
        && (host.contains('.')
            || host.starts_with("localhost")
            || host.parse::<std::net::IpAddr>().is_ok()
            || host.split(':').next().is_some_and(|h| h == "localhost"));
    if looks_like_host {
        let scheme = if host.starts_with("localhost") || host.starts_with("127.") {
            "http"
        } else {
            "https"
        };
        return Some(format!("{scheme}://{s}"));
    }
    let q: String = s
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            b' ' => "+".to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    Some(format!("https://duckduckgo.com/?q={q}"))
}

fn file_url(path: &std::path::Path) -> String {
    let p = path.to_string_lossy().replace('\\', "/");
    format!("file:///{}", p.trim_start_matches('/'))
}

fn rect(b: Bounds<Pixels>) -> Rect {
    Rect {
        position: LogicalPosition::new(f32::from(b.origin.x) as f64, f32::from(b.origin.y) as f64)
            .into(),
        size: LogicalSize::new(
            f32::from(b.size.width).max(1.) as f64,
            f32::from(b.size.height).max(1.) as f64,
        )
        .into(),
    }
}

impl Render for WebPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_chrome(window, cx);
        let t = *cx.global::<Theme>();
        let this = cx.entity();
        let address = self.address.clone();
        let tool = |id: &'static str, glyph: &'static str| {
            div()
                .id(id)
                .w(px(24.))
                .h(px(22.))
                .flex()
                .items_center()
                .justify_center()
                .text_color(t.muted)
                .cursor_pointer()
                .hover(|d| d.bg(t.highlight).text_color(t.fg))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(glyph)
        };
        let bar = div()
            .flex_none()
            .h(px(30.))
            .px(px(6.))
            .flex()
            .items_center()
            .gap(px(2.))
            .bg(t.surface)
            .border_b_1()
            .border_color(t.line)
            .font_family(FONT_MONO)
            .text_size(px(12.))
            .child(
                tool("web-back", "‹")
                    .on_click(cx.listener(|this, _, _, _| this.script("history.back()"))),
            )
            .child(
                tool("web-fwd", "›")
                    .on_click(cx.listener(|this, _, _, _| this.script("history.forward()"))),
            )
            .child(tool("web-reload", "↻").on_click(cx.listener(|this, _, _, _| this.reload())))
            .child(
                div()
                    .flex_1()
                    .mx(px(6.))
                    .h(px(22.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .border_1()
                    .border_color(t.line)
                    .bg(t.bg)
                    .text_color(t.fg)
                    .children(address),
            )
            .child({
                let content = self.content.clone();
                tool("web-external", "↗").on_click(move |_, _, cx| open_externally(&content, cx))
            });
        let fallback = match &self.state {
            State::Unsupported(msg) => Some(msg.clone()),
            _ => None,
        };
        let content = self.content.clone();
        let page = div()
            .flex_1()
            .min_h(px(0.))
            .relative()
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, cx| {
                        this.update(cx, |pane, cx| pane.sync(bounds, window, cx));
                    },
                )
                .size_full(),
            )
            .children(fallback.map(|msg| {
                div()
                    .absolute()
                    .inset_0()
                    .p(px(22.))
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .font_family(FONT_MONO)
                    .text_size(px(12.))
                    .text_color(t.muted)
                    .child(msg)
                    .child(
                        div()
                            .id("open-in-browser")
                            .px(px(10.))
                            .py(px(4.))
                            .border_1()
                            .border_color(t.line_strong)
                            .text_color(t.fg)
                            .cursor_pointer()
                            .hover(|s| s.bg(t.highlight))
                            .on_click(move |_, _, cx| open_externally(&content, cx))
                            .child("OPEN IN BROWSER"),
                    )
            }));
        div().size_full().flex().flex_col().child(bar).child(page)
    }
}

#[cfg(test)]
mod tests {
    use super::normalize_url;

    #[test]
    fn addresses() {
        assert_eq!(
            normalize_url("https://zed.dev/x").as_deref(),
            Some("https://zed.dev/x")
        );
        assert_eq!(
            normalize_url("delta.dev/docs").as_deref(),
            Some("https://delta.dev/docs")
        );
        assert_eq!(
            normalize_url("localhost:3000").as_deref(),
            Some("http://localhost:3000")
        );
        assert_eq!(
            normalize_url("rust gpui").as_deref(),
            Some("https://duckduckgo.com/?q=rust+gpui")
        );
        assert_eq!(normalize_url("  "), None);
    }
}
