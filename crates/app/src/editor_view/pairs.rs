//! Brackets and quotes: auto-close with skip-over, wrapping a selection,
//! deleting an empty pair, splitting a pair on Enter, and the matching
//! bracket highlight.

use std::ops::Range;

use gpui::Context;
use sai_buffer::Buffer;

use super::Editor;

/// How far the matching-bracket search looks, in chars each way.
const MATCH_SCAN: usize = 20_000;

/// Pairs that auto-close in a language (by status bar name). Plain text
/// gets none.
pub fn pairs_for(language: &str) -> &'static [(char, char)] {
    const CODE: &[(char, char)] = &[('(', ')'), ('[', ']'), ('{', '}'), ('"', '"'), ('\'', '\'')];
    const CODE_TICKS: &[(char, char)] = &[
        ('(', ')'),
        ('[', ']'),
        ('{', '}'),
        ('"', '"'),
        ('\'', '\''),
        ('`', '`'),
    ];
    // Rust's `'` starts lifetimes as often as char literals.
    const RUST: &[(char, char)] = &[('(', ')'), ('[', ']'), ('{', '}'), ('"', '"')];
    const JSON: &[(char, char)] = &[('[', ']'), ('{', '}'), ('"', '"')];
    const MARKDOWN: &[(char, char)] = &[('(', ')'), ('[', ']'), ('`', '`')];
    match language {
        "Rust" => RUST,
        "JSON" => JSON,
        "Markdown" => MARKDOWN,
        "JavaScript" | "TypeScript" | "TSX" | "Shell" | "Go" => CODE_TICKS,
        "Python" | "TOML" | "C" | "CSS" | "HTML" | "YAML" => CODE,
        _ => &[],
    }
}

/// Languages where a line ending in `:` opens a block.
pub fn colon_indents(language: &str) -> bool {
    matches!(language, "Python" | "YAML")
}

fn is_open(c: char) -> bool {
    matches!(c, '(' | '[' | '{')
}

fn partner(c: char) -> Option<(char, bool)> {
    Some(match c {
        '(' => (')', true),
        '[' => (']', true),
        '{' => ('}', true),
        ')' => ('(', false),
        ']' => ('[', false),
        '}' => ('{', false),
        _ => return None,
    })
}

/// The bracket at or just before `pos` and its match, if both are within
/// reach: (bracket, match) positions.
pub fn matching_bracket(buffer: &Buffer, pos: usize) -> Option<(usize, usize)> {
    let at = [pos, pos.wrapping_sub(1)]
        .into_iter()
        .find(|&p| buffer.char(p).and_then(partner).is_some())?;
    let c = buffer.char(at)?;
    let (other, forward) = partner(c)?;
    let mut depth = 0usize;
    if forward {
        let end = (at + MATCH_SCAN).min(buffer.len_chars());
        for (i, ch) in buffer
            .rope()
            .chars_at(at + 1)
            .take(end - at - 1)
            .enumerate()
        {
            if ch == c {
                depth += 1;
            } else if ch == other {
                if depth == 0 {
                    return Some((at, at + 1 + i));
                }
                depth -= 1;
            }
        }
    } else {
        let start = at.saturating_sub(MATCH_SCAN);
        let mut chars = buffer.rope().chars_at(at).reversed();
        for i in 0..at - start {
            let ch = chars.next()?;
            if ch == c {
                depth += 1;
            } else if ch == other {
                if depth == 0 {
                    return Some((at, at - 1 - i));
                }
                depth -= 1;
            }
        }
    }
    None
}

