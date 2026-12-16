//! Text buffer backed by a rope, so edits and line lookups stay O(log n) on
//! large files. Positions are char offsets unless a name says otherwise.
//!
//! Edits go through [`Buffer::edit`], which records undo history (grouped
//! into transactions) and returns byte/point info for incremental parsers.

use std::{
    borrow::Cow,
    fs::File,
    io::{self, BufReader, Write},
    ops::Range,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use ropey::Rope;

/// Lines longer than this are cut for display; the rope keeps the full text.
pub const MAX_DISPLAY_LINE: usize = 1024;

/// Consecutive edits closer together than this merge into one undo step.
const GROUP_WINDOW: Duration = Duration::from_millis(800);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Point {
    pub row: usize,
    /// Byte column within the row.
    pub column: usize,
}

/// What changed, in the units tree-sitter's `InputEdit` wants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EditInfo {
    pub start_byte: usize,
    pub old_end_byte: usize,
    pub new_end_byte: usize,
    pub start_point: Point,
    pub old_end_point: Point,
    pub new_end_point: Point,
}

#[derive(Clone, Debug)]
struct Change {
    /// Char offset where the change starts.
    at: usize,
    removed: String,
    inserted: String,
}

#[derive(Clone, Debug)]
struct Transaction {
    /// Unique per content state, so "back at the saved state" is exact.
    id: u64,
    changes: Vec<Change>,
    /// Cursor (char offset) before and after, so undo restores position.
    cursor_before: usize,
    cursor_after: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    CrLf,
}

impl LineEnding {
    pub fn as_str(self) -> &'static str {
        match self {
            LineEnding::Lf => "\n",
            LineEnding::CrLf => "\r\n",
        }
    }
}

pub struct Buffer {
    rope: Rope,
    path: Option<PathBuf>,
    line_ending: LineEnding,
    /// Bumped on every edit, undo and redo.
    version: u64,
    /// Id of the undo step that was on top when saved (`None`: no steps).
    saved_top: Option<u64>,
    next_id: u64,
    undo: Vec<Transaction>,
    redo: Vec<Transaction>,
    /// The open transaction accepts merges until this instant.
    group_until: Option<Instant>,
    /// Set by callers to stop merging (e.g. after a cursor jump).
    break_group: bool,
    /// Inside `begin_batch`/`end_batch`: `Some(true)` once the batch's
    /// transaction exists, so every later edit joins it.
    batch: Option<bool>,
}

