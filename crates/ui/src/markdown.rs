//! Markdown → GPUI elements for chat messages.
//!
//! Block structure (paragraphs, headings, lists, quotes, code, tables, rules)
//! becomes nested divs; inline styling becomes text runs so a paragraph is
//! still one wrapped text element. Links are clickable.

use crate::icon::{Icon, icon_sized};
use std::{ops::Range, rc::Rc};

/// Called with the byte offset of a task marker's `[` when it's clicked.
pub type TaskToggle = Rc<dyn Fn(usize, &mut gpui::Window, &mut App)>;
/// Called with a clicked link's target: a URL, or a file path that may end
/// in `:line`, `:line:col` or `#Lline`.
pub type LinkHandler = Rc<dyn Fn(&str, &mut gpui::Window, &mut App)>;
/// Called with a code block's language and text to preview it (HTML,
/// SVG, mermaid).
pub type PreviewHandler = Rc<dyn Fn(&str, &str, &mut gpui::Window, &mut App)>;
/// Called with a shell code block's command to run it in a terminal.
pub type RunHandler = Rc<dyn Fn(&str, &mut gpui::Window, &mut App)>;

/// Makes rendered text mouse-selectable: paragraphs register in `reg`
/// under `(item, block, n)`.
#[derive(Clone)]
pub struct Select {
    pub reg: crate::selection::Shared,
    pub item: usize,
    pub block: usize,
}

/// What clicks in rendered markdown do, and where relative paths start.
#[derive(Clone, Default)]
pub struct Hooks {
    /// Links and images; without it links open in the browser.
    pub on_link: Option<LinkHandler>,
    /// Adds a Preview button to previewable code blocks.
    pub on_preview: Option<PreviewHandler>,
    /// Base for relative image paths.
    pub base_dir: Option<std::path::PathBuf>,
    /// Adds a Run button to shell code blocks.
    pub on_run: Option<RunHandler>,
    /// Text selection; `None` leaves text unselectable.
    pub select: Option<Select>,
}

/// Code block languages that hold shell commands.
pub fn runnable(lang: &str) -> bool {
    matches!(
        lang.to_ascii_lowercase().as_str(),
        "sh" | "bash"
            | "zsh"
            | "fish"
            | "shell"
            | "console"
            | "terminal"
            | "shellsession"
            | "ps1"
            | "powershell"
            | "pwsh"
            | "cmd"
            | "bat"
            | "nu"
    )
}

/// The command to type for a shell code block: in transcripts (lines
/// starting `$ `) only the prompted lines, without the prompt.
pub fn command_text(code: &str) -> String {
    let prompted: Vec<&str> = code
        .lines()
        .filter_map(|l| {
            let l = l.trim_start();
            l.strip_prefix("$ ").or_else(|| (l == "$").then_some(""))
        })
        .collect();
    let cmd = if prompted.is_empty() {
        code.to_string()
    } else {
        prompted.join("\n")
    };
    cmd.trim_matches('\n').to_string()
}

/// Background of selected text.
pub fn selection_color(t: &Theme) -> Hsla {
    gpui::Rgba {
        a: 0.35,
        ..t.accent
    }
    .into()
}

/// Code block languages [`Hooks::on_preview`] can show.
pub fn previewable(lang: &str) -> bool {
    matches!(
        lang.to_ascii_lowercase().as_str(),
        "html" | "htm" | "svg" | "mermaid"
    )
}

/// Undo `%XX` escapes in a link target.
pub fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && b[i + 1].is_ascii_hexdigit()
            && b[i + 2].is_ascii_hexdigit()
            && let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16)
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Where an image link points: a web URL, or a file resolved against
/// `base`. `None` for sources we don't load (data: URIs and the like).
pub fn image_source(src: &str, base: Option<&std::path::Path>) -> Option<gpui::ImageSource> {
    let src = src.trim();
    if src.starts_with("https://") || src.starts_with("http://") {
        return Some(src.to_string().into());
    }
    let local = match src.strip_prefix("file://") {
        Some(p) => percent_decode(p),
        None if src.contains(':')
            && !src.starts_with('/')
            && !src.get(1..2).is_some_and(|c| c == ":") =>
        {
            return None;
        }
        None => percent_decode(src),
    };
    let path = std::path::Path::new(&local);
    let path = if let Some(rest) = local.strip_prefix("~/") {
        std::env::home_dir()?.join(rest)
    } else if path.is_absolute() {
        path.to_path_buf()
    } else {
        base?.join(local.strip_prefix("./").unwrap_or(&local))
    };
    Some(path.into())
}

use gpui::{
    AnyElement, App, Div, Font, FontStyle, FontWeight, Hsla, InteractiveText, IntoElement,
    ParentElement, Rgba, SharedString, StrikethroughStyle, Styled, StyledText, TextRun,
    UnderlineStyle, div, font, prelude::*, px, relative,
};
use pulldown_cmark::{
    CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd, TextMergeWithOffset,
};
use sai_theme::{FONT_MONO, MONO_CELL_EM, MONO_LINE_EM, Theme, mono_has};

#[derive(Clone, Copy, Default)]
struct Inline {
    bold: bool,
    italic: bool,
    strike: bool,
    code: bool,
    link: bool,
}

/// One paragraph-like run of text being built.
#[derive(Default)]
struct Para {
    text: String,
    styles: Vec<(Range<usize>, Inline)>,
    links: Vec<(Range<usize>, String)>,
}

impl Para {
    fn push(&mut self, s: &str, style: Inline) {
        let start = self.text.len();
        self.text.push_str(s);
        self.styles.push((start..self.text.len(), style));
    }

    fn is_empty(&self) -> bool {
        self.text.trim().is_empty()
    }

    fn push_link(&mut self, s: &str, style: Inline, target: String) {
        let start = self.text.len();
        self.push(
            s,
            Inline {
                link: true,
                ..style
            },
        );
        self.links.push((start..self.text.len(), target));
    }
}

