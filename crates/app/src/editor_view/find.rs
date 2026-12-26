//! Find and replace within one file: a bar at the top of the editor,
//! match highlights, and next/previous/replace/replace-all.

use std::ops::Range;

use gpui::{
    AnyElement, Context, Entity, Focusable, MouseButton, Subscription, Window, div, prelude::*, px,
};
use sai_theme::{Theme, space};
use sai_ui::TypeExt;
use sai_ui::{Icon, caret, icon};
use sai_ui::{InputEvent, TextInput, keycap, label};

use super::{Editor, dirty::DirtyLines};

/// Stop counting after this many matches.
const LIMIT: usize = 10_000;
/// Above this size, a full rescan (new query, or edits it can't patch in)
/// waits for navigation instead of running on every frame.
const LIVE_REFRESH_MAX_CHARS: usize = 5_000_000;

/// What the match list was computed for.
struct Computed {
    version: u64,
    query: String,
    case_sensitive: bool,
}

pub struct Find {
    query: Entity<TextInput>,
    replace: Entity<TextInput>,
    pub show_replace: bool,
    case_sensitive: bool,
    pub matches: Vec<Range<usize>>,
    pub current: Option<usize>,
    /// Copy of the query input's text.
    query_text: String,
    /// Where the search started, for incremental matching while typing.
    origin: usize,
    computed: Option<Computed>,
    /// Lines edited since the matches were computed.
    pub dirty: Option<DirtyLines>,
    _subs: Vec<Subscription>,
}

/// Update `matches` (sorted, from before the edits `d` describes) for the
/// edited lines only.
fn patch_matches(
    buffer: &sai_buffer::Buffer,
    matches: &mut Vec<Range<usize>>,
    d: DirtyLines,
    query: &str,
    case_sensitive: bool,
) {
    let ca = buffer.line_to_char(d.start);
    let cb_new = buffer.line_to_char(d.end);
    let cb_old = (cb_new as isize - d.chars).max(ca as isize) as usize;
    let i0 = matches.partition_point(|m| m.start < ca);
    let i1 = matches.partition_point(|m| m.start < cb_old);
    for m in &mut matches[i1..] {
        m.start = (m.start as isize + d.chars) as usize;
        m.end = (m.end as isize + d.chars) as usize;
    }
    let fresh = buffer.find_in_lines(query, case_sensitive, d.start..d.end, LIMIT);
    matches.splice(i0..i1, fresh);
    matches.truncate(LIMIT);
}

impl Editor {
    pub(super) fn open_find(
        &mut self,
        with_replace: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sel = self.selection();
        let prefill = (!sel.is_empty() && sel.len() <= 200)
            .then(|| self.buffer.slice_string(sel.clone()))
            .filter(|s| !s.contains('\n'));
        if self.find.is_none() {
            let query = cx.new(|cx| TextInput::new("Find", cx));
            let replace = cx.new(|cx| TextInput::new("Replace", cx));
            let subs = vec![
                cx.subscribe(&query, |this, _, ev: &InputEvent, cx| match ev {
                    InputEvent::Changed => {
                        this.sync_query(cx);
                        this.refresh_matches(true);
                        let origin = this.find.as_ref().map(|f| f.origin).unwrap_or(0);
                        this.jump_from(origin, true, false, cx);
                    }
                    InputEvent::Submit | InputEvent::SubmitAlt => this.step(true, cx),
                }),
                cx.subscribe(&replace, |this, _, ev: &InputEvent, cx| {
                    if let InputEvent::Submit | InputEvent::SubmitAlt = ev {
                        this.replace_current(cx);
                    }
                }),
            ];
            self.find = Some(Find {
                query,
                replace,
                show_replace: false,
                case_sensitive: false,
                matches: Vec::new(),
                current: None,
                query_text: String::new(),
                origin: sel.start,
                computed: None,
                dirty: None,
                _subs: subs,
            });
        }
        let f = self.find.as_mut().expect("set above");
        f.origin = sel.start;
        f.show_replace |= with_replace;
        if let Some(p) = prefill {
            f.query.update(cx, |q, cx| q.set_text(p, cx));
        }
        let target = if with_replace && !f.query.read(cx).text().is_empty() {
            &f.replace
        } else {
            &f.query
        };
        let handle = target.focus_handle(cx);
        window.focus(&handle, cx);
        self.sync_query(cx);
        self.refresh_matches(true);
        self.jump_from(sel.start, true, false, cx);
        cx.notify();
    }

