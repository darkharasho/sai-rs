//! Syntax highlighting with tree-sitter.
//!
//! The tree is parsed once and then updated incrementally from the buffer's
//! [`EditInfo`]s. Highlights are queried only for the visible byte range, so
//! cost tracks the viewport, not the file. Files over [`MAX_PARSE_BYTES`]
//! aren't parsed at all.
//!
//! Parsing can run off the UI thread: [`Syntax::start_parse`] hands out a
//! [`ParseJob`] (a `Send` snapshot), and [`Syntax::finish_parse`] takes the
//! new tree back, replaying edits made in the meantime. Until then,
//! highlights come from the old tree, shifted by those edits.

use std::{
    collections::HashMap,
    ops::Range,
    path::Path,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

use ropey::Rope;
use sai_buffer::EditInfo;
use streaming_iterator::StreamingIterator;
use tree_sitter::{InputEdit, Language, Node, Parser, Point, Query, QueryCursor, Tree};

pub const MAX_PARSE_BYTES: usize = 8 << 20;

/// In-progress matches a highlight query may track at once. Too low and
/// big nested captures get dropped; see the `match_limit` test.
const MATCH_LIMIT: u32 = 256;

/// Theme-level highlight categories. Capture names map onto these.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Highlight {
    Keyword,
    String,
    Comment,
    Function,
    Type,
    Constant,
    Number,
    Property,
    Variable,
    Operator,
    Punctuation,
    Attribute,
    Tag,
    Heading,
    Emphasis,
    Link,
}

impl Highlight {
    /// Every category, in declaration order.
    pub const ALL: [Highlight; 16] = [
        Highlight::Keyword,
        Highlight::String,
        Highlight::Comment,
        Highlight::Function,
        Highlight::Type,
        Highlight::Constant,
        Highlight::Number,
        Highlight::Property,
        Highlight::Variable,
        Highlight::Operator,
        Highlight::Punctuation,
        Highlight::Attribute,
        Highlight::Tag,
        Highlight::Heading,
        Highlight::Emphasis,
        Highlight::Link,
    ];

    /// The name on the wire (link) and in the phone app: the variant in
    /// snake_case.
    pub fn name(self) -> &'static str {
        match self {
            Highlight::Keyword => "keyword",
            Highlight::String => "string",
            Highlight::Comment => "comment",
            Highlight::Function => "function",
            Highlight::Type => "type",
            Highlight::Constant => "constant",
            Highlight::Number => "number",
            Highlight::Property => "property",
            Highlight::Variable => "variable",
            Highlight::Operator => "operator",
            Highlight::Punctuation => "punctuation",
            Highlight::Attribute => "attribute",
            Highlight::Tag => "tag",
            Highlight::Heading => "heading",
            Highlight::Emphasis => "emphasis",
            Highlight::Link => "link",
        }
    }
}

fn category(capture: &str) -> Option<Highlight> {
    let head = capture.split('.').next().unwrap_or(capture);
    Some(match head {
        "keyword" | "conditional" | "repeat" | "include" | "exception" | "storageclass" => {
            Highlight::Keyword
        }
        "string" | "character" | "escape" => Highlight::String,
        "comment" => Highlight::Comment,
        "function" | "method" | "constructor" => Highlight::Function,
        "type" | "namespace" | "module" => Highlight::Type,
        "constant" | "boolean" => Highlight::Constant,
        "number" | "float" => Highlight::Number,
        "property" | "field" | "label" => Highlight::Property,
        "variable" if capture == "variable.builtin" => Highlight::Keyword,
        "variable" if capture == "variable.parameter" => Highlight::Variable,
        "operator" => Highlight::Operator,
        "punctuation" => Highlight::Punctuation,
        "attribute" | "annotation" | "decorator" => Highlight::Attribute,
        "tag" => Highlight::Tag,
        "text" if capture.starts_with("text.title") => Highlight::Heading,
        "text" if capture.starts_with("text.emphasis") || capture.starts_with("text.strong") => {
            Highlight::Emphasis
        }
        "text" if capture.starts_with("text.uri") || capture.starts_with("text.reference") => {
            Highlight::Link
        }
        "markup" if capture.starts_with("markup.heading") => Highlight::Heading,
        "markup" if capture.starts_with("markup.link") => Highlight::Link,
        "markup" => Highlight::Emphasis,
        "embedded" | "none" | "spell" => return None,
        _ => return None,
    })
}

