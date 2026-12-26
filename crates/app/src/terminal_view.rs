//! Terminal tab: draws a sai-terminal grid and forwards keys and mouse.

use std::{cell::Cell, path::PathBuf, rc::Rc};

use gpui::{
    App, Bounds, ClipboardItem, Context, ElementInputHandler, EntityInputHandler, FocusHandle,
    Focusable, Hsla, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Rgba,
    ScrollEvent, SharedString, StyledText, Task, TextRun, UTF16Selection, UnderlineStyle, Window,
    actions, canvas, div, font, point, prelude::*, px, rgb, size,
};
use sai_terminal::{
    MouseEvent, Palette, Snapshot, TermEvent, TermMode, Terminal, mouse_report, wants_mouse,
};
use sai_theme::{FONT_MONO, Theme, space};
use sai_ui::TypeExt;
use sai_ui::{Icon, icon};

use crate::app_settings::AppSettings;

actions!(
    terminal,
    [
        Copy,
        Paste,
        Clear,
        /// Search the terminal's scrollback.
        FindInTerminal,
        FindOlder,
        FindNewer,
        CloseTerminalFind
    ]
);

/// Key context of the scrollback find bar.
pub const FIND_CONTEXT: &str = "TerminalFind";

pub const CONTEXT: &str = "Terminal";

pub fn key_bindings() -> Vec<(&'static str, Box<dyn gpui::Action>)> {
    vec![
        ("ctrl-shift-c", Box::new(Copy)),
        ("ctrl-shift-v", Box::new(Paste)),
        ("cmd-c", Box::new(Copy)),
        ("cmd-v", Box::new(Paste)),
        ("cmd-k", Box::new(Clear)),
        ("ctrl-shift-f", Box::new(FindInTerminal)),
        ("cmd-f", Box::new(FindInTerminal)),
    ]
}

/// Menu hint for copy/paste: Ctrl+Shift here, since plain Ctrl+C is the
/// shell's interrupt; ⌘ on macOS.
fn menu_keys(key: &str) -> Option<String> {
    Some(if cfg!(target_os = "macos") {
        format!("⌘{key}")
    } else {
        format!("Ctrl+Shift+{key}")
    })
}

/// Clear is only bound on macOS (⌘K).
fn clear_keys() -> Option<String> {
    cfg!(target_os = "macos").then(|| "⌘K".to_string())
}

/// Bindings inside the find bar.
pub fn find_key_bindings() -> Vec<(&'static str, Box<dyn gpui::Action>)> {
    // Up/down stay with the text field; the ↑ ↓ buttons step instead.
    vec![("escape", Box::new(CloseTerminalFind))]
}

pub struct TerminalView {
    focus: FocusHandle,
    term: Option<Terminal>,
    error: Option<String>,
    title: String,
    exited: bool,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    cell: (f32, f32),
    selecting: bool,
    scroll_accum: f32,
    /// Button held while the app gets mouse reports, and the last cell sent.
    report_held: Option<u8>,
    /// Where the right-click menu is open, in window coordinates.
    menu: Option<gpui::Point<Pixels>>,
    report_cell: Option<(usize, usize)>,
    /// Scrollback find bar, and what it last reported.
    find: Option<(gpui::Entity<sai_ui::TextInput>, gpui::Subscription)>,
    find_status: Option<SharedString>,
    /// Commands to run once the shell has started (see [`Self::run`]).
    pending: Vec<String>,
    /// The shell has printed its prompt: startup output went quiet.
    ready: bool,
    last_output: Option<std::time::Instant>,
    /// Text an input method is composing (shown at the cursor, not yet
    /// sent), and the cursor cell from the last frame for its popup.
    preedit: Option<String>,
    cursor_cell: Cell<Option<(usize, usize)>>,
    _events: Option<Task<()>>,
    _ready: Option<Task<()>>,
}

