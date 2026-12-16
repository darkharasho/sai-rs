//! Soft wrap. With wrap on, the editor's list shows display rows instead of
//! buffer lines; `WrapMap` maps rows to (line, display-column span). With
//! wrap off, rows are lines and none of this allocates.

use std::ops::Range;

use super::{Editor, expand_tabs};
use crate::app_settings::AppSettings;

/// Files with more lines than this don't wrap (the map is rebuilt per edit).
pub const MAX_WRAP_LINES: usize = 20_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub line: usize,
    /// Display columns covered by this row.
    pub start: usize,
    pub end: usize,
    /// The line's last row (the cursor may sit at `end` here).
    pub last: bool,
}

#[derive(Default)]
pub struct WrapMap {
    /// (buffer version, columns, tab size) the rows were built for.
    key: Option<(u64, usize, usize)>,
    rows: Vec<Row>,
    /// Index of each line's first row.
    first_row: Vec<usize>,
}

/// Break one display line into spans of at most `cols`, preferring to break
/// after a space in the second half of a span.
pub fn wrap_line(disp: &str, cols: usize) -> Vec<Range<usize>> {
    let chars: Vec<char> = disp.chars().collect();
    let n = chars.len();
    if n <= cols || cols == 0 {
        return vec![0..n];
    }
    let mut out = Vec::new();
    let mut start = 0;
    while n - start > cols {
        let hard = start + cols;
        let soft = (start + cols / 2..hard)
            .rev()
            .find(|&i| chars[i] == ' ')
            .map(|i| i + 1);
        let end = soft.unwrap_or(hard);
        out.push(start..end);
        start = end;
    }
    out.push(start..n);
    out
}

impl Editor {
    /// Whether rows are wrapped right now.
    pub(super) fn wrapping(&self) -> bool {
        self.soft_wrap_on() && self.buffer.line_count() <= MAX_WRAP_LINES
    }

    /// Rebuild the wrap map if the text, width or tab size changed.
    pub(super) fn update_wrap(&mut self, cols: usize) {
        if !self.wrapping() {
            self.wrap = WrapMap::default();
            return;
        }
        let tab = AppSettings::tab_size_or(4);
        let key = (self.buffer.version(), cols.max(8), tab);
        if self.wrap.key == Some(key) {
            return;
        }
        let cols = key.1;
        let mut rows = Vec::with_capacity(self.buffer.line_count());
        let mut first_row = Vec::with_capacity(self.buffer.line_count());
        for line in 0..self.buffer.line_count() {
            let raw = self.buffer.display_line(line);
            let (disp, _) = expand_tabs(&raw, tab);
            first_row.push(rows.len());
            let spans = wrap_line(&disp, cols);
            let last = spans.len() - 1;
            rows.extend(spans.into_iter().enumerate().map(|(i, r)| Row {
                line,
                start: r.start,
                end: r.end,
                last: i == last,
            }));
        }
        self.wrap = WrapMap {
            key: Some(key),
            rows,
            first_row,
        };
    }

    pub(super) fn row_count(&self) -> usize {
        if self.wrapping() && self.wrap.key.is_some() {
            self.wrap.rows.len()
        } else {
            self.buffer.line_count()
        }
    }

    pub(super) fn row(&self, r: usize) -> Row {
        if self.wrapping()
            && let Some(row) = self.wrap.rows.get(r)
        {
            return *row;
        }
        Row {
            line: r,
            start: 0,
            end: usize::MAX,
            last: true,
        }
    }

    /// The row showing char offset `pos`.
    pub(super) fn row_of(&self, pos: usize) -> usize {
        let line = self.buffer.char_to_line(pos);
        if !self.wrapping() || self.wrap.key.is_none() {
            return line;
        }
        let first = self.wrap.first_row.get(line).copied().unwrap_or(0);
        let dcol = self.display_col(pos);
        let mut r = first;
        while let Some(row) = self.wrap.rows.get(r) {
            if row.line != line || row.last || dcol < row.end {
                break;
            }
            r += 1;
        }
        r
    }

    /// First row of `line`.
    pub(super) fn first_row_of_line(&self, line: usize) -> usize {
        if self.wrapping() {
            self.wrap.first_row.get(line).copied().unwrap_or(line)
        } else {
            line
        }
    }

    /// Up/down by display rows while wrapping. `goal` is the column within
    /// the row to aim for.
    pub(super) fn vertical_wrapped(
        &mut self,
        delta: isize,
        select: bool,
        cx: &mut gpui::Context<Self>,
    ) {
        let r = self.row_of(self.cursor);
        let here = self.row(r);
        let goal = self
            .goal_col
            .unwrap_or_else(|| self.display_col(self.cursor).saturating_sub(here.start));
        let last = self.row_count().saturating_sub(1) as isize;
        let target = r as isize + delta;
        let pos = if target < 0 {
            0
        } else if target > last {
            self.buffer.len_chars()
        } else {
            let row = self.row(target as usize);
            // Off the end of a wrapped (not last) row would land on the next row.
            let max = if row.last {
                row.end
            } else {
                row.end.saturating_sub(1)
            };
            self.char_at_display_col(row.line, (row.start + goal).min(max))
        };
        self.set_cursor(pos, select, cx);
        self.goal_col = Some(goal);
    }
}

#[cfg(test)]
mod tests {
    use super::wrap_line;

    #[test]
    fn wraps_at_spaces_when_it_can() {
        assert_eq!(wrap_line("short", 10), vec![0..5]);
        assert_eq!(
            wrap_line("hello world again", 10),
            vec![0..6, 6..12, 12..17]
        );
        // No space in the second half: hard break.
        assert_eq!(wrap_line("abcdefghijklmnop", 6), vec![0..6, 6..12, 12..16]);
        assert_eq!(wrap_line("", 10), vec![0..0]);
    }
}
