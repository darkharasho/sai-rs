//! Multiple cursors. The primary selection stays in `anchor`/`cursor`;
//! `extra` holds the others. Commands run once per cursor, last to first
//! in the document, so each edit only shifts cursors already handled.

use gpui::{Context, Window};
use sai_buffer::is_word_char;

use super::Editor;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sel {
    pub anchor: usize,
    pub cursor: usize,
}

impl Sel {
    fn start(&self) -> usize {
        self.anchor.min(self.cursor)
    }
    fn end(&self) -> usize {
        self.anchor.max(self.cursor)
    }
}

fn shift(p: usize, delta: isize) -> usize {
    (p as isize + delta).max(0) as usize
}

impl Editor {
    pub(super) fn has_extra_cursors(&self) -> bool {
        !self.extra.is_empty()
    }

    /// Run `f` (a single-cursor command) at every cursor.
    pub(super) fn multi(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        mut f: impl FnMut(&mut Self, &mut Window, &mut Context<Self>),
    ) {
        if self.extra.is_empty() {
            f(self, window, cx);
            return;
        }
        let mut sels: Vec<(Sel, bool)> = std::mem::take(&mut self.extra)
            .into_iter()
            .map(|s| (s, false))
            .collect();
        sels.push((
            Sel {
                anchor: self.anchor,
                cursor: self.cursor,
            },
            true,
        ));
        sels.sort_by_key(|(s, _)| std::cmp::Reverse(s.start()));
        self.buffer.begin_batch();
        let mut done: Vec<(Sel, bool)> = Vec::with_capacity(sels.len());
        for (sel, primary) in sels {
            let before = self.buffer.len_chars() as isize;
            self.anchor = sel.anchor;
            self.cursor = sel.cursor;
            // Each cursor keeps its own column on vertical moves.
            self.goal_col = None;
            f(self, window, cx);
            let delta = self.buffer.len_chars() as isize - before;
            if delta != 0 {
                for (d, _) in done.iter_mut() {
                    d.anchor = shift(d.anchor, delta);
                    d.cursor = shift(d.cursor, delta);
                }
            }
            done.push((
                Sel {
                    anchor: self.anchor,
                    cursor: self.cursor,
                },
                primary,
            ));
        }
        self.buffer.end_batch();
        self.goal_col = None;
        self.set_cursors(done);
        cx.notify();
    }

    /// Store cursors back: one primary, the rest extra, overlaps merged.
    fn set_cursors(&mut self, mut all: Vec<(Sel, bool)>) {
        all.sort_by_key(|(s, _)| (s.start(), s.end()));
        let mut merged: Vec<(Sel, bool)> = Vec::with_capacity(all.len());
        for (s, p) in all {
            if let Some((last, lp)) = merged.last_mut()
                && (s.start() < last.end()
                    || s == *last
                    || (s.start() == last.end() && s.start() == s.end()))
            {
                let (a, b) = (last.start().min(s.start()), last.end().max(s.end()));
                let forward = last.cursor >= last.anchor;
                *last = if forward {
                    Sel {
                        anchor: a,
                        cursor: b,
                    }
                } else {
                    Sel {
                        anchor: b,
                        cursor: a,
                    }
                };
                *lp |= p;
                continue;
            }
            merged.push((s, p));
        }
        let primary = merged
            .iter()
            .position(|(_, p)| *p)
            .unwrap_or(merged.len() - 1);
        let (p, _) = merged.remove(primary);
        self.anchor = p.anchor;
        self.cursor = p.cursor;
        self.extra = merged.into_iter().map(|(s, _)| s).collect();
    }

    /// Back to one cursor. Returns whether there were others.
    pub(super) fn clear_extra_cursors(&mut self, cx: &mut Context<Self>) -> bool {
        if self.extra.is_empty() {
            return false;
        }
        self.extra.clear();
        cx.notify();
        true
    }

    /// Add a cursor at `pos` (alt-click); the old primary becomes extra.
    pub(super) fn add_cursor_at(&mut self, pos: usize, cx: &mut Context<Self>) {
        let mut all: Vec<(Sel, bool)> = self.extra.drain(..).map(|s| (s, false)).collect();
        all.push((
            Sel {
                anchor: self.anchor,
                cursor: self.cursor,
            },
            false,
        ));
        all.push((
            Sel {
                anchor: pos,
                cursor: pos,
            },
            true,
        ));
        self.set_cursors(all);
        cx.notify();
    }