/// The value of attribute `name` in an HTML tag's attribute text.
fn html_attr(attrs: &str, name: &str) -> Option<String> {
    let lower = attrs.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find(name) {
        let at = from + i;
        from = at + name.len();
        let before_ok = at == 0 || lower.as_bytes()[at - 1].is_ascii_whitespace();
        let rest = attrs[from..].trim_start();
        if !before_ok || !rest.starts_with('=') {
            continue;
        }
        let rest = rest[1..].trim_start();
        let value = match rest.chars().next()? {
            q @ ('"' | '\'') => rest[1..].split(q).next()?,
            _ => rest.split(|c: char| c.is_whitespace() || c == '>').next()?,
        };
        return Some(value.replace("&amp;", "&"));
    }
    None
}

/// The first `http://` or `https://` URL in `s`, without trailing
/// punctuation (a closing bracket stays if the URL opened one).
pub fn find_url(s: &str) -> Option<Range<usize>> {
    let start = [s.find("https://"), s.find("http://")]
        .into_iter()
        .flatten()
        .min()?;
    let tail = &s[start..];
    let mut end = tail
        .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '`' | '\''))
        .unwrap_or(tail.len());
    loop {
        let url = &tail[..end];
        let Some(last) = url.chars().last() else {
            break;
        };
        let unbalanced = |open: char, close: char| {
            last == close && url.matches(open).count() < url.matches(close).count()
        };
        if matches!(last, '.' | ',' | ';' | ':' | '!' | '?' | '*' | '_')
            || unbalanced('(', ')')
            || unbalanced('[', ']')
            || unbalanced('{', '}')
        {
            end -= last.len_utf8();
        } else {
            break;
        }
    }
    let scheme = if tail.starts_with("https://") { 8 } else { 7 };
    (end > scheme).then(|| start..start + end)
}

/// Extensions that make a bare `name.ext` code span a file link.
const FILE_EXTS: &[&str] = &[
    "rs", "toml", "md", "mdx", "json", "jsonc", "ts", "tsx", "js", "jsx", "mjs", "cjs", "py", "go",
    "c", "h", "cc", "cpp", "hpp", "java", "kt", "swift", "rb", "sh", "bash", "zsh", "fish", "yml",
    "yaml", "lock", "txt", "html", "css", "scss", "sql", "nix", "zig", "lua", "vue", "svelte",
    "cs", "ex", "exs", "dart", "php", "cfg", "ini", "conf", "xml", "gradle", "env", "log", "csv",
    "svg", "ps1", "desktop", "service", "plist",
];

/// Whether a code span reads as a file path: `src/a.rs`, `Cargo.toml:12`,
/// `./x/y.ts#L3`. Directories and `name.method` calls don't count.
pub fn is_path_like(s: &str) -> bool {
    let (path, _) = split_line_suffix(s);
    if path.is_empty()
        || path.len() > 300
        || path.starts_with('-')
        || !path.chars().all(|c| {
            c.is_alphanumeric() || matches!(c, '/' | '\\' | '.' | '_' | '-' | '~' | '@' | '+')
        })
    {
        return false;
    }
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    if ext.is_empty()
        || !ext.chars().any(|c| c.is_ascii_alphabetic())
        || !ext.chars().all(|c| c.is_ascii_alphanumeric())
    {
        return false;
    }
    let ext = ext.to_ascii_lowercase();
    if path.contains(['/', '\\']) {
        !stem.is_empty() || name.len() > 1
    } else {
        !stem.is_empty() && FILE_EXTS.contains(&ext.as_str())
    }
}

/// The first file path written in running text, e.g. `src/a.rs:12` in "see
/// src/a.rs:12." Stricter than [`is_path_like`]: a known extension, and a
/// folder or a line number, so plain words and `v1.2` stay text.
pub fn find_path(s: &str) -> Option<Range<usize>> {
    let mut at = 0;
    for word in s.split_inclusive(char::is_whitespace) {
        let start = at;
        at += word.len();
        let open = |c: char| matches!(c, '(' | '[' | '{' | '"' | '\'' | '<' | ',' | '=');
        let close = |c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    ')' | ']' | '}' | '"' | '\'' | '>' | ',' | '.' | ';' | ':' | '!' | '?'
                )
        };
        let from = word.len() - word.trim_start_matches(open).len();
        let w = word.trim_start_matches(open).trim_end_matches(close);
        let (path, line) = split_line_suffix(w);
        let known = path
            .rsplit_once('.')
            .is_some_and(|(_, e)| FILE_EXTS.contains(&e.to_ascii_lowercase().as_str()));
        if known && (line.is_some() || path.contains(['/', '\\'])) && is_path_like(w) {
            return Some(start + from..start + from + w.len());
        }
    }
    None
}

/// Split `path:12`, `path:12-20`, `path:12:4` or `path#L12` into the path and its line.
pub fn split_line_suffix(s: &str) -> (&str, Option<u64>) {
    if let Some((p, frag)) = s.rsplit_once("#L") {
        let n: String = frag.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(n) = n.parse() {
            return (p, Some(n));
        }
    }
    // A range counts as its first line.
    if let Some((p, range)) = s.rsplit_once(':')
        && let Some((a, b)) = range.split_once(['-', '\u{2013}'])
        && let (Ok(a), Ok(_)) = (a.parse(), b.parse::<u64>())
    {
        return (p, Some(a));
    }
    let mut parts = s.rsplitn(3, ':');
    let last = parts.next().unwrap_or("");
    let mid = parts.next();
    let first = parts.next();
    match (first, mid) {
        (Some(p), Some(line)) if line.parse::<u64>().is_ok() && last.parse::<u64>().is_ok() => {
            (p, line.parse().ok())
        }
        (_, Some(_)) if last.parse::<u64>().is_ok() => {
            let p = &s[..s.len() - last.len() - 1];
            (p, last.parse().ok())
        }
        _ => (s, None),
    }
}

enum Frame {
    Root,
    Quote,
    List {
        next: Option<u64>,
    },
    /// `true` for task-list items (the checkbox replaces the bullet).
    Item(bool),
    Heading(HeadingLevel),
    Table,
    TableRow {
        header: bool,
    },
    TableCell,
}

/// The font for one inline run. Everything is Lilex; code spans stand out by
/// colour and background, headings and `**strong**` by its bundled Bold.
fn inline_font(s: Inline, heading: bool) -> Font {
    let mut f = font(FONT_MONO);
    if s.bold || heading {
        f = f.bold();
    }
    if s.italic {
        f.style = FontStyle::Italic;
    }
    f
}