impl Buffer {
    pub fn from_text(text: &str) -> Self {
        Self::with_rope(Rope::from_str(text), None)
    }

    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref();
        let rope = Rope::from_reader(BufReader::with_capacity(1 << 20, File::open(path)?))?;
        Ok(Self::with_rope(rope, Some(path.to_path_buf())))
    }

    fn with_rope(rope: Rope, path: Option<PathBuf>) -> Self {
        // Detect line endings from the first line break.
        let mut line_ending = LineEnding::Lf;
        if rope.len_lines() > 1 {
            let first = rope.line(0);
            let n = first.len_chars();
            if n >= 2 && first.char(n - 2) == '\r' {
                line_ending = LineEnding::CrLf;
            }
        }
        Self {
            rope,
            path,
            line_ending,
            version: 0,
            saved_top: None,
            next_id: 1,
            undo: Vec::new(),
            redo: Vec::new(),
            group_until: None,
            break_group: false,
            batch: None,
        }
    }

    pub fn rope(&self) -> &Rope {
        &self.rope
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn set_path(&mut self, path: PathBuf) {
        self.path = Some(path);
    }

    pub fn line_ending(&self) -> LineEnding {
        self.line_ending
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    /// Unsaved changes: the text isn't at the state it was saved in. Undo
    /// back to that state counts as clean again.
    pub fn is_dirty(&self) -> bool {
        self.undo.last().map(|t| t.id) != self.saved_top
    }

    pub fn len_bytes(&self) -> usize {
        self.rope.len_bytes()
    }

    pub fn len_chars(&self) -> usize {
        self.rope.len_chars()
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

    /// Chars in line `ix`, excluding the line ending.
    pub fn line_len(&self, ix: usize) -> usize {
        if ix >= self.rope.len_lines() {
            return 0;
        }
        let line = self.rope.line(ix);
        let mut n = line.len_chars();
        while n > 0 && matches!(line.char(n - 1), '\n' | '\r') {
            n -= 1;
        }
        n
    }

    pub fn line_to_char(&self, line: usize) -> usize {
        self.rope.line_to_char(line.min(self.rope.len_lines()))
    }

    pub fn char_to_line(&self, ch: usize) -> usize {
        self.rope.char_to_line(ch.min(self.rope.len_chars()))
    }

    /// (line, column in chars) for a char offset.
    pub fn char_to_line_col(&self, ch: usize) -> (usize, usize) {
        let ch = ch.min(self.rope.len_chars());
        let line = self.rope.char_to_line(ch);
        (line, ch - self.rope.line_to_char(line))
    }

    /// Char offset for (line, column), clamping the column to the line.
    pub fn line_col_to_char(&self, line: usize, col: usize) -> usize {
        let line = line.min(self.rope.len_lines().saturating_sub(1));
        self.rope.line_to_char(line) + col.min(self.line_len(line))
    }

    pub fn char(&self, ch: usize) -> Option<char> {
        (ch < self.rope.len_chars()).then(|| self.rope.char(ch))
    }

    pub fn slice_string(&self, chars: Range<usize>) -> String {
        let end = chars.end.min(self.rope.len_chars());
        let start = chars.start.min(end);
        self.rope.slice(start..end).to_string()
    }

    fn point(&self, char_ix: usize) -> Point {
        let line = self.rope.char_to_line(char_ix);
        let line_byte = self.rope.line_to_byte(line);
        Point {
            row: line,
            column: self.rope.char_to_byte(char_ix) - line_byte,
        }
    }

    fn apply(&mut self, at: usize, remove_len: usize, insert: &str) -> EditInfo {
        let start_byte = self.rope.char_to_byte(at);
        let old_end_byte = self.rope.char_to_byte(at + remove_len);
        let start_point = self.point(at);
        let old_end_point = self.point(at + remove_len);
        if remove_len > 0 {
            self.rope.remove(at..at + remove_len);
        }
        if !insert.is_empty() {
            self.rope.insert(at, insert);
        }
        let new_end_char = at + insert.chars().count();
        EditInfo {
            start_byte,
            old_end_byte,
            new_end_byte: start_byte + insert.len(),
            start_point,
            old_end_point,
            new_end_point: self.point(new_end_char),
        }
    }

    /// Char ranges of `query` in the text, in order, up to `limit`.
    /// Matches don't span lines. Case-insensitive folds ASCII only, so
    /// offsets stay exact.
    pub fn find_all(&self, query: &str, case_sensitive: bool, limit: usize) -> Vec<Range<usize>> {
        let mut out = Vec::new();
        if query.is_empty() || query.contains('\n') {
            return out;
        }
        let needle = if case_sensitive {
            query.to_string()
        } else {
            query.to_ascii_lowercase()
        };
        let qlen = query.chars().count();
        for (i, line) in self.rope.lines().enumerate() {
            let line: Cow<'_, str> = line.into();
            let hay: Cow<'_, str> = if case_sensitive {
                line.clone()
            } else {
                Cow::Owned(line.to_ascii_lowercase())
            };
            let start = self.rope.line_to_char(i);
            let mut from = 0;
            while let Some(b) = hay[from..].find(&needle) {
                let at = from + b;
                let ch = start + hay[..at].chars().count();
                out.push(ch..ch + qlen);
                if out.len() >= limit {
                    return out;
                }
                from = at + needle.len().max(1);
            }
        }
        out
    }

    /// Replace `range` (chars) with `text`, recording undo history.
    /// `cursor_before`/`cursor_after` are restored by undo/redo.
    pub fn edit(
        &mut self,
        range: Range<usize>,
        text: &str,
        cursor_before: usize,
        cursor_after: usize,
    ) -> EditInfo {
        let len = self.rope.len_chars();
        let range = range.start.min(len)..range.end.min(len).max(range.start.min(len));
        let removed = self.rope.slice(range.clone()).to_string();
        let info = self.apply(range.start, range.len(), text);
        let change = Change {
            at: range.start,
            removed,
            inserted: text.to_string(),
        };
        let now = Instant::now();
        let in_batch = self.batch == Some(true);
        if self.batch == Some(false) {
            self.batch = Some(true);
            self.break_group = true; // A batch starts its own undo step.
        }
        let merge = in_batch
            || !self.break_group
                && self.group_until.is_some_and(|t| now < t)
                && self.redo.is_empty()
                && self
                    .undo
                    .last()
                    .is_some_and(|t| t.cursor_after == cursor_before);
        let id = self.next_id;
        self.next_id += 1;
        if merge {
            let t = self.undo.last_mut().unwrap();
            t.changes.push(change);
            t.cursor_after = cursor_after;
            // A merged step is a new state (it may have been the saved one).
            t.id = id;
        } else {
            self.undo.push(Transaction {
                id,
                changes: vec![change],
                cursor_before,
                cursor_after,
            });
        }
        self.group_until = Some(now + GROUP_WINDOW);
        self.break_group = false;
        self.redo.clear();
        self.version += 1;
        info
    }

    /// Group the edits until `end_batch` into one undo step (several
    /// cursors editing at once).
    pub fn begin_batch(&mut self) {
        self.batch = Some(false);
    }

    pub fn end_batch(&mut self) {
        self.batch = None;
        self.break_group = true;
    }

    /// Stop the next edit from merging into the current undo step.
    pub fn break_undo_group(&mut self) {
        self.break_group = true;
    }

    /// Undo one step. Returns the cursor to restore and the edits applied
    /// (for incremental parsers), or `None` if there's nothing to undo.
    pub fn undo(&mut self) -> Option<(usize, Vec<EditInfo>)> {
        let t = self.undo.pop()?;
        let mut infos = Vec::new();
        for c in t.changes.iter().rev() {
            infos.push(self.apply(c.at, c.inserted.chars().count(), &c.removed));
        }
        let cursor = t.cursor_before;
        self.redo.push(t);
        self.version += 1;
        self.group_until = None;
        Some((cursor, infos))
    }

    pub fn redo(&mut self) -> Option<(usize, Vec<EditInfo>)> {
        let t = self.redo.pop()?;
        let mut infos = Vec::new();
        for c in &t.changes {
            infos.push(self.apply(c.at, c.removed.chars().count(), &c.inserted));
        }
        let cursor = t.cursor_after;
        self.undo.push(t);
        self.version += 1;
        self.group_until = None;
        Some((cursor, infos))
    }

    /// Write to disk atomically (temp file + rename) and mark clean.
    pub fn save(&mut self) -> io::Result<()> {
        let path = self
            .path
            .clone()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "buffer has no path"))?;
        let dir = path.parent().unwrap_or(Path::new("."));
        let tmp = dir.join(format!(
            ".{}.sai-rs-save-{}",
            path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
            std::process::id()
        ));
        {
            let mut f = io::BufWriter::with_capacity(1 << 20, File::create(&tmp)?);
            for chunk in self.rope.chunks() {
                f.write_all(chunk.as_bytes())?;
            }
            let f = f.into_inner().map_err(|e| e.into_error())?;
            f.sync_all()?;
        }
        // Keep the original file's permissions.
        if let Ok(meta) = std::fs::metadata(&path) {
            let _ = std::fs::set_permissions(&tmp, meta.permissions());
        }
        std::fs::rename(&tmp, &path).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })?;
        self.saved_top = self.undo.last().map(|t| t.id);
        Ok(())
    }

    /// Re-read from disk, dropping history. Used when the file changed
    /// outside the editor and the buffer has no unsaved edits.
    pub fn reload(&mut self) -> io::Result<()> {
        let path = self
            .path
            .clone()
            .ok_or_else(|| io::Error::other("buffer has no path"))?;
        let fresh = Self::open(&path)?;
        self.rope = fresh.rope;
        self.line_ending = fresh.line_ending;
        self.undo.clear();
        self.redo.clear();
        self.version += 1;
        self.saved_top = None;
        Ok(())
    }

    // Kept for the spike's callers.
    pub fn insert(&mut self, char_ix: usize, text: &str) {
        self.edit(
            char_ix..char_ix,
            text,
            char_ix,
            char_ix + text.chars().count(),
        );
    }

    pub fn remove(&mut self, chars: Range<usize>) {
        let start = chars.start;
        self.edit(chars, "", start, start);
    }
}