impl Editor {
    /// Type `text` at the cursor, with pair handling for single chars.
    pub(super) fn type_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.read_only(cx) {
            return;
        }
        let mut chars = text.chars();
        let (Some(c), None) = (chars.next(), chars.next()) else {
            return self.insert(text, cx);
        };
        let pairs = pairs_for(&self.language);
        let sel = self.selection();
        // Skip over a closer we put there.
        if sel.is_empty()
            && self.buffer.char(self.cursor) == Some(c)
            && self.autoclosed.contains(&self.cursor)
            && pairs.iter().any(|(_, close)| *close == c)
        {
            self.autoclosed.retain(|p| *p != self.cursor);
            let to = self.cursor + 1;
            self.cursor = to;
            self.anchor = to;
            self.autoscroll = true;
            self.buffer.break_undo_group();
            cx.notify();
            return;
        }
        let Some(&(open, close)) = pairs.iter().find(|(open, _)| *open == c) else {
            return self.insert(text, cx);
        };
        if !sel.is_empty() {
            // Wrap the selection, keeping it selected.
            let inner = self.buffer.slice_string(sel.clone());
            if inner.contains('\n') && open == close {
                return self.insert(text, cx);
            }
            self.buffer.break_undo_group();
            self.replace(sel.clone(), &format!("{open}{inner}{close}"), cx);
            let n = inner.chars().count();
            self.anchor = sel.start + 1;
            self.cursor = sel.start + 1 + n;
            self.buffer.break_undo_group();
            return;
        }
        let next = self.buffer.char(self.cursor);
        let prev = self.cursor.checked_sub(1).and_then(|p| self.buffer.char(p));
        let next_ok = next
            .is_none_or(|n| n.is_whitespace() || matches!(n, ')' | ']' | '}' | ',' | ';' | ':'));
        // A quote right after a word char is an apostrophe or a closer.
        let quote_ok =
            open != close || prev.is_none_or(|p| !(p.is_alphanumeric() || p == '_' || p == open));
        if !(next_ok && quote_ok) {
            return self.insert(text, cx);
        }
        let at = self.cursor;
        self.insert(&format!("{open}{close}"), cx);
        self.cursor = at + 1;
        self.anchor = at + 1;
        self.autoclosed.push(at + 1);
        if self.autoclosed.len() > 16 {
            self.autoclosed.remove(0);
        }
    }

    /// Backspace inside an empty pair, `(|)`: the range deleting both.
    pub(super) fn empty_pair_at_cursor(&self) -> Option<Range<usize>> {
        let c = self.cursor;
        let (prev, next) = (self.buffer.char(c.checked_sub(1)?)?, self.buffer.char(c)?);
        pairs_for(&self.language)
            .iter()
            .any(|&(o, cl)| o == prev && cl == next)
            .then_some(c - 1..c + 1)
    }

    /// Enter between `{` and `}` (or `(` `)`, `[` `]`): the indented inner
    /// line plus the closer on its own line. Returns the text to insert and
    /// where the cursor ends up, relative to the insert.
    pub(super) fn split_pair(&self, indent: &str) -> Option<(String, usize)> {
        let sel = self.selection();
        if !sel.is_empty() || sel.start == 0 {
            return None;
        }
        let prev = self.buffer.char(sel.start - 1)?;
        let next = self.buffer.char(sel.start)?;
        if !(is_open(prev) && partner(prev).is_some_and(|(close, _)| close == next)) {
            return None;
        }
        let nl = self.buffer.line_ending().as_str();
        let inner = format!("{nl}{indent}{}", self.indent_unit());
        let at = inner.chars().count();
        Some((format!("{inner}{nl}{indent}"), at))
    }

    /// Keep auto-inserted closers' positions right as text changes.
    pub(super) fn shift_autoclosed(&mut self, start: usize, old_end: usize, new_end: usize) {
        self.autoclosed.retain_mut(|p| {
            if *p < start {
                true
            } else if *p >= old_end {
                *p = (*p as isize + new_end as isize - old_end as isize) as usize;
                true
            } else {
                false // Its closer was deleted or replaced.
            }
        });
    }

    /// The bracket pair to outline: at the cursor, computed once per
    /// cursor position and text version.
    pub(super) fn bracket_pair(&mut self) -> Option<(usize, usize)> {
        let key = (self.cursor, self.buffer.version());
        if self.bracket_cache.0 != Some(key) {
            let found = if self.selection().is_empty() {
                matching_bracket(&self.buffer, self.cursor)
            } else {
                None
            };
            self.bracket_cache = (Some(key), found);
        }
        self.bracket_cache.1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_matching_brackets_both_ways() {
        let b = Buffer::from_text("fn a(b: [u8; (2)]) {}");
        // Cursor right after `(` at 4 and before `(`.
        assert_eq!(matching_bracket(&b, 4), Some((4, 17)));
        assert_eq!(matching_bracket(&b, 5), Some((4, 17)));
        assert_eq!(matching_bracket(&b, 18), Some((17, 4)));
        assert_eq!(matching_bracket(&b, 13), Some((13, 15)));
        assert_eq!(matching_bracket(&b, 1), None);
        let unbalanced = Buffer::from_text("((x)");
        assert_eq!(matching_bracket(&unbalanced, 0), None);
    }

    #[test]
    fn languages_pick_their_pairs() {
        assert!(!pairs_for("Rust").iter().any(|p| p.0 == '\''));
        assert!(pairs_for("Python").iter().any(|p| p.0 == '\''));
        assert!(pairs_for("Plain text").is_empty());
        assert!(colon_indents("Python") && !colon_indents("Rust"));
    }
}