/// Heading sizes stay close to the body so replies stay dense; the section
/// spine and Bold carry the structure.
fn heading_size(base: f32, heading: Option<HeadingLevel>) -> f32 {
    match heading {
        Some(HeadingLevel::H1 | HeadingLevel::H2) => base + 1.,
        _ => base,
    }
}

struct Builder<'a> {
    t: &'a Theme,
    base_size: f32,
    /// Stack of (frame, children) — children collect into the parent on close.
    stack: Vec<(Frame, Vec<AnyElement>)>,
    para: Para,
    inline: Inline,
    link_url: Option<String>,
    code: Option<(String, String)>,
    id_counter: usize,
    id_prefix: SharedString,
    on_task: Option<TaskToggle>,
    hooks: Hooks,
    /// Image being read: (source, alt text so far).
    image: Option<(String, String)>,
    /// Task marker waiting for its paragraph: (checked, source byte offset).
    pending_task: Option<(bool, usize)>,
    /// Paragraphs registered for selection so far.
    seq: usize,
}

impl<'a> Builder<'a> {
    fn children(&mut self) -> &mut Vec<AnyElement> {
        &mut self.stack.last_mut().unwrap().1
    }

    /// The next selection key and the selected bytes of a `len`-byte
    /// paragraph there.
    fn next_key(&mut self, len: usize) -> Option<(crate::selection::Key, Option<Range<usize>>)> {
        let sel = self.hooks.select.as_ref()?;
        let key = (sel.item, sel.block, self.seq);
        self.seq += 1;
        let range = sel.reg.borrow().range_for(key, len);
        Some((key, range))
    }

    /// Register a laid-out paragraph and wrap it to record where it's drawn.
    fn track(
        &self,
        key: Option<crate::selection::Key>,
        text: SharedString,
        layout: Option<gpui::TextLayout>,
        joiner: &'static str,
        el: AnyElement,
    ) -> AnyElement {
        match (key, self.hooks.select.as_ref()) {
            (Some(key), Some(sel)) => {
                sel.reg
                    .borrow_mut()
                    .register(key, text, layout.clone(), joiner);
                if layout.is_some() {
                    crate::selection::track(&sel.reg, key, el)
                } else {
                    el
                }
            }
            _ => el,
        }
    }