pub struct LanguageConfig {
    pub name: &'static str,
    pub language: Language,
    pub query: Query,
    /// Capture index → category.
    categories: Vec<Option<Highlight>>,
}

fn config(name: &'static str, language: Language, queries: &[&str]) -> Option<LanguageConfig> {
    let source = queries.concat();
    // Combined queries can reference nodes a grammar lacks; fall back to the
    // grammar's own (last) query.
    let query = Query::new(&language, &source)
        .or_else(|_| Query::new(&language, queries.last().copied().unwrap_or("")))
        .ok()?;
    let categories = query.capture_names().iter().map(|n| category(n)).collect();
    Some(LanguageConfig {
        name,
        language,
        query,
        categories,
    })
}

/// The language key for a file name: (key, display name).
fn language_key(path: &Path) -> Option<(&'static str, &'static str)> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    Some(match (name.as_str(), ext.as_str()) {
        (_, "rs") => ("rust", "Rust"),
        (_, "js" | "mjs" | "cjs") => ("js", "JavaScript"),
        (_, "jsx") => ("jsx", "JavaScript"),
        (_, "ts" | "mts" | "cts") => ("ts", "TypeScript"),
        (_, "tsx") => ("tsx", "TSX"),
        (_, "py" | "pyi") => ("python", "Python"),
        (_, "json" | "jsonc") => ("json", "JSON"),
        ("cargo.lock", _) | (_, "toml") => ("toml", "TOML"),
        (_, "sh" | "bash" | "zsh") | (".bashrc" | ".zshrc" | ".profile", _) => ("shell", "Shell"),
        (_, "go") => ("go", "Go"),
        (_, "c" | "h") => ("c", "C"),
        (_, "css" | "scss") => ("css", "CSS"),
        (_, "html" | "htm") => ("html", "HTML"),
        (_, "yml" | "yaml") => ("yaml", "YAML"),
        (_, "md" | "markdown") => ("markdown", "Markdown"),
        _ => return None,
    })
}

/// Compile a language's grammar and queries (slow: done once per key).
fn build(key: &'static str, name: &'static str) -> Option<LanguageConfig> {
    match key {
        "rust" => config(
            name,
            tree_sitter_rust::LANGUAGE.into(),
            &[tree_sitter_rust::HIGHLIGHTS_QUERY],
        ),
        "js" => config(
            name,
            tree_sitter_javascript::LANGUAGE.into(),
            &[tree_sitter_javascript::HIGHLIGHT_QUERY],
        ),
        "jsx" => config(
            name,
            tree_sitter_javascript::LANGUAGE.into(),
            &[
                tree_sitter_javascript::JSX_HIGHLIGHT_QUERY,
                tree_sitter_javascript::HIGHLIGHT_QUERY,
            ],
        ),
        "ts" => config(
            name,
            tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            &[
                tree_sitter_javascript::HIGHLIGHT_QUERY,
                tree_sitter_typescript::HIGHLIGHTS_QUERY,
            ],
        ),
        "tsx" => config(
            name,
            tree_sitter_typescript::LANGUAGE_TSX.into(),
            &[
                tree_sitter_javascript::JSX_HIGHLIGHT_QUERY,
                tree_sitter_javascript::HIGHLIGHT_QUERY,
                tree_sitter_typescript::HIGHLIGHTS_QUERY,
            ],
        ),
        "python" => config(
            name,
            tree_sitter_python::LANGUAGE.into(),
            &[tree_sitter_python::HIGHLIGHTS_QUERY],
        ),
        "json" => config(
            name,
            tree_sitter_json::LANGUAGE.into(),
            &[tree_sitter_json::HIGHLIGHTS_QUERY],
        ),
        "toml" => config(
            name,
            tree_sitter_toml_ng::LANGUAGE.into(),
            &[tree_sitter_toml_ng::HIGHLIGHTS_QUERY],
        ),
        "shell" => config(
            name,
            tree_sitter_bash::LANGUAGE.into(),
            &[tree_sitter_bash::HIGHLIGHT_QUERY],
        ),
        "go" => config(
            name,
            tree_sitter_go::LANGUAGE.into(),
            &[tree_sitter_go::HIGHLIGHTS_QUERY],
        ),
        "c" => config(
            name,
            tree_sitter_c::LANGUAGE.into(),
            &[tree_sitter_c::HIGHLIGHT_QUERY],
        ),
        "css" => config(
            name,
            tree_sitter_css::LANGUAGE.into(),
            &[tree_sitter_css::HIGHLIGHTS_QUERY],
        ),
        "html" => config(
            name,
            tree_sitter_html::LANGUAGE.into(),
            &[tree_sitter_html::HIGHLIGHTS_QUERY],
        ),
        "yaml" => config(
            name,
            tree_sitter_yaml::LANGUAGE.into(),
            &[tree_sitter_yaml::HIGHLIGHTS_QUERY],
        ),
        "markdown" => config(
            name,
            tree_sitter_md::LANGUAGE.into(),
            &[tree_sitter_md::HIGHLIGHT_QUERY_BLOCK],
        ),
        _ => None,
    }
}

