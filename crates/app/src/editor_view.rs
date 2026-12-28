//! Code editor: rope buffer, tree-sitter highlighting, one cursor with a
//! selection, undo/redo, clipboard, IME, mouse selection, save.
//!
//! Layout assumes the monospace UI font: a column is `char_w` wide, so
//! cursor and hit-testing are arithmetic. Tabs expand to `tab_size` columns.
//! `Bench` mode scrolls the whole file one viewport per frame and reports
//! frame-time percentiles, then quits.

use std::{
    cell::Cell,
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant, SystemTime},
};

use gpui::{
    AnyElement, App, Bounds, ClipboardItem, Context, DispatchPhase, ElementInputHandler,
    EntityInputHandler, FocusHandle, Focusable, Hsla, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, ScrollEvent, ScrollStrategy, SharedString, StyledText, Task,
    TextRun, UTF16Selection, UniformListScrollHandle, Window, actions, canvas, div, font, point,
    prelude::*, px, size, uniform_list,
};
use sai_buffer::{Buffer, EditInfo, is_word_char};
use sai_syntax::{Highlight, Span, Syntax};
use sai_theme::{FONT_MONO, Theme};

use crate::app_settings::AppSettings;

mod dirty;
mod find;
mod marks;
mod multi;
mod pairs;
mod save;
pub(crate) mod wrap;

actions!(
    editor,
    [
        MoveLeft,
        MoveRight,
        MoveUp,
        MoveDown,
        SelectLeft,
        SelectRight,
        SelectUp,
        SelectDown,
        WordLeft,
        WordRight,
        SelectWordLeft,
        SelectWordRight,
        LineStart,
        LineEnd,
        SelectLineStart,
        SelectLineEnd,
        PageUp,
        PageDown,
        DocStart,
        DocEnd,
        SelectDocStart,
        SelectDocEnd,
        Backspace,
        Delete,
        DeleteWordLeft,
        DeleteWordRight,
        Newline,
        Indent,
        Outdent,
        Undo,
        Redo,
        Copy,
        Cut,
        Paste,
        SelectAll,
        DuplicateLine,
        DeleteLine,
        ToggleComment,
        /// Save the file.
        Save,
        /// Find in this file.
        Find,
        /// Find and replace in this file.
        FindReplace,
        FindNext,
        FindPrev,
        CloseFind,
        /// Wrap long lines to the pane width.
        ToggleSoftWrap,
        /// Show who last changed the cursor line.
        ToggleInlineBlame,
        /// Add a cursor on the line above.
        AddCursorAbove,
        /// Add a cursor on the line below.
        AddCursorBelow,
        /// Select the word, then add a cursor at its next occurrence.
        SelectNextOccurrence,
    ]
);

pub const CONTEXT: &str = "Editor";

pub fn key_bindings() -> Vec<(&'static str, Box<dyn gpui::Action>)> {
    vec![
        ("left", Box::new(MoveLeft)),
        ("right", Box::new(MoveRight)),
        ("up", Box::new(MoveUp)),
        ("down", Box::new(MoveDown)),
        ("shift-left", Box::new(SelectLeft)),
        ("shift-right", Box::new(SelectRight)),
        ("shift-up", Box::new(SelectUp)),
        ("shift-down", Box::new(SelectDown)),
        ("ctrl-left", Box::new(WordLeft)),
        ("ctrl-right", Box::new(WordRight)),
        ("alt-left", Box::new(WordLeft)),
        ("alt-right", Box::new(WordRight)),
        ("ctrl-shift-left", Box::new(SelectWordLeft)),
        ("ctrl-shift-right", Box::new(SelectWordRight)),
        ("alt-shift-left", Box::new(SelectWordLeft)),
        ("alt-shift-right", Box::new(SelectWordRight)),
        ("home", Box::new(LineStart)),
        ("end", Box::new(LineEnd)),
        ("cmd-left", Box::new(LineStart)),
        ("cmd-right", Box::new(LineEnd)),
        ("shift-home", Box::new(SelectLineStart)),
        ("shift-end", Box::new(SelectLineEnd)),
        ("cmd-shift-left", Box::new(SelectLineStart)),
        ("cmd-shift-right", Box::new(SelectLineEnd)),
        ("pageup", Box::new(PageUp)),
        ("pagedown", Box::new(PageDown)),
        ("ctrl-home", Box::new(DocStart)),
        ("ctrl-end", Box::new(DocEnd)),
        ("cmd-up", Box::new(DocStart)),
        ("cmd-down", Box::new(DocEnd)),
        ("ctrl-shift-home", Box::new(SelectDocStart)),
        ("ctrl-shift-end", Box::new(SelectDocEnd)),
        ("backspace", Box::new(Backspace)),
        ("shift-backspace", Box::new(Backspace)),
        ("delete", Box::new(Delete)),
        ("ctrl-backspace", Box::new(DeleteWordLeft)),
        ("alt-backspace", Box::new(DeleteWordLeft)),
        ("ctrl-delete", Box::new(DeleteWordRight)),
        ("enter", Box::new(Newline)),
        ("tab", Box::new(Indent)),
        ("shift-tab", Box::new(Outdent)),
        ("secondary-z", Box::new(Undo)),
        ("secondary-shift-z", Box::new(Redo)),
        ("ctrl-y", Box::new(Redo)),
        ("secondary-c", Box::new(Copy)),
        ("secondary-x", Box::new(Cut)),
        ("secondary-v", Box::new(Paste)),
        ("secondary-a", Box::new(SelectAll)),
        ("secondary-shift-d", Box::new(DuplicateLine)),
        ("secondary-shift-k", Box::new(DeleteLine)),
        ("secondary-/", Box::new(ToggleComment)),
        ("secondary-s", Box::new(Save)),
        ("secondary-f", Box::new(Find)),
        (
            if cfg!(target_os = "macos") {
                "cmd-alt-f"
            } else {
                "ctrl-h"
            },
            Box::new(FindReplace),
        ),
        ("f3", Box::new(FindNext)),
        ("shift-f3", Box::new(FindPrev)),
        ("escape", Box::new(CloseFind)),
        ("alt-z", Box::new(ToggleSoftWrap)),
        ("secondary-d", Box::new(SelectNextOccurrence)),
        (
            if cfg!(target_os = "macos") {
                "cmd-alt-up"
            } else {
                "ctrl-alt-up"
            },
            Box::new(AddCursorAbove),
        ),
        (
            if cfg!(target_os = "macos") {
                "cmd-alt-down"
            } else {
                "ctrl-alt-down"
            },
            Box::new(AddCursorBelow),
        ),
    ]
}

const PAD_LEFT: f32 = 14.;

pub struct Bench {
    started: Instant,
    last: Instant,
    frames: Vec<Duration>,
    line: usize,
    step: usize,
    max_frames: usize,
}

/// (cursor, version) → the bracket pair to outline there.
type BracketCache = (Option<(usize, u64)>, Option<(usize, usize)>);

/// What a file on disk looked like when we last read or wrote it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DiskStamp {
    mtime: SystemTime,
    pub(crate) len: u64,
}

/// Files under this size reparse on the UI thread (it takes well under a
/// frame); bigger ones parse in the background.
const SYNC_PARSE_MAX_BYTES: usize = 256 << 10;

pub struct Editor {
    focus: FocusHandle,
    buffer: Buffer,
    syntax: Option<Syntax>,
    parse_task: Option<Task<()>>,
    /// Status bar name of the language, worked out once per path.
    language: String,
    /// Char offsets. The selection is `anchor..cursor` (either order).
    cursor: usize,
    anchor: usize,
    /// Display column to keep when moving vertically.
    goal_col: Option<usize>,
    marked: Option<Range<usize>>,
    /// An IME composition holds a buffer batch open (one undo step).
    composing: bool,
    scroll: UniformListScrollHandle,
    scroll_x: f32,
    autoscroll: bool,
    selecting: bool,
    /// Where the right-click menu is open, in window coordinates.
    menu: Option<Point<Pixels>>,
    /// Where a drag-select pointer is, and the timer that keeps scrolling
    /// while it's held past the edge.
    drag_pos: Option<gpui::Point<Pixels>>,
    drag_scrolling: bool,
    /// Display width of the widest line drawn last frame, for the
    /// horizontal scroll limit.
    widest_visible: Rc<Cell<usize>>,
    /// Text area bounds from the last paint, for hit-testing.
    text_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    char_w: f32,
    uses_tabs: bool,
    /// The file as of our last read or write; a different stamp on disk
    /// means someone else changed it.
    disk: Option<DiskStamp>,
    /// The file changed on disk while there were unsaved edits. Auto save
    /// and plain Save hold off until the user reloads or overwrites.
    conflict: bool,
    /// The file's text is still being read in the background.
    loading: bool,
    load_error: Option<String>,
    /// A `goto_line` that came in while loading.
    pending_goto: Option<u64>,
    pub status: Option<SharedString>,
    bench: Option<Bench>,
    find: Option<find::Find>,
    /// HEAD text of the file, for change marks; `None` if untracked.
    head: Option<std::sync::Arc<str>>,
    marks: Vec<(Range<usize>, sai_git::LineMark)>,
    /// Buffer version `marks` were computed for.
    marks_version: u64,
    marks_task: Option<Task<()>>,
    /// This file's own wrap choice (alt-z); `None` follows the setting.
    soft_wrap: Option<bool>,
    wrap: wrap::WrapMap,
    /// Inline blame for the cursor line: (line, buffer version, blame).
    blame: Option<(usize, u64, sai_git::Blame)>,
    /// The (line, version) a blame is running or done for.
    blame_for: Option<(usize, u64)>,
    blame_task: Option<Task<()>>,
    /// This file's own blame choice; `None` follows the setting.
    blame_on: Option<bool>,
    /// Editor settings as of the last render.
    cfg: sai_settings::Editor,
    /// Buffer version an auto save is waiting on.
    auto_save_for: Option<u64>,
    auto_save_task: Option<Task<()>>,
    /// Cursors besides the primary one (`anchor`/`cursor`).
    extra: Vec<multi::Sel>,
    /// Positions of closers auto-inserted after an opener, which typing
    /// the closer skips over.
    autoclosed: Vec<usize>,
    bracket_cache: BracketCache,
    _watch: Option<Task<()>>,
}

/// Display column of char `i` in a line, from its [`expand_tabs`] map.
/// Past the map (a line cut at `MAX_DISPLAY_LINE`) it's the last column.
pub(crate) fn col_at(map: &[usize], i: usize) -> usize {
    map.get(i).or(map.last()).copied().unwrap_or(0)
}

/// Lines shorter than this are shaped whole; longer ones only around
/// the visible columns.
const WINDOW_MIN_CHARS: usize = 1024;

/// The part of `disp` covering columns `from..to`: (its first column,
/// byte range). Cuts fall on char boundaries.
fn visible_slice(disp: &str, from: usize, to: usize) -> (usize, Range<usize>) {
    let mut col = 0;
    let mut start = None;
    for (b, c) in disp.char_indices() {
        if start.is_none() && col >= from {
            start = Some((col, b));
        }
        if col >= to {
            let (c0, b0) = start.unwrap_or((col, b));
            return (c0, b0..b);
        }
        col += char_cols(c);
    }
    let (c0, b0) = start.unwrap_or((col, disp.len()));
    (c0, b0..disp.len())
}

/// Columns a char takes: 2 for wide (CJK, most emoji), 0 for combining
/// marks and other zero-width chars, else 1.
pub(crate) fn char_cols(c: char) -> usize {
    if c.is_control() {
        return 1; // Drawn as a placeholder glyph.
    }
    unicode_width::UnicodeWidthChar::width(c).unwrap_or(1)
}