    fn flush_para(&mut self) {
        if self.para.is_empty() {
            self.para = Para::default();
            return;
        }
        let para = std::mem::take(&mut self.para);
        let heading = self.stack.iter().rev().find_map(|(f, _)| match f {
            Frame::Heading(l) => Some(*l),
            _ => None,
        });
        let t = self.t;
        let fg: Hsla = t.fg.into();
        let runs: Vec<TextRun> = para
            .styles
            .iter()
            .filter(|(r, _)| !r.is_empty())
            .map(|(r, s)| TextRun {
                len: r.len(),
                font: inline_font(*s, heading.is_some()),
                color: if s.link {
                    t.accent.into()
                } else if s.code {
                    t.yellow.into()
                } else {
                    fg
                },
                background_color: s.code.then(|| t.highlight.into()),
                underline: s.link.then(|| UnderlineStyle {
                    color: Some(t.accent.into()),
                    thickness: px(1.),
                    wavy: false,
                }),
                strikethrough: s.strike.then(|| StrikethroughStyle {
                    color: Some(fg),
                    thickness: px(1.),
                }),
            })
            .collect();
        let text: SharedString = para.text.into();
        let sel = self.next_key(text.len());
        let runs = crate::selection::highlight_runs(
            runs,
            sel.as_ref().and_then(|(_, r)| r.clone()),
            selection_color(t),
        );
        let styled = StyledText::new(text.clone()).with_runs(runs);
        let layout = styled.layout().clone();
        let joiner = if self
            .stack
            .iter()
            .any(|(f, _)| matches!(f, Frame::Item(_) | Frame::TableCell))
        {
            "\n"
        } else {
            "\n\n"
        };
        let size = heading_size(self.base_size, heading);
        let el: AnyElement = if para.links.is_empty() {
            styled.into_any_element()
        } else {
            self.id_counter += 1;
            let ranges: Vec<Range<usize>> = para.links.iter().map(|(r, _)| r.clone()).collect();
            let urls: Vec<String> = para.links.into_iter().map(|(_, u)| u).collect();
            InteractiveText::new(
                SharedString::from(format!("{}-link-{}", self.id_prefix, self.id_counter)),
                styled,
            )
            .on_click(ranges, {
                let on_link = self.hooks.on_link.clone();
                move |ix, window, cx: &mut App| match &on_link {
                    Some(f) => f(&urls[ix], window, cx),
                    None => cx.open_url(&urls[ix]),
                }
            })
            .into_any_element()
        };
        let el = self.track(sel.map(|(k, _)| k), text, Some(layout), joiner, el);
        let wrapped = div()
            .text_size(px(size))
            .line_height(px((size * 1.5).round()))
            .when(heading.is_some(), |d| d.mt(px(4.)))
            .child(el);
        let el = match self.pending_task.take() {
            Some((done, offset)) => {
                self.id_counter += 1;
                let box_size = size * 0.95;
                let cb = self.on_task.clone();
                div()
                    .flex()
                    .gap(px(8.))
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "{}-task-{}",
                                self.id_prefix, self.id_counter
                            )))
                            .flex_none()
                            .mt(px(((size * 1.5).round() - box_size) / 2.))
                            .size(px(box_size))
                            .flex()
                            .items_center()
                            .justify_center()
                            .border_1()
                            .border_color(if done { t.accent } else { t.line_strong })
                            .when(done, |d| d.bg(t.accent))
                            .text_size(px(size * 0.7))
                            .text_color(t.accent_ink)
                            .when(done, |d| d.child(icon_sized(Icon::Check, size * 0.8)))
                            .when_some(cb, |d, cb| {
                                d.cursor_pointer()
                                    .on_click(move |_, window, cx| cb(offset, window, cx))
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .when(done, |d| d.text_color(t.muted))
                            .child(wrapped),
                    )
                    .into_any_element()
            }
            None => wrapped.into_any_element(),
        };
        self.children().push(el);
    }

    fn push_frame(&mut self, f: Frame) {
        self.flush_para();
        self.stack.push((f, Vec::new()));
    }

    fn pop_frame(&mut self) {
        self.flush_para();
        let (frame, children) = self.stack.pop().unwrap();
        let t = self.t;
        let el: Div = match frame {
            Frame::Root => unreachable!(),
            Frame::Heading(_) => div().flex().flex_col().children(children),
            Frame::Quote => div()
                .pl(px(12.))
                .border_l_2()
                .border_color(t.line_strong)
                .text_color(t.muted)
                .flex()
                .flex_col()
                .gap(px(6.))
                .children(children),
            Frame::List { .. } => div().flex().flex_col().gap(px(3.)).children(children),
            Frame::Item(true) => div().flex().flex_col().gap(px(3.)).children(children),
            Frame::Item(false) => {
                let marker = match self.stack.last_mut() {
                    Some((Frame::List { next: Some(n) }, _)) => {
                        let m = format!("{n}.");
                        *n += 1;
                        m
                    }
                    _ => "•".to_string(),
                };
                div()
                    .flex()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_none()
                            .min_w(px(14.))
                            .text_color(t.faint)
                            .line_height(px((self.base_size * 1.5).round()))
                            .child(marker),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .children(children),
                    )
            }
            Frame::Table => div()
                .flex()
                .flex_col()
                .border_1()
                .border_color(t.line)
                .font_family(FONT_MONO)
                .children(children),
            Frame::TableRow { header } => div()
                .flex()
                .border_b_1()
                .border_color(t.line)
                .when(header, |d| d.bg(t.raised))
                .children(children),
            Frame::TableCell => div()
                .flex_1()
                .min_w(px(0.))
                .px(px(8.))
                .py(px(3.))
                .border_r_1()
                .border_color(t.line)
                .children(children),
        };
        self.children().push(el.into_any_element());
    }

    /// Raw HTML in a message. Common formatting tags render natively
    /// (`<br>`, `<b>`, `<i>`, `<code>`, `<kbd>`, `<a>`, `<img>`,
    /// `<details>`…); anything else shows as code, as before.
    fn html(&mut self, s: &str) {
        let mut rest = s;
        while !rest.is_empty() {
            let Some(open) = rest.find('<') else {
                self.html_text(rest);
                break;
            };
            self.html_text(&rest[..open]);
            let Some(close) = rest[open..].find('>') else {
                self.html_text(&rest[open..]);
                break;
            };
            let tag = &rest[open..open + close + 1];
            if !self.html_tag(tag) {
                let style = Inline {
                    code: true,
                    ..self.inline
                };
                self.para.push(tag, style);
            }
            rest = &rest[open + close + 1..];
        }
    }

    fn html_text(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        let text = s
            .replace("&nbsp;", "\u{a0}")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&#39;", "'")
            .replace("&amp;", "&");
        let style = self.inline;
        self.para.push(&text, style);
    }

    /// Apply one tag; `false` if it isn't one we render.
    fn html_tag(&mut self, tag: &str) -> bool {
        let inner = tag.trim_start_matches('<').trim_end_matches('>').trim();
        if inner.starts_with("!--") {
            return true;
        }
        let closing = inner.starts_with('/');
        let inner = inner.trim_start_matches('/').trim_end_matches('/').trim();
        let name_end = inner
            .find(|c: char| c.is_whitespace())
            .unwrap_or(inner.len());
        let name = inner[..name_end].to_ascii_lowercase();
        let attrs = &inner[name_end..];
        let on = !closing;
        match name.as_str() {
            "br" => {
                let style = self.inline;
                self.para.push("\n", style);
            }
            "b" | "strong" => self.inline.bold = on,
            "i" | "em" => self.inline.italic = on,
            "s" | "del" | "strike" => self.inline.strike = on,
            "code" | "kbd" | "samp" | "tt" => self.inline.code = on,
            "a" if on => {
                let Some(href) = html_attr(attrs, "href") else {
                    return true;
                };
                self.inline.link = true;
                self.para
                    .links
                    .push((self.para.text.len()..self.para.text.len(), href));
            }
            "a" => {
                if self.inline.link {
                    self.inline.link = false;
                    let end = self.para.text.len();
                    if let Some((r, _)) = self.para.links.last_mut() {
                        r.end = end;
                    }
                }
            }
            "img" if on => {
                if let Some(src) = html_attr(attrs, "src") {
                    let alt = html_attr(attrs, "alt").unwrap_or_default();
                    self.flush_para();
                    self.image_block(&src, &alt);
                }
            }
            "p" | "div" | "details" | "summary" | "picture" | "source" | "center" => {
                self.flush_para();
            }
            "img" | "u" | "ins" | "mark" | "small" | "sup" | "sub" | "span" | "font" => {}
            _ => return false,
        }
        true
    }

    /// An image on its own row, scaled down to fit; click to open it.
    fn image_block(&mut self, src: &str, alt: &str) {
        self.id_counter += 1;
        let id = SharedString::from(format!("{}-img-{}", self.id_prefix, self.id_counter));
        let label = if alt.trim().is_empty() {
            src.to_string()
        } else {
            alt.trim().to_string()
        };
        let fallback = {
            let t = *self.t;
            let label = label.clone();
            move || {
                div()
                    .px(px(8.))
                    .py(px(4.))
                    .border_1()
                    .border_color(t.line)
                    .text_color(t.faint)
                    .child(format!("image: {label}"))
                    .into_any_element()
            }
        };
        let body: AnyElement = match image_source(src, self.hooks.base_dir.as_deref()) {
            Some(source) => gpui::img(source)
                .max_w_full()
                .max_h(px(self.base_size * 30.))
                .with_fallback(fallback)
                .into_any_element(),
            None => fallback(),
        };
        let on_link = self.hooks.on_link.clone();
        let target = src.to_string();
        let el = div()
            .id(id)
            .flex()
            .when(on_link.is_some(), |d| d.cursor_pointer())
            .child(body)
            .on_click(move |_, window, cx| {
                if let Some(f) = &on_link {
                    f(&target, window, cx);
                }
            });
        self.children().push(el.into_any_element());
    }

    fn code_block(&mut self, lang: String, code: String) {
        let t = self.t;
        self.id_counter += 1;
        let code = code.strip_suffix('\n').unwrap_or(&code).to_string();
        // Whole-pixel cells keep columns lined up where text runs meet
        // drawn box lines and fallback glyphs.
        let size = (self.base_size * MONO_CELL_EM).round().max(1.) / MONO_CELL_EM;
        let preview = self.hooks.on_preview.clone().filter(|_| previewable(&lang));
        let run = self.hooks.on_run.clone().filter(|_| runnable(&lang));
        let (prefix, n) = (self.id_prefix.clone(), self.id_counter);
        let id = |what: &str| SharedString::from(format!("{prefix}-{what}-{n}"));
        let group = id("cb");
        let button = |id: SharedString, text: &'static str, color: Rgba| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap(px(3.))
                .px(px(6.))
                .cursor_pointer()
                .text_color(color)
                .hover(|d| d.bg(t.raised))
                .child(text)
        };
        let copy = || {
            let code = code.clone();
            button(id("copy"), "COPY", t.muted).on_click(move |_, _, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(code.clone()))
            })
        };
        let sel_color = selection_color(t);
        let mut lines = Vec::new();
        for (i, l) in code.lines().enumerate() {
            let sel = self.next_key(l.len());
            let (row, layout) = code_line(
                l,
                size,
                t.fg,
                sel.as_ref().and_then(|(_, r)| r.clone()),
                sel_color,
            );
            let joiner = if i == 0 { "\n\n" } else { "\n" };
            lines.push(self.track(
                sel.map(|(k, _)| k),
                l.to_string().into(),
                layout,
                joiner,
                row.into_any_element(),
            ));
        }
        let header = !lang.is_empty() || run.is_some();
        let el = div()
            .group(group.clone())
            .relative()
            .flex()
            .flex_col()
            .border_1()
            .border_color(t.line)
            .bg(t.bg)
            .when(header, |d| {
                d.child(
                    div()
                        .pl(px(10.))
                        .pr(px(4.))
                        .h(px(self.base_size + 8.))
                        .flex()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(t.line)
                        .text_size(px(self.base_size - 1.))
                        .text_color(t.faint)
                        .child(lang.to_uppercase())
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(2.))
                                .when_some(run, |d, f| {
                                    let cmd = command_text(&code);
                                    d.child(
                                        button(id("run"), "RUN", t.accent)
                                            .child(icon_sized(Icon::Play, self.base_size - 2.))
                                            .on_click(move |_, window, cx| f(&cmd, window, cx)),
                                    )
                                })
                                .when_some(preview, |d, f| {
                                    let (lang, code) = (lang.clone(), code.clone());
                                    d.child(
                                        button(id("preview"), "PREVIEW", t.accent)
                                            .child(icon_sized(Icon::External, self.base_size - 2.))
                                            .on_click(move |_, window, cx| {
                                                f(&lang, &code, window, cx)
                                            }),
                                    )
                                })
                                .child(copy()),
                        ),
                )
            })
            .child(
                div()
                    .id(id("code"))
                    .overflow_x_scroll()
                    .px(px(10.))
                    .py(px(8.))
                    .font_family(FONT_MONO)
                    .text_size(px(size))
                    .line_height(px(size * MONO_LINE_EM))
                    .text_color(t.fg)
                    .child(div().whitespace_nowrap().flex().flex_col().children(lines)),
            )
            .when(!header, |d| {
                d.child(
                    div()
                        .absolute()
                        .top(px(4.))
                        .right(px(4.))
                        .bg(t.bg)
                        .border_1()
                        .border_color(t.line)
                        .text_size(px(self.base_size - 1.))
                        .opacity(0.)
                        .group_hover(group.clone(), |s| s.opacity(1.))
                        .child(copy()),
                )
            });
        self.children().push(el.into_any_element());
    }
}

