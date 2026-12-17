//! A WebKitGTK page rendered into a `gtk::OffscreenWindow`, drawn by GPUI as
//! an image, with GPUI mouse, keyboard and focus forwarded as synthesized GDK
//! events.
//!
//! Used on native Wayland, where a WebKitGTK view can't be parented to the
//! GPUI window's surface. Everything here runs on GPUI's main thread, which
//! also pumps GTK (see `ensure_platform`).
use super::keys::{ClipboardKey, HOLD, KeyGate, KeyPairs, clipboard_key};
use super::popup::{MenuAction, OptionMenuState, menu_key};
use super::{frame, gdk_events, input};
use crate::WebContent;
use gpui::{
    Bounds, CursorStyle, KeyDownEvent, KeyUpEvent, Keystroke, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, RenderImage, ScrollEvent,
};
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;
use webkit2gtk::{
    FileChooserRequestExt, HitTestResultExt, LoadEvent, OptionMenu, OptionMenuExt, ScriptDialog,
    ScriptDialogType, URIRequestExt, WebView, WebViewExt,
};

/// The integer scale GTK renders at: `GDK_SCALE` (set at startup on
/// Wayland), else 1.
pub fn gtk_scale() -> i32 {
    std::env::var("GDK_SCALE")
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok())
        .filter(|s| *s >= 1)
        .unwrap_or(1)
}

/// What the page asks of the app, sent from GTK signal handlers (which must
/// return at once) to the pane.
pub enum PageEvent {
    /// `window.open` or a `target=_blank` link: open this URL in a new tab.
    OpenUrl(String),
    /// An alert or confirm for the app to show and answer.
    Dialog(PageDialog),
    /// ctrl-c / ctrl-x copied this text from the page: put it on the
    /// app's clipboard.
    Copied(String),
    /// ctrl-v in the page: paste the app's clipboard text with
    /// [`OffscreenView::paste`].
    Paste,
}

/// JS dialogs sent to the app and not answered yet. The view closes them
/// before it destroys its WebView (see `Drop`).
type DialogCell = Rc<RefCell<Vec<ScriptDialog>>>;

/// A JS alert or confirm waiting for an answer. Answering it after its page
/// is gone does nothing: the view closed it (unanswered: dismissed, not
/// confirmed) while its WebView was still alive, since WebKit runs the
/// dialog's completion handler on close.
pub struct PageDialog {
    dialog: ScriptDialog,
    pending: std::rc::Weak<RefCell<Vec<ScriptDialog>>>,
}

impl PageDialog {
    pub fn message(&self) -> String {
        self.dialog
            .message()
            .map(|m| m.to_string())
            .unwrap_or_default()
    }

    /// A confirm (OK/Cancel) rather than an alert (OK).
    pub fn is_confirm(&self) -> bool {
        self.dialog.dialog_type() == ScriptDialogType::Confirm
    }

    /// Answer and close it; `ok` is the confirm's result. A no-op once the
    /// page is gone.
    pub fn answer(self, ok: bool) {
        let Some(pending) = self.pending.upgrade() else {
            return;
        };
        let Ok(mut pending) = pending.try_borrow_mut() else {
            return;
        };
        let Some(i) = pending.iter().position(|d| d == &self.dialog) else {
            return;
        };
        pending.remove(i);
        drop(pending);
        if self.is_confirm() {
            self.dialog.confirm_set_confirmed(ok);
        }
        self.dialog.close();
    }
}

/// The isolated script world the clipboard scripts run in.
const SCRIPT_WORLD: &str = "sai-rs";

/// The page's selected text: in the focused text field, else the document
/// selection (password fields give nothing). With `CUT` true, an editable
/// selection is deleted too.
const SELECTION_JS: &str = r#"(() => {
  try {
    const a = document.activeElement;
    let t;
    if (a && (a.tagName === "INPUT" || a.tagName === "TEXTAREA")
        && typeof a.selectionStart === "number") {
      if (a.type === "password") return "";
      t = a.value.substring(a.selectionStart, a.selectionEnd);
    } else {
      t = String(getSelection());
    }
    if (CUT && t) document.execCommand("delete");
    return t;
  } catch (e) { return ""; }
})()"#;