/// The Unicode "control picture" for a C0 control or DEL (␀, ␍, ␌...)
/// when the mono font has it, else `?`.
fn control_picture(c: char) -> char {
    let pic = match c as u32 {
        n @ 0..=0x1f => char::from_u32(0x2400 + n),
        0x7f => Some('\u{2421}'),
        _ => None,
    };
    pic.filter(|p| sai_theme::mono_has(*p)).unwrap_or('?')
}

/// Expand tabs: display string plus char col → display col (len chars+1).
/// Columns follow [`char_cols`]; the display string holds one char per
/// raw char except tabs, which become spaces.
pub(crate) fn expand_tabs(line: &str, tab: usize) -> (String, Vec<usize>) {
    let mut out = String::with_capacity(line.len());
    let mut map = Vec::with_capacity(line.len() + 1);
    let mut col = 0;
    for c in line.chars() {
        map.push(col);
        if c == '\t' {
            let n = tab - (col % tab);
            out.extend(std::iter::repeat_n(' ', n));
            col += n;
        } else if c.is_control() {
            // NUL, a lone CR, form feed...: a visible one-column stand-in.
            out.push(control_picture(c));
            col += 1;
        } else {
            out.push(c);
            col += char_cols(c);
        }
    }
    map.push(col);
    (out, map)
}

/// `disp` (from [`expand_tabs`]) with the whitespace of `raw` from char
/// `from` on drawn: `·` for a space, `→` then spaces for a tab. Each
/// replacement is one char for one, so `map` still holds.
fn show_whitespace(raw: &str, disp: &str, map: &[usize], from: usize) -> String {
    let dot = if sai_theme::mono_has('·') { '·' } else { ' ' };
    let arrow = if sai_theme::mono_has('→') {
        '→'
    } else {
        ' '
    };
    let mut chars: Vec<char> = disp.chars().collect();
    // Index into `disp`: tabs take one char per column, others one.
    let mut di = 0;
    for (ci, ch) in raw.chars().enumerate() {
        if ci >= from {
            match ch {
                ' ' => chars[di] = dot,
                '\t' => chars[di] = arrow,
                _ => {}
            }
        }
        di += if ch == '\t' { map[ci + 1] - map[ci] } else { 1 };
    }
    chars.into_iter().collect()
}

/// Split a display line into pieces drawn at fixed columns: runs of
/// narrow chars, and each wide char on its own. `runs` cover `disp`'s
/// bytes. Lines without wide chars come back whole.
fn text_pieces(disp: &str, runs: Vec<TextRun>) -> Vec<(usize, String, Vec<TextRun>)> {
    if !disp.chars().any(|c| char_cols(c) == 2) {
        return vec![(0, disp.to_string(), runs)];
    }
    // (start col, byte range) of each piece.
    let mut cuts: Vec<(usize, Range<usize>)> = Vec::new();
    let mut col = 0;
    let mut start = (0, 0); // (col, byte)
    for (b, c) in disp.char_indices() {
        let w = char_cols(c);
        if w == 2 {
            if b > start.1 {
                cuts.push((start.0, start.1..b));
            }
            cuts.push((col, b..b + c.len_utf8()));
            start = (col + 2, b + c.len_utf8());
        }
        col += w;
    }
    if start.1 < disp.len() {
        cuts.push((start.0, start.1..disp.len()));
    }
    cuts.into_iter()
        .map(|(col, r)| (col, disp[r.clone()].to_string(), slice_runs(&runs, r)))
        .collect()
}

/// The parts of `runs` (over a string's bytes) covering `range`.
fn slice_runs(runs: &[TextRun], range: Range<usize>) -> Vec<TextRun> {
    let mut out = Vec::new();
    let mut at = 0;
    for run in runs {
        let (s, e) = (at.max(range.start), (at + run.len).min(range.end));
        if s < e {
            out.push(TextRun {
                len: e - s,
                ..run.clone()
            });
        }
        at += run.len;
    }
    out
}

impl From<(SystemTime, u64)> for DiskStamp {
    fn from((mtime, len): (SystemTime, u64)) -> Self {
        DiskStamp { mtime, len }
    }
}

pub(crate) fn disk_stamp(path: &Path) -> Option<DiskStamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some(DiskStamp {
        mtime: meta.modified().ok()?,
        len: meta.len(),
    })
}

fn language_label(path: Option<&Path>) -> String {
    path.map(sai_syntax::language_name)
        .unwrap_or_else(|| "Plain text".into())
}

fn line_comment(path: Option<&Path>) -> Option<&'static str> {
    let ext = path?.extension()?.to_str()?;
    Some(match ext {
        "rs" | "js" | "jsx" | "ts" | "tsx" | "go" | "c" | "h" | "cpp" | "java" | "kt" | "swift"
        | "cs" | "scss" | "jsonc" | "zig" => "//",
        "py" | "sh" | "bash" | "zsh" | "toml" | "yaml" | "yml" | "rb" | "pl" | "r" | "nix" => "#",
        "lua" | "sql" | "hs" => "--",
        _ => return None,
    })
}

impl Editor {
    pub fn new(buffer: Buffer, bench: bool, cx: &mut Context<Self>) -> Self {
        let stamp = buffer.path().and_then(disk_stamp);
        let mut this = Self::empty(buffer, bench, cx);
        this.loaded(stamp, cx);
        this
    }

    /// Open `path` with its text read in the background; the tab shows
    /// right away and fills in when the read finishes.
    pub fn open(path: PathBuf, cx: &mut Context<Self>) -> Self {
        let mut this = Self::empty(Buffer::placeholder(path.clone()), false, cx);
        this.loading = true;
        cx.spawn(async move |this, cx| {
            let p = path.clone();
            let read = cx
                .background_executor()
                .spawn(async move { Buffer::read(&p) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                match read {
                    Ok(loaded) => {
                        let stamp = loaded.stamp().map(|(mtime, len)| DiskStamp { mtime, len });
                        this.buffer.finish_load(loaded);
                        this.loaded(stamp, cx);
                    }
                    Err(e) => this.load_error = Some(format!("Can't open {}: {e}", path.display())),
                }
                cx.notify();
            });
        })
        .detach();
        this
    }

    /// Set up everything that depends on the buffer's text, once it's in.
    /// `stamp` is the file as it was when read.
    fn loaded(&mut self, stamp: Option<DiskStamp>, cx: &mut Context<Self>) {
        // A paired device was editing this file: open on its buffer.
        let stamp = match self.take_held_buffer(cx) {
            Some(disk) => disk,
            None => stamp,
        };
        let buffer = &self.buffer;
        self.syntax = buffer
            .path()
            .and_then(sai_syntax::language_for)
            .and_then(|cfg| Syntax::new_unparsed(cfg, buffer.rope()));
        self.uses_tabs =
            (0..buffer.line_count().min(2000)).any(|i| buffer.display_line(i).starts_with('\t'));
        self.disk = stamp;
        self.wrap = wrap::WrapMap::default();
        // Nothing typed into the placeholder carries over.
        self.marked = None;
        self.composing = false;
        let len = buffer.len_chars();
        self.cursor = self.cursor.min(len);
        self.anchor = self.anchor.min(len);
        let enc = buffer.encoding();
        if enc.binary {
            self.status = Some("Binary file: read-only".into());
        } else if enc.lossy {
            self.status = Some("Not UTF-8: read-only".into());
        }
        self.watch_disk(cx);
        self.load_head(cx);
        if let Some(line) = self.pending_goto.take() {
            self.goto_line(line, cx);
        }
    }

    /// Take the buffer a project keeps for this file because a paired
    /// device edits it (see `project_model`), so both edit one buffer.
    /// Returns the disk stamp that buffer was read or written at.
    fn take_held_buffer(&mut self, cx: &mut Context<Self>) -> Option<Option<DiskStamp>> {
        if self.buffer.is_dirty() {
            return None;
        }
        let own = self.buffer.path()?.to_path_buf();
        let canonical = dunce::canonicalize(&own).ok()?;
        let held = crate::project_model::Projects::take_held_buffer(&canonical, cx)?;
        self.buffer = held.buffer;
        self.buffer.set_path(own);
        self.conflict = held.conflict;
        if self.buffer.is_dirty() {
            self.status = Some("Unsaved edits from a paired device".into());
        }
        Some(held.disk)
    }

    fn empty(buffer: Buffer, bench: bool, cx: &mut Context<Self>) -> Self {
        OPEN_EDITORS.with(|o| {
            let mut o = o.borrow_mut();
            o.retain(|e| e.upgrade().is_some());
            o.push(cx.weak_entity());
        });
        let bench = bench.then(|| Bench {
            started: Instant::now(),
            last: Instant::now(),
            frames: Vec::new(),
            line: 0,
            step: 37,
            max_frames: 1200,
        });
        Self {
            focus: cx.focus_handle(),
            language: language_label(buffer.path()),
            buffer,
            syntax: None,
            parse_task: None,
            cursor: 0,
            anchor: 0,
            goal_col: None,
            marked: None,
            composing: false,
            scroll: UniformListScrollHandle::new(),
            scroll_x: 0.,
            autoscroll: false,
            selecting: false,
            menu: None,
            drag_pos: None,
            drag_scrolling: false,
            widest_visible: Rc::new(Cell::new(0)),
            text_bounds: Rc::new(Cell::new(None)),
            char_w: 7.6,
            uses_tabs: false,
            disk: None,
            conflict: false,
            loading: false,
            load_error: None,
            pending_goto: None,
            status: None,
            bench,
            find: None,
            head: None,
            marks: Vec::new(),
            marks_version: u64::MAX,
            marks_task: None,
            soft_wrap: None,
            wrap: wrap::WrapMap::default(),
            blame: None,
            blame_for: None,
            blame_task: None,
            blame_on: None,
            cfg: AppSettings::get(cx).editor.clone(),
            auto_save_for: None,
            auto_save_task: None,
            extra: Vec::new(),
            autoclosed: Vec::new(),
            bracket_cache: (None, None),
            _watch: None,
        }
    }

    pub fn path(&self) -> Option<&Path> {
        self.buffer.path()
    }

    /// Put the cursor at the start of 1-based `line` and scroll it into view.
    pub fn goto_line(&mut self, line: u64, cx: &mut Context<Self>) {
        if self.loading {
            self.pending_goto = Some(line);
            return;
        }
        let l = (line.saturating_sub(1) as usize).min(self.buffer.line_count().saturating_sub(1));
        let pos = self.buffer.line_to_char(l);
        self.extra.clear();
        self.cursor = pos;
        self.anchor = pos;
        self.goal_col = None;
        self.scroll
            .scroll_to_item(self.first_row_of_line(l), ScrollStrategy::Center);
        cx.notify();
    }

    pub fn is_dirty(&self) -> bool {
        self.buffer.is_dirty()
    }

    /// Why the unsaved edits couldn't be saved just now (after
    /// [`Self::save_now`]).
    pub fn save_problem(&self) -> String {
        let Some(path) = self.path() else {
            return "it was never saved to a file".into();
        };
        if self.conflict {
            "it changed on disk after you edited it".into()
        } else if path.parent().is_some_and(|d| !d.is_dir()) {
            "its folder is gone".into()
        } else {
            match &self.status {
                Some(s) => s.to_string(),
                None => "saving failed".into(),
            }
        }
    }