/// One line of a code block, and its layout when the line is one text
/// element (selectable). Characters the mono font lacks come from
/// fallback fonts with their own widths, which breaks box drawings and
/// tables, so each sits in a box one cell wide (two for wide characters).
/// Light box-drawing characters are drawn as 1px lines, like a terminal
/// does: the font's thin strokes join badly and pick up colour fringes.
fn code_line(
    line: &str,
    size: f32,
    fg: Rgba,
    sel: Option<Range<usize>>,
    sel_color: Hsla,
) -> (Div, Option<gpui::TextLayout>) {
    let row = div().flex().flex_row();
    if line.chars().all(|c| mono_has(c) && box_arms(c).is_none()) {
        let text = if line.is_empty() { " " } else { line };
        let styled = StyledText::new(text.to_string()).with_highlights(sel.map(|r| {
            (
                r,
                gpui::HighlightStyle {
                    background_color: Some(sel_color),
                    ..Default::default()
                },
            )
        }));
        let layout = styled.layout().clone();
        return (row.child(styled), Some(layout));
    }
    let cell = size * MONO_CELL_EM;
    let mut row = row;
    let mut run = String::new();
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        let arms = box_arms(ch);
        if arms.is_none() && mono_has(ch) {
            run.push(ch);
            continue;
        }
        if !run.is_empty() {
            row = row.child(std::mem::take(&mut run));
        }
        if let Some(arms) = arms {
            // A run of horizontal lines is one element.
            let mut n = 1;
            if ch == '─' {
                while chars.peek() == Some(&'─') {
                    chars.next();
                    n += 1;
                }
            }
            row = row.child(box_cell(arms, cell * n as f32, size * MONO_LINE_EM, fg));
            continue;
        }
        let cells = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if cells == 0 {
            // Joiners and combining marks: nothing to place.
            continue;
        }
        row = row.child(
            div()
                .flex_none()
                .w(px(cell * cells as f32))
                .flex()
                .justify_center()
                .overflow_hidden()
                .child(ch.to_string()),
        );
    }
    if !run.is_empty() {
        row = row.child(run);
    }
    (row, None)
}

