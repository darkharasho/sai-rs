//! Terminal sessions on alacritty_terminal: a PTY running the user's shell,
//! its I/O event loop, and plain-data grid snapshots for the UI to draw.

use std::{
    borrow::Cow,
    collections::HashMap,
    io,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

pub use alacritty_terminal::term::TermMode;
use alacritty_terminal::{
    event::{Event, EventListener, WindowSize},
    event_loop::{EventLoop, EventLoopSender, Msg},
    grid::{Dimensions, Scroll},
    index::{Boundary, Column, Direction, Line, Point, Side},
    selection::{Selection, SelectionType},
    sync::FairMutex,
    term::{
        Config, Term,
        cell::Flags,
        search::{Match, RegexSearch},
    },
    tty,
    vte::ansi::{Color, CursorShape, NamedColor, Rgb},
};

#[derive(Debug, Clone)]
pub enum TermEvent {
    /// New output; redraw.
    Wakeup,
    Title(String),
    Bell,
    /// The shell exited.
    Exit,
    /// The program asked to put text on the clipboard (OSC 52).
    Copy(String),
}

#[derive(Clone)]
struct Listener {
    /// Unbounded, so Exit, Title and Copy are never dropped; wakeups are
    /// coalesced through `wake_pending` instead of filling it.
    tx: async_channel::Sender<TermEvent>,
    /// A `Wakeup` is queued and not yet handled.
    wake_pending: Arc<AtomicBool>,
    /// Set once the event loop exists, for replies the terminal writes back.
    pty: Arc<Mutex<Option<EventLoopSender>>>,
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        let ev = match event {
            Event::Wakeup | Event::MouseCursorDirty | Event::CursorBlinkingChange => {
                if self.wake_pending.swap(true, Ordering::AcqRel) {
                    return; // One is already on its way.
                }
                TermEvent::Wakeup
            }
            Event::Title(t) => TermEvent::Title(t),
            Event::ResetTitle => TermEvent::Title(String::new()),
            Event::Bell => TermEvent::Bell,
            Event::Exit | Event::ChildExit(_) => TermEvent::Exit,
            Event::ClipboardStore(_, text) => TermEvent::Copy(text),
            Event::PtyWrite(text) => {
                if let Some(s) = self.pty.lock().unwrap().as_ref() {
                    let _ = s.send(Msg::Input(Cow::Owned(text.into_bytes())));
                }
                return;
            }
            // Clipboard reads, colour and size queries aren't supported yet.
            _ => return,
        };
        let _ = self.tx.try_send(ev);
    }
}

#[derive(Clone, Copy)]
struct Size {
    cols: usize,
    rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// Colours the UI wants: 16 ANSI colours plus defaults. Values above
/// `0xffffff` may stand for colours the caller fills in later (sai link
/// sends ANSI indices and "default" that way); they come back unchanged in
/// runs, also for dim text.
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub ansi: [u32; 16],
    pub fg: u32,
    pub bg: u32,
    pub cursor: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub text: String,
    /// Columns this run covers (wide chars count 2).
    pub cols: usize,
    pub fg: u32,
    /// `None` = default background.
    pub bg: Option<u32>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub rows: Vec<Vec<Run>>,
    pub cols: usize,
    /// (row, col) in the visible grid, when visible.
    pub cursor: Option<(usize, usize)>,
    pub cursor_block: bool,
    /// Selected (row, col range) spans in visible coordinates.
    pub selection: Vec<(usize, std::ops::Range<usize>)>,
    pub display_offset: usize,
    pub mode: TermMode,
}

pub struct Terminal {
    term: Arc<FairMutex<Term<Listener>>>,
    sender: EventLoopSender,
    size: Size,
    pub events: async_channel::Receiver<TermEvent>,
    wake_pending: Arc<AtomicBool>,
    /// Scrollback search: the query, its compiled form, and the last match.
    search: Mutex<Option<(String, RegexSearch, Option<Match>)>>,
}

fn rgb(c: Rgb) -> u32 {
    (u32::from(c.r) << 16) | (u32::from(c.g) << 8) | u32::from(c.b)
}

/// xterm 256-colour table entry.
fn indexed(i: u8, p: &Palette) -> u32 {
    match i {
        0..=15 => p.ansi[i as usize],
        16..=231 => {
            let i = i - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + v as u32 * 40 };
            (level(i / 36) << 16) | (level((i / 6) % 6) << 8) | level(i % 6)
        }
        232..=255 => {
            let v = 8 + (i as u32 - 232) * 10;
            (v << 16) | (v << 8) | v
        }
    }
}