fn palette(t: &Theme) -> Palette {
    let c = |r: Rgba| {
        ((r.r * 255.).round() as u32) << 16
            | ((r.g * 255.).round() as u32) << 8
            | (r.b * 255.).round() as u32
    };
    Palette {
        ansi: t.ansi.map(c),
        fg: c(t.fg),
        bg: c(t.bg),
        cursor: c(t.accent),
    }
}

fn hsla(c: u32) -> Hsla {
    rgb(c).into()
}

impl TerminalView {
    pub fn new(cwd: PathBuf, env: Vec<(String, String)>, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            focus: cx.focus_handle(),
            term: None,
            error: None,
            title: "Terminal".into(),
            exited: false,
            bounds: Rc::new(Cell::new(None)),
            cell: (8., 18.),
            selecting: false,
            scroll_accum: 0.,
            report_held: None,
            menu: None,
            report_cell: None,
            find: None,
            find_status: None,
            pending: Vec::new(),
            ready: false,
            last_output: None,
            preedit: None,
            cursor_cell: Cell::new(None),
            _events: None,
            _ready: None,
        };
        match Terminal::spawn(cwd, None, 80, 24, &env) {
            Ok(term) => {
                let rx = term.events.clone();
                this.term = Some(term);
                this._events = Some(cx.spawn(async move |this, cx| {
                    while let Ok(ev) = rx.recv().await {
                        // Coalesce bursts of output into one redraw.
                        let mut batch = vec![ev];
                        while let Ok(more) = rx.try_recv() {
                            batch.push(more);
                        }
                        let alive = this.update(cx, |this, cx| {
                            if let Some(term) = this.term.as_ref() {
                                term.clear_wakeup();
                            }
                            this.last_output = Some(std::time::Instant::now());
                            for ev in batch {
                                match ev {
                                    TermEvent::Title(t) => {
                                        this.title = if t.is_empty() {
                                            "Terminal".into()
                                        } else {
                                            crate::chat_worktree::short_title(&t)
                                        }
                                    }
                                    TermEvent::Exit => this.exited = true,
                                    TermEvent::Copy(text) => {
                                        cx.write_to_clipboard(ClipboardItem::new_string(text))
                                    }
                                    TermEvent::Wakeup | TermEvent::Bell => {}
                                }
                            }
                            cx.notify();
                        });
                        if alive.is_err() {
                            break;
                        }
                    }
                }));
            }
            Err(e) => this.error = Some(format!("Couldn't start a shell: {e}")),
        }
        // Input typed before the shell's line editor starts is thrown away,
        // so commands wait until startup output has been quiet a moment.
        this._ready = Some(cx.spawn(async move |this, cx| {
            let started = std::time::Instant::now();
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(100))
                    .await;
                let done = this.update(cx, |this, _| {
                    let quiet = this
                        .last_output
                        .is_some_and(|t| t.elapsed() > std::time::Duration::from_millis(300));
                    if quiet || started.elapsed() > std::time::Duration::from_secs(5) {
                        this.ready = true;
                        for cmd in std::mem::take(&mut this.pending) {
                            this.send_command(&cmd);
                        }
                        true
                    } else {
                        false
                    }
                });
                if done.unwrap_or(true) {
                    break;
                }
            }
        }));
        this
    }

    pub fn exited(&self) -> bool {
        self.exited || self.term.is_none()
    }

    /// Its terminal, if its shell started.
    pub fn terminal(&self) -> Option<&Terminal> {
        self.term.as_ref()
    }

    /// Type `command` at the prompt and press enter (once the shell is up).
    pub fn run(&mut self, command: &str) {
        if self.ready {
            self.send_command(command);
        } else {
            self.pending.push(command.to_string());
        }
    }

    fn send_command(&self, command: &str) {
        if let Some(term) = self.term.as_ref() {
            term.clear_selection();
            term.paste(command);
            term.write(b"\r".to_vec());
        }
    }

    pub fn title(&self) -> String {
        if self.exited {
            format!("{} (exited)", self.title)
        } else {
            self.title.clone()
        }
    }

    fn cell_at(&self, pos: gpui::Point<Pixels>) -> (usize, usize) {
        let Some(b) = self.bounds.get() else {
            return (0, 0);
        };
        let x = f32::from(pos.x - b.left()).max(0.);
        let y = f32::from(pos.y - b.top()).max(0.);
        ((y / self.cell.1) as usize, (x / self.cell.0 + 0.5) as usize)
    }

    fn key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Keys typed into the find bar bubble up here; they aren't for the shell.
        if !self.focus.is_focused(window) {
            return;
        }
        // Mid-composition, keys belong to the input method.
        if self.preedit.is_some() {
            return;
        }
        let Some(term) = self.term.as_ref() else {
            return;
        };
        let k = &ev.keystroke;
        let m = k.modifiers;
        if m.platform {
            return; // cmd shortcuts belong to the app (macOS).
        }
        let app_cursor = term.mode().contains(TermMode::APP_CURSOR);
        if let Some(bytes) = sai_terminal::key_bytes(
            &k.key,
            m.control,
            m.alt,
            m.shift,
            app_cursor,
            k.key_char.as_deref(),
        ) {
            term.clear_selection();
            term.scroll_to_bottom();
            term.write(bytes);
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.term.as_ref().and_then(Terminal::selection_text) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        if let (Some(term), Some(text)) = (
            self.term.as_ref(),
            cx.read_from_clipboard().and_then(|i| i.text()),
        ) {
            term.paste(&text);
        }
    }

    fn clear(&mut self, _: &Clear, _: &mut Window, _: &mut Context<Self>) {
        if let Some(term) = self.term.as_ref() {
            term.write(b"\x0c".to_vec());
        }
    }

    /// The cell under `pos` (no rounding, unlike selection's `cell_at`).
    fn report_cell_at(&self, pos: gpui::Point<Pixels>) -> (usize, usize) {
        let Some(b) = self.bounds.get() else {
            return (0, 0);
        };
        let x = f32::from(pos.x - b.left()).max(0.);
        let y = f32::from(pos.y - b.top()).max(0.);
        ((x / self.cell.0) as usize, (y / self.cell.1) as usize)
    }

    /// Send a mouse report if the app asked for them. Shift bypasses
    /// reporting so text can still be selected. Returns whether it was sent.
    fn report(&mut self, ev: MouseEvent, pos: gpui::Point<Pixels>, m: gpui::Modifiers) -> bool {
        let Some(term) = self.term.as_ref() else {
            return false;
        };
        let mode = term.mode();
        if m.shift || !wants_mouse(mode) {
            return false;
        }
        let (col, row) = self.report_cell_at(pos);
        if let Some(bytes) = mouse_report(mode, ev, col, row, false, m.alt, m.control) {
            term.write(bytes);
        }
        self.report_cell = Some((col, row));
        true
    }

    fn other_down(
        &mut self,
        button: u8,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus, cx);
        if self.report(MouseEvent::Press(button), ev.position, ev.modifiers) {
            self.report_held = Some(button);
        } else if button == 2 {
            // The program isn't taking the mouse: offer Copy / Paste.
            self.menu = Some(ev.position);
            cx.notify();
        }
    }

    fn context_menu(&self, t: &Theme, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        use sai_ui::context_menu::{self as cm, Entry, Item};
        let pos = self.menu?;
        let this = cx.entity().downgrade();
        let has_sel = self
            .term
            .as_ref()
            .and_then(Terminal::selection_text)
            .is_some_and(|s| !s.is_empty());
        let can_paste = self.term.is_some()
            && cx
                .read_from_clipboard()
                .is_some_and(|c| c.text().is_some_and(|t| !t.is_empty()));
        let with_keys = |item: Item, keys: Option<String>| match keys {
            Some(k) => item.keys(k),
            None => item,
        };
        let entries = vec![
            Entry::Item(with_keys(
                Item::new(
                    "Copy",
                    has_sel.then(|| {
                        sai_ui::context_menu::on(&this, |me, w, cx| me.copy(&Copy, w, cx))
                    }),
                ),
                menu_keys("C"),
            )),
            Entry::Item(with_keys(
                Item::new(
                    "Paste",
                    can_paste.then(|| {
                        sai_ui::context_menu::on(&this, |me, w, cx| me.paste(&Paste, w, cx))
                    }),
                ),
                menu_keys("V"),
            )),
            Entry::Separator,
            Entry::Item(with_keys(
                Item::new(
                    "Clear",
                    self.term.is_some().then(|| {
                        sai_ui::context_menu::on(&this, |me, w, cx| me.clear(&Clear, w, cx))
                    }),
                ),
                clear_keys(),
            )),
        ];
        let dismiss = sai_ui::context_menu::on(&this, |me, _, cx| {
            me.menu = None;
            cx.notify();
        });
        Some(cm::render(t, pos, entries, dismiss))
    }

    fn mouse_up(&mut self, ev: &gpui::MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.selecting = false;
        if let Some(b) = self.report_held.take() {
            self.report(MouseEvent::Release(b), ev.position, ev.modifiers);
        }
    }

    fn open_find(&mut self, _: &FindInTerminal, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.is_none() {
            let input = cx.new(|cx| sai_ui::TextInput::new("Find in scrollback", cx));
            let sub = cx.subscribe(&input, |this, _, ev: &sai_ui::InputEvent, cx| match ev {
                sai_ui::InputEvent::Submit | sai_ui::InputEvent::SubmitAlt => {
                    this.find_step(true, cx)
                }
                sai_ui::InputEvent::Changed => {
                    // A new query starts again from the bottom.
                    if let Some(t) = this.term.as_ref() {
                        t.end_search();
                    }
                    this.find_status = None;
                    cx.notify();
                }
            });
            self.find = Some((input, sub));
        }
        if let Some((input, _)) = &self.find {
            let h = input.focus_handle(cx);
            window.focus(&h, cx);
        }
        cx.notify();
    }

    fn find_step(&mut self, older: bool, cx: &mut Context<Self>) {
        let Some((input, _)) = &self.find else { return };
        let query = input.read(cx).text().to_string();
        let found = self.term.as_ref().is_some_and(|t| t.search(&query, older));
        self.find_status = (!found && !query.is_empty()).then(|| {
            if older {
                "No older matches".into()
            } else {
                "No newer matches".into()
            }
        });
        cx.notify();
    }

    fn close_find(&mut self, _: &CloseTerminalFind, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.take().is_some() {
            if let Some(t) = self.term.as_ref() {
                t.end_search();
                t.clear_selection();
                t.scroll_to_bottom();
            }
            self.find_status = None;
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    fn find_bar(&self, t: &Theme, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let (input, _) = self.find.as_ref()?;
        let button = |id: &'static str, i: Icon| {
            div()
                .id(id)
                .w(px(t.ty.row() - 2.))
                .h(px(t.ty.row() - 2.))
                .flex()
                .items_center()
                .justify_center()
                .text_color(t.muted)
                .cursor_pointer()
                .hover(|d| d.bg(t.highlight).text_color(t.fg))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(icon(t, i))
        };
        Some(
            div()
                .key_context(FIND_CONTEXT)
                .on_action(cx.listener(|this, _: &FindOlder, _, cx| this.find_step(true, cx)))
                .on_action(cx.listener(|this, _: &FindNewer, _, cx| this.find_step(false, cx)))
                .flex_none()
                .h(px(t.ty.control() + 4.))
                .px(px(space::S))
                .flex()
                .items_center()
                .gap(px(space::XS))
                .bg(t.surface)
                .border_b_1()
                .border_color(t.line)
                .body(t)
                .child(
                    div()
                        .w(px(260.))
                        .h(px(t.ty.row() - 2.))
                        .px(px(6.))
                        .flex()
                        .items_center()
                        .border_1()
                        .border_color(if self.find_status.is_some() {
                            t.red
                        } else {
                            t.line_strong
                        })
                        .bg(t.bg)
                        .text_color(t.fg)
                        .child(input.clone()),
                )
                .child(
                    button("term-find-older", Icon::ArrowUp)
                        .on_click(cx.listener(|this, _, _, cx| this.find_step(true, cx))),
                )
                .child(
                    button("term-find-newer", Icon::ArrowDown)
                        .on_click(cx.listener(|this, _, _, cx| this.find_step(false, cx))),
                )
                .children(
                    self.find_status
                        .clone()
                        .map(|s| div().text_color(t.red).child(s)),
                )
                .child(div().flex_1())
                .child(sai_ui::keycap(t, "esc"))
                .into_any_element(),
        )
    }

    fn mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        // ctrl/cmd-click opens a link.
        if ev.modifiers.secondary(cx) {
            let (col, row) = self.report_cell_at(ev.position);
            if let Some(url) = self.term.as_ref().and_then(|t| t.link_at(row, col)) {
                sai_webview::open_url(&url, cx);
                return;
            }
        }
        if self.report(MouseEvent::Press(0), ev.position, ev.modifiers) {
            self.report_held = Some(0);
            return;
        }
        let (row, col) = self.cell_at(ev.position);
        if let Some(term) = self.term.as_ref() {
            if ev.click_count == 1 && !ev.modifiers.shift {
                term.clear_selection();
            }
            term.start_selection(row, col, ev.click_count.min(3) as u8);
            self.selecting = true;
        }
        cx.notify();
    }

    fn mouse_move(&mut self, ev: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let wants = self.term.as_ref().is_some_and(|t| wants_mouse(t.mode()));
        if wants && !ev.modifiers.shift {
            // Only report when the pointer reaches a new cell.
            if Some(self.report_cell_at(ev.position)) != self.report_cell {
                self.report(
                    MouseEvent::Move(self.report_held),
                    ev.position,
                    ev.modifiers,
                );
            }
            return;
        }
        if !self.selecting || ev.pressed_button != Some(MouseButton::Left) {
            self.selecting = false;
            return;
        }
        let (row, col) = self.cell_at(ev.position);
        if let Some(term) = self.term.as_ref() {
            term.update_selection(row, col);
        }
        cx.notify();
    }

    fn scroll(&mut self, ev: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(term) = self.term.as_ref() else {
            return;
        };
        let dy = f32::from(ev.delta.pixel_delta(window.line_height()).y);
        self.scroll_accum += dy / self.cell.1;
        let lines = self.scroll_accum.trunc() as i32;
        if lines == 0 {
            return;
        }
        self.scroll_accum -= lines as f32;
        let mode = term.mode();
        if wants_mouse(mode) && !ev.modifiers.shift {
            let wheel = if lines > 0 {
                MouseEvent::WheelUp
            } else {
                MouseEvent::WheelDown
            };
            for _ in 0..lines.unsigned_abs() {
                self.report(wheel, ev.position, ev.modifiers);
            }
            return;
        }
        if mode.contains(TermMode::ALT_SCREEN) && mode.contains(TermMode::ALTERNATE_SCROLL) {
            // Full-screen apps (less, vim) get arrow keys instead.
            let key = sai_terminal::wheel_arrow(lines > 0, mode.contains(TermMode::APP_CURSOR));
            let bytes: Vec<u8> = key.repeat(lines.unsigned_abs() as usize);
            term.write(bytes);
        } else {
            term.scroll(lines);
        }
        cx.notify();
    }

    fn render_grid(&self, snap: &Snapshot, t: &Theme, font_size: f32) -> impl IntoElement + use<> {
        let (cw, ch) = self.cell;
        let mono = font(FONT_MONO);
        let mut rows = Vec::with_capacity(snap.rows.len());
        for (r, runs) in snap.rows.iter().enumerate() {
            let mut text = String::new();
            let mut text_runs = Vec::new();
            let mut bgs = Vec::new();
            let mut col = 0usize;
            for run in runs {
                if let Some(bg) = run.bg {
                    bgs.push((col, run.cols, bg));
                }
                let mut f = mono.clone();
                if run.bold {
                    f = f.bold();
                }
                if run.italic {
                    f = f.italic();
                }
                text.push_str(&run.text);
                text_runs.push(TextRun {
                    len: run.text.len(),
                    font: f,
                    color: hsla(run.fg),
                    background_color: None,
                    underline: run.underline.then(|| UnderlineStyle {
                        color: Some(hsla(run.fg)),
                        thickness: px(1.),
                        wavy: false,
                    }),
                    strikethrough: None,
                });
                col += run.cols;
            }
            // Trailing blanks don't need shaping.
            let trimmed = text.trim_end_matches(' ').len();
            let mut kept = 0;
            let mut trimmed_runs = Vec::new();
            for mut tr in text_runs {
                if kept >= trimmed {
                    break;
                }
                tr.len = tr.len.min(trimmed - kept);
                kept += tr.len;
                trimmed_runs.push(tr);
            }
            text.truncate(trimmed);
            let sel: Vec<_> = snap
                .selection
                .iter()
                .filter(|(row, _)| *row == r)
                .map(|(_, c)| c.clone())
                .collect();
            let cursor = snap.cursor.filter(|(row, _)| *row == r).map(|(_, c)| c);
            rows.push(
                div()
                    .relative()
                    .h(px(ch))
                    .children(bgs.into_iter().map(|(c0, n, bg)| {
                        div()
                            .absolute()
                            .top_0()
                            .h_full()
                            .left(px(c0 as f32 * cw))
                            .w(px(n as f32 * cw))
                            .bg(hsla(bg))
                    }))
                    .children(sel.into_iter().map(|c| {
                        div()
                            .absolute()
                            .top_0()
                            .h_full()
                            .left(px(c.start as f32 * cw))
                            .w(px(c.len() as f32 * cw))
                            .bg(Rgba { a: 0.3, ..t.accent })
                    }))
                    .children(cursor.map(|c| {
                        let d = div().absolute().top_0().h_full().left(px(c as f32 * cw));
                        if snap.cursor_block {
                            d.w(px(cw)).bg(Rgba {
                                a: 0.75,
                                ..t.accent
                            })
                        } else {
                            d.w(px(2.)).bg(t.accent)
                        }
                    }))
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .whitespace_nowrap()
                            .text_size(px(font_size))
                            .line_height(px(ch))
                            .child(
                                StyledText::new(SharedString::from(text)).with_runs(trimmed_runs),
                            ),
                    ),
            );
        }
        div().flex().flex_col().children(rows)
    }
}

