//! Web content panes: an OS webview placed over, or drawn into, a GPUI element.
//!
//! On Windows, macOS and Linux/X11 the webview (wry) is a native child of the
//! GPUI window (WebView2 child HWND, NSView subview, X11 child window). Each
//! frame the pane's element bounds are pushed to the webview, so it follows
//! layout.
//!
//! Native Wayland can't parent a WebKitGTK view to a foreign Wayland surface,
//! so there the page renders into a `gtk::OffscreenWindow` instead: frames
//! are copied into GPUI images and painted like any element, and GPUI mouse,
//! keyboard and focus are forwarded as synthesized GDK events (see
//! `offscreen`). A focused offscreen page has the [`CONTEXT`] key context;
//! the app keeps [`app_kept_shortcuts`] and binds `NoAction` there for
//! [`page_shortcut_blocks`]. Running the app on X11 (see
//! [`prefer_x11_for_webviews`]) still uses the child path, where the native
//! view takes keys itself.

mod offscreen;
mod wayland_env;
pub use offscreen::keys::{CONTEXT, app_kept_shortcuts, page_shortcut_blocks};
pub use wayland_env::{env_changes, prepare_wayland};

#[cfg(target_os = "linux")]
use std::time::Duration;

#[cfg(target_os = "linux")]
use gpui::{
    AnyElement, Corners, CursorStyle, DispatchPhase, ElementInputHandler, KeyDownEvent, KeyUpEvent,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PromptLevel, ScrollEvent, ScrollHandle, anchored,
    deferred,
};
use gpui::{
    App, Bounds, Context, Entity, EntityInputHandler, FocusHandle, IntoElement, MouseButton,
    ParentElement, Pixels, Render, SharedString, Styled, Task, UTF16Selection, Window, canvas, div,
    prelude::*, px,
};
#[cfg(target_os = "linux")]
use offscreen::{OffscreenView, PageEvent};
#[cfg(target_os = "linux")]
pub use offscreen::{frame::snap_to_device, gtk_scale};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use sai_theme::{FONT_MONO, Theme};
use sai_ui::{Icon, icon};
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

/// What a pane asks of the app.
#[derive(Clone, Debug, PartialEq)]
pub enum WebPaneEvent {
    /// The page opened a window (`window.open`, a `target=_blank` link): open
    /// this URL in a new tab.
    OpenUrl(String),
}

impl gpui::EventEmitter<WebPaneEvent> for WebPane {}

/// Where an offscreen page sends its requests (see `PageEvent`).
#[cfg(target_os = "linux")]
type PageEvents = async_channel::Sender<PageEvent>;
#[cfg(not(target_os = "linux"))]
type PageEvents = ();

/// A stand-in for the platform clipboard, for tests that can't reach it
/// (headless weston gives synthesized input no serial, so GPUI can't own
/// the Wayland selection). While set as a global, offscreen pages copy to
/// and paste from it instead.
#[cfg(all(debug_assertions, target_os = "linux"))]
#[derive(Default)]
pub struct TestClipboard(pub Option<String>);

#[cfg(all(debug_assertions, target_os = "linux"))]
impl gpui::Global for TestClipboard {}

/// Put text copied in an offscreen page on the app's clipboard.
#[cfg(target_os = "linux")]
fn clipboard_write(text: String, cx: &mut App) {
    #[cfg(debug_assertions)]
    if cx.has_global::<TestClipboard>() {
        cx.global_mut::<TestClipboard>().0 = Some(text);
        return;
    }
    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
}

/// The app's clipboard text, for a paste into an offscreen page.
#[cfg(target_os = "linux")]
fn clipboard_read(cx: &mut App) -> Option<String> {
    #[cfg(debug_assertions)]
    if cx.has_global::<TestClipboard>() {
        return cx.global::<TestClipboard>().0.clone();
    }
    cx.read_from_clipboard()?.text()
}

/// Platform setup. Call once on the main thread, before opening windows.
///
/// Cheap: the GTK/WebKit runtime on Linux starts only when the first webview
/// actually embeds, so native-Wayland sessions never load it.
pub fn init(_cx: &mut App) {}