/// Which way a light box-drawing character's lines go: up, down, left, right.
fn box_arms(ch: char) -> Option<[bool; 4]> {
    let (u, d, l, r) = match ch {
        '─' => (0, 0, 1, 1),
        '│' => (1, 1, 0, 0),
        '┌' | '╭' => (0, 1, 0, 1),
        '┐' | '╮' => (0, 1, 1, 0),
        '└' | '╰' => (1, 0, 0, 1),
        '┘' | '╯' => (1, 0, 1, 0),
        '├' => (1, 1, 0, 1),
        '┤' => (1, 1, 1, 0),
        '┬' => (0, 1, 1, 1),
        '┴' => (1, 0, 1, 1),
        '┼' => (1, 1, 1, 1),
        '╴' => (0, 0, 1, 0),
        '╵' => (1, 0, 0, 0),
        '╶' => (0, 0, 0, 1),
        '╷' => (0, 1, 0, 0),
        _ => return None,
    };
    Some([u == 1, d == 1, l == 1, r == 1])
}

fn box_cell([up, down, left, right]: [bool; 4], w: f32, h: f32, fg: Rgba) -> Div {
    let horizontal = left && right && !up && !down;
    // Centre of the cell, whole pixels so the lines stay sharp.
    let cx = if horizontal { 0. } else { (w / 2.).floor() };
    let line = || div().absolute().bg(fg);
    div()
        .flex_none()
        .relative()
        .w(px(w))
        .h(px(h))
        .when(horizontal, |d| {
            d.child(line().left_0().right_0().top(relative(0.5)).h(px(1.)))
        })
        .when(!horizontal && left, |d| {
            d.child(line().left_0().w(px(cx + 1.)).top(relative(0.5)).h(px(1.)))
        })
        .when(!horizontal && right, |d| {
            d.child(line().left(px(cx)).right_0().top(relative(0.5)).h(px(1.)))
        })
        .when(up, |d| {
            d.child(line().left(px(cx)).w(px(1.)).top_0().bottom(relative(0.5)))
        })
        .when(down, |d| {
            d.child(line().left(px(cx)).w(px(1.)).top(relative(0.5)).bottom_0())
        })
}

/// One commentable unit of a message: a top-level block, or one item of a
/// top-level list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    pub range: Range<usize>,
    /// Part of a list (consecutive items sit closer together).
    pub list_item: bool,
}

/// Split `text` into [`Block`]s. Each block's source renders on its own
/// with [`render`] (an ordered item keeps its number).
pub fn blocks(text: &str) -> Vec<Block> {
    let opts = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut in_list = false;
    let trim = |r: Range<usize>| {
        let slice = &text[r.clone()];
        let end = r.start + slice.trim_end().len();
        r.start..end
    };
    for (ev, range) in Parser::new_ext(text, opts).into_offset_iter() {
        match ev {
            Event::Start(tag) => {
                if depth == 0 {
                    if matches!(tag, Tag::List(_)) {
                        in_list = true;
                    } else {
                        out.push(Block {
                            range: trim(range),
                            list_item: false,
                        });
                    }
                } else if depth == 1 && in_list && matches!(tag, Tag::Item) {
                    out.push(Block {
                        range: trim(range),
                        list_item: true,
                    });
                }
                depth += 1;
            }
            Event::End(_) => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    in_list = false;
                }
            }
            Event::Rule if depth == 0 => out.push(Block {
                range: trim(range),
                list_item: false,
            }),
            _ => {}
        }
    }
    out.retain(|b| !text[b.range.clone()].trim().is_empty());
    if out.is_empty() && !text.trim().is_empty() {
        out.push(Block {
            range: 0..text.len(),
            list_item: false,
        });
    }
    out
}

/// Where [`blocks_extend`] starts parsing again: the start of the block
/// before the last one. A line added to the end can join the last block
/// to the one before it: a table row after a lone `|` the parser had ended
/// the table on, or a setext underline after a paragraph.
pub fn extend_from(old: &[Block]) -> usize {
    old.len().checked_sub(2).map_or(0, |i| old[i].range.start)
}

/// [`blocks`] of `text`, which grew from a text whose blocks were `old`:
/// the blocks before [`extend_from`] are kept, and only the text from there
/// on is parsed again (a streaming reply appends to its last block, or
/// starts new ones after it). The caller makes sure the start of `text` up
/// to that point didn't change.
pub fn blocks_extend(text: &str, old: &[Block]) -> Vec<Block> {
    let from = extend_from(old);
    if old.is_empty() || from > text.len() {
        return blocks(text);
    }
    let keep = old.len().saturating_sub(2);
    let mut out = old[..keep].to_vec();
    out.extend(blocks(&text[from..]).into_iter().map(|b| Block {
        range: b.range.start + from..b.range.end + from,
        list_item: b.list_item,
    }));
    out
}

/// Render `text` as markdown. `id_prefix` must be unique among siblings
/// (it scopes element ids for scroll state and link hit-testing).
pub fn render(text: &str, id_prefix: impl Into<SharedString>, base_size: f32, t: &Theme) -> Div {
    render_with(text, id_prefix, base_size, t, None, Hooks::default())
}

/// Like [`render`], with clicks going to `hooks`.
pub fn render_linked(
    text: &str,
    id_prefix: impl Into<SharedString>,
    base_size: f32,
    t: &Theme,
    hooks: Hooks,
) -> Div {
    render_with(text, id_prefix, base_size, t, None, hooks)
}

/// Like [`render`], with clickable task-list checkboxes.
pub fn render_interactive(
    text: &str,
    id_prefix: impl Into<SharedString>,
    base_size: f32,
    t: &Theme,
    on_task: Option<TaskToggle>,
) -> Div {
    render_with(text, id_prefix, base_size, t, on_task, Hooks::default())
}