    pub fn title(&self) -> String {
        self.path()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "untitled".into())
    }

    pub fn language(&self) -> String {
        self.language.clone()
    }

    /// "Ln 12, Col 4" for the status bar.
    pub fn position_label(&self) -> String {
        let (l, c) = self.buffer.char_to_line_col(self.cursor);
        let sel = self.selection();
        if sel.is_empty() {
            format!("Ln {}, Col {}", l + 1, c + 1)
        } else {
            format!("Ln {}, Col {} ({} selected)", l + 1, c + 1, sel.len())
        }
    }

    /// Check the file on disk every 2 s; reload if it changed and there are
    /// no unsaved edits, otherwise flag the conflict.
    fn watch_disk(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.buffer.path().map(Path::to_path_buf) else {
            return;
        };
        self._watch = Some(cx.spawn(async move |this, cx| {
            let mut tick = 0u32;
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                tick += 1;
                if tick.is_multiple_of(5) {
                    // Commits and checkouts move HEAD under the marks.
                    let _ = this.update(cx, |this, cx| this.load_head(cx));
                }
                let now = disk_stamp(&path);
                // Changed under unsaved edits: flag it, nothing to read.
                let Ok(changed) = this.update(cx, |this, cx| {
                    let changed = now.is_some() && now != this.disk && !this.loading;
                    if changed && this.buffer.is_dirty() {
                        if !this.conflict {
                            this.conflict = true;
                            cx.notify();
                        }
                        return false;
                    }
                    changed
                }) else {
                    break;
                };
                if !changed {
                    continue;
                }
                let p = path.clone();
                let read = cx
                    .background_executor()
                    .spawn(async move { Buffer::read(&p) })
                    .await;
                let alive = this.update(cx, |this, cx| {
                    if this.buffer.is_dirty() {
                        // Keep `disk` at what we last saw, so Save still
                        // notices until the user decides.
                        if !this.conflict {
                            this.conflict = true;
                            cx.notify();
                        }
                    } else if let Ok(loaded) = read {
                        this.apply_reload(loaded, now);
                        this.status = Some("Reloaded from disk".into());
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        }));
    }

    /// Replace the text with `loaded` as one undoable step.
    fn apply_reload(&mut self, loaded: sai_buffer::Loaded, stamp: Option<DiskStamp>) {
        if let Some(info) = self.buffer.reload_from(loaded) {
            self.note_edit(&info);
            let shift = |p: usize| {
                if p >= info.old_end_char {
                    p + info.new_end_char - info.old_end_char
                } else {
                    p.min(info.new_end_char.max(info.start_char))
                }
            };
            self.cursor = shift(self.cursor);
            self.anchor = shift(self.anchor);
            self.extra.clear();
        }
        let len = self.buffer.len_chars();
        self.cursor = self.buffer.snap(self.cursor.min(len));
        self.anchor = self.buffer.snap(self.anchor.min(len));
        self.disk = stamp;
        self.conflict = false;
    }

    /// The conflict bar's Reload: take the disk version; undo brings the
    /// unsaved version back.
    pub(super) fn reload_from_disk(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.buffer.path().map(Path::to_path_buf) else {
            return;
        };
        let stamp = disk_stamp(&path);
        match Buffer::read(&path) {
            Ok(loaded) => {
                self.apply_reload(loaded, stamp);
                self.status = Some("Reloaded from disk; undo to get your version back".into());
            }
            Err(e) => self.status = Some(format!("Reload failed: {e}").into()),
        }
        cx.notify();
    }

    // ---- selection helpers -------------------------------------------

    fn selection(&self) -> Range<usize> {
        self.anchor.min(self.cursor)..self.anchor.max(self.cursor)
    }

    fn set_cursor(&mut self, pos: usize, select: bool, cx: &mut Context<Self>) {
        let pos = self.buffer.snap(pos);
        self.autoclosed.clear();
        self.cursor = pos;
        if !select {
            self.anchor = pos;
        }
        self.autoscroll = true;
        self.buffer.break_undo_group();
        cx.notify();
    }

    fn display_col(&self, ch: usize) -> usize {
        let (line, col) = self.buffer.char_to_line_col(ch);
        let tab = AppSettings::tab_size_or(4);
        let text = self.buffer.display_line(line);
        let (_, map) = expand_tabs(&text, tab);
        col_at(&map, col)
    }

    fn char_at_display_col(&self, line: usize, dcol: usize) -> usize {
        let tab = AppSettings::tab_size_or(4);
        let text = self.buffer.display_line(line);
        let (_, map) = expand_tabs(&text, tab);
        let col = map.iter().position(|&d| d >= dcol).unwrap_or(map.len() - 1);
        self.buffer.line_col_to_char(line, col)
    }

    fn word_boundary(&self, from: usize, forward: bool) -> usize {
        let len = self.buffer.len_chars();
        let mut i = from;
        let class = |c: char| {
            if c.is_whitespace() {
                0
            } else if is_word_char(c) {
                1
            } else {
                2
            }
        };
        if forward {
            while i < len
                && self.buffer.char(i).is_some_and(|c| {
                    c.is_whitespace()
                        && c != '\n'
                        && !(c == '\r' && self.buffer.char(i + 1) == Some('\n'))
                })
            {
                i += 1;
            }
            let Some(c0) = self.buffer.char(i) else {
                return len;
            };
            if c0 == '\n' || (c0 == '\r' && self.buffer.char(i + 1) == Some('\n')) {
                return self.buffer.next_pos(i);
            }
            let k = class(c0);
            while i < len
                && self
                    .buffer
                    .char(i)
                    .is_some_and(|c| class(c) == k && c != '\n')
            {
                i += 1;
            }
        } else {
            while i > 0
                && self
                    .buffer
                    .char(i - 1)
                    .is_some_and(|c| c.is_whitespace() && c != '\n')
            {
                i -= 1;
            }
            if i > 0 && self.buffer.char(i - 1) == Some('\n') {
                // At a line start, step over the whole line break (CRLF too).
                return if i == from {
                    self.buffer.prev_pos(i)
                } else {
                    i
                };
            }
            let Some(c0) = (i > 0).then(|| self.buffer.char(i - 1)).flatten() else {
                return 0;
            };
            let k = class(c0);
            while i > 0
                && self
                    .buffer
                    .char(i - 1)
                    .is_some_and(|c| class(c) == k && c != '\n')
            {
                i -= 1;
            }
        }
        i
    }

    fn vertical(&mut self, delta: isize, select: bool, cx: &mut Context<Self>) {
        if self.wrapping() {
            self.vertical_wrapped(delta, select, cx);
            return;
        }
        let (line, _) = self.buffer.char_to_line_col(self.cursor);
        let goal = self
            .goal_col
            .unwrap_or_else(|| self.display_col(self.cursor));
        let last = self.buffer.line_count().saturating_sub(1) as isize;
        let target = (line as isize + delta).clamp(0, last) as usize;
        let pos = if delta < 0 && line == 0 {
            0
        } else if delta > 0 && line as isize == last {
            self.buffer.len_chars()
        } else {
            self.char_at_display_col(target, goal)
        };
        self.set_cursor(pos, select, cx);
        self.goal_col = Some(goal);
    }

    fn horizontal(&mut self, pos: usize, select: bool, cx: &mut Context<Self>) {
        self.goal_col = None;
        self.set_cursor(pos, select, cx);
    }

    // ---- editing -------------------------------------------------------

    /// Edits are ignored (binary, undecodable or still loading); says so.
    fn read_only(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.buffer.is_read_only() {
            return false;
        }
        if !self.loading {
            self.status = Some("Read-only".into());
            cx.notify();
        }
        true
    }

    fn replace(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        if self.read_only(cx) {
            return;
        }
        let before = self.cursor;
        let after = range.start + text.chars().count();
        let info = self.buffer.edit(range, text, before, after);
        self.note_edit(&info);
        self.cursor = after;
        self.anchor = after;
        self.goal_col = None;
        self.marked = None;
        self.autoscroll = true;
        self.status = None;
        cx.notify();
    }

    /// An edit as if typed (tests outside this module).
    #[cfg(test)]
    pub(crate) fn edit_for_test(
        &mut self,
        range: Range<usize>,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        self.replace(range, text, cx);
    }

    /// Undo as the keyboard does (tests outside this module).
    #[cfg(test)]
    pub(crate) fn undo_for_test(&mut self, cx: &mut Context<Self>) {
        self.end_composition();
        self.extra.clear();
        if let Some((cur, infos)) = self.buffer.undo() {
            for i in &infos {
                self.note_edit(i);
            }
            self.set_cursor(cur, false, cx);
        }
    }

    /// Apply edits a paired device made: char ranges, each against the
    /// text as the edit before it left it. They are one undo step of their
    /// own (desktop typing never merges into it, so undo here takes back a
    /// device's edit only once everything typed after it is undone), and
    /// the cursors stay where they were in the text. False, changing
    /// nothing, while the text loads or is read-only.
    pub(crate) fn apply_remote_edits(
        &mut self,
        edits: &[(Range<usize>, String)],
        cx: &mut Context<Self>,
    ) -> bool {
        if self.loading || self.buffer.is_read_only() {
            return false;
        }
        self.end_composition();
        self.marked = None;
        self.buffer.begin_batch();
        for (range, text) in edits {
            let n = text.chars().count();
            let info = self
                .buffer
                .edit(range.clone(), text, self.cursor, self.cursor);
            self.note_edit(&info);
            self.cursor = save::shift(self.cursor, range, n);
            self.anchor = save::shift(self.anchor, range, n);
            for s in &mut self.extra {
                s.cursor = save::shift(s.cursor, range, n);
                s.anchor = save::shift(s.anchor, range, n);
            }
        }
        self.buffer.end_batch();
        cx.notify();
        true
    }

    /// A paired device's Reload: take `loaded` (the file as just read) the
    /// way the conflict bar's Reload does, as one undoable step that leaves
    /// the buffer clean. False, changing nothing, while the text loads.
    pub(crate) fn revert_for_link(
        &mut self,
        loaded: sai_buffer::Loaded,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.loading {
            return false;
        }
        self.end_composition();
        self.marked = None;
        let stamp = loaded.stamp().map(Into::into);
        self.apply_reload(loaded, stamp);
        self.status = Some("Reloaded from disk by a device; undo to get the edits back".into());
        cx.notify();
        true
    }

    /// Save for a paired device, behind the same guard as Save here: a
    /// file changed on disk since it was last read or written isn't
    /// overwritten unless `force`. `Ok(false)`: it changed on disk.
    pub(crate) fn save_for_link(
        &mut self,
        force: bool,
        cx: &mut Context<Self>,
    ) -> Result<bool, String> {
        if self.loading {
            return Err("the file is still loading".into());
        }
        self.cfg = AppSettings::get(cx).editor.clone();
        self.clean_up_for_save();
        self.write_to_disk(false, force, cx);
        if self.conflict {
            Ok(false)
        } else if self.buffer.is_dirty() {
            Err(self
                .status
                .as_ref()
                .map_or("couldn't save".into(), |s| s.to_string()))
        } else {
            Ok(true)
        }
    }

    /// Every buffer edit (and undo/redo/reload step) comes through here, so
    /// the parser, wrap map and find matches can update just what changed.
    fn note_edit(&mut self, info: &EditInfo) {
        if let Some(s) = self.syntax.as_mut() {
            s.edit(info);
        }
        dirty::DirtyLines::add(&mut self.wrap.dirty, info);
        self.shift_autoclosed(info.start_char, info.old_end_char, info.new_end_char);
        if let Some(f) = self.find.as_mut() {
            dirty::DirtyLines::add(&mut f.dirty, info);
        }
    }

    fn end_composition(&mut self) {
        if std::mem::take(&mut self.composing) {
            self.buffer.end_batch();
        }
    }

    fn insert(&mut self, text: &str, cx: &mut Context<Self>) {
        let sel = self.selection();
        self.replace(sel, text, cx);
    }

    fn indent_unit(&self) -> String {
        if (self.cfg.detect_indentation && self.uses_tabs) || !self.cfg.insert_spaces {
            "\t".into()
        } else {
            " ".repeat(AppSettings::tab_size_or(4))
        }
    }

    fn selected_lines(&self) -> Range<usize> {
        let sel = self.selection();
        let first = self.buffer.char_to_line(sel.start);
        let mut last = self.buffer.char_to_line(sel.end);
        if last > first && self.buffer.line_to_char(last) == sel.end {
            last -= 1;
        }
        first..last + 1
    }

    /// Bring the syntax tree up to date: on this thread for small files,
    /// in the background for big ones (highlights lag a moment, shifted by
    /// the edits, until the parse lands).
    fn schedule_parse(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.syntax.as_mut() else {
            return;
        };
        if !s.is_stale() || s.is_parsing() {
            return;
        }
        // The first parse of a file goes to the background regardless, so
        // opening never waits on it.
        let first = self.parse_task.is_none();
        if !first && self.buffer.len_bytes() <= SYNC_PARSE_MAX_BYTES {
            s.reparse(self.buffer.rope());
            return;
        }
        let Some(job) = s.start_parse(self.buffer.rope()) else {
            return;
        };
        self.parse_task = Some(cx.spawn(async move |this, cx| {
            let parsed = cx
                .background_executor()
                .spawn(async move { job.run() })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(s) = this.syntax.as_mut() {
                    s.finish_parse(parsed);
                }
                cx.notify();
            });
        }));
    }

    // ---- actions -------------------------------------------------------

    fn move_left(&mut self, _: &MoveLeft, _: &mut Window, cx: &mut Context<Self>) {
        let sel = self.selection();
        let pos = if sel.is_empty() {
            self.buffer.prev_pos(self.cursor)
        } else {
            sel.start
        };
        self.horizontal(pos, false, cx);
    }
    fn move_right(&mut self, _: &MoveRight, _: &mut Window, cx: &mut Context<Self>) {
        let sel = self.selection();
        let pos = if sel.is_empty() {
            self.buffer.next_pos(self.cursor)
        } else {
            sel.end
        };
        self.horizontal(pos, false, cx);
    }
    fn select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.horizontal(self.buffer.prev_pos(self.cursor), true, cx);
    }
    fn select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        self.horizontal(self.buffer.next_pos(self.cursor), true, cx);
    }
    fn move_up(&mut self, _: &MoveUp, _: &mut Window, cx: &mut Context<Self>) {
        self.vertical(-1, false, cx);
    }
    fn move_down(&mut self, _: &MoveDown, _: &mut Window, cx: &mut Context<Self>) {
        self.vertical(1, false, cx);
    }
    fn select_up(&mut self, _: &SelectUp, _: &mut Window, cx: &mut Context<Self>) {
        self.vertical(-1, true, cx);
    }
    fn select_down(&mut self, _: &SelectDown, _: &mut Window, cx: &mut Context<Self>) {
        self.vertical(1, true, cx);
    }
    fn word_left(&mut self, _: &WordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.horizontal(self.word_boundary(self.cursor, false), false, cx);
    }
    fn word_right(&mut self, _: &WordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.horizontal(self.word_boundary(self.cursor, true), false, cx);
    }
    fn select_word_left(&mut self, _: &SelectWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.horizontal(self.word_boundary(self.cursor, false), true, cx);
    }
    fn select_word_right(&mut self, _: &SelectWordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.horizontal(self.word_boundary(self.cursor, true), true, cx);
    }

    /// Smart home: first non-blank, then column 0.
    fn line_start_pos(&self) -> usize {
        let (line, col) = self.buffer.char_to_line_col(self.cursor);
        let text = self.buffer.display_line(line);
        let indent = text.chars().take_while(|c| c.is_whitespace()).count();
        let start = self.buffer.line_to_char(line);
        if col == indent { start } else { start + indent }
    }
    fn line_end_pos(&self) -> usize {
        let line = self.buffer.char_to_line(self.cursor);
        self.buffer.line_to_char(line) + self.buffer.line_len(line)
    }
    fn line_start(&mut self, _: &LineStart, _: &mut Window, cx: &mut Context<Self>) {
        self.horizontal(self.line_start_pos(), false, cx);
    }
    fn line_end(&mut self, _: &LineEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.horizontal(self.line_end_pos(), false, cx);
    }
    fn select_line_start(&mut self, _: &SelectLineStart, _: &mut Window, cx: &mut Context<Self>) {
        self.horizontal(self.line_start_pos(), true, cx);
    }
    fn select_line_end(&mut self, _: &SelectLineEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.horizontal(self.line_end_pos(), true, cx);
    }
    fn page_rows(&self) -> isize {
        let h = self
            .text_bounds
            .get()
            .map(|b| f32::from(b.size.height))
            .unwrap_or(600.);
        ((h / AppSettings::line_height_or(20.)) as isize - 2).max(1)
    }
    fn page_up(&mut self, _: &PageUp, _: &mut Window, cx: &mut Context<Self>) {
        let n = self.page_rows();
        self.vertical(-n, false, cx);
    }
    fn page_down(&mut self, _: &PageDown, _: &mut Window, cx: &mut Context<Self>) {
        let n = self.page_rows();
        self.vertical(n, false, cx);
    }
    fn doc_start(&mut self, _: &DocStart, _: &mut Window, cx: &mut Context<Self>) {
        self.horizontal(0, false, cx);
    }
    fn doc_end(&mut self, _: &DocEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.horizontal(self.buffer.len_chars(), false, cx);
    }
    fn select_doc_start(&mut self, _: &SelectDocStart, _: &mut Window, cx: &mut Context<Self>) {
        self.horizontal(0, true, cx);
    }
    fn select_doc_end(&mut self, _: &SelectDocEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.horizontal(self.buffer.len_chars(), true, cx);
    }
    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.extra.clear();
        self.anchor = 0;
        self.cursor = self.buffer.len_chars();
        cx.notify();
    }

    fn backspace(&mut self, _: &Backspace, _: &mut Window, cx: &mut Context<Self>) {
        let sel = self.selection();
        if !sel.is_empty() {
            return self.replace(sel, "", cx);
        }
        if self.cursor == 0 {
            return;
        }
        if let Some(pair) = self.empty_pair_at_cursor() {
            return self.replace(pair, "", cx);
        }
        // Delete back to the previous tab stop inside leading spaces.
        let (line, col) = self.buffer.char_to_line_col(self.cursor);
        let text = self.buffer.display_line(line);
        let tab = AppSettings::tab_size_or(4);
        let prefix: String = text.chars().take(col).collect();
        let from = if !self.uses_tabs && col > 0 && prefix.chars().all(|c| c == ' ') {
            let rem = col % tab;
            self.cursor - if rem == 0 { tab } else { rem }.min(col)
        } else {
            // One grapheme: a CRLF pair or a char with its combining marks.
            self.buffer.prev_pos(self.cursor)
        };
        self.replace(from..self.cursor, "", cx);
    }
    fn delete(&mut self, _: &Delete, _: &mut Window, cx: &mut Context<Self>) {
        let sel = self.selection();
        let range = if sel.is_empty() {
            self.cursor..self.buffer.next_pos(self.cursor)
        } else {
            sel
        };
        self.replace(range, "", cx);
    }
    fn delete_word_left(&mut self, _: &DeleteWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        let sel = self.selection();
        let range = if sel.is_empty() {
            self.word_boundary(self.cursor, false)..self.cursor
        } else {
            sel
        };
        self.replace(range, "", cx);
    }
    fn delete_word_right(&mut self, _: &DeleteWordRight, _: &mut Window, cx: &mut Context<Self>) {
        let sel = self.selection();
        let range = if sel.is_empty() {
            self.cursor..self.word_boundary(self.cursor, true)
        } else {
            sel
        };
        self.replace(range, "", cx);
    }

    fn newline(&mut self, _: &Newline, _: &mut Window, cx: &mut Context<Self>) {
        let (line, col) = self.buffer.char_to_line_col(self.selection().start);
        let text = self.buffer.display_line(line);
        let auto = self.cfg.auto_indent;
        let mut indent: String = text
            .chars()
            .take_while(|c| auto && (*c == ' ' || *c == '\t'))
            .collect();
        let before = text.chars().take(col).collect::<String>();
        self.buffer.break_undo_group();
        // Enter between `{` and `}`: closer on its own line, cursor
        // indented in between.
        if auto && let Some((text, at)) = self.split_pair(&indent) {
            let start = self.selection().start;
            self.insert(&text, cx);
            self.cursor = start + at;
            self.anchor = self.cursor;
            return;
        }
        let trimmed = before.trim_end();
        if auto
            && (trimmed.ends_with(['{', '(', '['])
                || (trimmed.ends_with(':') && pairs::colon_indents(&self.language)))
        {
            indent.push_str(&self.indent_unit());
        }
        let nl = self.buffer.line_ending().as_str().to_string();
        self.insert(&format!("{nl}{indent}"), cx);
    }

    fn indent(&mut self, _: &Indent, _: &mut Window, cx: &mut Context<Self>) {
        if self.read_only(cx) {
            return;
        }
        let lines = self.selected_lines();
        if lines.len() > 1
            || !self.selection().is_empty()
                && lines.len() == 1
                && self.selection().len() >= self.buffer.line_len(lines.start)
        {
            let unit = self.indent_unit();
            self.buffer.break_undo_group();
            let (a, c) = (self.anchor, self.cursor);
            let mut shift = 0;
            for l in lines.clone() {
                let at = self.buffer.line_to_char(l);
                let info = self.buffer.edit(at..at, &unit, c, c);
                self.note_edit(&info);
                shift += unit.chars().count();
            }
            let first_shift = unit.chars().count();
            if a <= c {
                self.anchor = a + first_shift;
                self.cursor = c + shift;
            } else {
                self.cursor = c + first_shift;
                self.anchor = a + shift;
            }
            cx.notify();
        } else {
            let unit = if self.uses_tabs {
                "\t".to_string()
            } else {
                let tab = AppSettings::tab_size_or(4);
                let dcol = self.display_col(self.selection().start);
                " ".repeat(tab - dcol % tab)
            };
            self.insert(&unit, cx);
        }
    }

    fn outdent(&mut self, _: &Outdent, _: &mut Window, cx: &mut Context<Self>) {
        if self.read_only(cx) {
            return;
        }
        let lines = self.selected_lines();
        let tab = AppSettings::tab_size_or(4);
        self.buffer.break_undo_group();
        let (mut a, mut c) = (self.anchor, self.cursor);
        for l in lines {
            let text = self.buffer.display_line(l);
            let n = if text.starts_with('\t') {
                1
            } else {
                text.chars().take(tab).take_while(|ch| *ch == ' ').count()
            };
            if n == 0 {
                continue;
            }
            let at = self.buffer.line_to_char(l);
            let info = self.buffer.edit(at..at + n, "", c, c);
            self.note_edit(&info);
            let adj = |p: usize| if p > at { p - n.min(p - at) } else { p };
            a = adj(a);
            c = adj(c);
        }
        self.anchor = a;
        self.cursor = c;
        cx.notify();
    }

    fn undo(&mut self, _: &Undo, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        self.end_composition();
        self.extra.clear();
        if let Some((cur, infos)) = self.buffer.undo() {
            for i in &infos {
                self.note_edit(i);
            }
            self.set_cursor(cur, false, cx);
        }
    }
    fn redo(&mut self, _: &Redo, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        self.end_composition();
        self.extra.clear();
        if let Some((cur, infos)) = self.buffer.redo() {
            for i in &infos {
                self.note_edit(i);
            }
            self.set_cursor(cur, false, cx);
        }
    }

    /// With no selection, copy/cut act on the whole line.
    fn line_range(&self) -> Range<usize> {
        let line = self.buffer.char_to_line(self.cursor);
        self.buffer.line_to_char(line)..self.buffer.line_to_char(line + 1)
    }
    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        let sel = self.selection();
        let range = if sel.is_empty() {
            self.line_range()
        } else {
            sel
        };
        cx.write_to_clipboard(ClipboardItem::new_string(self.buffer.slice_string(range)));
    }
    fn cut(&mut self, _: &Cut, _: &mut Window, cx: &mut Context<Self>) {
        let sel = self.selection();
        let range = if sel.is_empty() {
            self.line_range()
        } else {
            sel
        };
        cx.write_to_clipboard(ClipboardItem::new_string(
            self.buffer.slice_string(range.clone()),
        ));
        self.buffer.break_undo_group();
        self.replace(range, "", cx);
    }
    fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|i| i.text()) {
            // Pasted line breaks follow the file's, so a paste can't mix
            // CRLF into an LF file or the other way round.
            let lf = text.replace("\r\n", "\n");
            let text = match self.buffer.line_ending() {
                sai_buffer::LineEnding::CrLf => lf.replace('\n', "\r\n"),
                sai_buffer::LineEnding::Lf => lf,
            };
            self.buffer.break_undo_group();
            self.insert(&text, cx);
            self.buffer.break_undo_group();
        }
    }
    fn duplicate_line(&mut self, _: &DuplicateLine, _: &mut Window, cx: &mut Context<Self>) {
        if self.read_only(cx) {
            return;
        }
        let lines = self.selected_lines();
        let start = self.buffer.line_to_char(lines.start);
        let end = self.buffer.line_to_char(lines.end);
        let mut text = self.buffer.slice_string(start..end);
        if !text.ends_with('\n') {
            text.insert_str(0, self.buffer.line_ending().as_str());
        }
        let at = end;
        self.buffer.break_undo_group();
        let (c, a) = (self.cursor, self.anchor);
        let info = self.buffer.edit(at..at, &text, c, c);
        self.note_edit(&info);
        let n = text.chars().count();
        self.cursor = c + n;
        self.anchor = a + n;
        self.autoscroll = true;
        cx.notify();
    }
    fn delete_line(&mut self, _: &DeleteLine, _: &mut Window, cx: &mut Context<Self>) {
        let lines = self.selected_lines();
        let start = self.buffer.line_to_char(lines.start);
        let end = self.buffer.line_to_char(lines.end);
        self.buffer.break_undo_group();
        self.replace(start..end, "", cx);
    }
    fn toggle_comment(&mut self, _: &ToggleComment, _: &mut Window, cx: &mut Context<Self>) {
        if self.read_only(cx) {
            return;
        }
        let Some(token) = line_comment(self.buffer.path()) else {
            return;
        };
        let lines = self.selected_lines();
        let all_commented = lines.clone().all(|l| {
            let t = self.buffer.display_line(l);
            t.trim().is_empty() || t.trim_start().starts_with(token)
        });
        let indent = lines
            .clone()
            .filter(|l| !self.buffer.display_line(*l).trim().is_empty())
            .map(|l| {
                self.buffer
                    .display_line(l)
                    .chars()
                    .take_while(|c| c.is_whitespace())
                    .count()
            })
            .min()
            .unwrap_or(0);
        self.buffer.break_undo_group();
        let c = self.cursor;
        for l in lines {
            let text = self.buffer.display_line(l).to_string();
            if text.trim().is_empty() {
                continue;
            }
            let ls = self.buffer.line_to_char(l);
            if all_commented {
                let lead = text.chars().take_while(|c| c.is_whitespace()).count();
                let rest: String = text.chars().skip(lead).collect();
                let n = token.chars().count() + usize::from(rest[token.len()..].starts_with(' '));
                let info = self.buffer.edit(ls + lead..ls + lead + n, "", c, c);
                self.note_edit(&info);
            } else {
                let info = self
                    .buffer
                    .edit(ls + indent..ls + indent, &format!("{token} "), c, c);
                self.note_edit(&info);
            }
        }
        let len = self.buffer.len_chars();
        self.cursor = self.cursor.min(len);
        self.anchor = self.anchor.min(len);
        cx.notify();
    }

    fn save(&mut self, _: &Save, _: &mut Window, cx: &mut Context<Self>) {
        self.save_now(cx);
    }

    pub fn save_now(&mut self, cx: &mut Context<Self>) {
        self.cfg = AppSettings::get(cx).editor.clone();
        self.clean_up_for_save();
        self.write_to_disk(true, false, cx);
    }

    /// Write the buffer out. `report` shows "Saved" (auto saves don't).
    /// Unless `force`, a file changed on disk since we last read or wrote
    /// it isn't overwritten: the conflict bar asks first.
    pub(super) fn write_to_disk(&mut self, report: bool, force: bool, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let on_disk = self.buffer.path().and_then(disk_stamp);
        if !force && on_disk.is_some() && on_disk != self.disk {
            self.conflict = true;
            cx.notify();
            return;
        }
        match self.buffer.save() {
            Ok(()) => {
                self.disk = self.buffer.path().and_then(disk_stamp);
                self.conflict = false;
                if report {
                    self.status = Some("Saved".into());
                }
            }
            Err(e) => self.status = Some(format!("Save failed: {e}").into()),
        }
        cx.notify();
    }

    fn soft_wrap_on(&self) -> bool {
        self.soft_wrap.unwrap_or(self.cfg.soft_wrap)
    }

    fn blame_enabled(&self) -> bool {
        self.blame_on.unwrap_or(self.cfg.inline_blame)
    }

    /// The editor's font: the setting, or the bundled mono font.
    fn font_name(&self) -> SharedString {
        if self.cfg.font_family.is_empty() {
            FONT_MONO.into()
        } else {
            self.cfg.font_family.clone().into()
        }
    }

    // ---- mouse -------------------------------------------------------

    /// Char offset under `x` on display row `r`.
    fn hit(&self, r: usize, x: Pixels) -> usize {
        let Some(b) = self.text_bounds.get() else {
            return self.cursor;
        };
        let row = self.row(r);
        let rel = f32::from(x - b.left()) - PAD_LEFT + self.scroll_x;
        let mut dcol = row.start + (rel / self.char_w).round().max(0.) as usize;
        if !row.last {
            // The end column belongs to the next row.
            dcol = dcol.min(row.end.saturating_sub(1));
        }
        self.char_at_display_col(row.line, dcol)
    }

    /// Right-click: keep a selection the click is inside, else move the
    /// cursor to the click, then open Cut / Copy / Paste / Select all.
    fn right_down(
        &mut self,
        line: usize,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus, cx);
        let pos = self.hit(line, ev.position.x);
        if !sai_ui::context_menu::keeps_selection(&self.selection(), pos) {
            self.extra.clear();
            self.anchor = pos;
            self.cursor = pos;
        }
        self.menu = Some(ev.position);
        cx.stop_propagation();
        cx.notify();
    }

    fn context_menu(&self, t: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        use sai_ui::context_menu::{self as cm, EditHandlers, EditState};
        let pos = self.menu?;
        let this = cx.entity().downgrade();
        let editable = !self.buffer.is_read_only();
        let state = EditState {
            // With nothing selected, Copy and Cut take the whole line.
            has_selection: true,
            can_paste: editable
                && cx
                    .read_from_clipboard()
                    .is_some_and(|c| c.text().is_some_and(|t| !t.is_empty())),
            editable,
        };
        let entries = cm::edit_entries(
            state,
            EditHandlers {
                cut: sai_ui::context_menu::on(&this, |me, w, cx| me.cut(&Cut, w, cx)),
                copy: sai_ui::context_menu::on(&this, |me, w, cx| me.copy(&Copy, w, cx)),
                paste: sai_ui::context_menu::on(&this, |me, w, cx| me.paste(&Paste, w, cx)),
                select_all: sai_ui::context_menu::on(&this, |me, w, cx| {
                    me.select_all(&SelectAll, w, cx)
                }),
            },
        );
        let dismiss = sai_ui::context_menu::on(&this, |me, _, cx| {
            me.menu = None;
            cx.notify();
        });
        Some(cm::render(t, pos, entries, dismiss))
    }

    fn mouse_down(
        &mut self,
        line: usize,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus, cx);
        self.marked = None;
        self.end_composition();
        self.autoclosed.clear();
        let pos = self.hit(line, ev.position.x);
        self.goal_col = None;
        if ev.modifiers.alt && ev.click_count == 1 {
            self.add_cursor_at(pos, cx);
            return;
        }
        self.extra.clear();
        match ev.click_count {
            2 => {
                let is_word = |c: char| is_word_char(c);
                let mut s = pos;
                let mut e = pos;
                while s > 0 && self.buffer.char(s - 1).is_some_and(is_word) {
                    s -= 1;
                }
                while self.buffer.char(e).is_some_and(is_word) {
                    e += 1;
                }
                self.anchor = s;
                self.cursor = e;
            }
            3 => {
                let line = self.row(line).line;
                self.anchor = self.buffer.line_to_char(line);
                self.cursor = self.buffer.line_to_char(line + 1);
            }
            _ => {
                self.cursor = pos;
                if !ev.modifiers.shift {
                    self.anchor = pos;
                }
                self.selecting = true;
            }
        }
        self.buffer.break_undo_group();
        cx.notify();
    }

    /// Drag-select to window point `p`, wherever it is: rows above or
    /// below the viewport scroll into view (and keep scrolling while the
    /// button is held there), as does text past the right edge.
    fn drag_to(&mut self, p: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        let Some(b) = self.text_bounds.get() else {
            return;
        };
        let list = self.scroll.0.borrow().base_handle.bounds();
        let offset_y = f32::from(self.scroll.0.borrow().base_handle.offset().y);
        let row_h = AppSettings::line_height_or(20.);
        let last = self.row_count().saturating_sub(1);
        let rel = f32::from(p.y - list.top()) - offset_y;
        let r = ((rel / row_h).floor().max(0.) as usize).min(last);
        let outside_y = p.y < list.top() || p.y > list.bottom();
        let outside = self.outside(p);
        if !self.wrapping() {
            // Past the edges sideways: nudge the view a few columns.
            let step = 3. * self.char_w;
            if p.x > b.right() {
                self.scroll_x = (self.scroll_x + step).min(self.max_scroll_x().max(self.scroll_x));
            } else if p.x < b.left() + px(PAD_LEFT) {
                self.scroll_x = (self.scroll_x - step).max(0.);
            }
        }
        let x = p.x.clamp(b.left(), b.right());
        let pos = self.hit(r, x);
        if pos != self.cursor {
            self.cursor = pos;
        }
        if outside_y {
            self.scroll.scroll_to_item(r, ScrollStrategy::Nearest);
        }
        self.drag_pos = Some(p);
        if outside && !self.drag_scrolling {
            self.drag_scrolling = true;
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(50))
                        .await;
                    let go = this.update(cx, |this, cx| {
                        let held = this.drag_pos.filter(|p| this.selecting && this.outside(*p));
                        match held {
                            Some(p) => this.drag_to(p, cx),
                            None => this.drag_scrolling = false,
                        }
                        this.drag_scrolling
                    });
                    if !go.unwrap_or(false) {
                        break;
                    }
                }
            })
            .detach();
        }
        cx.notify();
    }

    /// `p` is past the text area's edges (where dragging scrolls).
    fn outside(&self, p: gpui::Point<Pixels>) -> bool {
        let list = self.scroll.0.borrow().base_handle.bounds();
        let side = !self.wrapping()
            && self
                .text_bounds
                .get()
                .is_some_and(|b| p.x > b.right() || p.x < b.left() + px(PAD_LEFT));
        p.y < list.top() || p.y > list.bottom() || side
    }

    fn end_drag(&mut self) {
        self.selecting = false;
        self.drag_pos = None;
    }

    /// How far right the view can scroll: the widest visible line, plus a
    /// little room.
    fn max_scroll_x(&self) -> f32 {
        let w = self
            .text_bounds
            .get()
            .map_or(0., |b| f32::from(b.size.width));
        let content = PAD_LEFT + (self.widest_visible.get() as f32 + 6.) * self.char_w;
        (content - w).max(0.)
    }

    fn scroll_wheel(&mut self, ev: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let delta = ev.delta.pixel_delta(window.line_height());
        let dx = f32::from(delta.x);
        let dy = f32::from(delta.y);
        if dx.abs() > dy.abs() && dx != 0. && !self.wrapping() {
            self.scroll_x = (self.scroll_x - dx).clamp(0., self.max_scroll_x().max(self.scroll_x));
            cx.stop_propagation();
            cx.notify();
        }
    }

    // ---- bench -------------------------------------------------------

    fn bench_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let line_count = self.buffer.line_count();
        let Some(b) = self.bench.as_mut() else { return };
        let now = Instant::now();
        b.frames.push(now - b.last);
        b.last = now;
        b.line = (b.line + b.step) % line_count.max(1);
        self.scroll.scroll_to_item(b.line, ScrollStrategy::Top);
        if b.frames.len() >= b.max_frames {
            let mut f: Vec<f64> = b
                .frames
                .iter()
                .skip(10)
                .map(|d| d.as_secs_f64() * 1e3)
                .collect();
            f.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let pct = |p: f64| f[((f.len() as f64 - 1.) * p) as usize];
            println!(
                "bench: {} frames in {:.2}s, frame ms p50 {:.2} p95 {:.2} p99 {:.2} max {:.2}",
                f.len(),
                b.started.elapsed().as_secs_f64(),
                pct(0.5),
                pct(0.95),
                pct(0.99),
                f[f.len() - 1]
            );
            cx.quit();
            return;
        }
        window.request_animation_frame();
    }

    // ---- rendering ---------------------------------------------------

    pub(crate) fn color(t: &Theme, h: Highlight) -> Hsla {
        t.highlight(h).into()
    }

    #[allow(clippy::too_many_arguments)]
    /// Draw display row `r` (a whole line, or one wrapped piece of it).
    fn render_line(
        &self,
        r: usize,
        spans: &[Span],
        t: &Theme,
        font_size: f32,
        row_h: f32,
        gutter_w: f32,
        cursor_row: usize,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let row = self.row(r);
        let ix = row.line;
        let tab = AppSettings::tab_size_or(4);
        let raw = self.buffer.display_line(ix);
        let (disp, map) = expand_tabs(&raw, tab);
        let fg: Hsla = t.fg.into();
        let faint: Hsla = t.faint.into();
        // Whitespace shown from this char on (`usize::MAX` = none).
        let ws_from = match self.cfg.show_whitespace.as_str() {
            "all" => 0,
            "trailing" => raw.trim_end_matches([' ', '\t']).chars().count(),
            _ => usize::MAX,
        };
        let disp = if ws_from == usize::MAX {
            disp
        } else {
            show_whitespace(&raw, &disp, &map, ws_from)
        };
        // Runs over the display string's bytes.
        let mono = font(self.font_name());
        let mut runs: Vec<TextRun> = Vec::new();
        let mut span_i = 0;
        let mut disp_iter = disp.char_indices().peekable();
        for (ci, ch) in raw.chars().enumerate() {
            while span_i < spans.len() && spans[span_i].cols.end <= ci {
                span_i += 1;
            }
            let color = spans
                .get(span_i)
                .filter(|s| s.cols.start <= ci && ci < s.cols.end)
                .map(|s| Self::color(t, s.highlight))
                .unwrap_or(fg);
            let color = if ci >= ws_from && (ch == ' ' || ch == '\t') {
                faint
            } else {
                color
            };
            let width = if ch == '\t' { map[ci + 1] - map[ci] } else { 1 };
            let mut bytes = 0;
            for _ in 0..width {
                if let Some((_, c)) = disp_iter.next() {
                    bytes += c.len_utf8();
                }
            }
            match runs.last_mut() {
                Some(r) if r.color == color => r.len += bytes,
                _ => runs.push(TextRun {
                    len: bytes,
                    font: mono.clone(),
                    color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                }),
            }
        }
        let cw = self.char_w;
        // A wrapped row shows its line shifted left by the row's start.
        let sx = self.scroll_x + row.start as f32 * cw;
        // Wrapped rows clip at their end column; whole lines don't clip.
        let clip_w = (row.end != usize::MAX)
            .then(|| (row.end - row.start) as f32 * cw + if row.last { cw } else { 0. });
        let line_start = self.buffer.line_to_char(ix);
        let line_len = self.buffer.line_len(ix);
        let sel = self.selection();
        let sel_rect = (!sel.is_empty())
            .then(|| {
                let le = line_start + line_len;
                let s = sel.start.max(line_start);
                let e = sel.end.min(le + 1);
                (s < e || (sel.start <= line_start && sel.end > le)).then(|| {
                    let c0 = col_at(&map, s - line_start);
                    let c1 = col_at(&map, e.min(le) - line_start);
                    let extra = if sel.end > le { 0.6 } else { 0. };
                    (c0 as f32, c1 as f32 + extra)
                })
            })
            .flatten();
        let cursor_col = (r == cursor_row).then(|| {
            let col = self.cursor - line_start;
            col_at(&map, col) as f32
        });
        let is_current = self.row(cursor_row).line == ix;
        let first_piece = row.start == 0;
        let blame = (r == cursor_row && row.last && sel.is_empty())
            .then(|| self.blame_text(ix))
            .flatten()
            .map(|text| (map.last().copied().unwrap_or(0) as f32, text));
        // Keep rects on this row's span of the line.
        let lo = row.start as f32;
        let hi = if row.last {
            f32::INFINITY
        } else {
            row.end as f32
        };
        let clamp = |(a, b): (f32, f32)| {
            let (a, b) = (a.max(lo), b.min(hi));
            (a < b || (row.last && a == b)).then_some((a, b))
        };
        let sel_rect = sel_rect.and_then(clamp);
        let (extra_rects, extra_carets) = self.extra_on_line(line_start, line_len, &map);
        let extra_rects: Vec<(f32, f32)> = extra_rects.into_iter().filter_map(clamp).collect();
        let extra_carets: Vec<f32> = extra_carets
            .into_iter()
            .filter(|c| *c >= lo && (*c < hi || row.last))
            .collect();
        let cursor_col = cursor_col.filter(|c| *c >= lo && (*c < hi || row.last));
        let hits: Vec<(f32, f32, bool)> = self
            .match_cols(line_start, line_len, &map)
            .into_iter()
            .filter_map(|(a, b, cur)| clamp((a, b)).map(|(a, b)| (a, b, cur)))
            .collect();
        // The bracket at the cursor and its match, outlined.
        let brackets: Vec<f32> = self
            .bracket_cache
            .1
            .filter(|_| focused)
            .into_iter()
            .flat_map(|(a, b)| [a, b])
            .filter(|p| (line_start..line_start + line_len).contains(p))
            .map(|p| col_at(&map, p - line_start) as f32)
            .filter(|c| *c >= lo && (*c < hi || row.last))
            .collect();
        let mark = self.mark_for(ix);
        let numbers = self.cfg.line_numbers;
        // The guide sits at a screen column, so wrapped rows share it.
        let ruler =
            (self.cfg.ruler > 0).then_some(PAD_LEFT + self.cfg.ruler as f32 * cw - self.scroll_x);
        // A long line is shaped only around what's on screen: the row's
        // span when wrapped, else the scrolled-to columns plus a margin.
        let (first_col, disp, runs) = if raw.len() > WINDOW_MIN_CHARS {
            let (from, to) = if row.end != usize::MAX {
                (row.start, row.end + 1)
            } else {
                let w = self
                    .text_bounds
                    .get()
                    .map_or(2000., |b| f32::from(b.size.width));
                let from = (self.scroll_x / cw) as usize;
                (from.saturating_sub(64), from + (w / cw) as usize + 64)
            };
            let (c0, bytes) = visible_slice(&disp, from, to);
            (
                c0,
                disp[bytes.clone()].to_string(),
                slice_runs(&runs, bytes),
            )
        } else {
            (0, disp, runs)
        };
        // Wide chars sit in their own two-column cells so the font's own
        // CJK/emoji advance can't push later text off the column grid.
        let pieces: Vec<_> = text_pieces(&disp, runs)
            .into_iter()
            .map(|(col, text, runs)| {
                div()
                    .absolute()
                    .top_0()
                    .left(px((first_col + col) as f32 * cw))
                    .whitespace_nowrap()
                    .child(StyledText::new(SharedString::from(text)).with_runs(runs))
            })
            .collect();
        div()
            .id(r)
            .h(px(row_h))
            .w_full()
            .flex()
            .when(
                is_current && sel.is_empty() && self.cfg.highlight_current_line,
                |d| d.bg(t.surface),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(gutter_w))
                    .pr(px(10.))
                    .relative()
                    .flex()
                    .justify_end()
                    .children(mark.map(|m| {
                        let bar = div().absolute().left(px(3.)).w(px(3.));
                        match m {
                            sai_git::LineMark::Added => bar.top_0().h_full().bg(t.green),
                            sai_git::LineMark::Modified => bar.top_0().h_full().bg(t.accent),
                            // A short red tick on the boundary above.
                            sai_git::LineMark::DeletedAbove => {
                                bar.top(px(-2.)).h(px(5.)).w(px(7.)).bg(t.red)
                            }
                        }
                    }))
                    .text_color(if is_current { t.muted } else { t.faint })
                    .border_r_1()
                    .border_color(t.line)
                    .when(numbers && first_piece, |d| {
                        d.child(SharedString::from((ix + 1).to_string()))
                    })
                    .when(numbers && !first_piece, |d| {
                        d.child(SharedString::from("·"))
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .relative()
                    .overflow_hidden()
                    .cursor_text()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                            this.mouse_down(r, ev, window, cx)
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                            this.right_down(r, ev, window, cx)
                        }),
                    )
                    .children(ruler.filter(|x| *x >= 0.).map(|x| {
                        div()
                            .absolute()
                            .top_0()
                            .h_full()
                            .left(px(x))
                            .w(px(1.))
                            .bg(t.line)
                    }))
                    .children(hits.into_iter().map(|(a, b, current)| {
                        div()
                            .absolute()
                            .top(px(1.))
                            .h(px(row_h - 2.))
                            .left(px(PAD_LEFT + a * cw - sx))
                            .w(px(((b - a) * cw).max(2.)))
                            .bg(gpui::Rgba {
                                a: if current { 0.45 } else { 0.18 },
                                ..t.accent
                            })
                            .when(current, |d| d.border_1().border_color(t.accent))
                    }))
                    .children(brackets.into_iter().map(|c| {
                        div()
                            .absolute()
                            .top(px(1.))
                            .h(px(row_h - 2.))
                            .left(px(PAD_LEFT + c * cw - sx))
                            .w(px(cw))
                            .border_1()
                            .border_color(t.line_strong)
                            .bg(t.highlight)
                    }))
                    .children(extra_rects.into_iter().map(|(a, b)| {
                        div()
                            .absolute()
                            .top_0()
                            .h_full()
                            .left(px(PAD_LEFT + a * cw - sx))
                            .w(px(((b - a) * cw).max(2.)))
                            .bg(gpui::Rgba {
                                a: 0.28,
                                ..t.accent
                            })
                    }))
                    .children(extra_carets.into_iter().filter(|_| focused).map(|c| {
                        div()
                            .absolute()
                            .top(px(1.))
                            .h(px(row_h - 2.))
                            .left(px(PAD_LEFT + c * cw - sx - 1.))
                            .w(px(2.))
                            .bg(t.accent)
                    }))
                    .children(sel_rect.map(|(a, b)| {
                        div()
                            .absolute()
                            .top_0()
                            .h_full()
                            .left(px(PAD_LEFT + a * cw - sx))
                            .w(px(((b - a) * cw).max(2.)))
                            .bg(gpui::Rgba {
                                a: 0.28,
                                ..t.accent
                            })
                    }))
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .h_full()
                            // Wrapped rows clip to their own span, starting
                            // after the padding so earlier text can't show.
                            .when_some(clip_w, |d, w| {
                                d.left(px(PAD_LEFT)).w(px(w)).overflow_hidden()
                            })
                            .when(clip_w.is_none(), |d| d.left_0().w_full())
                            .child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .left(px(if clip_w.is_some() { -sx } else { PAD_LEFT - sx }))
                                    .size_full()
                                    .text_size(px(font_size))
                                    .line_height(px(row_h))
                                    .children(pieces),
                            ),
                    )
                    .children(blame.map(|(end_col, text)| {
                        div()
                            .absolute()
                            .top_0()
                            .left(px(PAD_LEFT + (end_col + 3.) * cw - sx))
                            .whitespace_nowrap()
                            .text_size(px(font_size * 0.92))
                            .line_height(px(row_h))
                            .text_color(t.faint)
                            .child(text)
                    }))
                    .children(cursor_col.filter(|_| focused).map(|c| {
                        div()
                            .absolute()
                            .top(px(1.))
                            .h(px(row_h - 2.))
                            .left(px(PAD_LEFT + c * cw - sx - 1.))
                            .w(px(2.))
                            .bg(t.accent)
                    })),
            )
    }
}