/// Word characters for double-click selection and word motions.
pub fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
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
        assert_eq!(b.line_ending(), LineEnding::CrLf);
        assert_eq!(b.line_len(0), 1);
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

    #[test]
    fn undo_redo_and_grouping() {
        let mut b = Buffer::from_text("");
        // Typing "ab" quickly groups into one step.
        b.edit(0..0, "a", 0, 1);
        b.edit(1..1, "b", 1, 2);
        assert_eq!(b.slice_string(0..2), "ab");
        assert!(b.is_dirty());
        // A break starts a new group.
        b.break_undo_group();
        b.edit(2..2, "c", 2, 3);
        assert_eq!(b.undo().unwrap().0, 2);
        assert_eq!(b.slice_string(0..10), "ab");
        assert_eq!(b.undo().unwrap().0, 0);
        assert_eq!(b.len_chars(), 0);
        assert!(b.undo().is_none());
        assert_eq!(b.redo().unwrap().0, 2);
        assert_eq!(b.slice_string(0..10), "ab");
    }

    #[test]
    fn edit_info_bytes_and_points() {
        let mut b = Buffer::from_text("héllo\nworld");
        // Replace "llo" (chars 2..5) on line 0.
        let info = b.edit(2..5, "LP", 5, 4);
        assert_eq!(info.start_byte, 3); // 'h' + 'é' (2 bytes)
        assert_eq!(info.old_end_byte, 6);
        assert_eq!(info.new_end_byte, 5);
        assert_eq!(info.start_point, Point { row: 0, column: 3 });
        assert_eq!(b.display_line(0), "héLP");
    }

    #[test]
    fn save_is_atomic_and_marks_clean() {
        let dir = std::env::temp_dir().join(format!("sai-buf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("f.txt");
        std::fs::write(&path, "x\n").unwrap();
        let mut b = Buffer::open(&path).unwrap();
        b.insert(0, "y");
        assert!(b.is_dirty());
        b.save().unwrap();
        assert!(!b.is_dirty());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "yx\n");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn line_col_roundtrip() {
        let b = Buffer::from_text("ab\ncde\n");
        assert_eq!(b.char_to_line_col(4), (1, 1));
        assert_eq!(b.line_col_to_char(1, 99), 6);
        assert_eq!(b.line_col_to_char(9, 0), b.line_to_char(2));
    }
}

#[cfg(test)]
mod find_tests {
    use super::Buffer;

    #[test]
    fn finds_across_lines_with_char_offsets() {
        let b = Buffer::from_text("héllo world\nWorld wide\nnone\n");
        assert_eq!(b.find_all("world", false, 100), vec![6..11, 12..17]);
        assert_eq!(b.find_all("world", true, 100), vec![6..11]);
        assert_eq!(b.find_all("o", true, 2).len(), 2);
        assert!(b.find_all("", false, 10).is_empty());
        assert!(b.find_all("a\nb", false, 10).is_empty());
    }

    #[test]
    fn undo_back_to_saved_is_clean() {
        let dir = std::env::temp_dir().join(format!("sai-buf-dirty-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.txt");
        std::fs::write(&path, "hello\n").unwrap();
        let mut b = Buffer::open(&path).unwrap();
        assert!(!b.is_dirty());
        b.edit(0..0, "X", 0, 1);
        assert!(b.is_dirty());
        b.undo();
        assert!(!b.is_dirty(), "undo to the opened state is clean");
        b.redo();
        assert!(b.is_dirty());
        b.save().unwrap();
        assert!(!b.is_dirty());
        // A new edit then its undo returns to the saved text.
        b.edit(1..1, "Y", 1, 2);
        assert!(b.is_dirty());
        b.undo();
        assert!(!b.is_dirty());
        // Typing that merges into the saved step changes that step: undoing
        // it goes past the saved text, so it's dirty.
        b.edit(1..1, "Y", 1, 2);
        b.save().unwrap();
        b.edit(2..2, "Z", 2, 3);
        assert!(b.is_dirty());
        b.undo();
        assert!(b.is_dirty(), "undid past the saved text");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