fn resolve(
    c: Color,
    p: &Palette,
    colors: &alacritty_terminal::term::color::Colors,
    bold: bool,
) -> Option<u32> {
    match c {
        Color::Spec(rgb_) => Some(rgb(rgb_)),
        Color::Indexed(i) => {
            let i = if bold && i < 8 { i + 8 } else { i };
            Some(colors[i as usize].map(rgb).unwrap_or_else(|| indexed(i, p)))
        }
        Color::Named(n) => {
            if let Some(set) = colors[n] {
                return Some(rgb(set));
            }
            let ix = n as usize;
            match n {
                NamedColor::Foreground | NamedColor::BrightForeground => Some(p.fg),
                NamedColor::Background => None,
                NamedColor::Cursor => Some(p.cursor),
                NamedColor::DimForeground => Some(p.fg),
                _ if ix < 16 => {
                    let ix = if bold && ix < 8 { ix + 8 } else { ix };
                    Some(p.ansi[ix])
                }
                _ if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize)
                    .contains(&ix) =>
                {
                    Some(p.ansi[ix - NamedColor::DimBlack as usize])
                }
                _ => Some(p.fg),
            }
        }
    }
}

/// The user's login shell.
pub fn default_shell() -> Option<String> {
    #[cfg(unix)]
    {
        if sai_host::flatpak() {
            return sai_host::host_shell().or_else(|| Some("/bin/sh".into()));
        }
        std::env::var("SHELL").ok().filter(|s| !s.is_empty())
    }
    #[cfg(windows)]
    {
        Some("powershell.exe".to_string())
    }
}

impl Terminal {
    pub fn spawn(
        cwd: PathBuf,
        shell: Option<String>,
        cols: usize,
        rows: usize,
        extra_env: &[(String, String)],
    ) -> io::Result<Self> {
        let size = Size {
            cols: cols.max(2),
            rows: rows.max(2),
        };
        let (tx, rx) = async_channel::unbounded();
        let pty_slot = Arc::new(Mutex::new(None));
        let wake_pending = Arc::new(AtomicBool::new(false));
        let listener = Listener {
            tx,
            wake_pending: wake_pending.clone(),
            pty: pty_slot.clone(),
        };
        let mut env = HashMap::new();
        env.insert("TERM".to_string(), "xterm-256color".to_string());
        env.insert("COLORTERM".to_string(), "truecolor".to_string());
        env.insert("TERM_PROGRAM".to_string(), "sai-rs".to_string());
        for (k, v) in extra_env {
            env.insert(k.clone(), v.clone());
        }
        // In a Flatpak the shell runs on the host; the env has to go along.
        let shell = shell.or_else(default_shell).map(|s| {
            let vars: Vec<(&str, &str)> =
                env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            let (program, args) = sai_host::wrap(std::ffi::OsStr::new(&s), &vars);
            let args = args
                .into_iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            tty::Shell::new(program.to_string_lossy().into_owned(), args)
        });
        let options = tty::Options {
            shell,
            working_directory: Some(cwd),
            drain_on_exit: true,
            env,
            #[cfg(windows)]
            escape_args: true,
        };
        let window = WindowSize {
            num_lines: size.rows as u16,
            num_cols: size.cols as u16,
            cell_width: 8,
            cell_height: 16,
        };
        let pty = tty::new(&options, window, 0)?;
        let term = Arc::new(FairMutex::new(Term::new(
            Config::default(),
            &size,
            listener.clone(),
        )));
        let event_loop = EventLoop::new(term.clone(), listener, pty, true, false)?;
        let sender = event_loop.channel();
        *pty_slot.lock().unwrap() = Some(sender.clone());
        event_loop.spawn();
        Ok(Self {
            term,
            sender,
            size,
            events: rx,
            wake_pending,
            search: Mutex::new(None),
        })
    }

    /// Call when handling a batch of events: output after this sends a
    /// fresh `Wakeup`.
    pub fn clear_wakeup(&self) {
        self.wake_pending.store(false, Ordering::Release);
    }

    pub fn write(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        let _ = self.sender.send(Msg::Input(bytes.into()));
    }