fn render_with(
    text: &str,
    id_prefix: impl Into<SharedString>,
    base_size: f32,
    t: &Theme,
    on_task: Option<TaskToggle>,
    hooks: Hooks,
) -> Div {
    let mut b = Builder {
        t,
        base_size,
        stack: vec![(Frame::Root, Vec::new())],
        para: Para::default(),
        inline: Inline::default(),
        link_url: None,
        code: None,
        id_counter: 0,
        id_prefix: id_prefix.into(),
        on_task,
        hooks,
        image: None,
        pending_task: None,
        seq: 0,
    };
    let opts = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    // Text comes whole: the parser splits it at every `_` (as in file names).
    let events = TextMergeWithOffset::new(Parser::new_ext(text, opts).into_offset_iter());
    for (ev, range) in events {
        if let Some((_, code)) = b.code.as_mut() {
            match ev {
                Event::Text(s) => {
                    code.push_str(&s);
                    continue;
                }
                Event::End(TagEnd::CodeBlock) => {
                    let (lang, code) = b.code.take().unwrap();
                    b.code_block(lang, code);
                    continue;
                }
                _ => continue,
            }
        }
        if let Some((_, alt)) = b.image.as_mut() {
            match ev {
                Event::Text(s) | Event::Code(s) => alt.push_str(&s),
                Event::End(TagEnd::Image) => {
                    let (src, alt) = b.image.take().unwrap();
                    b.image_block(&src, &alt);
                }
                _ => {}
            }
            continue;
        }
        match ev {
            Event::Start(tag) => match tag {
                Tag::Image { dest_url, .. } => {
                    b.flush_para();
                    b.image = Some((dest_url.to_string(), String::new()));
                }
                Tag::Paragraph => b.flush_para(),
                Tag::Heading { level, .. } => b.push_frame(Frame::Heading(level)),
                Tag::BlockQuote(_) => b.push_frame(Frame::Quote),
                Tag::CodeBlock(kind) => {
                    b.flush_para();
                    let lang = match kind {
                        CodeBlockKind::Fenced(l) => {
                            l.split_whitespace().next().unwrap_or("").to_string()
                        }
                        CodeBlockKind::Indented => String::new(),
                    };
                    b.code = Some((lang, String::new()));
                }
                Tag::List(start) => b.push_frame(Frame::List { next: start }),
                Tag::Item => b.push_frame(Frame::Item(false)),
                Tag::Table(_) => b.push_frame(Frame::Table),
                Tag::TableHead => b.push_frame(Frame::TableRow { header: true }),
                Tag::TableRow => b.push_frame(Frame::TableRow { header: false }),
                Tag::TableCell => b.push_frame(Frame::TableCell),
                Tag::Emphasis => b.inline.italic = true,
                Tag::Strong => b.inline.bold = true,
                Tag::Strikethrough => b.inline.strike = true,
                Tag::Link { dest_url, .. } => {
                    b.inline.link = true;
                    b.link_url = Some(dest_url.to_string());
                    b.para
                        .links
                        .push((b.para.text.len()..b.para.text.len(), dest_url.to_string()));
                }
                _ => {}
            },
            Event::End(end) => match end {
                TagEnd::Paragraph => b.flush_para(),
                TagEnd::Heading(_)
                | TagEnd::BlockQuote(_)
                | TagEnd::List(_)
                | TagEnd::Item
                | TagEnd::Table
                | TagEnd::TableHead
                | TagEnd::TableRow
                | TagEnd::TableCell => b.pop_frame(),
                TagEnd::Emphasis => b.inline.italic = false,
                TagEnd::Strong => b.inline.bold = false,
                TagEnd::Strikethrough => b.inline.strike = false,
                TagEnd::Link => {
                    b.inline.link = false;
                    b.link_url = None;
                    let end = b.para.text.len();
                    if let Some((r, _)) = b.para.links.last_mut() {
                        r.end = end;
                    }
                }
                _ => {}
            },
            Event::Text(s) => {
                let style = b.inline;
                if style.link {
                    b.para.push(&s, style);
                } else {
                    // Bare URLs become links, and file paths too when
                    // something here opens them.
                    let paths = b.hooks.on_link.is_some();
                    let plain = |para: &mut Para, mut rest: &str| {
                        while let Some(r) = find_path(rest).filter(|_| paths) {
                            para.push(&rest[..r.start], style);
                            para.push_link(&rest[r.clone()], style, rest[r.clone()].to_string());
                            rest = &rest[r.end..];
                        }
                        para.push(rest, style);
                    };
                    let mut rest: &str = &s;
                    let mut urls = Vec::new();
                    while let Some(r) = find_url(rest) {
                        urls.push((&rest[..r.start], &rest[r.clone()]));
                        rest = &rest[r.end..];
                    }
                    for (before, url) in urls {
                        plain(&mut b.para, before);
                        b.para.push_link(url, style, url.to_string());
                    }
                    plain(&mut b.para, rest);
                }
            }
            Event::Code(s) => {
                let style = Inline {
                    code: true,
                    ..b.inline
                };
                // A code span that is a URL or a file path is a link.
                let whole = find_url(&s).filter(|r| r.start == 0 && r.end == s.len());
                if !style.link && (whole.is_some() || is_path_like(&s)) {
                    b.para.push_link(&s, style, s.to_string());
                } else {
                    b.para.push(&s, style);
                }
            }
            // Chat models mean their newlines; render soft breaks as breaks.
            Event::SoftBreak => {
                let style = b.inline;
                b.para.push("\n", style);
            }
            Event::HardBreak => {
                let style = b.inline;
                b.para.push("\n", style);
            }
            Event::TaskListMarker(done) => {
                b.pending_task = Some((done, range.start));
                if let Some((Frame::Item(task), _)) = b.stack.last_mut() {
                    *task = true;
                }
            }
            Event::Rule => {
                b.flush_para();
                let line = div().h(px(1.)).bg(t.line).my(px(4.));
                b.children().push(line.into_any_element());
            }
            Event::Html(s) | Event::InlineHtml(s) => b.html(&s),
            _ => {}
        }
    }
    // Unterminated code fence while streaming.
    if let Some((lang, code)) = b.code.take() {
        b.code_block(lang, code);
    }
    while b.stack.len() > 1 {
        b.pop_frame();
    }
    b.flush_para();
    let (_, children) = b.stack.pop().unwrap();
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .font_family(FONT_MONO)
        .text_size(px(base_size))
        .text_color(t.fg)
        .children(children)
        .font_weight(FontWeight::NORMAL)
}

