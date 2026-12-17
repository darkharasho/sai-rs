//! Soft wrap. With wrap on, the editor's list shows display rows instead of
//! buffer lines; `WrapMap` maps rows to (line, display-column span). With
//! wrap off, rows are lines and none of this allocates.

use std::ops::Range;

use sai_buffer::Buffer;

use super::{Editor, char_cols, dirty::DirtyLines, expand_tabs};
use crate::app_settings::AppSettings;

/// Files with more lines than this don't wrap.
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
    /// (columns, tab size) the rows were built for.
    key: Option<(usize, usize)>,
    /// Buffer version the rows match.
    version: u64,
    /// Lines edited since; only these are re-wrapped.
    pub dirty: Option<DirtyLines>,
    rows: Vec<Row>,
    /// Index of each line's first row.
    first_row: Vec<usize>,
}

/// The rows for `line`.
fn line_rows(buffer: &Buffer, line: usize, cols: usize, tab: usize) -> impl Iterator<Item = Row> {
    let raw = buffer.display_line(line);
    let (disp, _) = expand_tabs(&raw, tab);
    let spans = wrap_columns(&disp, cols);
    let last = spans.len() - 1;
    spans.into_iter().enumerate().map(move |(i, r)| Row {
        line,
        start: r.start,
        end: r.end,
        last: i == last,
    })
}

/// Break one display line into spans of at most `cols`, preferring to break
/// after a space in the second half of a span.
/// [`wrap_line`] in display columns (wide chars take two, combining marks
/// none); a wide char never straddles two rows.
#[allow(clippy::single_range_in_vec_init)]
pub fn wrap_columns(disp: &str, cols: usize) -> Vec<Range<usize>> {
    let total: usize = disp.chars().map(char_cols).sum();
    if total <= cols || cols == 0 {
        return vec![0..total];
    }
    let mut out = Vec::new();
    let (mut start, mut col) = (0, 0);
    // Column just after the last space, a preferred place to break.
    let mut after_space = None;
    for c in disp.chars() {
        let w = char_cols(c);
        if col + w > start + cols && col > start {
            let end = match after_space {
                Some(s) if s > start + cols / 2 => s,
                _ => col,
            };
            out.push(start..end);
            start = end;
            after_space = None;
        }
        col += w;
        if c == ' ' {
            after_space = Some(col);
        }
    }
    out.push(start..col);
    out
}

impl WrapMap {
    fn build(buffer: &Buffer, cols: usize, tab: usize, version: u64) -> Self {
        let mut rows = Vec::with_capacity(buffer.line_count());
        let mut first_row = Vec::with_capacity(buffer.line_count());
        for line in 0..buffer.line_count() {
            first_row.push(rows.len());
            rows.extend(line_rows(buffer, line, cols, tab));
        }
        WrapMap {
            key: Some((cols, tab)),
            version,
            dirty: None,
            rows,
            first_row,
        }
    }

    /// Re-wrap lines `d.start..d.end` in place. `false` if the map doesn't
    /// line up with the edit (then the caller rebuilds it all).
    fn rewrap(&mut self, buffer: &Buffer, d: DirtyLines, cols: usize, tab: usize) -> bool {
        let lines = buffer.line_count();
        let old_lines = self.first_row.len();
        let old_end = d.end as isize - d.lines;
        if d.end > lines || old_end < d.start as isize || old_end as usize > old_lines {
            return false;
        }
        let old_end = old_end as usize;
        let row_at = |l: usize| self.first_row.get(l).copied().unwrap_or(self.rows.len());
        let (r0, r1) = (row_at(d.start), row_at(old_end));
        let fresh: Vec<Row> = (d.start..d.end)
            .flat_map(|l| line_rows(buffer, l, cols, tab))
            .collect();
        let after = r0 + fresh.len();
        self.rows.splice(r0..r1, fresh);
        if d.lines != 0 {
            for row in &mut self.rows[after..] {
                row.line = (row.line as isize + d.lines) as usize;
            }
        }
        // Each line's first row is the one starting at column 0.
        self.first_row.truncate(d.start);
        let rows = &self.rows;
        self.first_row
            .extend((r0..rows.len()).filter(|&r| rows[r].start == 0));
        self.first_row.len() == lines
    }
}

#[allow(clippy::single_range_in_vec_init)]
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

    /// Bring the wrap map up to date: re-wrap only the edited lines, or
    /// everything when the width or tab size changed.
    pub(super) fn update_wrap(&mut self, cols: usize) {
        if !self.wrapping() {
            self.wrap = WrapMap::default();
            return;
        }
        let tab = AppSettings::tab_size_or(4);
        let key = (cols.max(8), tab);
        let version = self.buffer.version();
        let dirty = self.wrap.dirty.take();
        if self.wrap.key == Some(key) && self.wrap.version == version {
            return;
        }
        if self.wrap.key == Some(key)
            && let Some(d) = dirty
            && self.wrap.rewrap(&self.buffer, d, key.0, tab)
        {
            self.wrap.version = version;
            return;
        }
        self.wrap = WrapMap::build(&self.buffer, key.0, tab, version);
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
    use super::*;

    #[test]
    fn rewrapping_edited_lines_matches_a_full_rebuild() {
        let text = "short\na much longer line that wraps around a few times here\n\tx\n\nend";
        let edits: &[(std::ops::Range<usize>, &str)] = &[
            (0..0, "new first line that is also rather long indeed\n"),
            (10..30, ""),
            (5..5, "\n\n"),
            (0..5, "q"),
            (3..3, "wrapping wrapping wrapping wrapping"),
        ];
        let mut b = Buffer::from_text(text);
        let mut map = WrapMap::build(&b, 12, 4, b.version());
        for (r, t) in edits {
            let info = b.edit(r.clone(), t, 0, 0);
            let mut d = None;
            DirtyLines::add(&mut d, &info);
            assert!(map.rewrap(&b, d.unwrap(), 12, 4));
            let full = WrapMap::build(&b, 12, 4, b.version());
            assert_eq!(map.rows, full.rows, "after {r:?} {t:?}");
            assert_eq!(map.first_row, full.first_row);
        }
    }

    #[test]
    fn column_wrapping_matches_char_wrapping_for_ascii() {
        for (s, cols) in [
            ("short", 10),
            ("hello world again", 10),
            ("abcdefghijklmnop", 6),
            ("", 10),
            ("a b c d e f g h i j k l m n o p", 8),
        ] {
            assert_eq!(wrap_columns(s, cols), wrap_line(s, cols), "{s:?}");
        }
        // Wide chars count two columns and don't straddle rows.
        assert_eq!(wrap_columns("ab中文字", 5), vec![0..4, 4..8]);
    }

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