    pub(super) fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    /// Recompute matches if the query or text changed. `force` ignores the
    /// size limit on live refresh.
    pub(super) fn refresh_matches(&mut self, force: bool) {
        let version = self.buffer.version();
        let big = self.buffer.len_chars() > LIVE_REFRESH_MAX_CHARS;
        let Some(f) = self.find.as_mut() else { return };
        let same_query = f
            .computed
            .as_ref()
            .is_some_and(|c| c.query == f.query_text && c.case_sensitive == f.case_sensitive);
        if same_query && f.computed.as_ref().is_some_and(|c| c.version == version) {
            return;
        }
        // Edits only: patch in the edited lines' matches. A capped list
        // isn't patched (it's a prefix of all matches).
        if same_query
            && f.matches.len() < LIMIT
            && let Some(d) = f.dirty
        {
            patch_matches(
                &self.buffer,
                &mut f.matches,
                d,
                &f.query_text,
                f.case_sensitive,
            );
        } else {
            if big && !force {
                return;
            }
            f.matches = self.buffer.find_all(&f.query_text, f.case_sensitive, LIMIT);
        }
        f.dirty = None;
        f.current = f.current.filter(|i| *i < f.matches.len());
        f.computed = Some(Computed {
            version,
            query: f.query_text.clone(),
            case_sensitive: f.case_sensitive,
        });
    }

    /// Select the first match at/after `pos` (or before, going back).
    fn jump_from(&mut self, pos: usize, forward: bool, strictly: bool, cx: &mut Context<Self>) {
        let Some(f) = self.find.as_ref() else { return };
        if f.matches.is_empty() {
            if let Some(f) = self.find.as_mut() {
                f.current = None;
            }
            cx.notify();
            return;
        }
        let n = f.matches.len();
        let i = if forward {
            let i = f.matches.partition_point(|m| {
                if strictly {
                    m.start <= pos
                } else {
                    m.start < pos
                }
            });
            if i == n { 0 } else { i }
        } else {
            let i = f.matches.partition_point(|m| m.start < pos);
            if i == 0 { n - 1 } else { i - 1 }
        };
        self.select_match(i, cx);
    }

    fn select_match(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(f) = self.find.as_mut() else { return };
        let Some(m) = f.matches.get(i).cloned() else {
            return;
        };
        f.current = Some(i);
        self.extra.clear();
        self.anchor = m.start;
        self.cursor = m.end;
        self.goal_col = None;
        self.autoscroll = true;
        cx.notify();
    }

