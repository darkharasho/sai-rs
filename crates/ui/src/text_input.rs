//! Single-line text field with IME support, selection, clipboard and mouse.
//!
//! Adapted from GPUI's `input` example. Emits [`InputEvent`]s so owners can
//! react to edits and Enter.

use std::ops::Range;

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, ClipboardItem, Context, CursorStyle, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable,
    GlobalElementId, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PaintQuad, Pixels, Point, ShapedLine, SharedString, Size, Style, TextRun, UTF16Selection,
    UnderlineStyle, Window, WrappedLine, actions, div, fill, point, prelude::*, px, relative, size,
};
use sai_theme::Theme;
use unicode_segmentation::UnicodeSegmentation;

actions!(
    input,
    [
        Backspace,
        Delete,
        DeleteWordLeft,
        Left,
        Right,
        WordLeft,
        WordRight,
        SelectLeft,
        SelectRight,
        SelectWordLeft,
        SelectWordRight,
        SelectAll,
        Home,
        End,
        SelectHome,
        SelectEnd,
        Undo,
        Redo,
        Paste,
        Cut,
        Copy,
        Submit,
        /// Submit the other way (ctrl/cmd-enter).
        SubmitAlt,
        /// Insert a line break (multi-line fields only).
        InsertNewline,
        Up,
        Down,
    ]
);

/// Key context for text fields; bindings in [`key_bindings`] use it.
pub const CONTEXT: &str = "TextInput";

/// `(keys, action)` pairs for the `TextInput` context. Keys may use `secondary-`.
pub fn key_bindings() -> Vec<(&'static str, Box<dyn gpui::Action>)> {
    vec![
        ("backspace", Box::new(Backspace)),
        ("delete", Box::new(Delete)),
        ("ctrl-backspace", Box::new(DeleteWordLeft)),
        ("alt-backspace", Box::new(DeleteWordLeft)),
        ("left", Box::new(Left)),
        ("right", Box::new(Right)),
        ("ctrl-left", Box::new(WordLeft)),
        ("ctrl-right", Box::new(WordRight)),
        ("alt-left", Box::new(WordLeft)),
        ("alt-right", Box::new(WordRight)),
        ("shift-left", Box::new(SelectLeft)),
        ("shift-right", Box::new(SelectRight)),
        ("ctrl-shift-left", Box::new(SelectWordLeft)),
        ("ctrl-shift-right", Box::new(SelectWordRight)),
        ("alt-shift-left", Box::new(SelectWordLeft)),
        ("alt-shift-right", Box::new(SelectWordRight)),
        ("shift-home", Box::new(SelectHome)),
        ("shift-end", Box::new(SelectEnd)),
        ("secondary-z", Box::new(Undo)),
        ("secondary-shift-z", Box::new(Redo)),
        ("ctrl-y", Box::new(Redo)),
        ("secondary-a", Box::new(SelectAll)),
        ("secondary-v", Box::new(Paste)),
        ("secondary-c", Box::new(Copy)),
        ("secondary-x", Box::new(Cut)),
        ("home", Box::new(Home)),
        ("end", Box::new(End)),
        ("enter", Box::new(Submit)),
        ("secondary-enter", Box::new(SubmitAlt)),
        ("shift-enter", Box::new(InsertNewline)),
        ("up", Box::new(Up)),
        ("down", Box::new(Down)),
    ]
}

pub enum InputEvent {
    Changed,
    Submit,
    /// Ctrl/Cmd+Enter: submit the other way (the chat composer queues
    /// instead of interrupting, or the reverse).
    SubmitAlt,
}

pub struct TextInput {
    focus_handle: FocusHandle,
    content: SharedString,
    placeholder: SharedString,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    last_layout: Option<ShapedLine>,
    last_bounds: Option<Bounds<Pixels>>,
    is_selecting: bool,
    multiline: bool,
    /// Multi-line layout from the last paint: (start byte, y offset, line).
    /// Offsets are within the content, before `scroll_y`.
    wrapped: Vec<(usize, Pixels, WrappedLine)>,
    line_height: Pixels,
    /// Multi-line fields stop growing at this many lines and scroll.
    max_lines: Option<usize>,
    /// How far the multi-line content is scrolled up.
    scroll_y: Pixels,
    /// Bring the cursor into view on the next paint.
    autoscroll: bool,
    /// Height of all the wrapped text at the last paint.
    content_height: Pixels,
    history: History,
    /// The kind and cursor of the edit about to be made, when the caller
    /// knows better than the text does (deleting at the cursor).
    next_edit: Option<(EditKind, usize)>,
    /// Where the right-click menu is open, in window coordinates.
    menu: Option<Point<Pixels>>,
}

