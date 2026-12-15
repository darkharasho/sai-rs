//! Text buffer backed by a rope, so edits and line lookups stay O(log n) on
//! large files.

use std::{
    borrow::Cow,
    fs::File,
    io::{self, BufReader},
    path::{Path, PathBuf},
};

use ropey::Rope;

/// Lines longer than this are cut for display; the rope keeps the full text.
pub const MAX_DISPLAY_LINE: usize = 1024;

pub struct Buffer {
    rope: Rope,
    path: Option<PathBuf>,
}

impl Buffer {
    pub fn from_text(text: &str) -> Self {
        Self { rope: Rope::from_str(text), path: None }
    }

    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref();
        let rope = Rope::from_reader(BufReader::with_capacity(1 << 20, File::open(path)?))?;
        Ok(Self { rope, path: Some(path.to_path_buf()) })
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn len_bytes(&self) -> usize {
        self.rope.len_bytes()
    }

    /// Number of lines, counting a trailing empty line after a final newline
    /// the way editors display it.
    pub fn line_count(&self) -> usize {
        self.rope.len_lines()
    }

    /// Line `ix` without its line ending, cut to [`MAX_DISPLAY_LINE`] chars.
    pub fn display_line(&self, ix: usize) -> Cow<'_, str> {
        if ix >= self.rope.len_lines() {
            return Cow::Borrowed("");
        }
        let line = self.rope.line(ix);
        let end = line.len_chars().min(MAX_DISPLAY_LINE);
        let mut slice = line.slice(..end);
        // Trim \n / \r\n.
        while slice.len_chars() > 0 {
            let last = slice.char(slice.len_chars() - 1);
            if last == '\n' || last == '\r' {
                slice = slice.slice(..slice.len_chars() - 1);
            } else {
                break;
            }
        }
        match slice.as_str() {
            Some(s) => Cow::Borrowed(s),
            None => Cow::Owned(slice.to_string()),
        }
    }

    pub fn insert(&mut self, char_ix: usize, text: &str) {
        self.rope.insert(char_ix, text);
    }

    pub fn remove(&mut self, chars: std::ops::Range<usize>) {
        self.rope.remove(chars);
    }

    pub fn line_to_char(&self, line: usize) -> usize {
        self.rope.line_to_char(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_line_strips_endings() {
        let b = Buffer::from_text("a\r\nbc\n\nlast");
        assert_eq!(b.line_count(), 4);
        assert_eq!(b.display_line(0), "a");
        assert_eq!(b.display_line(1), "bc");
        assert_eq!(b.display_line(2), "");
        assert_eq!(b.display_line(3), "last");
        assert_eq!(b.display_line(99), "");
    }

    #[test]
    fn long_lines_are_cut_for_display() {
        let long = "x".repeat(MAX_DISPLAY_LINE * 3);
        let b = Buffer::from_text(&long);
        assert_eq!(b.display_line(0).len(), MAX_DISPLAY_LINE);
    }

    #[test]
    fn edits_keep_line_index() {
        let mut b = Buffer::from_text("one\ntwo\nthree\n");
        let at = b.line_to_char(1);
        b.insert(at, "inserted\n");
        assert_eq!(b.display_line(1), "inserted");
        assert_eq!(b.display_line(2), "two");
        b.remove(at..at + "inserted\n".len());
        assert_eq!(b.display_line(1), "two");
    }
}
