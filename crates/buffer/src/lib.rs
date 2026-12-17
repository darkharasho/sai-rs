//! Text buffer backed by a rope, so edits and line lookups stay O(log n) on
//! large files. Positions are char offsets unless a name says otherwise.
//!
//! Edits go through [`Buffer::edit`], which records undo history (grouped
//! into transactions) and returns byte/point info for incremental parsers.

use std::{
    borrow::Cow,
    fs::File,
    io::{self, Write},
    ops::Range,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use ropey::Rope;
use unicode_segmentation::GraphemeCursor;

/// Lines longer than this are cut for display; the rope keeps the full
/// text. The editor only shapes the visible part of a long line, so this
/// just bounds the per-line column bookkeeping.
pub const MAX_DISPLAY_LINE: usize = 100_000;

/// Consecutive edits closer together than this merge into one undo step.
const GROUP_WINDOW: Duration = Duration::from_millis(800);
/// An undo step stops taking merges once it's this old, so steady typing
/// still leaves several steps.
const GROUP_MAX: Duration = Duration::from_millis(2500);
/// How far around a position grapheme boundaries are looked for.
const GRAPHEME_WINDOW: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Point {
    pub row: usize,
    /// Byte column within the row.
    pub column: usize,
}

/// What changed, in the units tree-sitter's `InputEdit` wants, plus char
/// offsets for the editor's own bookkeeping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EditInfo {
    pub start_char: usize,
    pub old_end_char: usize,
    pub new_end_char: usize,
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

/// Whether an edit added or removed text, for undo grouping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditKind {
    Insert,
    Delete,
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

/// How the file's bytes became text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Encoding {
    /// The file started with a UTF-8 byte order mark (kept on save).
    pub bom: bool,
    /// The bytes weren't valid UTF-8 (or were UTF-16); invalid sequences
    /// show as U+FFFD, so saving would change the file.
    pub lossy: bool,
    /// The file has NUL bytes: binary, shown for reading only.
    pub binary: bool,
}

/// A file's text, decoded. Done off the UI thread by [`Buffer::read`].
pub struct Loaded {
    path: PathBuf,
    text: String,
    encoding: Encoding,
    /// (mtime, size) taken before reading, so a write that lands during
    /// the read still looks like a change afterwards.
    stamp: Option<(SystemTime, u64)>,
}

impl Loaded {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn stamp(&self) -> Option<(SystemTime, u64)> {
        self.stamp
    }
}

/// Decode file bytes: strip a UTF-8 BOM, decode UTF-16 with a BOM, fall
/// back to lossy UTF-8, and mark NUL-containing files as binary.
pub fn decode(bytes: Vec<u8>) -> (String, Encoding) {
    let mut enc = Encoding::default();
    if let Some(rest) = bytes.strip_prefix(b"\xEF\xBB\xBF") {
        enc.bom = true;
        let rest = rest.to_vec();
        return match String::from_utf8(rest) {
            Ok(s) => {
                enc.binary = s.contains('\0');
                (s, enc)
            }
            Err(e) => lossy(e.into_bytes(), enc),
        };
    }
    let utf16 = match bytes.get(..2) {
        Some([0xFF, 0xFE]) => Some(false),
        Some([0xFE, 0xFF]) => Some(true),
        _ => None,
    };
    if let Some(big_endian) = utf16 {
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| {
                if big_endian {
                    u16::from_be_bytes(c)
                } else {
                    u16::from_le_bytes(c)
                }
            })
            .collect();
        enc.lossy = true; // Saving would write UTF-8.
        return (String::from_utf16_lossy(&units), enc);
    }
    match String::from_utf8(bytes) {
        Ok(s) => {
            enc.binary = s.contains('\0');
            (s, enc)
        }
        Err(e) => lossy(e.into_bytes(), enc),
    }
}

fn lossy(bytes: Vec<u8>, mut enc: Encoding) -> (String, Encoding) {
    enc.lossy = true;
    enc.binary = bytes.contains(&0);
    (String::from_utf8_lossy(&bytes).into_owned(), enc)
}