    /// Paste text, honouring bracketed-paste mode.
    pub fn paste(&self, text: &str) {
        let bracketed = self.term.lock().mode().contains(TermMode::BRACKETED_PASTE);
        let text = text.replace("\r\n", "\r").replace('\n', "\r");
        if bracketed {
            self.write(format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', "")).into_bytes());
        } else {
            self.write(text.into_bytes());
        }
        self.scroll_to_bottom();
    }

    pub fn mode(&self) -> TermMode {
        *self.term.lock().mode()
    }

    pub fn size(&self) -> (usize, usize) {
        (self.size.cols, self.size.rows)
    }

    pub fn resize(&mut self, cols: usize, rows: usize, cell_w: f32, cell_h: f32) {
        let cols = cols.max(2);
        let rows = rows.max(2);
        if cols == self.size.cols && rows == self.size.rows {
            return;
        }
        self.size = Size { cols, rows };
        self.term.lock().resize(self.size);
        let _ = self.sender.send(Msg::Resize(WindowSize {
            num_lines: rows as u16,
            num_cols: cols as u16,
            cell_width: cell_w.max(1.) as u16,
            cell_height: cell_h.max(1.) as u16,
        }));
    }

    /// Scroll the viewport into history (positive = up).
    pub fn scroll(&self, lines: i32) {
        self.term.lock().scroll_display(Scroll::Delta(lines));
    }

    pub fn scroll_to_bottom(&self) {
        self.term.lock().scroll_display(Scroll::Bottom);
    }

    fn point(&self, row: usize, col: usize) -> Point {
        let term = self.term.lock();
        let offset = term.grid().display_offset() as i32;
        Point::new(
            Line(row as i32 - offset),
            Column(col.min(self.size.cols - 1)),
        )
    }

    pub fn start_selection(&self, row: usize, col: usize, kind: u8) {
        let p = self.point(row, col);
        let ty = match kind {
            2 => SelectionType::Semantic,
            3 => SelectionType::Lines,
            _ => SelectionType::Simple,
        };
        self.term.lock().selection = Some(Selection::new(ty, p, Side::Left));
    }

    pub fn update_selection(&self, row: usize, col: usize) {
        let p = self.point(row, col);
        let mut term = self.term.lock();
        if let Some(sel) = term.selection.as_mut() {
            sel.update(p, Side::Right);
        }
    }

    /// The link under a cell: an OSC 8 hyperlink, or a plain http(s) URL
    /// in the text.
    pub fn link_at(&self, row: usize, col: usize) -> Option<String> {
        let p = self.point(row, col);
        let term = self.term.lock();
        let grid = term.grid();
        if let Some(h) = grid[p].hyperlink() {
            return Some(h.uri().to_string());
        }
        let line: String = (0..self.size.cols)
            .map(|c| grid[Point::new(p.line, Column(c))].c)
            .collect();
        url_at(&line, col)
    }

    /// Find `query` (plain text; case-insensitive unless it has capitals)
    /// in the scrollback, older matches first when `older`. Selects the
    /// match and scrolls to it. Returns whether one was found.
    pub fn search(&self, query: &str, older: bool) -> bool {
        if query.is_empty() {
            return false;
        }
        let mut state = self.search.lock().unwrap_or_else(|e| e.into_inner());
        if state.as_ref().is_none_or(|(q, _, _)| q != query) {
            let Ok(regex) = RegexSearch::new(&escape_regex(query)) else {
                return false;
            };
            *state = Some((query.to_string(), regex, None));
        }
        let (_, regex, last) = state.as_mut().expect("set above");
        let mut term = self.term.lock();
        let dir = if older {
            Direction::Left
        } else {
            Direction::Right
        };
        let origin = match last.as_ref() {
            Some(m) if older => m.start().sub(&*term, Boundary::Grid, 1),
            Some(m) => m.end().add(&*term, Boundary::Grid, 1),
            None => {
                // Start at the bottom of the screen going up.
                Point::new(
                    Line(term.screen_lines() as i32 - 1),
                    Column(self.size.cols.saturating_sub(1)),
                )
            }
        };
        let side = if older { Side::Right } else { Side::Left };
        let Some(m) = term.search_next(regex, origin, dir, side, None) else {
            return false;
        };
        term.scroll_to_point(*m.start());
        let mut sel = Selection::new(SelectionType::Simple, *m.start(), Side::Left);
        sel.update(*m.end(), Side::Right);
        term.selection = Some(sel);
        *last = Some(m);
        true
    }

    /// Forget the search position (the next search starts from the bottom).
    pub fn end_search(&self) {
        *self.search.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    pub fn clear_selection(&self) {
        self.term.lock().selection = None;
    }

    pub fn selection_text(&self) -> Option<String> {
        self.term
            .lock()
            .selection_to_string()
            .filter(|s| !s.is_empty())
    }

    pub fn snapshot(&self, p: &Palette) -> Snapshot {
        let term = self.term.lock();
        let content = term.renderable_content();
        let cols = self.size.cols;
        let rows_n = self.size.rows;
        let offset = content.display_offset;
        let mut rows: Vec<Vec<Run>> = vec![Vec::new(); rows_n];
        let colors = content.colors;
        for item in content.display_iter {
            let row = (item.point.line.0 + offset as i32) as usize;
            if row >= rows_n {
                continue;
            }
            push_cell(&mut rows[row], item.cell, p, colors);
        }
        let cursor_point = content.cursor.point;
        let crow = cursor_point.line.0 + offset as i32;
        let cursor =
            (content.cursor.shape != CursorShape::Hidden && crow >= 0 && (crow as usize) < rows_n)
                .then_some((crow as usize, cursor_point.column.0));
        let selection = content
            .selection
            .map(|sel| {
                let mut spans = Vec::new();
                let start_row = sel.start.line.0 + offset as i32;
                let end_row = sel.end.line.0 + offset as i32;
                for r in start_row.max(0)..=end_row.min(rows_n as i32 - 1) {
                    let a = if r == start_row || sel.is_block {
                        sel.start.column.0
                    } else {
                        0
                    };
                    let b = if r == end_row || sel.is_block {
                        sel.end.column.0 + 1
                    } else {
                        cols
                    };
                    spans.push((r as usize, a..b.min(cols)));
                }
                spans
            })
            .unwrap_or_default();
        Snapshot {
            rows,
            cols,
            cursor,
            cursor_block: matches!(content.cursor.shape, CursorShape::Block),
            selection,
            display_offset: offset,
            mode: content.mode,
        }
    }
    /// Lines of history kept above the screen.
    pub fn history_size(&self) -> usize {
        self.term.lock().grid().history_size()
    }

    /// The screen as the program drew it (at the bottom, whatever the
    /// view is scrolled to), and the last `history` lines above it, taken
    /// together: for mirroring the terminal elsewhere (sai link).
    pub fn mirror(&self, p: &Palette, history: usize) -> Mirror {
        let term = self.term.lock();
        let grid = term.grid();
        let colors = term.colors();
        let cols = self.size.cols.min(grid.columns());
        let rows_n = grid.screen_lines();
        let history_size = grid.history_size();
        let line_runs = |line: i32| {
            let mut runs = Vec::new();
            let row = &grid[Line(line)];
            for col in 0..cols {
                push_cell(&mut runs, &row[Column(col)], p, colors);
            }
            runs
        };
        let n = history.min(history_size) as i32;
        let history = (-n..0).map(line_runs).collect();
        let rows = (0..rows_n as i32).map(line_runs).collect();
        let mode = *term.mode();
        let point = grid.cursor.point;
        let cursor = (mode.contains(TermMode::SHOW_CURSOR)
            && point.line.0 >= 0
            && (point.line.0 as usize) < rows_n)
            .then_some((point.line.0 as usize, point.column.0));
        Mirror {
            screen: Snapshot {
                rows,
                cols,
                cursor,
                cursor_block: true,
                selection: Vec::new(),
                display_offset: 0,
                mode,
            },
            history,
            history_size,
        }
    }
}

/// What [`Terminal::mirror`] returns.
#[derive(Clone, Debug)]
pub struct Mirror {
    /// The screen at the bottom: no selection, `display_offset` 0.
    pub screen: Snapshot,
    /// The last lines of history, oldest first, just above the screen.
    pub history: Vec<Vec<Run>>,
    /// All the lines of history there are (the active screen's: the
    /// alternate screen has none).
    pub history_size: usize,
}

/// Add one cell to a line's runs, joining it to the last run when they
/// look the same.
fn push_cell(
    line: &mut Vec<Run>,
    cell: &alacritty_terminal::term::cell::Cell,
    p: &Palette,
    colors: &alacritty_terminal::term::color::Colors,
) {
    if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
        return;
    }
    let bold = cell.flags.contains(Flags::BOLD);
    let mut fg = resolve(cell.fg, p, colors, bold).unwrap_or(p.fg);
    let mut bg = resolve(cell.bg, p, colors, false);
    if cell.flags.contains(Flags::INVERSE) {
        let f = fg;
        fg = bg.unwrap_or(p.bg);
        bg = Some(f);
    }
    if cell.flags.contains(Flags::DIM) {
        fg = dim(fg);
    }
    let width = if cell.flags.contains(Flags::WIDE_CHAR) {
        2
    } else {
        1
    };
    let ch = if cell.flags.contains(Flags::HIDDEN) || cell.c == '\0' {
        ' '
    } else {
        cell.c
    };
    let italic = cell.flags.contains(Flags::ITALIC);
    let underline = cell.flags.intersects(Flags::ALL_UNDERLINES);
    match line.last_mut() {
        Some(r)
            if r.fg == fg
                && r.bg == bg
                && r.bold == bold
                && r.italic == italic
                && r.underline == underline =>
        {
            r.text.push(ch);
            if let Some(z) = cell.zerowidth() {
                r.text.extend(z);
            }
            r.cols += width;
        }
        _ => {
            let mut text = String::from(ch);
            if let Some(z) = cell.zerowidth() {
                text.extend(z);
            }
            line.push(Run {
                text,
                cols: width,
                fg,
                bg,
                bold,
                italic,
                underline,
            });
        }
    }
}

/// Dimmed text: two thirds of each channel. Colours above `0xffffff` are
/// placeholders a caller resolves itself (see [`Palette`]): left alone.
fn dim(c: u32) -> u32 {
    if c > 0xff_ffff {
        return c;
    }
    let f = |v: u32| v * 2 / 3;
    (f(c >> 16 & 0xff) << 16) | (f(c >> 8 & 0xff) << 8) | f(c & 0xff)
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.sender.send(Msg::Shutdown);
    }
}