#[cfg(test)]
mod block_tests {
    use super::*;

    #[test]
    fn prose_runs_are_lilex() {
        assert_eq!(inline_font(Inline::default(), false).family, FONT_MONO);
    }

    #[test]
    fn headings_are_compact_and_bold() {
        assert_eq!(heading_size(12., Some(HeadingLevel::H1)), 13.);
        assert_eq!(heading_size(12., Some(HeadingLevel::H2)), 13.);
        assert_eq!(heading_size(12., Some(HeadingLevel::H3)), 12.);
        assert_eq!(heading_size(12., None), 12.);
        assert_eq!(
            inline_font(Inline::default(), true).weight,
            FontWeight::BOLD
        );
    }

    #[test]
    fn root_is_lilex() {
        let t = Theme::dark();
        let mut d = render("hello", "md", 12., &t);
        assert_eq!(d.style().text.font_family.as_deref(), Some(FONT_MONO));
    }

    fn texts(src: &str) -> Vec<&str> {
        blocks(src).into_iter().map(|b| &src[b.range]).collect()
    }

    #[test]
    fn splits_paragraphs_lists_and_code() {
        let src = "Intro line\nstill intro\n\n- one\n- two\n  - nested\n\n```rs\nfn a() {}\n\nfn b() {}\n```\n\n# Head\n\n2. second\n3. third\n";
        assert_eq!(
            texts(src),
            vec![
                "Intro line\nstill intro",
                "- one",
                "- two\n  - nested",
                "```rs\nfn a() {}\n\nfn b() {}\n```",
                "# Head",
                "2. second",
                "3. third",
            ]
        );
        assert!(blocks(src)[1].list_item);
        assert!(!blocks(src)[0].list_item);
    }

    #[test]
    fn plain_text_is_one_block() {
        assert_eq!(texts("just words"), vec!["just words"]);
        assert!(blocks("   ").is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_in_text() {
        let s = "see https://example.com/a_(b). and (http://x.io/y)";
        let r = find_url(s).unwrap();
        assert_eq!(&s[r.clone()], "https://example.com/a_(b)");
        let rest = &s[r.end..];
        let r2 = find_url(rest).unwrap();
        assert_eq!(&rest[r2], "http://x.io/y");
        assert!(find_url("https:// nothing").is_none());
    }

    #[test]
    fn paths() {
        for p in [
            "src/main.rs",
            "crates/ui/src/markdown.rs:42",
            "Cargo.toml",
            "./a/b.ts#L3",
            "a.rs:1:5",
            "~/x/.bashrc.d/y.sh",
        ] {
            assert!(is_path_like(p), "{p}");
        }
        for p in [
            "t.fg",
            "v0.1.6",
            "self.base_size",
            "and/or",
            "foo()",
            "cargo build",
            "-j4",
            "std::fs",
        ] {
            assert!(!is_path_like(p), "{p}");
        }
    }

    #[test]
    fn line_suffix() {
        assert_eq!(split_line_suffix("a.rs:12"), ("a.rs", Some(12)));
        assert_eq!(split_line_suffix("a.rs:12:4"), ("a.rs", Some(12)));
        assert_eq!(split_line_suffix("a.rs#L7-L9"), ("a.rs", Some(7)));
        assert_eq!(split_line_suffix("a.rs"), ("a.rs", None));
        assert_eq!(split_line_suffix("a.rs:231-247"), ("a.rs", Some(231)));
        assert_eq!(split_line_suffix("a-b:x-y"), ("a-b:x-y", None));
    }

    #[test]
    fn paths_in_text() {
        let at = |s: &'static str| find_path(s).map(|r| &s[r]);
        assert_eq!(at("see src/my_file.rs:12."), Some("src/my_file.rs:12"));
        assert_eq!(at("(crates/a/b.toml), ok"), Some("crates/a/b.toml"));
        assert_eq!(at("fails at main.rs:3: oops"), Some("main.rs:3"));
        assert_eq!(at("/home/u/list.md is ready"), Some("/home/u/list.md"));
        for s in ["use main.rs", "and/or v1.2", "e.g. t.fg", "a/b", "it's 3:4"] {
            assert_eq!(find_path(s), None, "{s}");
        }
    }

    #[test]
    fn attrs() {
        let a = r#" src="a b.png" alt='hi there' width=40"#;
        assert_eq!(html_attr(a, "src").as_deref(), Some("a b.png"));
        assert_eq!(html_attr(a, "alt").as_deref(), Some("hi there"));
        assert_eq!(html_attr(a, "width").as_deref(), Some("40"));
        assert_eq!(html_attr(" data-src=x", "src"), None);
    }

    #[test]
    fn image_sources() {
        let base = std::path::Path::new("/p");
        assert!(image_source("data:image/png;base64,xx", Some(base)).is_none());
        assert!(image_source("https://x.io/a.png", None).is_some());
        assert!(image_source("a.png", Some(base)).is_some());
        assert!(image_source("a.png", None).is_none());
    }

    #[test]
    fn growing_blocks_match_a_full_parse() {
        let texts = [
            "Intro paragraph.\n\n- one\n- two\n\n```rust\nfn main() {}\n```\n\n## Done\n\nThe end.",
            "1. first\n2. second\n\n   more of second\n3. third\n\n---\n\nTitle\n=====\n\ntext",
            "> quote\n> more\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\nafter",
            "Points:\n\n| Pull | Pts |\n|---|---|\n| Common / Uncommon | 1 |\n| Rare, Holo Rare, Reverse Holo | 2–3 |\n| Poké Ball pattern | 5 |\n| Double Rare | 5–6 |\n\nDone.",
        ];
        // Every chunk size, so each text is cut at every point.
        for (text, step) in texts.iter().flat_map(|t| (1..=9).map(move |s| (*t, s))) {
            let mut old: Vec<Block> = Vec::new();
            let mut cut = 0;
            while cut < text.len() {
                cut = (cut + step).min(text.len());
                while !text.is_char_boundary(cut) {
                    cut += 1;
                }
                let part = &text[..cut];
                old = blocks_extend(part, &old);
                assert_eq!(old, blocks(part), "at {cut}: {part:?}");
            }
        }
    }
}