/// Paste `TEXT` (a JS string literal) where the caret is.
const PASTE_JS: &str = r#"(() => {
  const t = TEXT;
  const a = document.activeElement || document.body;
  let insert = true;
  try {
    const d = new DataTransfer();
    d.setData("text/plain", t);
    insert = a.dispatchEvent(new ClipboardEvent("paste",
      { clipboardData: d, bubbles: true, cancelable: true }));
  } catch (e) {}
  if (insert) document.execCommand("insertText", false, t);
})()"#;

/// A `<select>`'s option menu while it's open (drawn by `WebPane`).
struct OpenMenu {
    menu: OptionMenu,
    /// The anchor is in page coordinates here.
    state: OptionMenuState,
    highlighted: usize,
}

type MenuCell = Rc<RefCell<Option<OpenMenu>>>;

/// The shortest time between two frame copies (~60 Hz).
const MIN_FRAME_INTERVAL: std::time::Duration = std::time::Duration::from_micros(16_000);

pub struct OffscreenView {
    win: gtk::OffscreenWindow,
    webview: WebView,
    /// Set by `damage-event`: the page painted since the last copy.
    dirty: Rc<Cell<bool>>,
    /// From `mouse-target-changed`.
    cursor: Rc<Cell<CursorStyle>>,
    frame: Option<Arc<RenderImage>>,
    /// Frames copied so far.
    frames: u64,
    /// When the last frame was copied (see [`MIN_FRAME_INTERVAL`]).
    last_grab: Option<Instant>,
    /// Where the page is drawn, in window coordinates: the pane's page area
    /// snapped to device pixels. Input is mapped relative to it.
    bounds: Option<Bounds<Pixels>>,
    /// The offscreen window's logical size.
    size: (i32, i32),
    scale: i32,
    visible: bool,
    /// The pointer is over the page (an enter was sent, no leave yet).
    inside: bool,
    /// Buttons pressed on the page and not yet released.
    pressed: Vec<MouseButton>,
    /// The page has GPUI focus (a GDK focus-in was sent).
    focused: bool,
    /// Holds keys typed right after a click.
    gate: KeyGate,
    /// Pairs releases with the presses sent.
    pairs: KeyPairs,
    /// The open option menu, set by `show-option-menu`.
    menu: MenuCell,
    /// The menu opened or closed since the pump last looked.
    menu_changed: Rc<Cell<bool>>,
    /// JS dialogs the app hasn't answered yet.
    dialogs: DialogCell,
    /// Where copied text and paste requests go (the pane).
    events: async_channel::Sender<PageEvent>,
}