/// Bytes a key press sends to the PTY. `key` uses GPUI's key names.
pub fn key_bytes(
    key: &str,
    ctrl: bool,
    alt: bool,
    shift: bool,
    app_cursor: bool,
    text: Option<&str>,
) -> Option<Vec<u8>> {
    let csi = |s: &str| format!("\x1b[{s}").into_bytes();
    let ss3 = |s: &str| format!("\x1bO{s}").into_bytes();
    let modifier = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(ctrl);
    let arrow = |c: &str| {
        if modifier > 1 {
            csi(&format!("1;{modifier}{c}"))
        } else if app_cursor {
            ss3(c)
        } else {
            csi(c)
        }
    };
    let tilde = |n: u8| {
        if modifier > 1 {
            csi(&format!("{n};{modifier}~"))
        } else {
            csi(&format!("{n}~"))
        }
    };
    let mut out = match key {
        "enter" => b"\r".to_vec(),
        "tab" if shift => csi("Z"),
        "tab" => b"\t".to_vec(),
        "backspace" if ctrl => b"\x08".to_vec(),
        "backspace" => b"\x7f".to_vec(),
        "escape" => b"\x1b".to_vec(),
        "up" => arrow("A"),
        "down" => arrow("B"),
        "right" => arrow("C"),
        "left" => arrow("D"),
        "home" => arrow("H"),
        "end" => arrow("F"),
        "insert" => tilde(2),
        "delete" => tilde(3),
        "pageup" => tilde(5),
        "pagedown" => tilde(6),
        "f1" => ss3("P"),
        "f2" => ss3("Q"),
        "f3" => ss3("R"),
        "f4" => ss3("S"),
        "f5" => tilde(15),
        "f6" => tilde(17),
        "f7" => tilde(18),
        "f8" => tilde(19),
        "f9" => tilde(20),
        "f10" => tilde(21),
        "f11" => tilde(23),
        "f12" => tilde(24),
        "space" if ctrl => vec![0],
        _ if ctrl && key.chars().count() == 1 => {
            let c = key.chars().next()?.to_ascii_lowercase();
            match c {
                'a'..='z' => vec![(c as u8) & 0x1f],
                '[' | '3' => vec![0x1b],
                '\\' | '4' => vec![0x1c],
                ']' | '5' => vec![0x1d],
                '^' | '6' => vec![0x1e],
                '_' | '-' | '7' => vec![0x1f],
                '@' | '2' => vec![0],
                '/' => vec![0x1f],
                _ => return None,
            }
        }
        // Alt often comes without text (Linux); use the key itself.
        _ if alt && key.chars().count() == 1 => match text.filter(|t| !t.is_empty()) {
            Some(t) => t.as_bytes().to_vec(),
            None if shift => key.to_uppercase().into_bytes(),
            None => key.as_bytes().to_vec(),
        },
        _ => text.filter(|t| !t.is_empty())?.as_bytes().to_vec(),
    };
    // Keys whose sequence already carries the modifiers (CSI 1;m X,
    // CSI n;m ~) and function keys don't take the ESC prefix; everything
    // else does, Ctrl+Alt combos included (ESC then the control byte).
    let encodes_mods = matches!(
        key,
        "up" | "down"
            | "left"
            | "right"
            | "home"
            | "end"
            | "insert"
            | "delete"
            | "pageup"
            | "pagedown"
    ) || is_function_key(key);
    if alt && !encodes_mods {
        out.insert(0, 0x1b);
    }
    Some(out)
}

