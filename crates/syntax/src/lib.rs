//! Syntax highlighting with tree-sitter.
//!
//! The tree is parsed once and then updated incrementally from the buffer's
//! [`EditInfo`]s. Highlights are queried only for the visible byte range, so
//! cost tracks the viewport, not the file. Files over [`MAX_PARSE_BYTES`]
//! aren't parsed at all.

use std::{ops::Range, path::Path};

use ropey::Rope;
use sai_buffer::EditInfo;
use streaming_iterator::StreamingIterator;
use tree_sitter::{InputEdit, Language, Node, Parser, Point, Query, QueryCursor, Tree};

pub const MAX_PARSE_BYTES: usize = 8 << 20;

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

/// Pick a language from a file name. Returns `None` for unknown types.
pub fn language_for(path: &Path) -> Option<LanguageConfig> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match (name.as_str(), ext.as_str()) {
        (_, "rs") => config(
            "Rust",
            tree_sitter_rust::LANGUAGE.into(),
            &[tree_sitter_rust::HIGHLIGHTS_QUERY],
        ),
        (_, "js" | "mjs" | "cjs") => config(
            "JavaScript",
            tree_sitter_javascript::LANGUAGE.into(),
            &[tree_sitter_javascript::HIGHLIGHT_QUERY],
        ),
        (_, "jsx") => config(
            "JavaScript",
            tree_sitter_javascript::LANGUAGE.into(),
            &[
                tree_sitter_javascript::JSX_HIGHLIGHT_QUERY,
                tree_sitter_javascript::HIGHLIGHT_QUERY,
            ],
        ),
        (_, "ts" | "mts" | "cts") => config(
            "TypeScript",
            tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            &[
                tree_sitter_javascript::HIGHLIGHT_QUERY,
                tree_sitter_typescript::HIGHLIGHTS_QUERY,
            ],
        ),
        (_, "tsx") => config(
            "TSX",
            tree_sitter_typescript::LANGUAGE_TSX.into(),
            &[
                tree_sitter_javascript::JSX_HIGHLIGHT_QUERY,
                tree_sitter_javascript::HIGHLIGHT_QUERY,
                tree_sitter_typescript::HIGHLIGHTS_QUERY,
            ],
        ),
        (_, "py" | "pyi") => config(
            "Python",
            tree_sitter_python::LANGUAGE.into(),
            &[tree_sitter_python::HIGHLIGHTS_QUERY],
        ),
        (_, "json" | "jsonc") => config(
            "JSON",
            tree_sitter_json::LANGUAGE.into(),
            &[tree_sitter_json::HIGHLIGHTS_QUERY],
        ),
        ("cargo.lock", _) | (_, "toml") => config(
            "TOML",
            tree_sitter_toml_ng::LANGUAGE.into(),
            &[tree_sitter_toml_ng::HIGHLIGHTS_QUERY],
        ),
        (_, "sh" | "bash" | "zsh") | (".bashrc" | ".zshrc" | ".profile", _) => config(
            "Shell",
            tree_sitter_bash::LANGUAGE.into(),
            &[tree_sitter_bash::HIGHLIGHT_QUERY],
        ),
        (_, "go") => config(
            "Go",
            tree_sitter_go::LANGUAGE.into(),
            &[tree_sitter_go::HIGHLIGHTS_QUERY],
        ),
        (_, "c" | "h") => config(
            "C",
            tree_sitter_c::LANGUAGE.into(),
            &[tree_sitter_c::HIGHLIGHT_QUERY],
        ),
        (_, "css" | "scss") => config(
            "CSS",
            tree_sitter_css::LANGUAGE.into(),
            &[tree_sitter_css::HIGHLIGHTS_QUERY],
        ),
        (_, "html" | "htm") => config(
            "HTML",
            tree_sitter_html::LANGUAGE.into(),
            &[tree_sitter_html::HIGHLIGHTS_QUERY],
        ),
        (_, "yml" | "yaml") => config(
            "YAML",
            tree_sitter_yaml::LANGUAGE.into(),
            &[tree_sitter_yaml::HIGHLIGHTS_QUERY],
        ),
        (_, "md" | "markdown") => config(
            "Markdown",
            tree_sitter_md::LANGUAGE.into(),
            &[tree_sitter_md::HIGHLIGHT_QUERY_BLOCK],
        ),
        _ => None,
    }
}

/// Display name for the status bar, falling back to the extension.
pub fn language_name(path: &Path) -> String {
    language_for(path)
        .map(|c| c.name.to_string())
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
    config: LanguageConfig,
    parser: Parser,
    tree: Option<Tree>,
    cursor: QueryCursor,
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
    pub fn new(config: LanguageConfig, rope: &Rope) -> Option<Self> {
        if rope.len_bytes() > MAX_PARSE_BYTES {
            return None;
        }
        let mut parser = Parser::new();
        parser.set_language(&config.language).ok()?;
        let mut cursor = QueryCursor::new();
        cursor.set_match_limit(256);
        let mut this = Self {
            config,
            parser,
            tree: None,
            cursor,
        };
        this.reparse(rope);
        Some(this)
    }

    pub fn name(&self) -> &'static str {
        self.config.name
    }

    /// Tell the tree about an edit. Call [`Syntax::reparse`] afterwards.
    pub fn edit(&mut self, e: &EditInfo) {
        if let Some(tree) = self.tree.as_mut() {
            tree.edit(&InputEdit {
                start_byte: e.start_byte,
                old_end_byte: e.old_end_byte,
                new_end_byte: e.new_end_byte,
                start_position: ts_point(e.start_point),
                old_end_position: ts_point(e.old_end_point),
                new_end_position: ts_point(e.new_end_point),
            });
        }
    }

    /// Incremental reparse, reading straight from the rope's chunks.
    pub fn reparse(&mut self, rope: &Rope) {
        if rope.len_bytes() > MAX_PARSE_BYTES {
            self.tree = None;
            return;
        }
        let mut read = |byte: usize, _: Point| -> &[u8] {
            if byte >= rope.len_bytes() {
                return &[];
            }
            let (chunk, chunk_start, _, _) = rope.chunk_at_byte(byte);
            &chunk.as_bytes()[byte - chunk_start..]
        };
        self.tree = self
            .parser
            .parse_with_options(&mut read, self.tree.as_ref(), None);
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
}
