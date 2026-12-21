//! Project search sidebar: query, options, streamed results, replace all.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, PromptLevel, SharedString, Task,
    Window, div, prelude::*, px, uniform_list,
};
use sai_search::{FileMatches, Query};
use sai_theme::{Theme, space};
use sai_ui::TypeExt;
use sai_ui::{InputEvent, TextInput, label};

pub enum SearchEvent {
    Open { path: PathBuf, line: u64 },
}

impl EventEmitter<SearchEvent> for SearchPanel {}

pub struct SearchPanel {
    /// Workspace folders searched, the project root first.
    roots: Vec<PathBuf>,
    query: Entity<TextInput>,
    replace: Entity<TextInput>,
    regex: bool,
    case_sensitive: bool,
    whole_word: bool,
    results: Vec<FileMatches>,
    total: usize,
    error: Option<SharedString>,
    running: bool,
    cancel: Arc<AtomicBool>,
    _search: Option<Task<()>>,
    _subs: Vec<gpui::Subscription>,
}

enum Row {
    File(usize),
    Line(usize, usize),
}

impl SearchPanel {
    pub fn new(root: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| TextInput::new("Search the project", cx));
        let replace = cx.new(|cx| TextInput::new("Replace with", cx));
        let subs = vec![
            cx.subscribe_in(&query, window, |this, _, ev, _, cx| match ev {
                InputEvent::Changed => this.schedule(cx, 250),
                InputEvent::Submit | InputEvent::SubmitAlt => this.schedule(cx, 0),
            }),
        ];
        Self {
            roots: vec![root],
            query,
            replace,
            regex: false,
            case_sensitive: false,
            whole_word: false,
            results: Vec::new(),
            total: 0,
            error: None,
            running: false,
            cancel: Arc::default(),
            _search: None,
            _subs: subs,
        }
    }

    /// The workspace's folders changed; search them all from now on.
    pub fn set_roots(&mut self, roots: Vec<PathBuf>, cx: &mut Context<Self>) {
        if roots != self.roots {
            self.roots = roots;
            self.schedule(cx, 0);
        }
    }

    fn q(&self, cx: &App) -> Query {
        Query {
            text: self.query.read(cx).text().to_string(),
            regex: self.regex,
            case_sensitive: self.case_sensitive,
            whole_word: self.whole_word,
        }
    }

    /// Debounced search; a newer query cancels the running one.
    fn schedule(&mut self, cx: &mut Context<Self>, delay_ms: u64) {
        self.cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = cancel.clone();
        let q = self.q(cx);
        let roots = self.roots.clone();
        self.results.clear();
        self.total = 0;
        self.error = None;
        self.running = !q.text.is_empty();
        cx.notify();
        if q.text.is_empty() {
            self._search = None;
            return;
        }
        self._search = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(delay_ms))
                .await;
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let (tx, rx) = async_channel::unbounded::<FileMatches>();
            let c2 = cancel.clone();
            let worker = cx.background_executor().spawn(async move {
                let mut total = 0;
                for root in &roots {
                    let tx = tx.clone();
                    total += sai_search::search(root, &q, c2.clone(), move |f| {
                        let _ = tx.send_blocking(f);
                    })?;
                }
                Ok::<usize, String>(total)
            });
            while let Ok(f) = rx.recv().await {
                let mut batch = vec![f];
                while let Ok(more) = rx.try_recv() {
                    batch.push(more);
                }
                let alive = this.update(cx, |this, cx| {
                    for f in batch {
                        this.total += f.matches.len();
                        this.results.push(f);
                    }
                    cx.notify();
                });
                if alive.is_err() || cancel.load(Ordering::Relaxed) {
                    return;
                }
            }
            let res = worker.await;
            let _ = this.update(cx, |this, cx| {
                this.running = false;
                if let Err(e) = res {
                    this.error = Some(e.into());
                }
                this.results.sort_by(|a, b| a.path.cmp(&b.path));
                cx.notify();
            });
        }));
    }

    fn toggle(&mut self, which: u8, cx: &mut Context<Self>) {
        match which {
            0 => self.case_sensitive = !self.case_sensitive,
            1 => self.whole_word = !self.whole_word,
            _ => self.regex = !self.regex,
        }
        self.schedule(cx, 0);
    }

    fn replace_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let q = self.q(cx);
        let with = self.replace.read(cx).text().to_string();
        let files: Vec<PathBuf> = self.results.iter().map(|f| f.path.clone()).collect();
        if q.text.is_empty() || files.is_empty() {
            return;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Replace {} matches in {} files?", self.total, files.len()),
            Some(
                "Closed files change on disk. Open files change in their editor, as one undo step.",
            ),
            &["Replace", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            // Files open in an editor change through its buffer (one undo
            // step, nothing written under unsaved edits); the rest on disk.
            let mut replaced = 0;
            let mut errors: Vec<String> = Vec::new();
            let mut closed = Vec::new();
            cx.update(|cx| {
                for f in files {
                    match crate::editor_view::open_editor_for(&f, cx) {
                        Some(ed) => match ed.update(cx, |e, cx| e.replace_matches(&q, &with, cx)) {
                            Ok(n) => replaced += n,
                            Err(e) => errors.push(format!("{}: {e}", f.display())),
                        },
                        None => closed.push(f),
                    }
                }
            });
            let (n, errs) = cx
                .background_executor()
                .spawn(async move {
                    let mut n = 0;
                    let mut errs = Vec::new();
                    for f in &closed {
                        match sai_search::replace_in_file(f, &q, &with) {
                            Ok(k) => n += k,
                            Err(e) => errs.push(format!("{}: {e}", f.display())),
                        }
                    }
                    (n, errs)
                })
                .await;
            replaced += n;
            errors.extend(errs);
            let _ = this.update(cx, |this, cx| {
                let mut msg = format!("Replaced {replaced} matches");
                if let Some(first) = errors.first() {
                    msg.push_str(&format!(
                        "; {} file{} failed ({first})",
                        errors.len(),
                        if errors.len() == 1 { "" } else { "s" }
                    ));
                }
                // Search again for what's left, then show the outcome
                // (scheduling clears the line).
                this.schedule(cx, 0);
                this.error = Some(msg.into());
            });
        })
        .detach();
    }

    fn flat_rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        for (fi, f) in self.results.iter().enumerate() {
            rows.push(Row::File(fi));
            rows.extend((0..f.matches.len()).map(|li| Row::Line(fi, li)));
        }
        rows
    }
}