type ConfigCache = Mutex<HashMap<&'static str, Option<Arc<LanguageConfig>>>>;

/// Pick a language from a file name. Returns `None` for unknown types.
/// Compiled configs are cached, so only the first file of a language pays
/// for compiling its queries.
pub fn language_for(path: &Path) -> Option<Arc<LanguageConfig>> {
    static CACHE: OnceLock<ConfigCache> = OnceLock::new();
    let (key, name) = language_key(path)?;
    let cache = CACHE.get_or_init(Default::default);
    if let Some(hit) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(key) {
        return hit.clone();
    }
    // Compile outside the lock; a racing thread at worst compiles twice.
    let built = build(key, name).map(Arc::new);
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(key)
        .or_insert(built)
        .clone()
}

/// Display name for the status bar, falling back to the extension. Cheap:
/// nothing is compiled.
pub fn language_name(path: &Path) -> String {
    language_key(path)
        .map(|(_, name)| name.to_string())
        .unwrap_or_else(|| {
            path.extension()
                .and_then(|e| e.to_str())
                .map(str::to_uppercase)
                .unwrap_or_else(|| "Plain text".into())
        })
}

/// A highlighted span within one line, in char columns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub cols: Range<usize>,
    pub highlight: Highlight,
}

pub struct Syntax {
    config: Arc<LanguageConfig>,
    parser: Parser,
    tree: Option<Tree>,
    cursor: QueryCursor,
    /// Unique per `Syntax`, so a parse result can't land on another one.
    id: u64,
    /// The tree is behind the text.
    stale: bool,
    /// While a background parse runs: edits made since its snapshot.
    in_flight: Option<Vec<InputEdit>>,
}

/// A parse to run off the UI thread. See [`Syntax::start_parse`].
pub struct ParseJob {
    id: u64,
    language: Language,
    old: Option<Tree>,
    rope: Rope,
}

/// What a [`ParseJob`] produced, for [`Syntax::finish_parse`].
pub struct Parsed {
    id: u64,
    tree: Option<Tree>,
}

impl ParseJob {
    pub fn run(self) -> Parsed {
        let mut parser = Parser::new();
        let tree = parser
            .set_language(&self.language)
            .ok()
            .and_then(|_| parse_rope(&mut parser, &self.rope, self.old.as_ref()));
        Parsed { id: self.id, tree }
    }
}

fn parse_rope(parser: &mut Parser, rope: &Rope, old: Option<&Tree>) -> Option<Tree> {
    let mut read = |byte: usize, _: Point| -> &[u8] {
        if byte >= rope.len_bytes() {
            return &[];
        }
        let (chunk, chunk_start, _, _) = rope.chunk_at_byte(byte);
        &chunk.as_bytes()[byte - chunk_start..]
    };
    parser.parse_with_options(&mut read, old, None)
}