/// What the field looked like before an edit.
#[derive(Clone)]
struct Snapshot {
    content: SharedString,
    selected_range: Range<usize>,
    selection_reversed: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EditKind {
    /// One grapheme typed at the cursor.
    Typing,
    /// One grapheme or word removed at the cursor.
    Deleting,
    /// Anything else (paste, cut, replacing a selection, set_text): its
    /// own undo step.
    Other,
    /// Committing IME text: the composition's start already saved a step.
    Composed,
}

/// Undo/redo snapshots. Runs of typing (up to a word boundary) or of
/// deleting at the cursor undo as one step.
#[derive(Default)]
struct History {
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    last: Option<EditKind>,
    /// Where the cursor ended after the last edit; moving it ends a run.
    last_cursor: usize,
}

const HISTORY_MAX: usize = 200;

impl EventEmitter<InputEvent> for TextInput {}

impl TextInput {
    pub fn new(placeholder: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            content: SharedString::default(),
            placeholder: placeholder.into(),
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            last_layout: None,
            last_bounds: None,
            is_selecting: false,
            multiline: false,
            wrapped: Vec::new(),
            line_height: px(20.),
            max_lines: None,
            scroll_y: px(0.),
            autoscroll: false,
            content_height: px(0.),
            history: History::default(),
            next_edit: None,
            menu: None,
        }
    }

    /// Stop growing at `lines` lines and scroll past that (multi-line).
    pub fn max_lines(mut self, lines: usize) -> Self {
        self.max_lines = Some(lines.max(1));
        self
    }

    /// Save the state before an edit of `kind` made with the cursor at
    /// `cursor`, unless it continues the current run of typing or deleting.
    fn record(&mut self, kind: EditKind, text: &str, cursor: usize) {
        // A space after a word starts a new step, so undo goes word by word.
        let word_break = kind == EditKind::Typing
            && text.chars().all(char::is_whitespace)
            && !self.content[..cursor.min(self.content.len())]
                .chars()
                .next_back()
                .is_some_and(char::is_whitespace);
        let h = &self.history;
        let continues = kind != EditKind::Other
            && h.last == Some(kind)
            && cursor == h.last_cursor
            && !word_break;
        if !continues {
            let snap = self.snapshot();
            let h = &mut self.history;
            h.undo.push(snap);
            if h.undo.len() > HISTORY_MAX {
                h.undo.remove(0);
            }
        }
        self.history.redo.clear();
        self.history.last = Some(kind);
    }

    /// Replace `range` with `text` as one edit: records history, moves the
    /// cursor after the text, and tells listeners.
    fn edit(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        let (kind, cursor) = self.next_edit.take().unwrap_or_else(|| {
            let typing = range.is_empty() && text.graphemes(true).count() == 1 && text != "\n";
            (
                if typing {
                    EditKind::Typing
                } else {
                    EditKind::Other
                },
                range.start,
            )
        });
        if kind == EditKind::Composed {
            self.history.last = None;
        } else {
            self.record(kind, text, cursor);
        }
        self.content =
            (self.content[0..range.start].to_owned() + text + &self.content[range.end..]).into();
        let end = range.start + text.len();
        self.selected_range = end..end;
        self.selection_reversed = false;
        self.marked_range = None;
        self.history.last_cursor = end;
        self.autoscroll = true;
        cx.emit(InputEvent::Changed);
        cx.notify();
    }