impl OffscreenView {
    pub fn new(
        content: &WebContent,
        nav_tx: async_channel::Sender<String>,
        events: async_channel::Sender<PageEvent>,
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

        let menu: MenuCell = Rc::new(RefCell::new(None));
        let menu_changed = Rc::new(Cell::new(false));
        let dialogs: DialogCell = Rc::default();
        connect_popups(&webview, &menu, &menu_changed, &dialogs, events.clone());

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
            frames: 0,
            last_grab: None,
            bounds: None,
            size: (0, 0),
            scale: gtk_scale(),
            visible: true,
            inside: false,
            pressed: Vec::new(),
            focused: false,
            gate: KeyGate::new(HOLD),
            pairs: KeyPairs::default(),
            menu,
            menu_changed,
            dialogs,
            events,
        })
    }

    /// Copy a new frame if the page painted and is showing. True when there
    /// is a new frame.
    pub fn pump(&mut self) -> bool {
        if !self.visible || !self.dirty.get() {
            return false;
        }
        // At most ~60 copies a second; damage in between waits for the next.
        let now = Instant::now();
        if self
            .last_grab
            .is_some_and(|t| now.duration_since(t) < MIN_FRAME_INTERVAL)
        {
            return false;
        }
        match frame::grab(&self.win, self.size, self.scale) {
            Some(f) => {
                self.last_grab = Some(now);
                self.dirty.set(false);
                self.frame = Some(f);
                self.frames += 1;
                true
            }
            None => false,
        }
    }

    pub fn frame(&self) -> Option<Arc<RenderImage>> {
        self.frame.clone()
    }

    /// Whether a JS alert or confirm is waiting for the app's answer.
    pub fn dialog_pending(&self) -> bool {
        self.dialogs.try_borrow().is_ok_and(|d| !d.is_empty())
    }

    /// How many frames have been copied from the page.
    pub fn frames_copied(&self) -> u64 {
        self.frames
    }

    /// Where frames are drawn, in window coordinates (see `frame::page_rect`).
    pub fn paint_bounds(&self) -> Option<Bounds<Pixels>> {
        self.bounds
    }

    /// The pane's page area moved or resized (window coordinates, at the
    /// window's `scale`). The page is drawn at [`Self::paint_bounds`], which
    /// can be a fraction of a pixel inside `b` so frames stay pixel-exact.
    pub fn set_bounds(&mut self, b: Bounds<Pixels>, window_scale: f32) {
        let rect = frame::page_rect(b, window_scale, self.scale);
        self.bounds = Some(rect.paint);
        let size = rect.logical;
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
        if !v {
            self.release_keys();
            self.close_menu();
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

impl OffscreenView {
    /// GPUI focus moved to (true) or away from the page. Focusing also holds
    /// keys briefly, since it comes with a click (see [`KeyGate`]).
    pub fn focus(&mut self, focused: bool) {
        if focused {
            self.gate.click(Instant::now());
        } else {
            // Keys typed before focus left were meant for the page.
            for k in self.gate.flush() {
                self.forward(k);
            }
            self.release_keys();
            self.close_menu();
        }
        if self.focused == focused {
            return;
        }
        self.focused = focused;
        if focused {
            self.webview.grab_focus();
        }
        if let Some(top) = self.win.window() {
            gdk_events::send_focus(&top, focused);
        }
    }

    pub fn key_down(&mut self, e: &KeyDownEvent) {
        // An open menu takes keys before the gate: their presses never
        // reach the page, so neither do their releases (`pairs` has no
        // press to pair them with).
        if self.menu_open() {
            self.menu_key(&e.keystroke.key);
            return;
        }
        for k in self.gate.key(e.keystroke.clone(), Instant::now()) {
            self.forward(k);
        }
    }

    /// Releases go out only for keys whose press was sent; a key released
    /// while the gate still holds its press is released right after it.
    pub fn key_up(&mut self, e: &KeyUpEvent) {
        let k = &e.keystroke;
        if let Some(keyval) = self.pairs.released(&k.key, self.gate.held(&k.key))
            && let Some(win) = self.gdk_window()
        {
            let state = input::gdk_state(&k.modifiers, &self.pressed);
            gdk_events::send_key(&win, keyval, state, false);
        }
    }

    /// Called every pump tick: sends keys the gate has stopped holding.
    pub fn tick(&mut self) {
        for k in self.gate.tick(Instant::now()) {
            self.forward(k);
        }
    }

    /// Committed text that didn't come as key presses (IME, compose): each
    /// char is sent as a press/release pair.
    pub fn commit_text(&mut self, text: &str) {
        let Some(win) = self.gdk_window() else {
            return;
        };
        for c in text.chars().filter(|c| !c.is_control()) {
            // SAFETY: pure function of its integer argument.
            let keyval = unsafe { gdk_sys::gdk_unicode_to_keyval(c as u32) };
            gdk_events::send_key(&win, keyval, 0, true);
            gdk_events::send_key(&win, keyval, 0, false);
        }
    }

    /// Send a key press to the page (or to the menu, if one opened while the
    /// gate held the key; clipboard shortcuts are carried out instead).
    fn forward(&mut self, k: Keystroke) {
        if self.menu_open() {
            self.pairs.skipped(&k.key);
            self.menu_key(&k.key);
            return;
        }
        if let Some(clip) = clipboard_key(&k) {
            self.pairs.skipped(&k.key);
            self.clipboard(clip);
            return;
        }
        let Some(win) = self.gdk_window() else {
            return;
        };
        let Some(keyval) = input::keyval_for(&k) else {
            // Multi-char text with no keyval of its own (a compose result).
            if let Some(text) = k.key_char.as_deref() {
                self.commit_text(text);
            }
            return;
        };
        let state = input::gdk_state(&k.modifiers, &self.pressed);
        gdk_events::send_key(&win, keyval, state, true);
        if self.pairs.pressed(&k.key, keyval) {
            gdk_events::send_key(&win, keyval, state, false);
        }
    }

    /// Copy, cut or paste for the page through the app's clipboard. GTK's
    /// clipboard here runs on its own Wayland connection, which never gets
    /// keyboard focus or an input serial, so the compositor would ignore it.
    /// Copy/cut read the selection with a script (in an isolated world, so
    /// the page's own scripts can't interfere) and send it to the pane; cut
    /// then deletes it. Paste asks the pane for its clipboard text.
    fn clipboard(&mut self, key: ClipboardKey) {
        let cut = match key {
            ClipboardKey::Paste => {
                let _ = self.events.try_send(PageEvent::Paste);
                return;
            }
            ClipboardKey::Copy => false,
            ClipboardKey::Cut => true,
        };
        let script = SELECTION_JS.replace("CUT", if cut { "true" } else { "false" });
        let tx = self.events.clone();
        self.webview.evaluate_javascript(
            &script,
            Some(SCRIPT_WORLD),
            None,
            None::<&webkit2gtk::gio::Cancellable>,
            move |res| {
                if let Ok(v) = res {
                    let text = v.to_string();
                    // Nothing selected: the clipboard keeps what it had.
                    if !text.is_empty() {
                        let _ = tx.try_send(PageEvent::Copied(text));
                    }
                }
            },
        );
    }

    /// Paste `text` at the page's caret, as a paste: the page gets a `paste`
    /// event with it first, and if it doesn't take it the text is inserted
    /// (undoable, with `input` events).
    pub fn paste(&self, text: &str) {
        let script = PASTE_JS.replace("TEXT", &input::js_string(text));
        self.webview.evaluate_javascript(
            &script,
            Some(SCRIPT_WORLD),
            None,
            None::<&webkit2gtk::gio::Cancellable>,
            |_| {},
        );
    }

    /// Release every key still down (focus or visibility is going away), so
    /// the page isn't left with a stuck key.
    fn release_keys(&mut self) {
        let down = self.pairs.take_down();
        if let Some(win) = self.gdk_window() {
            for keyval in down {
                gdk_events::send_key(&win, keyval, 0, false);
            }
        }
    }
}

impl OffscreenView {
    pub fn menu_open(&self) -> bool {
        self.menu.try_borrow().is_ok_and(|m| m.is_some())
    }

    /// The open option menu with its anchor in window coordinates, and the
    /// highlighted item.
    pub fn menu(&self) -> Option<(OptionMenuState, usize)> {
        let m = self.menu.try_borrow().ok()?;
        let m = m.as_ref()?;
        let mut state = m.state.clone();
        if let Some(b) = self.bounds {
            state.anchor.origin += b.origin;
        }
        Some((state, m.highlighted))
    }

    /// True once after the menu opened or closed (the pane repaints).
    pub fn take_menu_changed(&self) -> bool {
        self.menu_changed.replace(false)
    }

    /// A key while the menu is open. Every key is eaten.
    pub fn menu_key(&mut self, key: &str) {
        let action = match self.menu.try_borrow().ok().as_deref() {
            Some(Some(m)) => menu_key(&m.state, m.highlighted, key),
            _ => return,
        };
        match action {
            MenuAction::Move(i) => self.menu_highlight(i),
            MenuAction::Choose(i) => self.menu_choose(i),
            MenuAction::Close => self.close_menu(),
            MenuAction::None => {}
        }
    }

    pub fn menu_highlight(&mut self, i: usize) {
        if let Ok(mut m) = self.menu.try_borrow_mut()
            && let Some(m) = m.as_mut()
            && m.state.enabled(i)
            && m.highlighted != i
        {
            // Only locally: WebKit's `select_item` would make every later
            // `close` (Escape, a click outside, hiding) commit this item.
            m.highlighted = i;
            self.menu_changed.set(true);
        }
    }

    /// Pick item `i` (if it's enabled) and close the menu.
    pub fn menu_choose(&mut self, i: usize) {
        let Some(m) = self.take_menu() else {
            return;
        };
        if m.state.enabled(i) {
            m.menu.activate_item(i as u32);
        }
        m.menu.close();
    }

    pub fn close_menu(&mut self) {
        if let Some(m) = self.take_menu() {
            m.menu.close();
        }
    }

    /// Take the menu out of its cell before calling into WebKit, whose
    /// `close` signal handler looks at the cell again.
    fn take_menu(&mut self) -> Option<OpenMenu> {
        let m = self.menu.try_borrow_mut().ok()?.take()?;
        self.menu_changed.set(true);
        Some(m)
    }
}

/// Handle what WebKit would otherwise open as separate GTK windows, which
/// have no place to go from an offscreen window. Handlers only touch cells
/// and channels and return at once.
fn connect_popups(
    webview: &WebView,
    menu: &MenuCell,
    menu_changed: &Rc<Cell<bool>>,
    dialogs: &DialogCell,
    events: async_channel::Sender<PageEvent>,
) {
    // <select>: keep the items for WebPane to draw.
    let (cell, changed) = (menu.clone(), menu_changed.clone());
    webview.connect_show_option_menu(move |_, opt, _, rect| {
        let items = (0..opt.n_items())
            .map(|i| match opt.item(i) {
                Some(mut it) => {
                    let label = it.label().map(|l| l.to_string()).unwrap_or_default();
                    let label = if it.is_group_child() {
                        format!("  {label}")
                    } else {
                        label
                    };
                    (label, it.is_enabled() && !it.is_group_label())
                }
                None => (String::new(), false),
            })
            .collect::<Vec<_>>();
        let selected = (0..opt.n_items())
            .find(|&i| opt.item(i).is_some_and(|mut it| it.is_selected()))
            .map(|i| i as usize);
        let anchor = Bounds::new(
            gpui::point(gpui::px(rect.x() as f32), gpui::px(rect.y() as f32)),
            gpui::size(
                gpui::px(rect.width() as f32),
                gpui::px(rect.height() as f32),
            ),
        );
        let state = OptionMenuState {
            items,
            selected,
            anchor,
        };
        let highlighted = state.first_highlight();
        // WebKit closes it itself when the select goes away or the page
        // navigates; forget it then (only if it's still this menu).
        let (c, ch) = (cell.clone(), changed.clone());
        opt.connect_close(move |closed| {
            if let Ok(mut m) = c.try_borrow_mut()
                && m.as_ref().is_some_and(|m| &m.menu == closed)
            {
                *m = None;
                ch.set(true);
            }
        });
        let old = match cell.try_borrow_mut() {
            Ok(mut m) => m.replace(OpenMenu {
                menu: opt.clone(),
                state,
                highlighted,
            }),
            Err(_) => return false,
        };
        changed.set(true);
        if let Some(old) = old {
            old.menu.close();
        }
        true
    });

    // Context menu: suppressed (v1).
    webview.connect_context_menu(|_, _, _, _| true);

    // window.open / target=_blank: the app opens a tab; no WebView here.
    let tx = events.clone();
    webview.connect_create(move |_, action| {
        if let Some(uri) = action.request().and_then(|r| r.uri())
            && !uri.is_empty()
            && uri != "about:blank"
        {
            let _ = tx.try_send(PageEvent::OpenUrl(uri.to_string()));
        }
        None
    });

    // File chooser: cancelled (v1).
    webview.connect_run_file_chooser(|_, req| {
        req.cancel();
        true
    });

    // JS dialogs. Alert and confirm are answered asynchronously by the app;
    // the view keeps a ref to them in `dialogs` so it can close any still
    // open before its WebView goes away. The rest are answered right here,
    // without calling `close`: WebKit closes a dialog nobody else holds a
    // ref to when this handler returns. (Closing it from inside the handler
    // crashes WebKitGTK 2.52 once the handler returns.) The prompt gets no
    // text, so the page sees null, as if cancelled; before-unload leaves
    // the page.
    let dialogs = dialogs.clone();
    webview.connect_script_dialog(move |_, dialog| {
        match dialog.dialog_type() {
            ScriptDialogType::Alert | ScriptDialogType::Confirm => {
                if let Ok(mut pending) = dialogs.try_borrow_mut() {
                    let event = PageEvent::Dialog(PageDialog {
                        dialog: dialog.clone(),
                        pending: Rc::downgrade(&dialogs),
                    });
                    // If the pane is gone, the dialog is dismissed on return.
                    if events.try_send(event).is_ok() {
                        pending.push(dialog.clone());
                    }
                }
            }
            ScriptDialogType::BeforeUnloadConfirm => dialog.confirm_set_confirmed(true),
            _ => {}
        }
        true
    });
}

impl Drop for OffscreenView {
    fn drop(&mut self) {
        self.close_menu();
        // Unanswered dialogs are closed while the WebView still exists:
        // closing runs WebKit's completion handler for the page. The app's
        // `PageDialog`s (dropped after this view) then only free their ref.
        let dialogs = self
            .dialogs
            .try_borrow_mut()
            .map(|mut d| std::mem::take(&mut *d))
            .unwrap_or_default();
        for d in dialogs {
            d.close();
        }
        // SAFETY: the offscreen window is a toplevel we own; nothing else
        // holds widget pointers into it, and the handlers connected above
        // only capture reference-counted cells.
        unsafe { self.win.destroy() };
    }
}