/// Input methods (IBus, Fcitx, the macOS and Windows IMEs) deliver
/// composed text here; plain keys go through `key_down`.
impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        range: std::ops::Range<usize>,
        actual: &mut Option<std::ops::Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let text: Vec<u16> = self
            .preedit
            .as_deref()
            .unwrap_or("")
            .encode_utf16()
            .collect();
        let r = range.start.min(text.len())..range.end.min(text.len());
        *actual = Some(r.clone());
        Some(String::from_utf16_lossy(&text[r]))
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let end = self
            .preedit
            .as_deref()
            .map_or(0, |p| p.encode_utf16().count());
        Some(UTF16Selection {
            range: end..end,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        self.preedit.as_deref().map(|p| 0..p.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.preedit = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<std::ops::Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.preedit = None;
        if let Some(term) = self.term.as_ref()
            && !text.is_empty()
        {
            term.clear_selection();
            term.scroll_to_bottom();
            term.write(text.as_bytes().to_vec());
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<std::ops::Range<usize>>,
        text: &str,
        _: Option<std::ops::Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.preedit = (!text.is_empty()).then(|| text.to_string());
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _: std::ops::Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let b = self.bounds.get()?;
        let (row, col) = self.cursor_cell.get().unwrap_or((0, 0));
        let (cw, ch) = self.cell;
        Some(Bounds::new(
            point(
                b.left() + px(col as f32 * cw),
                b.top() + px(row as f32 * ch),
            ),
            size(px(cw), px(ch)),
        ))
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

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Theme>();
        let ed = &AppSettings::get(cx).editor;
        let font_size = ed.font_size;
        let font_id = window.text_system().resolve_font(&font(FONT_MONO));
        let cw = window
            .text_system()
            .advance(font_id, px(font_size), 'm')
            .map(|s| f32::from(s.width))
            .unwrap_or(font_size * 0.6);
        let ch = (font_size * 1.35).round();
        self.cell = (cw, ch);
        // Fit the grid to the pane (one frame behind a resize).
        if let (Some(b), Some(term)) = (self.bounds.get(), self.term.as_mut()) {
            let cols = (f32::from(b.size.width) / cw).floor() as usize;
            let rows = (f32::from(b.size.height) / ch).floor() as usize;
            term.resize(cols, rows, cw, ch);
        }
        let bounds_cell = self.bounds.clone();
        let focus = self.focus.clone();
        let entity = cx.entity();
        // Clicks in the find bar shouldn't reach the grid's handlers.
        let find_bar = self.find_bar(&t, cx).map(|bar| {
            div()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(bar)
                .into_any_element()
        });
        let body = match (&self.term, &self.error) {
            (Some(term), _) => {
                let snap = term.snapshot(&palette(&t));
                self.cursor_cell.set(snap.cursor);
                let preedit = self.preedit.clone().zip(snap.cursor).map(|(text, (r, c))| {
                    div()
                        .absolute()
                        .top(px(r as f32 * ch))
                        .left(px(c as f32 * cw))
                        .h(px(ch))
                        .px(px(1.))
                        .bg(t.surface)
                        .text_color(t.fg)
                        .text_size(px(font_size))
                        .line_height(px(ch))
                        .whitespace_nowrap()
                        .underline()
                        .child(text)
                });
                div()
                    .relative()
                    .child(self.render_grid(&snap, &t, font_size))
                    .children(preedit)
                    .into_any_element()
            }
            (None, Some(e)) => div()
                .p(px(12.))
                .text_color(t.red)
                .child(e.clone())
                .into_any_element(),
            _ => div().into_any_element(),
        };
        div()
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::clear))
            .on_action(cx.listener(Self::open_find))
            .on_action(cx.listener(Self::close_find))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|this, ev, w, cx| this.other_down(1, ev, w, cx)),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, ev, w, cx| this.other_down(2, ev, w, cx)),
            )
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::mouse_up))
            .on_scroll(cx.listener(Self::scroll))
            .size_full()
            .flex()
            .flex_col()
            .bg(t.bg)
            .font_family(FONT_MONO) // type: editor.*
            .cursor_text()
            .children(find_bar)
            .children(self.context_menu(&t, cx))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h(px(0.))
                    .m(px(8.))
                    .overflow_hidden()
                    .child(body)
                    .child(
                        canvas(
                            move |b, _, _| {
                                bounds_cell.set(Some(b));
                                b
                            },
                            move |b, _, window, cx| {
                                window.handle_input(
                                    &focus,
                                    ElementInputHandler::new(b, entity),
                                    cx,
                                );
                            },
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                    ),
            )
    }
}

#[cfg(test)]
mod menu_tests {
    use super::*;

    #[test]
    fn menu_hints_match_the_terminal_bindings() {
        // Plain Ctrl+C is the shell's interrupt, so copy is Ctrl+Shift+C.
        let (copy, clear) = if cfg!(target_os = "macos") {
            ("⌘C", Some("⌘K"))
        } else {
            ("Ctrl+Shift+C", None)
        };
        assert_eq!(menu_keys("C").as_deref(), Some(copy));
        assert_eq!(clear_keys().as_deref(), clear);
        // Every hint is a real binding.
        let bound: Vec<_> = key_bindings().into_iter().map(|(k, _)| k).collect();
        assert!(bound.contains(&"ctrl-shift-c") && bound.contains(&"cmd-c"));
        assert!(bound.contains(&"cmd-k"));
    }
}