/// `f1`..`f12` (not the letter `f`).
fn is_function_key(key: &str) -> bool {
    key.strip_prefix('f')
        .and_then(|n| n.parse::<u8>().ok())
        .is_some_and(|n| (1..=24).contains(&n))
}

/// What a wheel step sends to a full-screen app that takes arrows for
/// scrolling (alternate scroll mode): SS3 arrows in application cursor
/// mode, CSI otherwise.
pub fn wheel_arrow(up: bool, app_cursor: bool) -> &'static [u8] {
    match (up, app_cursor) {
        (true, true) => b"\x1bOA",
        (false, true) => b"\x1bOB",
        (true, false) => b"\x1b[A",
        (false, false) => b"\x1b[B",
    }
}

/// A mouse event for an app that asked for mouse reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseEvent {
    /// Button 0 left, 1 middle, 2 right.
    Press(u8),
    Release(u8),
    /// Motion, with the button held if any.
    Move(Option<u8>),
    WheelUp,
    WheelDown,
}

/// Whether the app in the terminal wants mouse events.
pub fn wants_mouse(mode: TermMode) -> bool {
    mode.intersects(TermMode::MOUSE_MODE)
}

/// Encode a mouse report (xterm protocol, SGR or UTF-8 or legacy as the
/// app asked). `col`/`row` are 0-based cells. `None` when the mode doesn't
/// want this event.
pub fn mouse_report(
    mode: TermMode,
    ev: MouseEvent,
    col: usize,
    row: usize,
    shift: bool,
    alt: bool,
    ctrl: bool,
) -> Option<Vec<u8>> {
    if !wants_mouse(mode) {
        return None;
    }
    let (mut cb, release) = match ev {
        MouseEvent::Press(b) => (b as u32, false),
        MouseEvent::Release(b) => (b as u32, true),
        MouseEvent::Move(held) => {
            match held {
                Some(_) if mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION) => {}
                None if mode.contains(TermMode::MOUSE_MOTION) => {}
                _ => return None,
            }
            (32 + held.map(u32::from).unwrap_or(3), false)
        }
        MouseEvent::WheelUp => (64, false),
        MouseEvent::WheelDown => (65, false),
    };
    if shift {
        cb += 4;
    }
    if alt {
        cb += 8;
    }
    if ctrl {
        cb += 16;
    }
    let (x, y) = (col as u32 + 1, row as u32 + 1);
    if mode.contains(TermMode::SGR_MOUSE) {
        return Some(format!("\x1b[<{cb};{x};{y}{}", if release { 'm' } else { 'M' }).into_bytes());
    }
    // Legacy encodings can't say which button was released.
    let cb = if release { 3 + (cb & !3) } else { cb };
    let mut out = b"\x1b[M".to_vec();
    if mode.contains(TermMode::UTF8_MOUSE) {
        for v in [32 + cb, 32 + x, 32 + y] {
            let c = char::from_u32(v)?;
            let mut buf = [0u8; 4];
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
        }
    } else {
        if x > 223 || y > 223 {
            return None; // Too far for the one-byte encoding.
        }
        out.extend([(32 + cb) as u8, (32 + x) as u8, (32 + y) as u8]);
    }
    Some(out)
}