#[cfg(target_os = "linux")]
thread_local! {
    /// Panes with a live (native or offscreen) page; the GLib pump runs
    /// while there are any.
    static LIVE_PANES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Whether the GLib pump task is running.
    static PUMPING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Start GTK and pump its main context from GPUI's loop. Idempotent; also
/// restarts the pump after it stopped for lack of panes.
#[cfg(target_os = "linux")]
fn ensure_platform(cx: &mut App) -> Result<(), String> {
    use std::cell::Cell;
    thread_local!(static STARTED: Cell<bool> = const { Cell::new(false) });
    if !STARTED.get() {
        gtk::init().map_err(|e| format!("gtk init failed: {e}"))?;
        STARTED.set(true);
    }
    if PUMPING.get() {
        return Ok(());
    }
    PUMPING.set(true);
    // GPUI owns the event loop; WebKitGTK needs the GLib main context
    // pumped. ~120 Hz keeps page input and painting responsive. With no
    // panes left it keeps going a couple of seconds (WebKit tears its
    // processes down through the main loop), then stops waking the app.
    cx.spawn(async move |cx| {
        const LINGER: u32 = 250; // ticks of 8 ms
        let mut idle = 0;
        loop {
            cx.background_executor()
                .timer(Duration::from_millis(8))
                .await;
            while gtk::events_pending() {
                gtk::main_iteration_do(false);
            }
            if LIVE_PANES.get() > 0 {
                idle = 0;
            } else {
                idle += 1;
                if idle >= LINGER {
                    break;
                }
            }
        }
        PUMPING.set(false);
    })
    .detach();
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn ensure_platform(_cx: &mut App) -> Result<(), String> {
    Ok(())
}

/// Open `url` with the user's browser (or whatever app handles it), like
/// `cx.open_url`, except that on Linux a program it starts doesn't inherit
/// what sai-rs changed in its own environment for WebKit (a browser it
/// cold-starts would otherwise render at sai-rs's `GDK_SCALE`). That path
/// runs `xdg-open` itself, so it has no Wayland activation token; it's only
/// taken when sai-rs did change something.
pub fn open_url(url: &str, cx: &mut App) {
    #[cfg(target_os = "linux")]
    if !sai_host::flatpak() && !sai_host::child_env().is_empty() {
        use std::process::{Command, Stdio};
        let mut cmd = Command::new("xdg-open");
        cmd.arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        sai_host::restore_env(&mut cmd, sai_host::child_env());
        if let Ok(mut child) = cmd.spawn() {
            // Reap it without blocking the UI.
            std::thread::spawn(move || child.wait());
            return;
        }
    }
    cx.open_url(url);
}

/// Open pane content in the system browser. HTML is written to a temp file.
fn open_externally(content: &WebContent, cx: &mut App) {
    match content {
        WebContent::Url(u) => open_url(u, cx),
        WebContent::Html(h) => {
            let path =
                std::env::temp_dir().join(format!("sai-rs-pane-{}.html", std::process::id()));
            match std::fs::write(&path, h) {
                Ok(()) => open_url(&file_url(&path), cx),
                Err(e) => eprintln!("sai-webview: write {}: {e}", path.display()),
            }
        }
    }
}

/// Whether web panes can embed in this session: on Linux, an X11 or native
/// Wayland display (Wayland renders the page offscreen).
pub fn can_embed() -> bool {
    #[cfg(target_os = "linux")]
    {
        std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some()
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
            // SAFETY: called first thing in main, single-threaded. Recorded
            // so programs sai-rs starts stay on Wayland (`env_changes`).
            unsafe {
                wayland_env::remove_own("WAYLAND_DISPLAY");
                wayland_env::set_own("GDK_BACKEND", "x11");
                // WebKitGTK's DMA-BUF renderer can't allocate GBM buffers for a
                // child of a foreign XWayland window (blank page, "Failed to
                // create GBM buffer"). Fall back to its shared-memory path.
                if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
                    wayland_env::set_own("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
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
    /// Native Wayland: the page renders offscreen and is drawn as an image.
    #[cfg(target_os = "linux")]
    Offscreen {
        view: Box<OffscreenView>,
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
    /// The page area in window coordinates, as of the last paint.
    bounds: Option<Bounds<Pixels>>,
    /// Keyboard focus for the page (offscreen pages take keys through GPUI;
    /// made on first render, with the address bar).
    focus: Option<FocusHandle>,
    /// Copies offscreen frames (Offscreen only).
    #[cfg(target_os = "linux")]
    _pump: Option<Task<()>>,
    /// Wakes the frame pump when a hidden pane is shown again.
    #[cfg(target_os = "linux")]
    shown_tx: async_channel::Sender<()>,
    #[cfg(target_os = "linux")]
    shown_rx: async_channel::Receiver<()>,
    /// The cursor the last render asked for (Offscreen only).
    #[cfg(target_os = "linux")]
    drawn_cursor: CursorStyle,
    /// New windows and JS dialogs from the offscreen page.
    #[cfg(target_os = "linux")]
    events_tx: async_channel::Sender<PageEvent>,
    #[cfg(target_os = "linux")]
    events_rx: async_channel::Receiver<PageEvent>,
    #[cfg(target_os = "linux")]
    _events: Option<Task<()>>,
    /// Scrolls a long option menu to the highlighted item.
    #[cfg(target_os = "linux")]
    menu_scroll: ScrollHandle,
}

impl WebPane {
    pub fn new(content: WebContent) -> Self {
        let (nav_tx, nav_rx) = async_channel::unbounded();
        #[cfg(target_os = "linux")]
        let (events_tx, events_rx) = async_channel::unbounded();
        #[cfg(target_os = "linux")]
        let (shown_tx, shown_rx) = async_channel::bounded(1);
        Self {
            content,
            state: State::Pending,
            visible: true,
            address: None,
            nav_tx,
            nav_rx,
            _nav: None,
            _subs: Vec::new(),
            bounds: None,
            focus: None,
            #[cfg(target_os = "linux")]
            _pump: None,
            #[cfg(target_os = "linux")]
            shown_tx,
            #[cfg(target_os = "linux")]
            shown_rx,
            #[cfg(target_os = "linux")]
            drawn_cursor: CursorStyle::Arrow,
            #[cfg(target_os = "linux")]
            events_tx,
            #[cfg(target_os = "linux")]
            events_rx,
            #[cfg(target_os = "linux")]
            _events: None,
            #[cfg(target_os = "linux")]
            menu_scroll: ScrollHandle::new(),
        }
    }

    /// Whether the page's `<select>` menu is open (offscreen only).
    pub fn page_menu_open(&self) -> bool {
        match &self.state {
            #[cfg(target_os = "linux")]
            State::Offscreen { view } => view.menu_open(),
            _ => false,
        }
    }

    /// The channel offscreen pages send `PageEvent`s on.
    fn page_events(&self) -> PageEvents {
        #[cfg(target_os = "linux")]
        {
            self.events_tx.clone()
        }
    }

    /// The page area in window coordinates, once it has been laid out.
    pub fn page_bounds(&self) -> Option<Bounds<Pixels>> {
        self.bounds
    }

    /// The page's title (offscreen pages only; None elsewhere).
    pub fn page_title(&self) -> Option<String> {
        match &self.state {
            #[cfg(target_os = "linux")]
            State::Offscreen { view } => view.title(),
            _ => None,
        }
    }

    /// Run `js` in the page, ignoring the result.
    pub fn page_eval(&self, js: &str) {
        self.script(js);
    }

    /// Where the offscreen page is drawn, in window coordinates: the page
    /// area snapped to device pixels (offscreen only).
    pub fn page_paint_bounds(&self) -> Option<Bounds<Pixels>> {
        match &self.state {
            #[cfg(target_os = "linux")]
            State::Offscreen { view } => view.paint_bounds(),
            _ => None,
        }
    }

    /// Whether the page's JS alert or confirm is waiting for an answer
    /// (offscreen only).
    pub fn dialog_pending(&self) -> bool {
        match &self.state {
            #[cfg(target_os = "linux")]
            State::Offscreen { view } => view.dialog_pending(),
            _ => false,
        }
    }

    /// How many frames the offscreen page has copied (offscreen only).
    pub fn page_frames_copied(&self) -> Option<u64> {
        match &self.state {
            #[cfg(target_os = "linux")]
            State::Offscreen { view } => Some(view.frames_copied()),
            _ => None,
        }
    }

    /// The last offscreen frame's size in device pixels (offscreen only).
    pub fn page_frame_size(&self) -> Option<(u32, u32)> {
        match &self.state {
            #[cfg(target_os = "linux")]
            State::Offscreen { view } => view.frame().map(|f| {
                let s = f.size(0);
                (s.width.0 as u32, s.height.0 as u32)
            }),
            _ => None,
        }
    }

    /// Whether the page has keyboard focus.
    pub fn page_focused(&self, window: &Window) -> bool {
        self.focus.as_ref().is_some_and(|f| f.is_focused(window))
    }

    /// The cursor the offscreen page asks for (offscreen only).
    pub fn page_cursor(&self) -> Option<gpui::CursorStyle> {
        match &self.state {
            #[cfg(target_os = "linux")]
            State::Offscreen { view } => Some(view.cursor()),
            _ => None,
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
        match &self.state {
            State::Live { webview, .. } => {
                let _ = webview.load_url(&url);
            }
            #[cfg(target_os = "linux")]
            State::Offscreen { view } => view.load_url(&url),
            _ => {}
        }
        cx.notify();
    }

    fn script(&self, js: &str) {
        match &self.state {
            State::Live { webview, .. } => {
                let _ = webview.evaluate_script(js);
            }
            #[cfg(target_os = "linux")]
            State::Offscreen { view } => view.eval(js),
            _ => {}
        }
    }

    fn reload(&self) {
        match &self.state {
            State::Live { webview, .. } => {
                let _ = webview.reload();
            }
            #[cfg(target_os = "linux")]
            State::Offscreen { view } => view.reload(),
            _ => {}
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
                        if !this.focus_page(window, cx) {
                            window.blur(cx);
                        }
                    }
                },
            ));
            self.address = Some(input);
        }
        if self.focus.is_none() {
            let focus = cx.focus_handle();
            #[cfg(target_os = "linux")]
            self._subs.push(cx.on_blur(&focus, window, |pane, _, _| {
                if let State::Offscreen { view } = &mut pane.state {
                    view.focus(false);
                }
            }));
            self.focus = Some(focus);
        }
        #[cfg(target_os = "linux")]
        if self._events.is_none() {
            let rx = self.events_rx.clone();
            self._events = Some(cx.spawn_in(window, async move |this, cx| {
                while let Ok(ev) = rx.recv().await {
                    match ev {
                        PageEvent::OpenUrl(url) => {
                            if this
                                .update(cx, |_, cx| cx.emit(WebPaneEvent::OpenUrl(url)))
                                .is_err()
                            {
                                break;
                            }
                        }
                        PageEvent::Copied(text) => {
                            if this.update(cx, |_, cx| clipboard_write(text, cx)).is_err() {
                                break;
                            }
                        }
                        PageEvent::Paste => {
                            let pasted = this.update(cx, |pane, cx| {
                                if let (Some(text), State::Offscreen { view }) =
                                    (clipboard_read(cx), &pane.state)
                                {
                                    view.paste(&text);
                                }
                            });
                            if pasted.is_err() {
                                break;
                            }
                        }
                        // The page is blocked until it's answered. If the
                        // pane goes first, its view closes the dialog and
                        // this answer does nothing.
                        PageEvent::Dialog(dialog) => {
                            let answer = this.update_in(cx, |_, window, cx| {
                                let answers: &[&str] = if dialog.is_confirm() {
                                    &["OK", "Cancel"]
                                } else {
                                    &["OK"]
                                };
                                window.prompt(
                                    PromptLevel::Info,
                                    &dialog.message(),
                                    None,
                                    answers,
                                    cx,
                                )
                            });
                            let Ok(answer) = answer else { break };
                            dialog.answer(answer.await == Ok(0));
                        }
                    }
                }
            }));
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

    /// Give an offscreen page keyboard focus. False when there's no
    /// offscreen page (native views take focus themselves).
    pub fn focus_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        #[cfg(target_os = "linux")]
        if let (State::Offscreen { view }, Some(focus)) = (&mut self.state, &self.focus) {
            window.focus(focus, cx);
            view.focus(true);
            return true;
        }
        let _ = (window, cx);
        false
    }

    /// Native webviews draw above the app, so hide them when their tab isn't
    /// showing or an overlay (palette, dialog) covers them.
    pub fn set_visible(&mut self, visible: bool) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        #[cfg(target_os = "linux")]
        if visible {
            let _ = self.shown_tx.try_send(());
        }
        match &mut self.state {
            State::Live { webview, last } => {
                let _ = webview.set_visible(visible);
                if visible {
                    *last = None; // Re-apply bounds on the next paint.
                }
            }
            #[cfg(target_os = "linux")]
            State::Offscreen { view } => view.set_visible(visible),
            _ => {}
        }
    }

    pub fn is_live(&self) -> bool {
        match self.state {
            State::Live { .. } => true,
            #[cfg(target_os = "linux")]
            State::Offscreen { .. } => true,
            _ => false,
        }
    }

    /// Called from paint with the element's bounds in window coordinates.
    fn sync(&mut self, bounds: Bounds<Pixels>, window: &Window, cx: &mut Context<Self>) {
        self.bounds = Some(bounds);
        match &mut self.state {
            State::Pending => {
                let events = self.page_events();
                self.state = Self::create(
                    &self.content,
                    bounds,
                    self.nav_tx.clone(),
                    events,
                    window,
                    cx,
                );
                #[cfg(target_os = "linux")]
                if self.is_live() {
                    LIVE_PANES.set(LIVE_PANES.get() + 1);
                }
                match &mut self.state {
                    State::Live { .. } => eprintln!("sai-webview: live at {bounds:?}"),
                    #[cfg(target_os = "linux")]
                    State::Offscreen { view } => {
                        eprintln!(
                            "sai-webview: offscreen at {bounds:?} (scale {})",
                            gtk_scale()
                        );
                        view.set_bounds(bounds, window.scale_factor());
                        view.set_visible(self.visible);
                        self.start_pump(cx);
                    }
                    State::Unsupported(m) => eprintln!("sai-webview: unsupported: {m}"),
                    State::Pending => {}
                }
            }
            #[cfg(target_os = "linux")]
            State::Offscreen { view } => view.set_bounds(bounds, window.scale_factor()),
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
        events: PageEvents,
        window: &Window,
        cx: &mut App,
    ) -> State {
        let raw = match HasWindowHandle::window_handle(window).map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Wayland(_)) => {
                return Self::create_offscreen(content, nav, events, cx);
            }
            Err(e) => return State::Unsupported(format!("no window handle: {e}").into()),
            Ok(raw) => raw,
        };
        if let Err(e) = ensure_platform(cx) {
            return State::Unsupported(e.into());
        }
        let built = with_builder(|builder| {
            let builder =
                builder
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
            builder.build_as_child(&ParentHandle(raw))
        });
        match built {
            Ok(webview) => State::Live {
                webview: Box::new(webview),
                last: Some(bounds),
            },
            Err(e) => State::Unsupported(format!("webview failed: {e}").into()),
        }
    }

    /// Native Wayland: render the page offscreen. Any failure falls back to
    /// "open in browser" with the reason.
    fn create_offscreen(
        content: &WebContent,
        nav: async_channel::Sender<String>,
        events: PageEvents,
        cx: &mut App,
    ) -> State {
        let unsupported = |e: String| {
            State::Unsupported(
                format!(
                    "This web pane couldn't render on native Wayland, so it opens in your browser. \
                     To embed instead, set webview.backend = \"x11\" in settings (or run with SAI_RS_X11=1). \
                     ({e})"
                )
                .into(),
            )
        };
        #[cfg(target_os = "linux")]
        {
            if let Err(e) = ensure_platform(cx) {
                return unsupported(e);
            }
            match OffscreenView::new(content, nav, events) {
                Ok(view) => State::Offscreen {
                    view: Box::new(view),
                },
                Err(e) => unsupported(e),
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (content, nav, events, cx);
            unsupported("no offscreen renderer on this platform".into())
        }
    }

    /// Copy offscreen frames every 8 ms (GTK itself is pumped by
    /// `ensure_platform`) and repaint when there's a new one or the page
    /// wants a different cursor. Ends when the pane is gone.
    #[cfg(target_os = "linux")]
    fn start_pump(&mut self, cx: &mut Context<Self>) {
        if self._pump.is_some() {
            return;
        }
        let shown = self.shown_rx.clone();
        self._pump = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(8))
                    .await;
                // Hidden: sleep until `set_visible(true)` instead of ticking.
                match this.update(cx, |pane, _| pane.visible) {
                    Ok(true) => {}
                    Ok(false) => {
                        if shown.recv().await.is_err() {
                            break;
                        }
                        continue;
                    }
                    Err(_) => break,
                }
                let alive = this.update(cx, |pane, cx| {
                    let State::Offscreen { view } = &mut pane.state else {
                        return;
                    };
                    view.tick(); // Keys held after a click.
                    if view.take_menu_changed() {
                        if let Some((_, hl)) = view.menu() {
                            pane.menu_scroll.scroll_to_item(hl);
                        }
                        cx.notify();
                    }
                    let old = view.frame();
                    if view.pump() {
                        // Free the replaced frame's atlas texture (GPUI defers
                        // this while it's still on screen).
                        if let Some(old) = old {
                            cx.drop_image(old, None);
                        }
                        cx.notify();
                    } else if pane.visible && view.cursor() != pane.drawn_cursor {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        }));
    }

    /// Paint the offscreen page and route window-wide pointer events to it.
    /// Moves and releases are taken window-wide (not just over the page) so
    /// the page sees the pointer leave and drags that end outside it.
    #[cfg(target_os = "linux")]
    fn paint_offscreen(
        this: &Entity<Self>,
        bounds: Bounds<Pixels>,
        hitbox: &gpui::Hitbox,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some((frame, paint, cursor)) = this.update(cx, |pane, _| match &pane.state {
            State::Offscreen { view } => {
                pane.drawn_cursor = view.cursor();
                Some((view.frame(), view.paint_bounds(), pane.drawn_cursor))
            }
            _ => None,
        }) else {
            return;
        };
        window.set_cursor_style(cursor, hitbox);
        // Committed IME/compose text for the focused page.
        if let Some(focus) = this.read(cx).focus.clone() {
            window.handle_input(&focus, ElementInputHandler::new(bounds, this.clone()), cx);
        }
        // Into the device-pixel-snapped rect the frame was sized for, so
        // each frame pixel covers one device pixel.
        if let Some(frame) = frame {
            let at = paint.unwrap_or(bounds);
            let _ = window.paint_image(at, at, Corners::default(), frame, 0, false);
        }
        let pane = this.downgrade();
        window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
            if phase == DispatchPhase::Bubble {
                let _ = pane.update(cx, |pane, _| {
                    if let State::Offscreen { view } = &mut pane.state {
                        view.mouse_move(e);
                    }
                });
            }
        });
        let pane = this.downgrade();
        window.on_mouse_event(move |e: &MouseUpEvent, phase, _, cx| {
            if phase == DispatchPhase::Bubble {
                let _ = pane.update(cx, |pane, _| {
                    if let State::Offscreen { view } = &mut pane.state {
                        view.mouse_up(e);
                    }
                });
            }
        });
    }
}