fn ts_point(p: sai_buffer::Point) -> Point {
    Point {
        row: p.row,
        column: p.column,
    }
}

impl Syntax {
    /// Parse `rope` with `config`. `None` if the file is too large or the
    /// grammar can't be loaded.
    pub fn new(config: Arc<LanguageConfig>, rope: &Rope) -> Option<Self> {
        let mut this = Self::new_unparsed(config, rope)?;
        this.reparse(rope);
        Some(this)
    }

    /// Like [`Syntax::new`] but without parsing yet: the tree comes from
    /// [`Syntax::reparse`] or a background [`ParseJob`].
    pub fn new_unparsed(config: Arc<LanguageConfig>, rope: &Rope) -> Option<Self> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        if rope.len_bytes() > MAX_PARSE_BYTES {
            return None;
        }
        let mut parser = Parser::new();
        parser.set_language(&config.language).ok()?;
        let mut cursor = QueryCursor::new();
        cursor.set_match_limit(MATCH_LIMIT);
        Some(Self {
            config,
            parser,
            tree: None,
            cursor,
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            stale: true,
            in_flight: None,
        })
    }

    /// The tree is behind the text (an edit since the last parse).
    pub fn is_stale(&self) -> bool {
        self.stale
    }

    /// A background parse is running.
    pub fn is_parsing(&self) -> bool {
        self.in_flight.is_some()
    }

    /// Snapshot the text for a background parse, if one is due and none
    /// is running. Hand the result to [`Syntax::finish_parse`].
    pub fn start_parse(&mut self, rope: &Rope) -> Option<ParseJob> {
        if !self.stale || self.in_flight.is_some() {
            return None;
        }
        self.stale = false;
        if rope.len_bytes() > MAX_PARSE_BYTES {
            self.tree = None;
            return None;
        }
        self.in_flight = Some(Vec::new());
        Some(ParseJob {
            id: self.id,
            language: self.config.language.clone(),
            old: self.tree.clone(),
            rope: rope.clone(),
        })
    }

    /// Take a background parse's tree, replaying edits made since its
    /// snapshot. Results meant for another `Syntax` are ignored.
    pub fn finish_parse(&mut self, parsed: Parsed) {
        if parsed.id != self.id {
            return;
        }
        let edits = self.in_flight.take().unwrap_or_default();
        if let Some(mut tree) = parsed.tree {
            for e in &edits {
                tree.edit(e);
            }
            self.tree = Some(tree);
        }
    }

    /// The last highlight query hit [`MATCH_LIMIT`] and may have dropped
    /// captures.
    pub fn exceeded_match_limit(&self) -> bool {
        self.cursor.did_exceed_match_limit()
    }

    pub fn name(&self) -> &'static str {
        self.config.name
    }

    /// Tell the tree about an edit. Call [`Syntax::reparse`] (or start a
    /// background parse) afterwards.
    pub fn edit(&mut self, e: &EditInfo) {
        if e.start_byte == e.old_end_byte && e.start_byte == e.new_end_byte {
            return; // Nothing changed.
        }
        let edit = InputEdit {
            start_byte: e.start_byte,
            old_end_byte: e.old_end_byte,
            new_end_byte: e.new_end_byte,
            start_position: ts_point(e.start_point),
            old_end_position: ts_point(e.old_end_point),
            new_end_position: ts_point(e.new_end_point),
        };
        if let Some(tree) = self.tree.as_mut() {
            tree.edit(&edit);
        }
        if let Some(log) = self.in_flight.as_mut() {
            log.push(edit);
        }
        self.stale = true;
    }

    /// Incremental reparse on this thread, reading straight from the
    /// rope's chunks. Don't mix with a running background parse.
    pub fn reparse(&mut self, rope: &Rope) {
        self.stale = false;
        if rope.len_bytes() > MAX_PARSE_BYTES {
            self.tree = None;
            return;
        }
        self.tree = parse_rope(&mut self.parser, rope, self.tree.as_ref());
    }

    /// Highlight spans for `lines` (each inner Vec is one line), sorted and
    /// non-overlapping (innermost capture wins).
    pub fn highlight_lines(&mut self, rope: &Rope, lines: Range<usize>) -> Vec<Vec<Span>> {
        let count = lines.end.saturating_sub(lines.start);
        let mut out = vec![Vec::new(); count];
        let Some(tree) = self.tree.as_ref() else {
            return out;
        };
        if count == 0 || lines.start >= rope.len_lines() {
            return out;
        }
        let end_line = lines.end.min(rope.len_lines());
        let start_byte = rope.line_to_byte(lines.start);
        let end_byte = rope.line_to_byte(end_line);
        self.cursor.set_byte_range(start_byte..end_byte);
        let provider = |node: Node| {
            let r = node.byte_range();
            let r = r.start.min(rope.len_bytes())..r.end.min(rope.len_bytes());
            rope.byte_slice(r).chunks().map(str::as_bytes)
        };
        let mut captures = self
            .cursor
            .captures(&self.config.query, tree.root_node(), provider);
        // (line, start col, end col, highlight, depth) — later, narrower wins.
        let mut raw: Vec<(usize, usize, usize, Highlight)> = Vec::new();
        while let Some((m, ix)) = captures.next() {
            let cap = m.captures()[*ix];
            let Some(Some(h)) = self.config.categories.get(cap.index as usize).copied() else {
                continue;
            };
            let r = cap.node.byte_range();
            let (s, e) = (r.start.max(start_byte), r.end.min(end_byte));
            if s >= e {
                continue;
            }
            let first = rope.byte_to_line(s);
            let last = rope.byte_to_line(e.saturating_sub(1).max(s));
            for line in first.max(lines.start)..=last.min(end_line - 1) {
                let line_start_byte = rope.line_to_byte(line);
                let line_start_char = rope.line_to_char(line);
                let ls = s.max(line_start_byte);
                let le = e.min(rope.line_to_byte(line + 1).min(rope.len_bytes()));
                if ls >= le {
                    continue;
                }
                let c0 = rope.byte_to_char(ls) - line_start_char;
                let c1 = rope.byte_to_char(le) - line_start_char;
                raw.push((line, c0, c1, h));
            }
        }
        // Paint into per-line cells so inner captures override outer ones.
        for (line, c0, c1, h) in raw {
            let spans = &mut out[line - lines.start];
            insert_span(
                spans,
                Span {
                    cols: c0..c1,
                    highlight: h,
                },
            );
        }
        out
    }
}

