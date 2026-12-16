//! Save-time cleanups (trim trailing whitespace, final newline) and auto save.

use std::{ops::Range, time::Duration};

use gpui::Context;
use sai_buffer::Buffer;

use super::Editor;

/// How long after the last edit auto save writes the file.
const AUTO_SAVE_DELAY: Duration = Duration::from_secs(1);

/// Edits that clean `buffer` up for saving, in ascending order and not
/// overlapping: (range to replace, replacement).
pub fn cleanup_edits(
    buffer: &Buffer,
    trim: bool,
    final_newline: bool,
) -> Vec<(Range<usize>, String)> {
    let mut out = Vec::new();
    if trim {
        for line in 0..buffer.line_count() {
            let start = buffer.line_to_char(line);
            let end = start + buffer.line_len(line);
            let mut ws = end;
            while ws > start && buffer.char(ws - 1).is_some_and(|c| c == ' ' || c == '\t') {
                ws -= 1;
            }
            if ws < end {
                out.push((ws..end, String::new()));
            }
        }
    }
    let len = buffer.len_chars();
    if final_newline && len > 0 && buffer.char(len - 1) != Some('\n') {
        out.push((len..len, buffer.line_ending().as_str().to_string()));
    }
    out
}

/// Where `pos` lands after `range` is replaced by `inserted` chars. A
/// cursor right at a pure insertion stays before it.
fn shift(pos: usize, range: &Range<usize>, inserted: usize) -> usize {
    if pos > range.end || (pos == range.end && !range.is_empty()) {
        pos - range.len() + inserted
    } else if pos > range.start {
        range.start
    } else {
        pos
    }
}

impl Editor {
    /// Apply the cleanups the settings ask for, as one undo step.
    pub(super) fn clean_up_for_save(&mut self) {
        let edits = cleanup_edits(
            &self.buffer,
            self.cfg.trim_trailing_whitespace,
            self.cfg.insert_final_newline,
        );
        if edits.is_empty() {
            return;
        }
        self.buffer.begin_batch();
        // Back to front, so earlier ranges stay valid.
        for (range, text) in edits.iter().rev() {
            let n = text.chars().count();
            let info = self
                .buffer
                .edit(range.clone(), text, self.cursor, self.cursor);
            self.note_edit(&info);
            self.cursor = shift(self.cursor, range, n);
            self.anchor = shift(self.anchor, range, n);
            for s in &mut self.extra {
                s.cursor = shift(s.cursor, range, n);
                s.anchor = shift(s.anchor, range, n);
            }
        }
        self.buffer.end_batch();
    }

    /// With auto save on, save a file once its text has been still for a
    /// moment. Called each render; at most one timer runs.
    pub(super) fn schedule_auto_save(&mut self, cx: &mut Context<Self>) {
        let version = self.buffer.version();
        if !self.cfg.auto_save
            || !self.buffer.is_dirty()
            || self.buffer.path().is_none()
            || self.auto_save_for == Some(version)
        {
            return;
        }
        self.auto_save_for = Some(version);
        self.auto_save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(AUTO_SAVE_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                if this.buffer.version() == version && this.buffer.is_dirty() {
                    // No cleanups: trimming mid-typing would eat the space
                    // just typed.
                    this.write_to_disk(false, cx);
                }
            });
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(text: &str, trim: bool, nl: bool) -> String {
        let b = Buffer::from_text(text);
        let mut s: Vec<char> = text.chars().collect();
        for (r, t) in cleanup_edits(&b, trim, nl).into_iter().rev() {
            s.splice(r, t.chars());
        }
        s.into_iter().collect()
    }

    #[test]
    fn trims_and_adds_final_newline() {
        assert_eq!(apply("a  \n\tb\t\n  \nc ", true, true), "a\n\tb\n\nc\n");
        assert_eq!(apply("a  \r\nb ", true, false), "a\r\nb");
        assert_eq!(apply("a  \r\nb", false, true), "a  \r\nb\r\n");
        assert_eq!(apply("a\n", true, true), "a\n");
        assert_eq!(apply("", true, true), "");
    }

    #[test]
    fn positions_shift_with_edits() {
        assert_eq!(shift(10, &(4..6), 0), 8);
        assert_eq!(shift(5, &(4..6), 0), 4);
        assert_eq!(shift(4, &(4..6), 0), 4);
        assert_eq!(shift(3, &(3..3), 1), 3);
        assert_eq!(shift(5, &(3..3), 1), 6);
    }
}