/// A builder for a native webview. On Windows it carries a shared context
/// whose data lives in `<local data dir>/sai-rs/webview`: without one,
/// WebView2 keeps cookies and cache next to the exe (`sai-rs.exe.WebView2`),
/// which fails under Program Files. Every pane shares the one context, as
/// WebView2 requires for one data directory.
fn with_builder<R>(f: impl FnOnce(WebViewBuilder<'_>) -> R) -> R {
    #[cfg(windows)]
    {
        thread_local! {
            static CONTEXT: std::cell::RefCell<wry::WebContext> = std::cell::RefCell::new(
                wry::WebContext::new(Some(sai_settings::data_local_dir().join("webview"))),
            );
        }
        CONTEXT.with_borrow_mut(|ctx| f(WebViewBuilder::new_with_web_context(ctx)))
    }
    #[cfg(not(windows))]
    f(WebViewBuilder::new())
}

#[cfg(target_os = "linux")]
impl Drop for WebPane {
    fn drop(&mut self) {
        if self.is_live() {
            LIVE_PANES.set(LIVE_PANES.get().saturating_sub(1));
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

/// True when the window sits on a higher scale than GTK was started with, so
/// the offscreen page renders soft until sai-rs restarts.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn needs_restart_for_scale(window_scale: f32, gtk_scale: i32) -> bool {
    window_scale > gtk_scale as f32 + 0.01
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
        let tool = |id: &'static str, i: Icon| {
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
                .child(icon(&t, i))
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
                tool("web-back", Icon::ChevronLeft)
                    .on_click(cx.listener(|this, _, _, _| this.script("history.back()"))),
            )
            .child(
                tool("web-fwd", Icon::ChevronRight)
                    .on_click(cx.listener(|this, _, _, _| this.script("history.forward()"))),
            )
            .child(
                tool("web-reload", Icon::Reload)
                    .on_click(cx.listener(|this, _, _, _| this.reload())),
            )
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
                tool("web-external", Icon::External)
                    .on_click(move |_, _, cx| open_externally(&content, cx))
            });
        let fallback = match &self.state {
            State::Unsupported(msg) => Some(msg.clone()),
            _ => None,
        };
        let content = self.content.clone();
        #[cfg(target_os = "linux")]
        let offscreen = matches!(self.state, State::Offscreen { .. });
        #[cfg(target_os = "linux")]
        let scale_hint = offscreen && needs_restart_for_scale(window.scale_factor(), gtk_scale());
        #[cfg(not(target_os = "linux"))]
        let scale_hint = false;
        let page = div()
            .flex_1()
            .min_h(px(0.))
            .relative()
            .child(
                canvas(
                    |bounds, window, _| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
                    move |bounds, _hitbox, window, cx| {
                        this.update(cx, |pane, cx| pane.sync(bounds, window, cx));
                        #[cfg(target_os = "linux")]
                        Self::paint_offscreen(&this, bounds, &_hitbox, window, cx);
                    },
                )
                .size_full(),
            )
            .children(scale_hint.then(|| {
                div()
                    .absolute()
                    .right(px(8.))
                    .bottom(px(6.))
                    .font_family(FONT_MONO)
                    .text_size(px(10.))
                    .text_color(t.muted)
                    .child("RESTART FOR SHARP RENDERING")
            }))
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
        #[cfg(target_os = "linux")]
        let page = match (offscreen, self.focus.clone()) {
            (true, Some(focus)) => page
                .key_context(CONTEXT)
                .track_focus(&focus)
                .on_key_down(cx.listener(|pane, e: &KeyDownEvent, _, cx| {
                    // App shortcuts it keeps run as actions (GPUI dispatches
                    // bindings before key listeners); `NoAction` bindings in
                    // CONTEXT keep page shortcuts from matching Workspace ones.
                    if offscreen::keys::app_keeps(&e.keystroke) {
                        return;
                    }
                    if let State::Offscreen { view } = &mut pane.state {
                        view.key_down(e);
                        // Also stops GPUI's platform text input, so a typed
                        // char doesn't come back through replace_text_in_range.
                        cx.stop_propagation();
                    }
                }))
                .on_key_up(cx.listener(|pane, e: &KeyUpEvent, _, _| {
                    if let State::Offscreen { view } = &mut pane.state {
                        view.key_up(e);
                    }
                })),
            _ => page,
        };
        #[cfg(target_os = "linux")]
        let page = page.when(offscreen, |page| {
            page.on_any_mouse_down(cx.listener(|pane, e: &MouseDownEvent, window, cx| {
                // A click on the page while a menu is open only closes it.
                if let State::Offscreen { view } = &mut pane.state
                    && view.menu_open()
                {
                    view.close_menu();
                    cx.notify();
                    return;
                }
                // Focus first, so the page is focused when the click lands.
                pane.focus_page(window, cx);
                if let State::Offscreen { view } = &mut pane.state {
                    view.mouse_down(e);
                }
            }))
            .on_scroll(cx.listener(|pane, e: &ScrollEvent, _, _| {
                if let State::Offscreen { view } = &mut pane.state {
                    view.scroll(e);
                }
            }))
        });
        #[cfg(target_os = "linux")]
        let page = page.children(self.render_menu(&t, window, cx));
        div().size_full().flex().flex_col().child(bar).child(page)
    }
}