impl Focusable for SearchPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.query.focus_handle(cx)
    }
}

/// `p` relative to its workspace folder; prefixed with the folder's name
/// when there are several.
fn rel(roots: &[PathBuf], p: &Path) -> String {
    let Some(root) = roots
        .iter()
        .filter(|r| p.starts_with(r))
        .max_by_key(|r| r.components().count())
    else {
        return p.to_string_lossy().into_owned();
    };
    let r = p.strip_prefix(root).unwrap_or(p);
    if roots.len() > 1 {
        Path::new(&crate::file_tree::folder_name(root)).join(r)
    } else {
        r.to_path_buf()
    }
    .to_string_lossy()
    .into_owned()
}

impl Render for SearchPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Theme>();
        let toggle =
            |id: &'static str, text: &'static str, on: bool, which: u8, cx: &mut Context<Self>| {
                div()
                    .id(id)
                    .px(px(space::XS))
                    .border_1()
                    .border_color(if on { t.accent } else { t.line })
                    .text_color(if on { t.accent } else { t.faint })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle(which, cx)))
                    .child(text)
            };
        let rows = self.flat_rows();
        let count = rows.len();
        let results = self.results.clone();
        let roots = self.roots.clone();
        let entity = cx.entity().downgrade();
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .p(px(space::S))
                    .flex()
                    .flex_col()
                    .gap(px(space::XS))
                    .border_b_1()
                    .border_color(t.line)
                    .child(
                        div()
                            .flex()
                            .gap(px(space::XS))
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .px(px(space::S))
                                    .py(px(space::XXS))
                                    .border_1()
                                    .border_color(t.line)
                                    .bg(t.bg)
                                    .text_color(t.fg)
                                    .child(self.query.clone()),
                            )
                            .child(toggle("case", "Aa", self.case_sensitive, 0, cx))
                            .child(toggle("word", "W", self.whole_word, 1, cx))
                            .child(toggle("regex", ".*", self.regex, 2, cx)),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(space::XS))
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .px(px(space::S))
                                    .py(px(space::XXS))
                                    .border_1()
                                    .border_color(t.line)
                                    .bg(t.bg)
                                    .text_color(t.fg)
                                    .child(self.replace.clone()),
                            )
                            .child(
                                div()
                                    .id("replace-all")
                                    .px(px(space::S))
                                    .border_1()
                                    .border_color(t.line)
                                    .cursor_pointer()
                                    .hover(|d| d.bg(t.highlight))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.replace_all(window, cx)
                                    }))
                                    .child(label(&t, "All", t.muted)),
                            ),
                    )
                    .child(div().caption(&t).text_color(t.faint).child(
                        match (&self.error, self.running) {
                            (Some(e), _) => e.to_string(),
                            (None, true) => format!("Searching… {} matches", self.total),
                            (None, false) if self.total > 0 => {
                                format!("{} matches in {} files", self.total, self.results.len())
                            }
                            _ => String::new(),
                        },
                    )),
            )
            .child(
                uniform_list(
                    "search-results",
                    count,
                    move |range: std::ops::Range<usize>, _, _| {
                        range
                            .map(|ix| match rows[ix] {
                                Row::File(fi) => {
                                    let (path, m) = (&results[fi].path, &results[fi].matches);
                                    div()
                                        .h(px(t.ty.row()))
                                        .items_center()
                                        .px(px(space::M))
                                        .flex()
                                        .gap(px(space::XS))
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .child(div().text_color(t.fg).child(rel(&roots, path)))
                                        .child(div().text_color(t.faint).child(m.len().to_string()))
                                        .into_any_element()
                                }
                                Row::Line(fi, li) => {
                                    let path = &results[fi].path;
                                    let hit = &results[fi].matches[li];
                                    let (line, text, ranges) = (&hit.line, &hit.text, &hit.ranges);
                                    let path = path.clone();
                                    let line_no = *line;
                                    let entity = entity.clone();
                                    // Highlight the first match within the preview.
                                    let trimmed = text.trim_start();
                                    let cut = text.len() - trimmed.len();
                                    let (a, b) = ranges
                                        .first()
                                        .map(|r| {
                                            (
                                                r.start.saturating_sub(cut).min(trimmed.len()),
                                                r.end.saturating_sub(cut).min(trimmed.len()),
                                            )
                                        })
                                        .unwrap_or((0, 0));
                                    let (a, b) = if trimmed.is_char_boundary(a)
                                        && trimmed.is_char_boundary(b)
                                    {
                                        (a, b)
                                    } else {
                                        (0, 0)
                                    };
                                    div()
                                        .id(("hit", ix))
                                        .h(px(t.ty.row()))
                                        .items_center()
                                        .pl(px(18.))
                                        .pr(px(space::S))
                                        .flex()
                                        .gap(px(space::S))
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .cursor_pointer()
                                        .hover(|d| d.bg(t.raised))
                                        .on_click(move |_, _, cx| {
                                            let _ = entity.update(cx, |_, cx| {
                                                cx.emit(SearchEvent::Open {
                                                    path: path.clone(),
                                                    line: line_no,
                                                })
                                            });
                                        })
                                        .child(div().text_color(t.faint).child(line.to_string()))
                                        .child(
                                            div()
                                                .flex()
                                                .child(
                                                    div()
                                                        .text_color(t.muted)
                                                        .child(trimmed[..a].to_string()),
                                                )
                                                .child(
                                                    div()
                                                        .text_color(t.accent)
                                                        .bg(t.highlight)
                                                        .child(trimmed[a..b].to_string()),
                                                )
                                                .child(
                                                    div()
                                                        .text_color(t.muted)
                                                        .child(trimmed[b..].to_string()),
                                                ),
                                        )
                                        .into_any_element()
                                }
                            })
                            .collect()
                    },
                )
                .flex_1(),
            )
    }
}