/// Insert `new`, overwriting whatever it overlaps (later captures are more
/// specific in tree-sitter's ordering).
fn insert_span(spans: &mut Vec<Span>, new: Span) {
    let mut result = Vec::with_capacity(spans.len() + 2);
    for s in spans.drain(..) {
        if s.cols.end <= new.cols.start || s.cols.start >= new.cols.end {
            result.push(s);
            continue;
        }
        if s.cols.start < new.cols.start {
            result.push(Span {
                cols: s.cols.start..new.cols.start,
                highlight: s.highlight,
            });
        }
        if s.cols.end > new.cols.end {
            result.push(Span {
                cols: new.cols.end..s.cols.end,
                highlight: s.highlight,
            });
        }
    }
    result.push(new);
    result.sort_by_key(|s| s.cols.start);
    *spans = result;
}

#[cfg(test)]
mod tests {
    use super::*;

    use sai_buffer::Buffer;

    #[test]
    fn highlight_names_are_snake_case_and_unique() {
        let names: Vec<_> = Highlight::ALL.iter().map(|h| h.name()).collect();
        assert_eq!(names.len(), 16);
        assert_eq!(Highlight::Keyword.name(), "keyword");
        assert_eq!(Highlight::Punctuation.name(), "punctuation");
        let mut sorted = names.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), names.len());
        for n in names {
            assert!(n.chars().all(|c| c.is_ascii_lowercase() || c == '_'), "{n}");
        }
    }

    #[test]
    fn all_languages_load() {
        for f in [
            "a.rs",
            "a.js",
            "a.jsx",
            "a.ts",
            "a.tsx",
            "a.py",
            "a.json",
            "Cargo.toml",
            "a.sh",
            "a.go",
            "a.c",
            "a.css",
            "a.html",
            "a.yaml",
            "README.md",
        ] {
            assert!(language_for(Path::new(f)).is_some(), "{f}");
        }
        assert!(language_for(Path::new("a.unknown")).is_none());
    }

    #[test]
    fn rust_keywords_and_strings() {
        let text = "fn main() {\n    let s = \"hi\";\n}\n";
        let rope = Rope::from_str(text);
        let mut syn = Syntax::new(language_for(Path::new("x.rs")).unwrap(), &rope).unwrap();
        let lines = syn.highlight_lines(&rope, 0..3);
        assert!(
            lines[0]
                .iter()
                .any(|s| s.cols == (0..2) && s.highlight == Highlight::Keyword),
            "{:?}",
            lines[0]
        );
        assert!(
            lines[1].iter().any(|s| s.highlight == Highlight::String),
            "{:?}",
            lines[1]
        );
    }

    #[test]
    fn incremental_edit_keeps_highlights_right() {
        let mut buf = Buffer::from_text("fn a() {}\n");
        let mut syn = Syntax::new(language_for(Path::new("x.rs")).unwrap(), buf.rope()).unwrap();
        let info = buf.edit(0..0, "// note\n", 0, 8);
        syn.edit(&info);
        syn.reparse(buf.rope());
        let lines = syn.highlight_lines(buf.rope(), 0..2);
        assert!(
            lines[0].iter().any(|s| s.highlight == Highlight::Comment),
            "{:?}",
            lines[0]
        );
        assert!(
            lines[1]
                .iter()
                .any(|s| s.cols == (0..2) && s.highlight == Highlight::Keyword),
            "{:?}",
            lines[1]
        );
    }

    #[test]
    fn spans_do_not_overlap() {
        let mut v = vec![Span {
            cols: 0..10,
            highlight: Highlight::String,
        }];
        insert_span(
            &mut v,
            Span {
                cols: 3..5,
                highlight: Highlight::Keyword,
            },
        );
        assert_eq!(v.len(), 3);
        assert_eq!(v[1].cols, 3..5);
    }

    #[test]
    fn background_parse_replays_edits_made_meanwhile() {
        let mut buf = Buffer::from_text("fn a() {}\n");
        let cfg = language_for(Path::new("x.rs")).unwrap();
        let mut syn = Syntax::new_unparsed(cfg, buf.rope()).unwrap();
        let job = syn.start_parse(buf.rope()).unwrap();
        assert!(syn.start_parse(buf.rope()).is_none(), "one at a time");
        // Typed while the parse runs.
        let info = buf.edit(0..0, "// x\n", 0, 5);
        syn.edit(&info);
        syn.finish_parse(job.run());
        assert!(syn.is_stale() && !syn.is_parsing());
        let job = syn.start_parse(buf.rope()).unwrap();
        syn.finish_parse(job.run());
        let lines = syn.highlight_lines(buf.rope(), 0..2);
        assert!(lines[0].iter().any(|s| s.highlight == Highlight::Comment));
        assert!(
            lines[1]
                .iter()
                .any(|s| s.cols == (0..2) && s.highlight == Highlight::Keyword),
            "{:?}",
            lines[1]
        );
    }

    #[test]
    fn match_limit_keeps_highlights_on_real_files() {
        for (name, text) in [
            ("a.rs", include_str!("../../app/src/editor_view.rs")),
            ("a.rs", include_str!("lib.rs")),
            ("a.md", include_str!("../../../docs/POLISH.md")),
        ] {
            let rope = Rope::from_str(text);
            let mut syn = Syntax::new(language_for(Path::new(name)).unwrap(), &rope).unwrap();
            let n = rope.len_lines();
            for start in (0..n).step_by(60) {
                syn.highlight_lines(&rope, start..(start + 60).min(n));
                assert!(!syn.exceeded_match_limit(), "{name} lines {start}..");
            }
        }
    }
}