#[cfg(target_os = "linux")]
impl WebPane {
    /// The open `<select>` menu: under the select (above it when there's no
    /// room below), drawn over everything, in the app's style.
    fn render_menu(
        &self,
        t: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let State::Offscreen { view } = &self.state else {
            return None;
        };
        let (state, highlighted) = view.menu()?;
        let height = offscreen::menu_height(state.items.len());
        let origin = offscreen::menu_origin(state.anchor, height, window.viewport_size().height);
        let rows = state
            .items
            .into_iter()
            .enumerate()
            .map(|(i, (label, enabled))| {
                let row = div()
                    .id(i)
                    .flex_none()
                    .h(px(offscreen::ROW_H))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .whitespace_nowrap()
                    .child(label);
                let row = if i == highlighted {
                    row.bg(t.fg).text_color(t.bg)
                } else if enabled {
                    row.text_color(t.fg)
                } else {
                    row.text_color(t.faint)
                };
                row.when(enabled, |row| {
                    row.cursor_pointer()
                        .on_mouse_move(cx.listener(move |pane, _: &MouseMoveEvent, _, cx| {
                            if let State::Offscreen { view } = &mut pane.state {
                                view.menu_highlight(i);
                                cx.notify();
                            }
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |pane, _: &MouseDownEvent, _, cx| {
                                if let State::Offscreen { view } = &mut pane.state {
                                    view.menu_choose(i);
                                }
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        )
                })
            });
        let list = div()
            .id("web-option-menu")
            .occlude()
            .flex()
            .flex_col()
            .min_w(state.anchor.size.width)
            .max_h(height)
            .overflow_y_scroll()
            .track_scroll(&self.menu_scroll)
            .bg(t.bg)
            .border_1()
            .border_color(t.line_strong)
            .font_family(FONT_MONO)
            .text_size(px(12.))
            // Clicks elsewhere close it; clicks on the page are handled
            // (and swallowed) by the page's own mouse-down listener.
            .on_mouse_down_out(cx.listener(|pane, e: &MouseDownEvent, _, cx| {
                if pane.bounds.is_some_and(|b| b.contains(&e.position)) {
                    return;
                }
                if let State::Offscreen { view } = &mut pane.state {
                    view.close_menu();
                    cx.notify();
                }
            }))
            .children(rows);
        Some(
            deferred(anchored().position(origin).snap_to_window().child(list))
                .with_priority(1)
                .into_any_element(),
        )
    }
}

/// GPUI text input for an offscreen page: only committed text is used (IME
/// and compose results that didn't arrive as a key press); the page has no
/// text model GPUI can query, and preedit isn't shown.
impl EntityInputHandler for WebPane {
    fn text_for_range(
        &mut self,
        _: std::ops::Range<usize>,
        _: &mut Option<std::ops::Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        None
    }

    fn marked_text_range(
        &self,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        None
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {}

    fn replace_text_in_range(
        &mut self,
        _: Option<std::ops::Range<usize>>,
        text: &str,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
        #[cfg(target_os = "linux")]
        if let State::Offscreen { view } = &mut self.state {
            view.commit_text(text);
        }
        let _ = text;
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<std::ops::Range<usize>>,
        _: &str,
        _: Option<std::ops::Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
    }

    fn bounds_for_range(
        &mut self,
        _: std::ops::Range<usize>,
        element_bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(element_bounds)
    }

    fn character_index_for_point(
        &mut self,
        _: gpui::Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{needs_restart_for_scale, normalize_url};

    #[test]
    fn scale_hint() {
        assert!(!needs_restart_for_scale(1.0, 1));
        assert!(!needs_restart_for_scale(1.5, 2));
        assert!(needs_restart_for_scale(2.0, 1));
        assert!(needs_restart_for_scale(1.25, 1));
    }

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