fn escape_regex(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if "\\.^$|?*+()[]{}".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The http(s) URL in `line` covering char column `col`, if any.
pub fn url_at(line: &str, col: usize) -> Option<String> {
    let chars: Vec<char> = line.chars().collect();
    let text: String = chars.iter().collect();
    let mut search = 0;
    while let Some(rel) = text[search..].find("http") {
        let start_b = search + rel;
        search = start_b + 4;
        let rest = &text[start_b..];
        if !(rest.starts_with("http://") || rest.starts_with("https://")) {
            continue;
        }
        let start = text[..start_b].chars().count();
        let mut end = start;
        while end < chars.len() && !chars[end].is_whitespace() && !"\"'<>`\0".contains(chars[end]) {
            end += 1;
        }
        // Trailing punctuation usually ends the sentence, not the URL.
        while end > start && ".,;:!?)]}".contains(chars[end - 1]) {
            let c = chars[end - 1];
            let open = match c {
                ')' => '(',
                ']' => '[',
                '}' => '{',
                _ => '\0',
            };
            // Keep a closing bracket the URL itself opened (wiki links).
            if open != '\0' && chars[start..end - 1].contains(&open) {
                break;
            }
            end -= 1;
        }
        if (start..end).contains(&col) {
            return Some(chars[start..end].iter().collect());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn keys_map_to_escape_sequences() {
        assert_eq!(
            key_bytes("enter", false, false, false, false, None).unwrap(),
            b"\r"
        );
        assert_eq!(
            key_bytes("c", true, false, false, false, Some("c")).unwrap(),
            vec![3]
        );
        assert_eq!(
            key_bytes("up", false, false, false, false, None).unwrap(),
            b"\x1b[A"
        );
        assert_eq!(
            key_bytes("up", false, false, false, true, None).unwrap(),
            b"\x1bOA"
        );
        assert_eq!(
            key_bytes("left", true, false, false, false, None).unwrap(),
            b"\x1b[1;5D"
        );
        assert_eq!(
            key_bytes("b", false, true, false, false, Some("b")).unwrap(),
            b"\x1bb"
        );
        assert_eq!(
            key_bytes("a", false, false, false, false, Some("A")).unwrap(),
            b"A"
        );
        // Alt+F is a letter, not a function key.
        assert_eq!(
            key_bytes("f", false, true, false, false, Some("f")).unwrap(),
            b"\x1bf"
        );
        assert_eq!(
            key_bytes("f", false, true, false, false, None).unwrap(),
            b"\x1bf"
        );
        assert_eq!(
            key_bytes("f5", false, true, false, false, None).unwrap(),
            b"\x1b[15;3~"
        );
        // Ctrl+Alt+B: ESC then ^B.
        assert_eq!(
            key_bytes("b", true, true, false, false, Some("b")).unwrap(),
            b"\x1b\x02"
        );
        assert_eq!(
            key_bytes("delete", false, true, false, false, None).unwrap(),
            b"\x1b[3;3~"
        );
        assert_eq!(wheel_arrow(true, true), b"\x1bOA");
    }

    #[test]
    fn color_cube() {
        let p = Palette {
            ansi: [0; 16],
            fg: 1,
            bg: 2,
            cursor: 3,
        };
        assert_eq!(indexed(16, &p), 0);
        assert_eq!(indexed(231, &p), 0xffffff);
        assert_eq!(indexed(232, &p), 0x080808);
    }

    #[cfg(unix)]
    #[test]
    fn runs_a_shell_command() {
        let t = Terminal::spawn(std::env::temp_dir(), Some("/bin/sh".into()), 80, 24, &[]).unwrap();
        t.write(b"echo sai-term-$((40+2))\r".to_vec());
        let p = Palette {
            ansi: [0; 16],
            fg: 0xffffff,
            bg: 0,
            cursor: 0xffffff,
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let snap = t.snapshot(&p);
            let text: String = snap
                .rows
                .iter()
                .map(|r| r.iter().map(|x| x.text.as_str()).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n");
            if text.contains("sai-term-42") {
                break;
            }
            assert!(Instant::now() < deadline, "no output:\n{text}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[cfg(unix)]
    #[test]
    fn passes_extra_env() {
        let t = Terminal::spawn(
            std::env::temp_dir(),
            Some("/bin/sh".into()),
            80,
            24,
            &[("SAI_T".into(), "42".into())],
        )
        .unwrap();
        t.write(b"echo sai-env-$SAI_T\r".to_vec());
        let p = Palette {
            ansi: [0; 16],
            fg: 0xffffff,
            bg: 0,
            cursor: 0xffffff,
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let snap = t.snapshot(&p);
            let text: String = snap
                .rows
                .iter()
                .map(|r| r.iter().map(|x| x.text.as_str()).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n");
            if text.contains("sai-env-42") {
                break;
            }
            assert!(Instant::now() < deadline, "no output:\n{text}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The mirror shows the bottom whatever the view is scrolled to, with
    /// the history just above it; placeholder colours stay as they are.
    #[cfg(unix)]
    #[test]
    fn mirror_is_the_bottom_with_history() {
        let t = Terminal::spawn(std::env::temp_dir(), Some("/bin/sh".into()), 40, 10, &[]).unwrap();
        t.write(b"seq 1 30; echo sai-done\r".to_vec());
        let p = Palette {
            ansi: std::array::from_fn(|i| 0x100_0000 | i as u32),
            fg: 0x100_0100,
            bg: 0x100_0101,
            cursor: 0,
        };
        let text = |r: &Vec<Run>| r.iter().map(|x| x.text.as_str()).collect::<String>();
        let deadline = Instant::now() + Duration::from_secs(5);
        let m = loop {
            let m = t.mirror(&p, 50);
            if m.screen
                .rows
                .iter()
                .any(|r| text(r).starts_with("sai-done"))
            {
                break m;
            }
            assert!(Instant::now() < deadline, "no output");
            std::thread::sleep(Duration::from_millis(50));
        };
        assert_eq!(m.screen.rows.len(), 10);
        assert_eq!(m.history.len(), m.history_size.min(50));
        assert!(m.history_size >= 20, "{}", m.history_size);
        let all: Vec<String> = m.history.iter().chain(&m.screen.rows).map(text).collect();
        let at = |s: &str| all.iter().position(|l| l.trim_end() == s).unwrap();
        assert_eq!(at("2"), at("1") + 1, "{all:?}");
        assert_eq!(at("30"), at("1") + 29);
        assert!(
            m.screen.rows[0]
                .iter()
                .all(|r| r.fg == p.fg && r.bg.is_none())
        );
        // Scrolling the view back doesn't move the mirror.
        t.scroll(5);
        let again = t.mirror(&p, 0);
        assert_eq!(again.screen.rows, m.screen.rows);
        assert!(again.history.is_empty());
        assert_eq!(dim(p.fg), p.fg);
    }

    #[test]
    fn mouse_reports() {
        use super::{MouseEvent::*, TermMode, mouse_report};
        let sgr = TermMode::MOUSE_REPORT_CLICK | TermMode::SGR_MOUSE;
        assert_eq!(
            mouse_report(sgr, Press(0), 4, 9, false, false, false).unwrap(),
            b"\x1b[<0;5;10M"
        );
        assert_eq!(
            mouse_report(sgr, Release(0), 4, 9, false, false, false).unwrap(),
            b"\x1b[<0;5;10m"
        );
        assert_eq!(
            mouse_report(sgr, WheelUp, 0, 0, false, false, true).unwrap(),
            b"\x1b[<80;1;1M"
        );
        // Click-only mode ignores motion; drag mode reports it with a button held.
        assert_eq!(
            mouse_report(sgr, Move(Some(0)), 1, 1, false, false, false),
            None
        );
        let drag = sgr | TermMode::MOUSE_DRAG;
        assert_eq!(
            mouse_report(drag, Move(Some(0)), 1, 1, false, false, false).unwrap(),
            b"\x1b[<32;2;2M"
        );
        assert_eq!(
            mouse_report(drag, Move(None), 1, 1, false, false, false),
            None
        );
        // Legacy X10-style bytes.
        let legacy = TermMode::MOUSE_REPORT_CLICK;
        assert_eq!(
            mouse_report(legacy, Press(2), 0, 0, false, false, false).unwrap(),
            vec![0x1b, b'[', b'M', 34, 33, 33]
        );
        assert_eq!(
            mouse_report(legacy, Release(2), 0, 0, false, false, false).unwrap(),
            vec![0x1b, b'[', b'M', 35, 33, 33]
        );
        assert_eq!(
            mouse_report(TermMode::empty(), Press(0), 0, 0, false, false, false),
            None
        );
    }

    #[test]
    fn urls_in_text() {
        use super::url_at;
        let line = "see https://example.com/a?b=1. and (http://x.y/z)";
        assert_eq!(
            url_at(line, 6).as_deref(),
            Some("https://example.com/a?b=1")
        );
        assert_eq!(url_at(line, 2), None);
        assert_eq!(url_at(line, 40).as_deref(), Some("http://x.y/z"));
        assert_eq!(
            url_at("https://en.wikipedia.org/wiki/Rust_(language) x", 10).as_deref(),
            Some("https://en.wikipedia.org/wiki/Rust_(language)")
        );
    }
}