pub struct Buffer {
    rope: Rope,
    path: Option<PathBuf>,
    line_ending: LineEnding,
    encoding: Encoding,
    /// Edits are ignored (binary or undecodable files, or still loading).
    read_only: bool,
    /// Bumped on every edit, undo and redo.
    version: u64,
    /// Id of the undo step that was on top when saved (`None`: no steps).
    saved_top: Option<u64>,
    next_id: u64,
    undo: Vec<Transaction>,
    redo: Vec<Transaction>,
    /// The open transaction accepts merges until this instant.
    group_until: Option<Instant>,
    /// When the open transaction started, to cap its length.
    group_started: Option<Instant>,
    /// The last edit's kind, whether its text ended in whitespace, and
    /// whether it crossed a line break.
    last_edit: Option<(EditKind, bool, bool)>,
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
        Ok(Self::from_loaded(Self::read(path)?))
    }

    /// Read and decode a file; safe to run off the UI thread.
    pub fn read(path: impl AsRef<Path>) -> io::Result<Loaded> {
        let path = path.as_ref();
        let stamp = std::fs::metadata(path)
            .ok()
            .and_then(|m| Some((m.modified().ok()?, m.len())));
        let (text, encoding) = decode(std::fs::read(path)?);
        Ok(Loaded {
            path: path.to_path_buf(),
            text,
            encoding,
            stamp,
        })
    }

    pub fn from_loaded(loaded: Loaded) -> Self {
        let mut this = Self::with_rope(Rope::from_str(&loaded.text), Some(loaded.path));
        this.encoding = loaded.encoding;
        this.read_only = loaded.encoding.lossy || loaded.encoding.binary;
        this
    }

    /// An empty, read-only buffer for `path` while its text loads.
    pub fn placeholder(path: PathBuf) -> Self {
        let mut this = Self::with_rope(Rope::new(), Some(path));
        this.read_only = true;
        this
    }

    fn detect_line_ending(rope: &Rope) -> LineEnding {
        // The first line break decides.
        if rope.len_lines() > 1 {
            let first = rope.line(0);
            let n = first.len_chars();
            if n >= 2 && first.char(n - 2) == '\r' {
                return LineEnding::CrLf;
            }
        }
        LineEnding::Lf
    }

    fn with_rope(rope: Rope, path: Option<PathBuf>) -> Self {
        Self {
            line_ending: Self::detect_line_ending(&rope),
            rope,
            path,
            encoding: Encoding::default(),
            read_only: false,
            version: 0,
            saved_top: None,
            next_id: 1,
            undo: Vec::new(),
            redo: Vec::new(),
            group_until: None,
            group_started: None,
            last_edit: None,
            break_group: false,
            batch: None,
        }
    }

    /// Swap in a file's text once it has loaded: the buffer becomes that
    /// file, fresh and clean, as if just opened.
    pub fn finish_load(&mut self, loaded: Loaded) {
        let version = self.version;
        *self = Self::from_loaded(loaded);
        // A new version, so caches keyed on it don't think nothing changed.
        self.version = version + 1;
    }

    pub fn encoding(&self) -> Encoding {
        self.encoding
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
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

    /// Grapheme boundary search in a small window around `pos`, so a CRLF
    /// pair or a base char plus its combining marks move as one.
    fn grapheme_step(&self, pos: usize, forward: bool) -> Option<usize> {
        let len = self.rope.len_chars();
        let lo = pos.saturating_sub(GRAPHEME_WINDOW);
        let hi = (pos + GRAPHEME_WINDOW).min(len);
        let text = self.rope.slice(lo..hi).to_string();
        let rel_byte = self.rope.slice(lo..pos).len_bytes();
        let mut cursor = GraphemeCursor::new(rel_byte, text.len(), true);
        let next = if forward {
            cursor.next_boundary(&text, 0)
        } else {
            cursor.prev_boundary(&text, 0)
        };
        let b = next.ok().flatten()?;
        Some(lo + text[..b].chars().count())
    }

    /// The position one grapheme after `pos` (CRLF counts as one).
    pub fn next_pos(&self, pos: usize) -> usize {
        let len = self.rope.len_chars();
        if pos >= len {
            return len;
        }
        self.grapheme_step(pos, true)
            .filter(|p| *p > pos)
            .unwrap_or(pos + 1)
            .min(len)
    }

    /// The position one grapheme before `pos` (CRLF counts as one).
    pub fn prev_pos(&self, pos: usize) -> usize {
        let pos = pos.min(self.rope.len_chars());
        if pos == 0 {
            return 0;
        }
        self.grapheme_step(pos, false)
            .filter(|p| *p < pos)
            .unwrap_or(pos - 1)
    }

    /// `pos`, moved off the middle of a CRLF pair.
    pub fn snap(&self, pos: usize) -> usize {
        let pos = pos.min(self.rope.len_chars());
        if pos > 0 && self.char(pos - 1) == Some('\r') && self.char(pos) == Some('\n') {
            pos - 1
        } else {
            pos
        }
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
            start_char: at,
            old_end_char: at + remove_len,
            new_end_char,
            start_byte,
            old_end_byte,
            new_end_byte: start_byte + insert.len(),
            start_point,
            old_end_point,
            new_end_point: self.point(new_end_char),
        }
    }

    /// Char ranges of `query` in the text, in order, up to `limit`.
    /// Matches don't span lines.
    pub fn find_all(&self, query: &str, case_sensitive: bool, limit: usize) -> Vec<Range<usize>> {
        self.find_in_lines(query, case_sensitive, 0..self.rope.len_lines(), limit)
    }

    /// [`Buffer::find_all`] over `lines` only. Case-insensitive search
    /// folds each char to one char, so offsets stay exact.
    pub fn find_in_lines(
        &self,
        query: &str,
        case_sensitive: bool,
        lines: Range<usize>,
        limit: usize,
    ) -> Vec<Range<usize>> {
        let mut out = Vec::new();
        if query.is_empty() || query.contains('\n') || limit == 0 {
            return out;
        }
        let needle = if case_sensitive {
            query.to_string()
        } else {
            fold_case(query)
        };
        let qlen = query.chars().count();
        let end = lines.end.min(self.rope.len_lines());
        for i in lines.start.min(end)..end {
            let line: Cow<'_, str> = self.rope.line(i).into();
            let hay: Cow<'_, str> = if case_sensitive {
                line
            } else {
                Cow::Owned(fold_case(&line))
            };
            let start = self.rope.line_to_char(i);
            let mut from = 0;
            let mut chars_before = 0;
            while let Some(b) = hay[from..].find(&needle) {
                let at = from + b;
                chars_before += hay[from..at].chars().count();
                let ch = start + chars_before;
                out.push(ch..ch + qlen);
                if out.len() >= limit {
                    return out;
                }
                // Matches don't overlap (Replace All relies on that).
                chars_before += qlen;
                from = at + needle.len();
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
        if self.read_only {
            // Nothing changes; an empty edit keeps callers' bookkeeping sane.
            let at = range.start;
            let p = self.point(at);
            let b = self.rope.char_to_byte(at);
            return EditInfo {
                start_char: at,
                old_end_char: at,
                new_end_char: at,
                start_byte: b,
                old_end_byte: b,
                new_end_byte: b,
                start_point: p,
                old_end_point: p,
                new_end_point: p,
            };
        }
        let removed = self.rope.slice(range.clone()).to_string();
        let info = self.apply(range.start, range.len(), text);
        let kind = if text.is_empty() {
            EditKind::Delete
        } else {
            EditKind::Insert
        };
        let crosses_line = text.contains('\n') || removed.contains('\n');
        let ends_ws = text.chars().last().is_some_and(char::is_whitespace);
        let starts_word = text.chars().next().is_some_and(|c| !c.is_whitespace());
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
        // Natural breaks: switching between typing and deleting, starting a
        // new word after whitespace, crossing a line, or a long-running step.
        let boundary = match self.last_edit {
            None => true,
            Some((last_kind, last_ws, last_line)) => {
                last_kind != kind
                    || last_line
                    || crosses_line
                    || (kind == EditKind::Insert && last_ws && starts_word)
            }
        };
        let merge = in_batch
            || !self.break_group
                && !boundary
                && self.group_until.is_some_and(|t| now < t)
                && self.group_started.is_some_and(|t| now < t + GROUP_MAX)
                && self.redo.is_empty()
                && self
                    .undo
                    .last()
                    .is_some_and(|t| t.cursor_after == cursor_before);
        if !merge {
            self.group_started = Some(now);
        }
        self.last_edit = Some((kind, ends_ws, crosses_line));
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

    /// Inside `begin_batch`/`end_batch`.
    pub fn in_batch(&self) -> bool {
        self.batch.is_some()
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
        self.last_edit = None;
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
        self.last_edit = None;
        Some((cursor, infos))
    }

    /// Write to disk and mark clean. Writes a temp file and renames it
    /// over the original, so a crash can't leave half a file. Symlinks are
    /// followed (the link stays a link). Files with several hard links, an
    /// owner the temp file can't take on, or in a folder we can't create
    /// files in are written in place instead.
    pub fn save(&mut self) -> io::Result<()> {
        if self.read_only {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "file is read-only here",
            ));
        }
        let path = self
            .path
            .clone()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "buffer has no path"))?;
        // Write through symlinks to the real file.
        let target = std::fs::canonicalize(&path).unwrap_or(path);
        let meta = std::fs::metadata(&target).ok();
        if meta.as_ref().is_some_and(several_links) || !self.save_atomic(&target, meta.as_ref())? {
            self.save_in_place(&target)?;
        }
        self.saved_top = self.undo.last().map(|t| t.id);
        Ok(())
    }

    fn write_text(&self, w: &mut impl Write) -> io::Result<()> {
        if self.encoding.bom {
            w.write_all("\u{FEFF}".as_bytes())?;
        }
        for chunk in self.rope.chunks() {
            w.write_all(chunk.as_bytes())?;
        }
        Ok(())
    }

    /// Temp file + rename. `Ok(false)`: can't here; write in place instead.
    fn save_atomic(&self, target: &Path, meta: Option<&std::fs::Metadata>) -> io::Result<bool> {
        let dir = target.parent().unwrap_or(Path::new("."));
        let tmp = dir.join(format!(
            ".{}.sai-rs-save-{}",
            target
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file"),
            std::process::id()
        ));
        let file = match File::create(&tmp) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied && meta.is_some() => {
                return Ok(false);
            }
            Err(e) => return Err(e),
        };
        let written = (|| {
            let mut f = io::BufWriter::with_capacity(1 << 20, file);
            self.write_text(&mut f)?;
            let f = f.into_inner().map_err(|e| e.into_error())?;
            if let Some(meta) = meta {
                // Keep the original file's permissions and owner; where
                // that's refused (some network or FUSE mounts), write in
                // place instead, which keeps them by definition.
                if f.set_permissions(meta.permissions()).is_err() {
                    return Ok(false);
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    if std::os::unix::fs::fchown(&f, Some(meta.uid()), Some(meta.gid())).is_err() {
                        return Ok(false);
                    }
                }
            }
            f.sync_all()?;
            Ok(true)
        })();
        match written {
            Ok(true) => {}
            other => {
                let _ = std::fs::remove_file(&tmp);
                return other;
            }
        }
        std::fs::rename(&tmp, target).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })?;
        Ok(true)
    }

    fn save_in_place(&self, target: &Path) -> io::Result<()> {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(target)?;
        let mut f = io::BufWriter::with_capacity(1 << 20, file);
        self.write_text(&mut f)?;
        let f = f.into_inner().map_err(|e| e.into_error())?;
        f.sync_all()
    }

    /// Re-read from disk as one undoable edit (the changed middle of the
    /// text), so undo goes back to the version before. The buffer is clean
    /// afterwards. Returns the edit for incremental parsers, if any.
    pub fn reload(&mut self) -> io::Result<Option<EditInfo>> {
        let path = self
            .path
            .clone()
            .ok_or_else(|| io::Error::other("buffer has no path"))?;
        Ok(self.reload_from(Self::read(&path)?))
    }

    /// [`Buffer::reload`] with text already read (e.g. off the UI thread).
    pub fn reload_from(&mut self, loaded: Loaded) -> Option<EditInfo> {
        self.encoding = loaded.encoding;
        self.read_only = loaded.encoding.lossy || loaded.encoding.binary;
        let new = loaded.text;
        let old_len = self.rope.len_chars();
        let new_len = new.chars().count();
        let prefix = self
            .rope
            .chars()
            .zip(new.chars())
            .take_while(|(a, b)| a == b)
            .count();
        let max_suffix = old_len.min(new_len) - prefix;
        let suffix = self
            .rope
            .chars_at(old_len)
            .reversed()
            .zip(new.chars().rev())
            .take(max_suffix)
            .take_while(|(a, b)| a == b)
            .count();
        let info = (prefix + suffix < old_len.max(new_len)).then(|| {
            let start_b = new.char_indices().nth(prefix).map_or(new.len(), |(b, _)| b);
            let end_b = new
                .char_indices()
                .nth(new_len - suffix)
                .map_or(new.len(), |(b, _)| b);
            let was_read_only = std::mem::replace(&mut self.read_only, false);
            self.break_group = true;
            let info = self.edit(
                prefix..old_len - suffix,
                &new[start_b..end_b],
                prefix,
                prefix,
            );
            self.break_group = true;
            self.read_only = was_read_only;
            info
        });
        self.line_ending = Self::detect_line_ending(&self.rope);
        self.saved_top = self.undo.last().map(|t| t.id);
        info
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

#[cfg(unix)]
fn several_links(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.nlink() > 1
}

#[cfg(not(unix))]
fn several_links(_: &std::fs::Metadata) -> bool {
    false
}

/// Lowercase each char to exactly one char (chars whose lowercase is
/// longer stay as they are), so char offsets line up with the original.
pub fn fold_case(s: &str) -> String {
    s.chars()
        .map(|c| {
            let mut l = c.to_lowercase();
            match (l.next(), l.next()) {
                (Some(one), None) => one,
                _ => c,
            }
        })
        .collect()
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
        let long = "x".repeat(MAX_DISPLAY_LINE + 10);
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

#[cfg(test)]
mod polish_tests {
    use super::*;

    fn tmp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sai-buf-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn crlf_pairs_move_as_one() {
        let b = Buffer::from_text("ab\r\ncd");
        assert_eq!(b.next_pos(2), 4, "right over CRLF");
        assert_eq!(b.prev_pos(4), 2, "left over CRLF");
        assert_eq!(b.next_pos(1), 2);
        assert_eq!(b.prev_pos(0), 0);
        assert_eq!(b.next_pos(6), 6);
        assert_eq!(b.snap(3), 2);
        assert_eq!(b.snap(4), 4);
    }

    #[test]
    fn graphemes_move_as_one() {
        // 'e' + combining acute, then 'x'.
        let b = Buffer::from_text("e\u{301}x");
        assert_eq!(b.next_pos(0), 2);
        assert_eq!(b.prev_pos(2), 0);
        assert_eq!(b.next_pos(2), 3);
    }

    #[test]
    fn form_feed_is_not_a_line_break() {
        // Lines must agree with git, ripgrep and tree-sitter.
        let b = Buffer::from_text("a\u{c}b\u{2028}c\rd\ne");
        assert_eq!(b.line_count(), 2);
    }

    #[test]
    fn steady_typing_breaks_at_words() {
        let mut b = Buffer::from_text("");
        for (i, c) in "hello world".chars().enumerate() {
            b.edit(i..i, &c.to_string(), i, i + 1);
        }
        b.undo();
        assert_eq!(b.slice_string(0..20), "hello ");
        b.undo();
        assert_eq!(b.len_chars(), 0);
    }

    #[test]
    fn switching_insert_and_delete_breaks_groups() {
        let mut b = Buffer::from_text("");
        b.edit(0..0, "a", 0, 1);
        b.edit(1..1, "b", 1, 2);
        b.edit(1..2, "", 2, 1);
        b.undo();
        assert_eq!(b.slice_string(0..10), "ab");
    }

    #[test]
    fn long_steps_split_after_a_while() {
        let mut b = Buffer::from_text("");
        b.edit(0..0, "a", 0, 1);
        b.group_started = Some(Instant::now() - GROUP_MAX);
        b.edit(1..1, "b", 1, 2);
        b.undo();
        assert_eq!(b.slice_string(0..10), "a");
    }

    #[test]
    fn reload_is_undoable_and_clean() {
        let dir = tmp_dir("reload");
        let path = dir.join("r.txt");
        std::fs::write(&path, "one\ntwo\nthree\n").unwrap();
        let mut b = Buffer::open(&path).unwrap();
        b.edit(0..0, "X", 0, 1);
        std::fs::write(&path, "one\nTWO\nthree\n").unwrap();
        let info = b.reload().unwrap().unwrap();
        assert_eq!(b.slice_string(0..100), "one\nTWO\nthree\n");
        assert!(!b.is_dirty());
        // Only the changed middle was replaced.
        assert_eq!(info.start_char, 0);
        assert_eq!(info.old_end_char, 8);
        b.undo();
        assert_eq!(b.slice_string(0..100), "Xone\ntwo\nthree\n");
        assert!(b.is_dirty());
        // Reloading identical text is a no-op that leaves the buffer clean.
        b.redo();
        assert!(b.reload().unwrap().is_none());
        assert!(!b.is_dirty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn bom_is_kept_and_bad_utf8_is_read_only() {
        let dir = tmp_dir("enc");
        let bom = dir.join("bom.txt");
        std::fs::write(&bom, b"\xEF\xBB\xBFhi\n").unwrap();
        let mut b = Buffer::open(&bom).unwrap();
        assert!(b.encoding().bom);
        assert_eq!(b.slice_string(0..10), "hi\n");
        b.edit(2..2, "!", 2, 3);
        b.save().unwrap();
        assert_eq!(std::fs::read(&bom).unwrap(), b"\xEF\xBB\xBFhi!\n");

        let bad = dir.join("bad.txt");
        std::fs::write(&bad, b"a\xFFb").unwrap();
        let mut b = Buffer::open(&bad).unwrap();
        assert!(b.is_read_only() && b.encoding().lossy);
        b.edit(0..0, "x", 0, 1);
        assert_eq!(b.slice_string(0..10), "a\u{FFFD}b");
        assert!(b.save().is_err());
        assert_eq!(std::fs::read(&bad).unwrap(), b"a\xFFb");

        let bin = dir.join("bin");
        std::fs::write(&bin, b"\x00\x01ok").unwrap();
        assert!(Buffer::open(&bin).unwrap().encoding().binary);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn save_keeps_symlinks_and_hard_links() {
        let dir = tmp_dir("links");
        let real = dir.join("real.txt");
        std::fs::write(&real, "a\n").unwrap();
        let link = dir.join("link.txt");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let mut b = Buffer::open(&link).unwrap();
        b.edit(0..0, "b", 0, 1);
        b.save().unwrap();
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "ba\n");

        let hard = dir.join("hard.txt");
        std::fs::hard_link(&real, &hard).unwrap();
        let mut b = Buffer::open(&hard).unwrap();
        b.edit(0..0, "c", 0, 1);
        b.save().unwrap();
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "cba\n");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unicode_case_folding_keeps_offsets() {
        let b = Buffer::from_text("ÄBC äbc\nİx");
        assert_eq!(b.find_all("äb", false, 10), vec![0..2, 4..6]);
        assert_eq!(b.find_in_lines("x", false, 1..2, 10), vec![9..10]);
    }
}