    /// Delete the selection, or (with none) up to `to` from the cursor.
    fn delete_to(&mut self, to: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let cursor = self.cursor_offset();
            self.select_to(to, cx);
            self.next_edit = Some((EditKind::Deleting, cursor));
            if self.selected_range.is_empty() {
                self.next_edit = None;
                return;
            }
        } else {
            self.next_edit = Some((EditKind::Other, 0));
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            content: self.content.clone(),
            selected_range: self.selected_range.clone(),
            selection_reversed: self.selection_reversed,
        }
    }

    fn restore(&mut self, s: Snapshot, cx: &mut Context<Self>) {
        self.content = s.content;
        self.selected_range = s.selected_range;
        self.selection_reversed = s.selection_reversed;
        self.marked_range = None;
        self.history.last = None;
        self.autoscroll = true;
        cx.emit(InputEvent::Changed);
        cx.notify();
    }

    fn undo(&mut self, _: &Undo, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(s) = self.history.undo.pop() {
            let now = self.snapshot();
            self.history.redo.push(now);
            self.restore(s, cx);
        }
    }

    fn redo(&mut self, _: &Redo, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(s) = self.history.redo.pop() {
            let now = self.snapshot();
            self.history.undo.push(now);
            self.restore(s, cx);
        }
    }

    /// Byte offset where the line holding `offset` starts (multi-line:
    /// the logical line; single-line: the start).
    fn line_start(&self, offset: usize) -> usize {
        if !self.multiline {
            return 0;
        }
        self.content[..offset].rfind('\n').map_or(0, |i| i + 1)
    }

    fn line_end(&self, offset: usize) -> usize {
        if !self.multiline {
            return self.content.len();
        }
        self.content[offset..]
            .find('\n')
            .map_or(self.content.len(), |i| offset + i)
    }

    /// The word (or run of spaces/punctuation) around `offset`.
    fn word_range(&self, offset: usize) -> Range<usize> {
        for (idx, w) in self.content.split_word_bound_indices() {
            let end = idx + w.len();
            if offset < end || end == self.content.len() {
                return idx..end;
            }
        }
        offset..offset
    }

    /// A field that wraps and grows; Shift+Enter inserts a line break.
    pub fn multiline(mut self) -> Self {
        self.multiline = true;
        self
    }

    pub fn text(&self) -> &str {
        &self.content
    }

    /// Replace the whole text (an undoable step), cursor at the end.
    pub fn set_text(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        let text: SharedString = text.into();
        if text == self.content {
            return;
        }
        self.next_edit = Some((EditKind::Other, 0));
        self.edit(0..self.content.len(), &text, cx);
    }

    /// Type `text` at the cursor, replacing any selection.
    pub fn insert(&mut self, text: &str, cx: &mut Context<Self>) {
        let range = self
            .marked_range
            .take()
            .unwrap_or(self.selected_range.clone());
        self.edit(range, text, cx);
    }

    pub fn set_placeholder(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.placeholder = text.into();
        cx.notify();
    }

    fn left(&mut self, _: &Left, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.previous_boundary(self.cursor_offset()), cx);
        } else {
            self.move_to(self.selected_range.start, cx)
        }
    }

    fn right(&mut self, _: &Right, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.next_boundary(self.selected_range.end), cx);
        } else {
            self.move_to(self.selected_range.end, cx)
        }
    }

    fn word_left(&mut self, _: &WordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.previous_word(self.cursor_offset()), cx);
    }

    fn word_right(&mut self, _: &WordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.next_word(self.cursor_offset()), cx);
    }

    fn select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_boundary(self.cursor_offset()), cx);
    }

    fn select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_boundary(self.cursor_offset()), cx);
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
        self.select_to(self.content.len(), cx)
    }

    fn select_word_left(&mut self, _: &SelectWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_word(self.cursor_offset()), cx);
    }

    fn select_word_right(&mut self, _: &SelectWordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_word(self.cursor_offset()), cx);
    }

    fn home(&mut self, _: &Home, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.line_start(self.cursor_offset()), cx);
    }

    fn end(&mut self, _: &End, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.line_end(self.cursor_offset()), cx);
    }

    fn select_home(&mut self, _: &SelectHome, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.line_start(self.cursor_offset()), cx);
    }

    fn select_end(&mut self, _: &SelectEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.line_end(self.cursor_offset()), cx);
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        self.delete_to(self.previous_boundary(self.cursor_offset()), window, cx)
    }

    fn delete_word_left(
        &mut self,
        _: &DeleteWordLeft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.delete_to(self.previous_word(self.cursor_offset()), window, cx)
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        self.delete_to(self.next_boundary(self.cursor_offset()), window, cx)
    }

    fn submit(&mut self, _: &Submit, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(InputEvent::Submit);
    }

    fn submit_alt(&mut self, _: &SubmitAlt, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(InputEvent::SubmitAlt);
    }

    fn insert_newline(&mut self, _: &InsertNewline, window: &mut Window, cx: &mut Context<Self>) {
        if self.multiline {
            self.replace_text_in_range(None, "\n", window, cx);
        }
    }

    /// Where `offset` is drawn in the multi-line layout (relative to bounds).
    fn wrapped_position(&self, offset: usize) -> Option<Point<Pixels>> {
        let lh = self.line_height;
        let (start, y, line) = self
            .wrapped
            .iter()
            .rev()
            .find(|(start, _, _)| *start <= offset)?;
        let p = line
            .position_for_index(offset - start, lh)
            .unwrap_or(point(line.width(), px(0.)));
        Some(point(p.x, *y + p.y))
    }

    fn wrapped_index(&self, pos: Point<Pixels>) -> usize {
        let lh = self.line_height;
        let Some((start, y, line)) = self
            .wrapped
            .iter()
            .rev()
            .find(|(_, y, _)| *y <= pos.y)
            .or(self.wrapped.first())
        else {
            return 0;
        };
        let local = point(pos.x, (pos.y - *y).max(px(0.)));
        let ix = match line.closest_index_for_position(local, lh) {
            Ok(i) | Err(i) => i,
        };
        (start + ix).min(self.content.len())
    }

    fn vertical(&mut self, dir: f32, cx: &mut Context<Self>) -> bool {
        if !self.multiline || self.wrapped.is_empty() {
            return false;
        }
        let Some(p) = self.wrapped_position(self.cursor_offset()) else {
            return false;
        };
        let target_y = p.y + self.line_height * dir + self.line_height / 2.;
        let last = self
            .wrapped
            .last()
            .map(|(_, y, l)| *y + l.size(self.line_height).height)
            .unwrap_or(px(0.));
        if target_y < px(0.) || target_y > last {
            return false;
        }
        let ix = self.wrapped_index(point(p.x, target_y));
        self.move_to(ix, cx);
        true
    }

    fn up(&mut self, _: &Up, _: &mut Window, cx: &mut Context<Self>) {
        if !self.vertical(-1., cx) {
            cx.propagate();
        }
    }

    fn down(&mut self, _: &Down, _: &mut Window, cx: &mut Context<Self>) {
        if !self.vertical(1., cx) {
            cx.propagate();
        }
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.is_selecting = true;
        window.focus(&self.focus_handle, cx);
        let ix = self.index_for_mouse_position(event.position);
        match event.click_count {
            2 => {
                let word = self.word_range(ix);
                self.move_to(word.start, cx);
                self.select_to(word.end, cx);
                self.is_selecting = false;
            }
            n if n >= 3 => {
                self.move_to(self.line_start(ix), cx);
                self.select_to(self.line_end(ix), cx);
                self.is_selecting = false;
            }
            _ if event.modifiers.shift => self.select_to(ix, cx),
            _ => self.move_to(ix, cx),
        }
    }

    fn on_right_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        let ix = self.index_for_mouse_position(event.position);
        if !crate::context_menu::keeps_selection(&self.selected_range, ix) {
            self.move_to(ix, cx);
        }
        self.menu = Some(event.position);
        cx.stop_propagation();
        cx.notify();
    }

    /// Cut / Copy / Paste / Select all at the open menu's position.
    fn context_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let pos = self.menu?;
        let t = *cx.try_global::<Theme>()?;
        let this = cx.entity().downgrade();
        let state = crate::context_menu::EditState {
            has_selection: !self.selected_range.is_empty(),
            can_paste: cx
                .read_from_clipboard()
                .is_some_and(|c| c.text().is_some_and(|t| !t.is_empty())),
            editable: true,
        };
        let entries = crate::context_menu::edit_entries(
            state,
            crate::context_menu::EditHandlers {
                cut: crate::context_menu::on(&this, |me, w, cx| me.cut(&Cut, w, cx)),
                copy: crate::context_menu::on(&this, |me, w, cx| me.copy(&Copy, w, cx)),
                paste: crate::context_menu::on(&this, |me, w, cx| me.paste(&Paste, w, cx)),
                select_all: crate::context_menu::on(&this, |me, w, cx| {
                    me.select_all(&SelectAll, w, cx)
                }),
            },
        );
        let dismiss = crate::context_menu::on(&this, |me, _, cx| {
            me.menu = None;
            cx.notify();
        });
        Some(crate::context_menu::render(&t, pos, entries, dismiss))
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_selecting {
            self.select_to(self.index_for_mouse_position(event.position), cx);
        }
    }

    fn on_scroll_wheel(
        &mut self,
        event: &gpui::ScrollEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(b) = self.last_bounds else { return };
        let max = (self.content_height - b.size.height).max(px(0.));
        if max <= px(0.) {
            return; // Nothing to scroll; let the pane behind scroll.
        }
        let dy = event.delta.pixel_delta(self.line_height).y;
        self.scroll_y = (self.scroll_y - dy).max(px(0.)).min(max);
        cx.stop_propagation();
        cx.notify();
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            let text = if self.multiline {
                text.to_string()
            } else {
                text.replace('\n', " ")
            };
            self.replace_text_in_range(None, &text, window, cx);
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
            self.replace_text_in_range(None, "", window, cx)
        }
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.selected_range = offset..offset;
        self.selection_reversed = false;
        self.autoscroll = true;
        cx.notify()
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn index_for_mouse_position(&self, position: Point<Pixels>) -> usize {
        if self.content.is_empty() {
            return 0;
        }
        if self.multiline {
            let Some(b) = self.last_bounds else { return 0 };
            return self.wrapped_index(point(
                position.x - b.left(),
                position.y - b.top() + self.scroll_y,
            ));
        }
        let (Some(bounds), Some(line)) = (self.last_bounds.as_ref(), self.last_layout.as_ref())
        else {
            return 0;
        };
        if position.y < bounds.top() {
            return 0;
        }
        if position.y > bounds.bottom() {
            return self.content.len();
        }
        line.closest_index_for_x(position.x - bounds.left())
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        if self.selection_reversed {
            self.selected_range.start = offset
        } else {
            self.selected_range.end = offset
        };
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        self.autoscroll = true;
        cx.notify()
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf8_offset = 0;
        let mut utf16_count = 0;
        for ch in self.content.chars() {
            if utf16_count >= offset {
                break;
            }
            utf16_count += ch.len_utf16();
            utf8_offset += ch.len_utf8();
        }
        utf8_offset
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16_offset = 0;
        let mut utf8_count = 0;
        for ch in self.content.chars() {
            if utf8_count >= offset {
                break;
            }
            utf8_count += ch.len_utf8();
            utf16_offset += ch.len_utf16();
        }
        utf16_offset
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .rev()
            .find_map(|(idx, _)| (idx < offset).then_some(idx))
            .unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .find_map(|(idx, _)| (idx > offset).then_some(idx))
            .unwrap_or(self.content.len())
    }

    fn previous_word(&self, offset: usize) -> usize {
        self.content
            .split_word_bound_indices()
            .rev()
            .find_map(|(idx, w)| (idx < offset && !w.trim().is_empty()).then_some(idx))
            .unwrap_or(0)
    }

    fn next_word(&self, offset: usize) -> usize {
        self.content
            .split_word_bound_indices()
            .find_map(|(idx, w)| {
                let end = idx + w.len();
                (end > offset && !w.trim().is_empty()).then_some(end)
            })
            .unwrap_or(self.content.len())
    }
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.content[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_range = self.range_from_utf16(&range_utf16);
        self.selection_reversed = false;
        cx.notify();
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.content.encode_utf16().count())
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked_range = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());
        // Committing IME text continues the step its composition started.
        if self.marked_range.is_some() && self.next_edit.is_none() {
            self.next_edit = Some((EditKind::Composed, 0));
        }
        self.edit(range, new_text, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());
        if self.marked_range.is_none() {
            // A composition starts: undo takes it back as one step.
            self.record(EditKind::Other, new_text, range.start);
        }
        self.content =
            (self.content[0..range.start].to_owned() + new_text + &self.content[range.end..])
                .into();
        self.autoscroll = true;
        self.marked_range =
            (!new_text.is_empty()).then(|| range.start..range.start + new_text.len());
        let start16 = self.offset_to_utf16(range.start);
        let len16 = new_text.encode_utf16().count();
        self.selected_range = new_selected_range_utf16
            .map(|sel| {
                self.range_from_utf16(
                    &(start16 + sel.start.min(len16)..start16 + sel.end.min(len16)),
                )
            })
            .unwrap_or_else(|| range.start + new_text.len()..range.start + new_text.len());
        self.selection_reversed = false;
        cx.emit(InputEvent::Changed);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let last_layout = self.last_layout.as_ref()?;
        if last_layout.text != self.content {
            return None;
        }
        let range = self.range_from_utf16(&range_utf16);
        Some(Bounds::from_corners(
            point(
                bounds.left() + last_layout.x_for_index(range.start),
                bounds.top(),
            ),
            point(
                bounds.left() + last_layout.x_for_index(range.end),
                bounds.bottom(),
            ),
        ))
    }

    fn selection_bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Bounds<Pixels>> {
        self.bounds_for_range(range_utf16, bounds, window, cx)
            .into_iter()
            .collect()
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let line_point = self.last_bounds?.localize(&point)?;
        let last_layout = self.last_layout.as_ref()?;
        if last_layout.text != self.content {
            return None;
        }
        Some(self.offset_to_utf16(last_layout.closest_index_for_x(line_point.x)))
    }
}