impl Focusable for Editor {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl EntityInputHandler for Editor {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let rope = self.buffer.rope();
        let max = rope.len_utf16_cu();
        let r = range.start.min(max)..range.end.min(max);
        let chars = rope.utf16_cu_to_char(r.start)..rope.utf16_cu_to_char(r.end);
        *actual = Some(r);
        Some(self.buffer.slice_string(chars))
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let rope = self.buffer.rope();
        let sel = self.selection();
        Some(UTF16Selection {
            range: rope.char_to_utf16_cu(sel.start)..rope.char_to_utf16_cu(sel.end),
            reversed: self.cursor < self.anchor,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let rope = self.buffer.rope();
        self.marked
            .as_ref()
            .map(|m| rope.char_to_utf16_cu(m.start)..rope.char_to_utf16_cu(m.end))
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.marked = None;
        self.end_composition();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only(cx) {
            self.marked = None;
            self.end_composition();
            return;
        }
        if range.is_none() && self.marked.is_none() {
            self.end_composition(); // A composition the IME never closed.
            // Plain typing: pairs auto-close, at every cursor.
            let text = text.to_string();
            self.multi(window, cx, |this, _, cx| this.type_text(&text, cx));
            return;
        }
        let rope = self.buffer.rope();
        let r = range
            .map(|r| rope.utf16_cu_to_char(r.start)..rope.utf16_cu_to_char(r.end))
            .or(self.marked.clone())
            .unwrap_or_else(|| self.selection());
        self.replace(r, text, cx);
        self.end_composition();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        new_selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only(cx) {
            return;
        }
        // The whole composition, through to the commit, is one undo step.
        if !self.composing && !self.buffer.in_batch() {
            self.buffer.begin_batch();
            self.composing = true;
        }
        let rope = self.buffer.rope();
        let r = range
            .map(|r| rope.utf16_cu_to_char(r.start)..rope.utf16_cu_to_char(r.end))
            .or(self.marked.clone())
            .unwrap_or_else(|| self.selection());
        let start = r.start;
        self.replace(r, text, cx);
        self.marked = (!text.is_empty()).then(|| start..start + text.chars().count());
        // The IME's caret (or selection) inside the composing text.
        if let Some(sel) = new_selected.filter(|_| !text.is_empty()) {
            let to_char = |u: usize| {
                let mut units = 0;
                text.chars()
                    .take_while(|c| {
                        units += c.len_utf16();
                        units <= u
                    })
                    .count()
            };
            self.anchor = start + to_char(sel.start);
            self.cursor = start + to_char(sel.end);
        }
        if text.is_empty() {
            self.end_composition();
        }
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let b = self.text_bounds.get()?;
        let rope = self.buffer.rope();
        let pos = rope.utf16_cu_to_char(range.start.min(rope.len_utf16_cu()));
        let r = self.row_of(pos);
        let row = self.row(r);
        let row_h = AppSettings::line_height_or(20.);
        let list = self.scroll.0.borrow().base_handle.bounds();
        let offset_y = f32::from(self.scroll.0.borrow().base_handle.offset().y);
        let y = list.top() + px(r as f32 * row_h + offset_y);
        let col = self.display_col(pos).saturating_sub(row.start);
        let x = b.left() + px(PAD_LEFT + col as f32 * self.char_w - self.scroll_x);
        Some(Bounds::new(point(x, y), size(px(self.char_w), px(row_h))))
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

impl Render for Editor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.bench.is_some() {
            self.bench_tick(window, cx);
        }
        self.schedule_parse(cx);
        let t = *cx.global::<Theme>();
        if self.cfg != AppSettings::get(cx).editor {
            self.cfg = AppSettings::get(cx).editor.clone();
        }
        let (font_size, row_h) = (self.cfg.font_size, self.cfg.line_height);
        let font_id = window.text_system().resolve_font(&font(self.font_name()));
        self.char_w = window
            .text_system()
            .advance(font_id, px(font_size), 'm')
            .map(|s| f32::from(s.width))
            .unwrap_or(font_size * 0.6);
        // Without numbers the gutter keeps room for the change marks.
        let gutter_w = if self.cfg.line_numbers {
            self.buffer.line_count().to_string().len().max(3) as f32 * self.char_w + 22.
        } else {
            12.
        };
        // Soft wrap: fit rows to the text area (one frame behind a resize).
        if self.wrapping() {
            let width = self
                .text_bounds
                .get()
                .map(|b| f32::from(b.size.width))
                .unwrap_or(600.);
            let cols = ((width - PAD_LEFT - 2. * self.char_w) / self.char_w).max(8.) as usize;
            self.update_wrap(cols);
            self.scroll_x = 0.;
        }
        let count = self.row_count();
        let cursor_row = self.row_of(self.cursor);
        let focused = self.focus.is_focused(window);
        if !focused && self.composing {
            // Focus went elsewhere mid-composition; don't keep merging
            // every later edit into its undo step.
            self.marked = None;
            self.end_composition();
        }

        if std::mem::take(&mut self.autoscroll) {
            self.scroll
                .scroll_to_item(cursor_row, ScrollStrategy::Nearest);
            if let Some(b) = self.text_bounds.get().filter(|_| !self.wrapping()) {
                let x = PAD_LEFT + self.display_col(self.cursor) as f32 * self.char_w;
                let w = f32::from(b.size.width);
                if x - self.scroll_x > w - 3. * self.char_w {
                    self.scroll_x = x - w + 6. * self.char_w;
                } else if x - self.scroll_x < PAD_LEFT {
                    self.scroll_x = (x - PAD_LEFT - 6. * self.char_w).max(0.);
                }
            }
        }

        self.bracket_pair();
        // Keep match highlights and change marks current as the text changes.
        self.refresh_matches(false);
        self.schedule_marks(cx);
        self.schedule_blame(cx);
        self.schedule_auto_save(cx);
        let find_bar = self.find_bar(&t, cx);
        let conflict_bar = self.conflict_bar(&t, cx);
        let placeholder = (self.loading || self.load_error.is_some()).then(|| {
            div()
                .p(px(12.))
                .text_color(if self.load_error.is_some() {
                    t.red
                } else {
                    t.faint
                })
                .child(self.load_error.clone().unwrap_or_else(|| "Loading…".into()))
        });
        let bounds_cell = self.text_bounds.clone();
        let entity = cx.entity();
        let focus = self.focus.clone();
        let gw = gutter_w;
        div()
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, a, w, cx| {
                this.multi(w, cx, |this, w, cx| this.move_left(a, w, cx))
            }))
            .on_action(cx.listener(|this, a, w, cx| {
                this.multi(w, cx, |this, w, cx| this.move_right(a, w, cx))
            }))
            .on_action(
                cx.listener(|this, a, w, cx| {
                    this.multi(w, cx, |this, w, cx| this.move_up(a, w, cx))
                }),
            )
            .on_action(cx.listener(|this, a, w, cx| {
                this.multi(w, cx, |this, w, cx| this.move_down(a, w, cx))
            }))
            .on_action(cx.listener(|this, a, w, cx| {
                this.multi(w, cx, |this, w, cx| this.select_left(a, w, cx))
            }))
            .on_action(cx.listener(|this, a, w, cx| {
                this.multi(w, cx, |this, w, cx| this.select_right(a, w, cx))
            }))
            .on_action(cx.listener(|this, a, w, cx| {
                this.multi(w, cx, |this, w, cx| this.select_up(a, w, cx))
            }))
            .on_action(cx.listener(|this, a, w, cx| {
                this.multi(w, cx, |this, w, cx| this.select_down(a, w, cx))
            }))
            .on_action(cx.listener(|this, a, w, cx| {
                this.multi(w, cx, |this, w, cx| this.word_left(a, w, cx))
            }))
            .on_action(cx.listener(|this, a, w, cx| {
                this.multi(w, cx, |this, w, cx| this.word_right(a, w, cx))
            }))
            .on_action(cx.listener(|this, a, w, cx| {
                this.multi(w, cx, |this, w, cx| this.select_word_left(a, w, cx))
            }))
            .on_action(cx.listener(|this, a, w, cx| {
                this.multi(w, cx, |this, w, cx| this.select_word_right(a, w, cx))
            }))
            .on_action(cx.listener(|this, a, w, cx| {
                this.multi(w, cx, |this, w, cx| this.line_start(a, w, cx))
            }))
            .on_action(cx.listener(|this, a, w, cx| {
                this.multi(w, cx, |this, w, cx| this.line_end(a, w, cx))
            }))
            .on_action(cx.listener(|this, a, w, cx| {
                this.multi(w, cx, |this, w, cx| this.select_line_start(a, w, cx))
            }))
            .on_action(cx.listener(|this, a, w, cx| {
                this.multi(w, cx, |this, w, cx| this.select_line_end(a, w, cx))
            }))
            .on_action(cx.listener(Self::page_up))
            .on_action(cx.listener(Self::page_down))
            .on_action(cx.listener(Self::doc_start))
            .on_action(cx.listener(Self::doc_end))
            .on_action(cx.listener(Self::select_doc_start))
            .on_action(cx.listener(Self::select_doc_end))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(|this, a, w, cx| {
                this.multi(w, cx, |this, w, cx| this.backspace(a, w, cx))
            }))
            .on_action(
                cx.listener(|this, a, w, cx| {
                    this.multi(w, cx, |this, w, cx| this.delete(a, w, cx))
                }),
            )
            .on_action(cx.listener(|this, a, w, cx| {
                this.multi(w, cx, |this, w, cx| this.delete_word_left(a, w, cx))
            }))
            .on_action(cx.listener(|this, a, w, cx| {
                this.multi(w, cx, |this, w, cx| this.delete_word_right(a, w, cx))
            }))
            .on_action(
                cx.listener(|this, a, w, cx| {
                    this.multi(w, cx, |this, w, cx| this.newline(a, w, cx))
                }),
            )
            .on_action(
                cx.listener(|this, a, w, cx| {
                    this.multi(w, cx, |this, w, cx| this.indent(a, w, cx))
                }),
            )
            .on_action(
                cx.listener(|this, a, w, cx| {
                    this.multi(w, cx, |this, w, cx| this.outdent(a, w, cx))
                }),
            )
            .on_action(cx.listener(Self::undo))
            .on_action(cx.listener(Self::redo))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_action(
                cx.listener(|this, a, w, cx| this.multi(w, cx, |this, w, cx| this.paste(a, w, cx))),
            )
            .on_action(cx.listener(Self::duplicate_line))
            .on_action(cx.listener(Self::delete_line))
            .on_action(cx.listener(Self::toggle_comment))
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(|this, _: &Find, window, cx| this.open_find(false, window, cx)))
            .on_action(
                cx.listener(|this, _: &FindReplace, window, cx| this.open_find(true, window, cx)),
            )
            .on_action(cx.listener(|this, _: &FindNext, _, cx| {
                if this.find.is_some() {
                    this.step(true, cx)
                }
            }))
            .on_action(cx.listener(|this, _: &FindPrev, _, cx| {
                if this.find.is_some() {
                    this.step(false, cx)
                }
            }))
            .on_action(cx.listener(|this, _: &CloseFind, window, cx| {
                // Escape drops extra cursors first, then closes find.
                if !this.clear_extra_cursors(cx) {
                    this.close_find(window, cx);
                }
            }))
            .on_action(
                cx.listener(|this, _: &AddCursorAbove, _, cx| this.add_cursor_vertical(false, cx)),
            )
            .on_action(
                cx.listener(|this, _: &AddCursorBelow, _, cx| this.add_cursor_vertical(true, cx)),
            )
            .on_action(
                cx.listener(|this, _: &SelectNextOccurrence, _, cx| {
                    this.select_next_occurrence(cx)
                }),
            )
            .on_action(cx.listener(|this, _: &ToggleInlineBlame, _, cx| {
                this.blame_on = Some(!this.blame_enabled());
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleSoftWrap, _, cx| {
                this.soft_wrap = Some(!this.soft_wrap_on());
                if this.soft_wrap_on() && this.buffer.line_count() > wrap::MAX_WRAP_LINES {
                    this.status = Some("Soft wrap is off for files this large".into());
                }
                this.autoscroll = true;
                cx.notify();
            }))
            .on_scroll(cx.listener(Self::scroll_wheel))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.end_drag()),
            )
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(t.bg)
            .font_family(self.font_name())
            .text_size(px(font_size))
            .line_height(px(row_h))
            .children(conflict_bar)
            .children(find_bar)
            .children(self.context_menu(&t, cx))
            .children(placeholder)
            .child(
                uniform_list(
                    "editor-lines",
                    count,
                    cx.processor(move |this, range: Range<usize>, _, cx| {
                        let _t0 = Instant::now();
                        if range.is_empty() {
                            return Vec::new();
                        }
                        // Highlight the lines the visible rows come from.
                        let first = this.row(range.start).line;
                        let last = this.row(range.end - 1).line;
                        let lines = first..last + 1;
                        let spans = match this.syntax.as_mut() {
                            Some(s) => s.highlight_lines(this.buffer.rope(), lines.clone()),
                            None => vec![Vec::new(); lines.len()],
                        };
                        // An upper bound on display width (tabs at full size).
                        let tab = AppSettings::tab_size_or(4);
                        let widest = lines
                            .clone()
                            .map(|l| {
                                let t = this.buffer.display_line(l);
                                t.chars().count() + t.matches('\t').count() * (tab - 1)
                            })
                            .max()
                            .unwrap_or(0);
                        this.widest_visible.set(widest);
                        range
                            .map(|r| {
                                let line = this.row(r).line;
                                let sp = spans.get(line - first).cloned().unwrap_or_default();
                                this.render_line(
                                    r, &sp, &t, font_size, row_h, gw, cursor_row, focused, cx,
                                )
                            })
                            .collect::<Vec<_>>()
                            .tap_time(_t0)
                    }),
                )
                .track_scroll(&self.scroll)
                .flex_1(),
            )
            // Records the text area for hit-testing and registers IME input.
            .child(
                canvas(
                    move |bounds, _, _| bounds,
                    move |bounds, _, window, cx| {
                        let text_area = Bounds::new(
                            point(bounds.left() + px(gw), bounds.top()),
                            size(bounds.size.width - px(gw), bounds.size.height),
                        );
                        bounds_cell.set(Some(text_area));
                        // Drags are followed anywhere in the window, so a
                        // selection can run past the editor's edges.
                        let drag = entity.downgrade();
                        window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                            if phase != DispatchPhase::Bubble {
                                return;
                            }
                            let _ = drag.update(cx, |this, cx| {
                                if !this.selecting {
                                    return;
                                }
                                if ev.pressed_button == Some(MouseButton::Left) {
                                    this.drag_to(ev.position, cx);
                                } else {
                                    this.end_drag();
                                }
                            });
                        });
                        let up = entity.downgrade();
                        window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                            if phase == DispatchPhase::Bubble {
                                let _ = up.update(cx, |this, _| this.end_drag());
                            }
                        });
                        window.handle_input(&focus, ElementInputHandler::new(bounds, entity), cx);
                    },
                )
                .absolute()
                .size_full(),
            )
    }
}