    pub(super) fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        self.sync_query(cx);
        self.refresh_matches(true);
        let sel = self.selection();
        if forward {
            self.jump_from(sel.start, true, true, cx);
        } else {
            self.jump_from(sel.start, false, false, cx);
        }
    }

    /// Copy the query text out of its input (rendering and handlers that
    /// can't borrow the input call this first).
    pub(super) fn sync_query(&mut self, cx: &mut Context<Self>) {
        if let Some(f) = self.find.as_mut() {
            f.query_text = f.query.read(cx).text().to_string();
        }
    }

    pub(super) fn replace_current(&mut self, cx: &mut Context<Self>) {
        self.sync_query(cx);
        self.refresh_matches(true);
        let Some(f) = self.find.as_ref() else { return };
        let with = f.replace.read(cx).text().to_string();
        let sel = self.selection();
        let on_match = f.matches.contains(&sel);
        if !on_match {
            // First press just moves to the next match.
            self.jump_from(sel.start, true, false, cx);
            return;
        }
        self.buffer.break_undo_group();
        self.replace(sel.clone(), &with, cx);
        self.refresh_matches(true);
        let after = sel.start + with.chars().count();
        self.jump_from(after, true, false, cx);
    }

    pub(super) fn replace_all(&mut self, cx: &mut Context<Self>) {
        self.sync_query(cx);
        self.refresh_matches(true);
        let Some(f) = self.find.as_ref() else { return };
        let with = f.replace.read(cx).text().to_string();
        // The bar's list stops at LIMIT; replace every match regardless.
        let matches = if f.matches.len() >= LIMIT {
            self.buffer
                .find_all(&f.query_text, f.case_sensitive, usize::MAX)
        } else {
            f.matches.clone()
        };
        if matches.is_empty() {
            return;
        }
        self.replace_ranges(&matches, &with);
        self.refresh_matches(true);
        self.status = Some(format!("Replaced {}", matches.len()).into());
        cx.notify();
    }

    /// Replace each of `ranges` (sorted, not overlapping) with `with` as
    /// one undo step. Cursors move to the first replacement.
    pub(crate) fn replace_ranges(&mut self, ranges: &[Range<usize>], with: &str) {
        let keep = self.cursor;
        self.buffer.begin_batch();
        for m in ranges.iter().rev() {
            let info = self.buffer.edit(m.clone(), with, keep, keep);
            self.note_edit(&info);
        }
        self.buffer.end_batch();
        self.extra.clear();
        let first = ranges.first().map_or(keep, |m| m.start);
        self.cursor = first.min(self.buffer.len_chars());
        self.anchor = self.cursor;
        self.autoscroll = true;
    }

    pub(super) fn toggle_case(&mut self, cx: &mut Context<Self>) {
        if let Some(f) = self.find.as_mut() {
            f.case_sensitive = !f.case_sensitive;
        }
        self.sync_query(cx);
        self.refresh_matches(true);
        let origin = self.selection().start;
        self.jump_from(origin, true, false, cx);
    }

    pub(super) fn find_bar(&self, t: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let f = self.find.as_ref()?;
        let count = match (f.matches.len(), f.current) {
            (0, _) if f.query_text.is_empty() => String::new(),
            (0, _) => "no matches".into(),
            (n, Some(i)) => format!("{}/{}{}", i + 1, n, if n >= LIMIT { "+" } else { "" }),
            (n, None) => format!("{n}{}", if n >= LIMIT { "+" } else { "" }),
        };
        let field = |input: &Entity<TextInput>| {
            div()
                .w(px(260.))
                .h(px(t.ty.row()))
                .px(px(space::S))
                .flex()
                .items_center()
                .border_1()
                .border_color(t.line_strong)
                .bg(t.bg)
                .text_color(t.fg)
                .child(input.clone())
        };
        let button = |id: &'static str, face: AnyElement, on: bool| {
            div()
                .id(id)
                .h(px(t.ty.row()))
                .min_w(px(22.))
                .px(px(space::S))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_color(if on { t.accent_ink } else { t.muted })
                .when(on, |d| d.bg(t.accent))
                .when(!on, |d| d.hover(|d| d.bg(t.highlight)))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(face)
        };
        let no_match = !f.query_text.is_empty() && f.matches.is_empty();
        Some(
            div()
                .key_context("FindBar")
                .flex_none()
                .px(px(space::M))
                .py(px(space::XS))
                .flex()
                .flex_col()
                .gap(px(space::XS))
                .bg(t.surface)
                .border_b_1()
                .border_color(t.line)
                .body(t)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::XS))
                        .child(
                            button(
                                "find-toggle-replace",
                                caret(t, f.show_replace).into_any_element(),
                                false,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(f) = this.find.as_mut() {
                                    f.show_replace = !f.show_replace;
                                }
                                cx.notify();
                            })),
                        )
                        .child(field(&f.query).when(no_match, |d| d.border_color(t.red)))
                        .child(
                            button("find-case", "Aa".into_any_element(), f.case_sensitive)
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_case(cx))),
                        )
                        .child(
                            button(
                                "find-prev",
                                icon(t, Icon::ArrowUp).into_any_element(),
                                false,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.step(false, cx))),
                        )
                        .child(
                            button(
                                "find-next",
                                icon(t, Icon::ArrowDown).into_any_element(),
                                false,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.step(true, cx))),
                        )
                        .child(
                            div()
                                .min_w(px(70.))
                                .text_color(if no_match { t.red } else { t.faint })
                                .child(count),
                        )
                        .child(div().flex_1())
                        .child(keycap(t, "esc"))
                        .child(
                            button("find-close", icon(t, Icon::Close).into_any_element(), false)
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.close_find(window, cx)),
                                ),
                        ),
                )
                .when(f.show_replace, |d| {
                    d.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(space::XS))
                            .pl(px(28.))
                            .child(field(&f.replace))
                            .child(
                                button("replace-one", "Replace".into_any_element(), false)
                                    .border_1()
                                    .border_color(t.line)
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.replace_current(cx)),
                                    ),
                            )
                            .child(
                                button("replace-all", "All".into_any_element(), false)
                                    .border_1()
                                    .border_color(t.line)
                                    .on_click(cx.listener(|this, _, _, cx| this.replace_all(cx))),
                            )
                            .child(label(t, "Enter replaces one", t.faint)),
                    )
                })
                .into_any_element(),
        )
    }

    /// Match highlights on one line: (start col, end col, current) in
    /// display columns, using the line's char→column `map`.
    pub(super) fn match_cols(
        &self,
        line_start: usize,
        line_len: usize,
        map: &[usize],
    ) -> Vec<(f32, f32, bool)> {
        let Some(f) = self.find.as_ref() else {
            return Vec::new();
        };
        let line_end = line_start + line_len;
        let first = f.matches.partition_point(|m| m.end <= line_start);
        f.matches[first..]
            .iter()
            .enumerate()
            .take_while(|(_, m)| m.start < line_end)
            .map(|(k, m)| {
                let a = super::col_at(map, m.start.saturating_sub(line_start)) as f32;
                let b = super::col_at(map, m.end.min(line_end) - line_start) as f32;
                (a, b, f.current == Some(first + k))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sai_buffer::Buffer;

    #[test]
    fn patched_matches_equal_a_rescan() {
        let mut b = Buffer::from_text("foo word0\nfoo word1\nfoo word2 foo\n");
        let mut m = b.find_all("foo", false, LIMIT);
        let steps: &[&[(Range<usize>, &str)]] = &[
            &[(0..0, "f"), (1..1, "o"), (2..2, "o")],
            &[(3..3, "foo "), (7..7, "\n")],
            &[(30..32, "")],
            &[(0..12, "")],
        ];
        for step in steps {
            let mut d = None;
            for (r, t) in step.iter() {
                let info = b.edit(r.clone(), t, 0, 0);
                DirtyLines::add(&mut d, &info);
            }
            patch_matches(&b, &mut m, d.unwrap(), "foo", false);
            assert_eq!(m, b.find_all("foo", false, LIMIT), "{step:?}");
        }
    }

    #[test]
    fn patching_after_every_keystroke() {
        let text: String = (0..6).map(|i| format!("foo word{i}\n")).collect();
        let mut b = Buffer::from_text(&text);
        let mut m = b.find_all("foo", false, LIMIT);
        for (at, c) in "foofoo \n".chars().enumerate() {
            let info = b.edit(at..at, &c.to_string(), at, at + 1);
            let mut d = None;
            DirtyLines::add(&mut d, &info);
            patch_matches(&b, &mut m, d.unwrap(), "foo", false);
            assert_eq!(m, b.find_all("foo", false, LIMIT), "after {c:?}");
        }
    }
}