struct TextElement {
    input: Entity<TextInput>,
}

struct PrepaintState {
    line: Option<ShapedLine>,
    cursor: Option<PaintQuad>,
    selection: Option<PaintQuad>,
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> PrepaintState {
        let t = *cx.global::<Theme>();
        let input = self.input.read(cx);
        let content = input.content.clone();
        let selected_range = input.selected_range.clone();
        let cursor = input.cursor_offset();
        let style = window.text_style();

        let (display_text, text_color) = if content.is_empty() {
            (input.placeholder.clone(), t.faint.into())
        } else {
            (content, style.color)
        };
        let run = TextRun {
            len: display_text.len(),
            font: style.font(),
            color: text_color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = if let Some(marked) = input.marked_range.as_ref() {
            vec![
                TextRun {
                    len: marked.start,
                    ..run.clone()
                },
                TextRun {
                    len: marked.end - marked.start,
                    underline: Some(UnderlineStyle {
                        color: Some(run.color),
                        thickness: px(1.0),
                        wavy: false,
                    }),
                    ..run.clone()
                },
                TextRun {
                    len: display_text.len() - marked.end,
                    ..run
                },
            ]
            .into_iter()
            .filter(|r| r.len > 0)
            .collect()
        } else {
            vec![run]
        };
        let font_size = style.font_size.to_pixels(window.rem_size());
        let line = window
            .text_system()
            .shape_line(display_text, font_size, &runs, None);

        let (selection, cursor) = if selected_range.is_empty() {
            let x = if input.content.is_empty() {
                px(0.)
            } else {
                line.x_for_index(cursor)
            };
            (
                None,
                Some(fill(
                    Bounds::new(
                        point(bounds.left() + x, bounds.top()),
                        size(px(2.), bounds.size.height),
                    ),
                    t.accent,
                )),
            )
        } else {
            (
                Some(fill(
                    Bounds::from_corners(
                        point(
                            bounds.left() + line.x_for_index(selected_range.start),
                            bounds.top(),
                        ),
                        point(
                            bounds.left() + line.x_for_index(selected_range.end),
                            bounds.bottom(),
                        ),
                    ),
                    gpui::Rgba {
                        a: 0.35,
                        ..t.accent
                    },
                )),
                None,
            )
        };
        PrepaintState {
            line: Some(line),
            cursor,
            selection,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        prepaint: &mut PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );
        if let Some(selection) = prepaint.selection.take() {
            window.paint_quad(selection)
        }
        let line = prepaint.line.take().unwrap();
        line.paint(
            bounds.origin,
            window.line_height(),
            gpui::TextAlign::Left,
            None,
            window,
            cx,
        )
        .ok();
        if focus_handle.is_focused(window)
            && let Some(cursor) = prepaint.cursor.take()
        {
            window.paint_quad(cursor);
        }
        let is_placeholder = self.input.read(cx).content.is_empty();
        self.input.update(cx, |input, _| {
            input.last_layout = (!is_placeholder).then_some(line);
            input.last_bounds = Some(bounds);
        });
    }
}

impl Render for TextInput {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .w_full()
            .key_context(CONTEXT)
            .track_focus(&self.focus_handle(cx))
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::delete_word_left))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::word_left))
            .on_action(cx.listener(Self::word_right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_word_left))
            .on_action(cx.listener(Self::select_word_right))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::select_home))
            .on_action(cx.listener(Self::select_end))
            .on_action(cx.listener(Self::undo))
            .on_action(cx.listener(Self::redo))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::submit))
            .on_action(cx.listener(Self::submit_alt))
            .on_action(cx.listener(Self::insert_newline))
            .on_action(cx.listener(Self::up))
            .on_action(cx.listener(Self::down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_right_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .when(self.max_lines.is_some(), |d| {
                d.on_scroll(cx.listener(Self::on_scroll_wheel))
            })
            .map(|d| {
                if self.multiline {
                    d.child(MultiLineElement { input: cx.entity() })
                } else {
                    d.child(TextElement { input: cx.entity() })
                }
            })
            .children(self.context_menu(cx))
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// Wrapping, growing text for multi-line fields.
struct MultiLineElement {
    input: Entity<TextInput>,
}

/// The text style a multi-line field lays out with. Taken while the
/// element's own style is in effect: the measure callback runs later,
/// under the window's root style, and measuring with that (a bigger font
/// and line height) made the field wrap early and grow by phantom lines.
#[derive(Clone)]
struct WrapStyle {
    font: gpui::Font,
    font_size: Pixels,
    line_height: Pixels,
    color: gpui::Hsla,
}

impl WrapStyle {
    fn current(window: &Window) -> Self {
        let style = window.text_style();
        Self {
            font: style.font(),
            font_size: style.font_size.to_pixels(window.rem_size()),
            line_height: window.line_height(),
            color: style.color,
        }
    }
}

/// Lay out the field's text (or placeholder) wrapped to `width`: each
/// line with its start byte and y offset, and the total height.
fn shape_wrapped(
    input: &TextInput,
    width: Option<Pixels>,
    ws: &WrapStyle,
    window: &mut Window,
    cx: &App,
) -> (Vec<(usize, Pixels, WrappedLine)>, Pixels) {
    let t = *cx.global::<Theme>();
    let lh = ws.line_height;
    let (text, color) = if input.content.is_empty() {
        (input.placeholder.clone(), t.faint.into())
    } else {
        (input.content.clone(), ws.color)
    };
    let run = TextRun {
        len: text.len(),
        font: ws.font.clone(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let lines = window
        .text_system()
        .shape_text(text.clone(), ws.font_size, &[run], width, None)
        .unwrap_or_default();
    let mut out = Vec::new();
    let mut y = px(0.);
    let mut start = 0;
    for line in lines {
        let h = line.size(lh).height.max(lh);
        let len = line.len();
        out.push((start, y, line));
        y += h;
        start += len + 1; // the '\n' shape_text split on
    }
    (out, y.max(lh))
}

/// The field's height for content `h` tall: capped at `max_lines`.
fn visible_height(h: Pixels, lh: Pixels, max_lines: Option<usize>) -> Pixels {
    match max_lines {
        Some(n) => h.min(lh * n as f32),
        None => h,
    }
}

struct MultiPrepaint {
    lines: Vec<(usize, Pixels, WrappedLine)>,
    cursor: Option<PaintQuad>,
    selection: Vec<PaintQuad>,
    scroll: Pixels,
    content_h: Pixels,
}

impl Element for MultiLineElement {
    type RequestLayoutState = ();
    type PrepaintState = MultiPrepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        let input = self.input.clone();
        let ws = WrapStyle::current(window);
        let max_lines = input.read(cx).max_lines;
        let id = window.request_measured_layout(
            style,
            move |known: Size<Option<Pixels>>, avail: Size<AvailableSpace>, window, cx| {
                let width = known.width.or(match avail.width {
                    AvailableSpace::Definite(w) => Some(w),
                    _ => None,
                });
                let (_, h) = shape_wrapped(input.read(cx), width, &ws, window, cx);
                let h = visible_height(h, ws.line_height, max_lines);
                size(width.unwrap_or(px(0.)), h)
            },
        );
        (id, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> MultiPrepaint {
        let t = *cx.global::<Theme>();
        let ws = WrapStyle::current(window);
        let lh = ws.line_height;
        let input = self.input.read(cx);
        let (lines, content_h) = shape_wrapped(input, Some(bounds.size.width), &ws, window, cx);
        let pos = |offset: usize| -> Point<Pixels> {
            let Some((start, y, line)) = lines.iter().rev().find(|(s, _, _)| *s <= offset) else {
                return point(px(0.), px(0.));
            };
            let p = line
                .position_for_index(offset - start, lh)
                .unwrap_or(point(line.width(), px(0.)));
            point(p.x, *y + p.y)
        };
        // Scroll past `max_lines`, keeping the cursor in view after it moves.
        let view_h = bounds.size.height;
        let mut scroll = input.scroll_y;
        if input.autoscroll && !input.content.is_empty() {
            let c = pos(input.cursor_offset()).y;
            if c < scroll {
                scroll = c;
            } else if c + lh > scroll + view_h {
                scroll = c + lh - view_h;
            }
        }
        let scroll = scroll.min((content_h - view_h).max(px(0.))).max(px(0.));
        let origin = bounds.origin - point(px(0.), scroll);
        let bounds = Bounds::new(origin, size(bounds.size.width, content_h.max(view_h)));
        let sel = input.selected_range.clone();
        let mut selection = Vec::new();
        let mut cursor = None;
        if input.content.is_empty() {
            cursor = Some(fill(Bounds::new(bounds.origin, size(px(2.), lh)), t.accent));
        } else if sel.is_empty() {
            let p = pos(input.cursor_offset());
            cursor = Some(fill(
                Bounds::new(bounds.origin + p, size(px(2.), lh)),
                t.accent,
            ));
        } else {
            let a = pos(sel.start);
            let b = pos(sel.end);
            let color = gpui::Rgba {
                a: 0.35,
                ..t.accent
            };
            let right = bounds.size.width;
            if a.y == b.y {
                selection.push(fill(
                    Bounds::from_corners(bounds.origin + a, bounds.origin + point(b.x, b.y + lh)),
                    color,
                ));
            } else {
                selection.push(fill(
                    Bounds::from_corners(bounds.origin + a, bounds.origin + point(right, a.y + lh)),
                    color,
                ));
                if b.y > a.y + lh {
                    selection.push(fill(
                        Bounds::from_corners(
                            bounds.origin + point(px(0.), a.y + lh),
                            bounds.origin + point(right, b.y),
                        ),
                        color,
                    ));
                }
                selection.push(fill(
                    Bounds::from_corners(
                        bounds.origin + point(px(0.), b.y),
                        bounds.origin + point(b.x, b.y + lh),
                    ),
                    color,
                ));
            }
        }
        MultiPrepaint {
            lines,
            cursor,
            selection,
            scroll,
            content_h,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        prepaint: &mut MultiPrepaint,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );
        let lh = window.line_height();
        let origin = bounds.origin - point(px(0.), prepaint.scroll);
        let mask = gpui::ContentMask { bounds };
        window.with_content_mask(Some(mask), |window| {
            for q in prepaint.selection.drain(..) {
                window.paint_quad(q);
            }
            for (_, y, line) in &prepaint.lines {
                line.paint(
                    origin + point(px(0.), *y),
                    lh,
                    gpui::TextAlign::Left,
                    Some(bounds),
                    window,
                    cx,
                )
                .ok();
            }
            if focus_handle.is_focused(window)
                && let Some(c) = prepaint.cursor.take()
            {
                window.paint_quad(c);
            }
        });
        let is_placeholder = self.input.read(cx).content.is_empty();
        let lines = std::mem::take(&mut prepaint.lines);
        let (scroll, content_h) = (prepaint.scroll, prepaint.content_h);
        self.input.update(cx, |input, _| {
            input.wrapped = if is_placeholder { Vec::new() } else { lines };
            input.last_bounds = Some(bounds);
            input.line_height = lh;
            input.scroll_y = scroll;
            input.content_height = content_h;
            input.autoscroll = false;
        });
    }
}