/// Small helpers on settings used by the editor.
impl AppSettings {
    pub fn tab_size_or(default: usize) -> usize {
        TAB_SIZE.with(|t| t.get()).unwrap_or(default)
    }
    pub fn line_height_or(default: f32) -> f32 {
        LINE_HEIGHT.with(|t| t.get()).unwrap_or(default)
    }
}

thread_local! {
    /// Mirrors of editor settings for code paths without `cx` (updated on render).
    static TAB_SIZE: Cell<Option<usize>> = const { Cell::new(None) };
    static LINE_HEIGHT: Cell<Option<f32>> = const { Cell::new(None) };
}

/// Refresh the mirrors above; called from the shell each frame.
pub fn sync_settings(cx: &App) {
    let e = &AppSettings::get(cx).editor;
    TAB_SIZE.with(|t| t.set(Some(e.tab_size as usize)));
    LINE_HEIGHT.with(|t| t.set(Some(e.line_height)));
}

thread_local! {
    /// Every editor alive, so project-wide edits can go through the open
    /// buffer instead of writing under it.
    static OPEN_EDITORS: std::cell::RefCell<Vec<gpui::WeakEntity<Editor>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// The open (loaded) editor showing `path`, if any.
pub fn open_editor_for(path: &Path, cx: &App) -> Option<gpui::Entity<Editor>> {
    let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    OPEN_EDITORS.with(|o| {
        o.borrow().iter().filter_map(|e| e.upgrade()).find(|e| {
            let ed = e.read(cx);
            !ed.loading
                && ed
                    .buffer
                    .path()
                    .is_some_and(|p| p == path || std::fs::canonicalize(p).is_ok_and(|p| p == real))
        })
    })
}

impl Editor {
    /// Project replace for a file open here: replace `q`'s matches in the
    /// buffer as one undo step. A buffer that was clean is saved, so the
    /// file on disk changes as it would for a closed file; one with
    /// unsaved edits stays unsaved. Returns how many were replaced.
    pub fn replace_matches(
        &mut self,
        q: &sai_search::Query,
        with: &str,
        cx: &mut Context<Self>,
    ) -> Result<usize, String> {
        if self.buffer.is_read_only() {
            return Err("read-only".into());
        }
        let text = self.buffer.rope().to_string();
        let ranges = sai_search::match_ranges(&text, q)?;
        if ranges.is_empty() {
            return Ok(0);
        }
        let rope = self.buffer.rope();
        let chars: Vec<Range<usize>> = ranges
            .iter()
            .map(|r| rope.byte_to_char(r.start)..rope.byte_to_char(r.end))
            .collect();
        let was_clean = !self.buffer.is_dirty();
        self.replace_ranges(&chars, with);
        if was_clean {
            self.write_to_disk(false, false, cx);
            if self.buffer.is_dirty() {
                let why = if self.conflict {
                    "it changed on disk".to_string()
                } else {
                    self.status
                        .as_ref()
                        .map_or("unknown".into(), |s| s.to_string())
                };
                cx.notify();
                return Err(format!(
                    "replaced {} in the editor but not saved ({why})",
                    chars.len()
                ));
            }
        }
        cx.notify();
        Ok(chars.len())
    }
}

/// The open (loaded) editor whose path is one of `paths`, as given (no
/// filesystem calls: safe on the UI thread).
pub(crate) fn open_editor_at(paths: &[PathBuf], cx: &App) -> Option<gpui::Entity<Editor>> {
    OPEN_EDITORS.with(|o| {
        o.borrow().iter().filter_map(|e| e.upgrade()).find(|e| {
            let ed = e.read(cx);
            !ed.loading
                && ed
                    .buffer
                    .path()
                    .is_some_and(|p| paths.iter().any(|q| q == p))
        })
    })
}

impl Editor {
    /// The buffer's version, which changes with every edit.
    pub(crate) fn buffer_version(&self) -> u64 {
        self.buffer.version()
    }

    /// The text as shown (unsaved edits included) and its version; `None`
    /// while it loads. Cheap: ropes share their chunks.
    pub(crate) fn text_snapshot(&self) -> Option<(u64, ropey::Rope)> {
        (!self.loading).then(|| (self.buffer.version(), self.buffer.rope().clone()))
    }
}

/// Path helper for tabs.
pub fn same_file(a: &Path, b: &Path) -> bool {
    a == b || std::fs::canonicalize(a).ok() == std::fs::canonicalize(b).ok()
}

trait TapTime {
    fn tap_time(self, t0: Instant) -> Self;
}

impl<T> TapTime for T {
    fn tap_time(self, t0: Instant) -> Self {
        if std::env::var_os("SAI_RS_FRAME_STATS").is_some() {
            eprintln!("rows {:.3} ms", t0.elapsed().as_secs_f64() * 1e3);
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::{expand_tabs, show_whitespace};

    #[test]
    fn whitespace_marks_keep_columns() {
        let raw = "a\tb  ";
        let (disp, map) = expand_tabs(raw, 4);
        assert_eq!(show_whitespace(raw, &disp, &map, 0), "a→  b··");
        assert_eq!(show_whitespace(raw, &disp, &map, 3), "a   b··");
    }

    #[test]
    fn wide_and_combining_chars_take_their_columns() {
        // 'e' + combining acute (0 cols), a wide CJK char (2), then a tab.
        let raw = "e\u{301}中\tx";
        let (disp, map) = expand_tabs(raw, 4);
        assert_eq!(map, vec![0, 1, 1, 3, 4, 5]);
        assert_eq!(disp, "e\u{301}中 x");
        assert_eq!(show_whitespace(raw, &disp, &map, 0), "e\u{301}中→x");
        // Control chars take one visible column.
        let (disp, map) = expand_tabs("a\0b", 4);
        assert_eq!(map, vec![0, 1, 2, 3]);
        assert_eq!(disp.chars().count(), 3);
    }

    #[test]
    fn wide_chars_get_their_own_pieces() {
        use gpui::{TextRun, font};
        let run = |len| TextRun {
            len,
            font: font("x"),
            color: gpui::black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let disp = "ab中cd";
        // A colour change after "a" and another after "中".
        let pieces = super::text_pieces(disp, vec![run(1), run(4), run(2)]);
        let shape: Vec<(usize, &str, Vec<usize>)> = pieces
            .iter()
            .map(|(c, t, r)| (*c, t.as_str(), r.iter().map(|r| r.len).collect()))
            .collect();
        assert_eq!(
            shape,
            vec![
                (0, "ab", vec![1, 1]),
                (2, "中", vec![3]),
                (4, "cd", vec![2])
            ]
        );
    }

    #[test]
    fn visible_slices_cut_on_columns() {
        use super::visible_slice;
        let s = "abcdef中gh";
        assert_eq!(visible_slice(s, 2, 4), (2, 2..4));
        // The wide char spans columns 6-7.
        assert_eq!(visible_slice(s, 6, 9), (6, 6..10));
        assert_eq!(visible_slice(s, 7, 9), (8, 9..10));
        assert_eq!(visible_slice(s, 50, 60), (10, 11..11));
        assert_eq!(super::col_at(&[0, 1, 2], 9), 2);
    }

    #[test]
    fn tabs_expand_to_stops() {
        let (s, map) = expand_tabs("a\tb", 4);
        assert_eq!(s, "a   b");
        assert_eq!(map, vec![0, 1, 4, 5]);
    }
}
