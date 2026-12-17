//! Which lines edits touched since someone (the wrap map, the find bar)
//! last caught up, so they can redo just those lines.

use sai_buffer::EditInfo;

/// Lines `start..end` (current line numbers) may differ from before; lines
/// before `start` are unchanged, and line `i >= end` is old line
/// `i - lines`. `chars` is the overall change in length.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DirtyLines {
    pub start: usize,
    pub end: usize,
    pub lines: isize,
    pub chars: isize,
}

impl DirtyLines {
    /// Fold one more edit into `dirty`.
    pub fn add(dirty: &mut Option<Self>, e: &EditInfo) {
        let (s, oe, ne) = (e.start_point.row, e.old_end_point.row, e.new_end_point.row);
        let lines = ne as isize - oe as isize;
        let chars = e.new_end_char as isize - e.old_end_char as isize;
        *dirty = Some(match *dirty {
            None => Self {
                start: s,
                end: ne + 1,
                lines,
                chars,
            },
            Some(p) => {
                // Dirty lines after the edit move with it.
                let end = if p.end > oe {
                    (p.end as isize + lines) as usize
                } else {
                    p.end
                };
                Self {
                    start: p.start.min(s),
                    end: end.max(ne + 1),
                    lines: p.lines + lines,
                    chars: p.chars + chars,
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sai_buffer::Buffer;

    /// Apply edits, tracking dirt, and check every line outside the dirty
    /// span matches the old text where the span says it should.
    fn check(text: &str, edits: &[(std::ops::Range<usize>, &str)]) {
        let mut b = Buffer::from_text(text);
        let old: Vec<String> = (0..b.line_count())
            .map(|i| b.display_line(i).into_owned())
            .collect();
        let mut dirty = None;
        for (r, t) in edits {
            let info = b.edit(r.clone(), t, 0, 0);
            DirtyLines::add(&mut dirty, &info);
        }
        let d = dirty.unwrap();
        assert_eq!(
            d.chars,
            b.len_chars() as isize - text.chars().count() as isize
        );
        assert_eq!(
            b.line_count() as isize - old.len() as isize,
            d.lines,
            "{d:?}"
        );
        for i in 0..b.line_count() {
            if i < d.start {
                assert_eq!(b.display_line(i), old[i], "line {i} {d:?}");
            } else if i >= d.end {
                assert_eq!(
                    b.display_line(i),
                    old[(i as isize - d.lines) as usize],
                    "{d:?}"
                );
            }
        }
    }

    #[test]
    fn spans_cover_every_change() {
        let text = "a\nb\nc\nd\ne\nf\ng\n";
        check(text, &[(2..2, "x")]);
        check(text, &[(2..2, "x\ny\n")]);
        check(text, &[(2..6, "")]);
        // Two edits, the later one above the first.
        check(text, &[(10..10, "q\n"), (0..0, "p\n")]);
        // Later one below, after the first added lines.
        check(text, &[(2..2, "1\n2\n"), (12..12, "z")]);
        check(text, &[(2..2, "1\n2\n"), (4..8, "")]);
    }
}