    /// Add a cursor on the line above or below the outermost one.
    pub(super) fn add_cursor_vertical(&mut self, down: bool, cx: &mut Context<Self>) {
        let mut cursors: Vec<usize> = self.extra.iter().map(|s| s.cursor).collect();
        cursors.push(self.cursor);
        let edge = if down {
            cursors.iter().max()
        } else {
            cursors.iter().min()
        }
        .copied()
        .unwrap_or(self.cursor);
        let (line, _) = self.buffer.char_to_line_col(edge);
        let target = if down {
            if line + 1 >= self.buffer.line_count() {
                return;
            }
            line + 1
        } else {
            let Some(l) = line.checked_sub(1) else { return };
            l
        };
        let col = self
            .goal_col
            .unwrap_or_else(|| self.display_col(self.cursor));
        let pos = self.char_at_display_col(target, col);
        let mut all: Vec<(Sel, bool)> = self.extra.drain(..).map(|s| (s, false)).collect();
        all.push((
            Sel {
                anchor: self.anchor,
                cursor: self.cursor,
            },
            true,
        ));
        all.push((
            Sel {
                anchor: pos,
                cursor: pos,
            },
            false,
        ));
        self.set_cursors(all);
        self.goal_col = Some(col);
        self.autoscroll = true;
        cx.notify();
    }

    /// Select the word at the cursor, or add the next occurrence of the
    /// selected text as a new cursor.
    pub(super) fn select_next_occurrence(&mut self, cx: &mut Context<Self>) {
        let sel = self.selection();
        if sel.is_empty() {
            let mut s = self.cursor;
            let mut e = self.cursor;
            while s > 0 && self.buffer.char(s - 1).is_some_and(is_word_char) {
                s -= 1;
            }
            while self.buffer.char(e).is_some_and(is_word_char) {
                e += 1;
            }
            if s < e {
                self.anchor = s;
                self.cursor = e;
                cx.notify();
            }
            return;
        }
        let text = self.buffer.slice_string(sel.clone());
        let taken: Vec<usize> = self
            .extra
            .iter()
            .map(|s| s.start())
            .chain([sel.start])
            .collect();
        let last_end = self
            .extra
            .iter()
            .map(|s| s.end())
            .chain([sel.end])
            .max()
            .unwrap_or(sel.end);
        let hits = self.buffer.find_all(&text, true, 100_000);
        let next = hits
            .iter()
            .find(|m| m.start >= last_end && !taken.contains(&m.start))
            .or_else(|| hits.iter().find(|m| !taken.contains(&m.start)))
            .cloned();
        let Some(m) = next else { return };
        let mut all: Vec<(Sel, bool)> = self.extra.drain(..).map(|s| (s, false)).collect();
        all.push((
            Sel {
                anchor: self.anchor,
                cursor: self.cursor,
            },
            false,
        ));
        all.push((
            Sel {
                anchor: m.start,
                cursor: m.end,
            },
            true,
        ));
        self.set_cursors(all);
        self.autoscroll = true;
        cx.notify();
    }

    /// Extra selections and cursors on one line, in display columns:
    /// (selection rects, cursor columns).
    pub(super) fn extra_on_line(
        &self,
        line_start: usize,
        line_len: usize,
        map: &[usize],
    ) -> (Vec<(f32, f32)>, Vec<f32>) {
        let le = line_start + line_len;
        let col = |p: usize| map.get(p - line_start).copied().unwrap_or(0) as f32;
        let mut rects = Vec::new();
        let mut carets = Vec::new();
        for s in &self.extra {
            if (line_start..=le).contains(&s.cursor) {
                carets.push(col(s.cursor));
            }
            let (a, b) = (s.start().max(line_start), s.end().min(le + 1));
            if s.start() != s.end() && a < b {
                let extra = if s.end() > le { 0.6 } else { 0. };
                rects.push((col(a), col(b.min(le)) + extra));
            }
        }
        (rects, carets)
    }
}
