//! Diff tab: one file's changes, unified or side by side.

use std::{
    path::{Path, PathBuf},
    rc::Rc,
};

use gpui::{
    Context, EventEmitter, MouseButton, SharedString, Task, UniformListScrollHandle, Window, div,
    prelude::*, px, uniform_list,
};
use sai_git::{DiffLine, Hunk, LineKind};
use sai_theme::{FONT_MONO, Theme, space};
use sai_ui::label;
use sai_ui::{Icon, icon};

use crate::app_settings::AppSettings;

enum Row {
    /// Hunk index and its `@@` line.
    Header(usize, SharedString),
    Unified(DiffLine),
    Split(Option<DiffLine>, Option<DiffLine>),
}

/// The diff changed what's staged.
pub enum DiffEvent {
    IndexChanged,
}

impl EventEmitter<DiffEvent> for DiffView {}

pub struct DiffView {
    root: PathBuf,
    pub path: PathBuf,
    staged: bool,
    untracked: bool,
    /// A chat's work against the commit it branched from (no staging).
    base: Option<String>,
    hunks: Vec<Hunk>,
    /// The diff's file header and each hunk's raw text, for staging hunks.
    patch: (String, Vec<String>),
    error: Option<String>,
    split: bool,
    scroll: UniformListScrollHandle,
    /// Rows for the current hunks and layout, built once per change.
    rows: Option<(bool, Rc<Vec<Row>>)>,
    /// (added, removed) line counts.
    counts: (usize, usize),
    /// The first load hasn't finished.
    loading: bool,
    /// A reload is running; the hunks on screen may be stale.
    reloading: bool,
    _load: Option<Task<()>>,
}

impl DiffView {
    pub fn new(
        root: PathBuf,
        path: PathBuf,
        staged: bool,
        untracked: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            staged,
            untracked,
            ..Self::new_unloaded(root, path)
        };
        this.reload(cx);
        this
    }

    /// The repo (or worktree) the diff runs in.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// A chat worktree's file against `base` (its merge base with main).
    pub fn against(root: PathBuf, path: PathBuf, base: String, cx: &mut Context<Self>) -> Self {
        let mut this = Self::new_unloaded(root, path);
        this.base = Some(base);
        this.reload(cx);
        this
    }

    fn new_unloaded(root: PathBuf, path: PathBuf) -> Self {
        Self {
            root,
            path,
            staged: false,
            untracked: false,
            base: None,
            hunks: Vec::new(),
            patch: (String::new(), Vec::new()),
            error: None,
            split: false,
            scroll: UniformListScrollHandle::new(),
            rows: None,
            counts: (0, 0),
            loading: true,
            reloading: false,
            _load: None,
        }
    }

    /// The base a chat diff compares against, if this is one.
    pub fn base(&self) -> Option<&str> {
        self.base.as_deref()
    }

    /// Compare against another base (a chat diff reopened later).
    pub fn set_base(&mut self, base: String, cx: &mut Context<Self>) {
        self.base = Some(base);
        self.reload(cx);
    }

    /// Run git diff in the background and show the result when it lands;
    /// the old diff stays up meanwhile.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let rel = self
            .path
            .strip_prefix(&self.root)
            .unwrap_or(&self.path)
            .to_string_lossy()
            .into_owned();
        let (root, base, staged, untracked) = (
            self.root.clone(),
            self.base.clone(),
            self.staged,
            self.untracked,
        );
        self.reloading = true;
        self._load = Some(cx.spawn(async move |this, cx| {
            let parsed = cx
                .background_executor()
                .spawn(async move {
                    let text = match &base {
                        Some(base) => sai_git::diff_against(&root, base, &rel),
                        None => sai_git::diff_text(&root, &rel, staged, untracked),
                    };
                    text.map(|t| (sai_git::parse_diff(&t), sai_git::split_patch(&t)))
                        .map_err(|e| e.to_string())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                this.reloading = false;
                match parsed {
                    Ok((hunks, patch)) => {
                        let count = |k| {
                            hunks
                                .iter()
                                .flat_map(|h| &h.lines)
                                .filter(|l| l.kind == k)
                                .count()
                        };
                        this.counts = (count(LineKind::Added), count(LineKind::Removed));
                        this.hunks = hunks;
                        this.patch = patch;
                        this.rows = None;
                        this.error = None;
                    }
                    Err(e) => this.error = Some(e),
                }
                cx.notify();
            });
        }));
    }

    pub fn title(&self) -> String {
        let name = self
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let side = if self.base.is_some() {
            " (chat)"
        } else if self.staged {
            " (staged)"
        } else {
            ""
        };
        format!("Δ {name}{side}")
    }

    /// Stage hunk `i` (or unstage it in a staged diff).
    fn apply_hunk(&mut self, i: usize, cx: &mut Context<Self>) {
        if self.reloading {
            return; // The hunk list is about to change.
        }
        let Some(hunk) = self.patch.1.get(i) else {
            return;
        };
        self.reloading = true;
        let patch = format!("{}{}", self.patch.0, hunk);
        let (root, reverse) = (self.root.clone(), self.staged);
        cx.spawn(async move |this, cx| {
            let r = cx
                .background_executor()
                .spawn(async move { sai_git::apply_to_index(&root, &patch, reverse) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Err(e) = r {
                    this.reloading = false;
                    this.error = Some(format!(
                        "Couldn't {} the hunk: {e}",
                        if reverse { "unstage" } else { "stage" }
                    ));
                } else {
                    this.reload(cx);
                }
                cx.emit(DiffEvent::IndexChanged);
                cx.notify();
            });
        })
        .detach();
    }

    /// The rows to draw, rebuilt only when the hunks or layout change.
    fn rows(&mut self) -> Rc<Vec<Row>> {
        if let Some((split, rows)) = &self.rows
            && *split == self.split
        {
            return rows.clone();
        }
        let rows = Rc::new(self.build_rows());
        self.rows = Some((self.split, rows.clone()));
        rows
    }

    fn build_rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        for (i, h) in self.hunks.iter().enumerate() {
            rows.push(Row::Header(i, h.header.clone().into()));
            if self.split {
                for (l, r) in sai_git::side_by_side(h) {
                    rows.push(Row::Split(l.cloned(), r.cloned()));
                }
            } else {
                rows.extend(h.lines.iter().cloned().map(Row::Unified));
            }
        }
        rows
    }
}

fn line_bg(t: &Theme, kind: LineKind) -> Option<gpui::Rgba> {
    match kind {
        LineKind::Added => Some(t.diff_add_bg),
        LineKind::Removed => Some(t.diff_del_bg),
        LineKind::Context => None,
    }
}

fn gutter(t: &Theme, n: Option<u32>) -> impl IntoElement {
    div()
        .flex_none()
        .w(px(44.))
        .pr(px(space::S))
        .flex()
        .justify_end()
        .text_color(t.faint)
        .child(n.map(|n| n.to_string()).unwrap_or_default())
}

fn half(t: &Theme, line: Option<&DiffLine>, old_side: bool) -> impl IntoElement {
    let bg = line.and_then(|l| line_bg(t, l.kind));
    let n = line.and_then(|l| if old_side { l.old_no } else { l.new_no });
    div()
        .flex_1()
        .min_w(px(0.))
        .h_full()
        .flex()
        .overflow_hidden()
        .when_some(bg, |d, bg| d.bg(bg))
        .when(line.is_none(), |d| d.bg(t.surface))
        .child(gutter(t, n))
        .child(
            div().whitespace_nowrap().text_color(t.fg).child(
                line.map(|l| l.text.replace('\t', "    "))
                    .unwrap_or_default(),
            ),
        )
}

impl Render for DiffView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Theme>();
        let ed = &AppSettings::get(cx).editor;
        let (size, row_h) = (ed.font_size, ed.line_height);
        let rows = self.rows();
        let count = rows.len();
        let (added, removed) = self.counts;
        let rel = self
            .path
            .strip_prefix(&self.root)
            .unwrap_or(&self.path)
            .to_string_lossy()
            .into_owned();
        let view = cx.entity().downgrade();
        // Untracked files stage whole, from the git panel; chat diffs span
        // commits, so there's nothing to stage.
        let hunk_action = (!self.untracked && self.base.is_none()).then_some(if self.staged {
            "Unstage hunk"
        } else {
            "Stage hunk"
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.bg)
            .font_family(FONT_MONO) // type: editor.*
            .text_size(px(size)) // type: editor.*
            .line_height(px(row_h))
            .child(
                div()
                    .flex_none()
                    .h(px(t.ty.row()))
                    .px(px(space::M))
                    .flex()
                    .items_center()
                    .gap(px(space::S))
                    .border_b_1()
                    .border_color(t.line)
                    .child(div().text_color(t.fg).child(rel))
                    .child(div().text_color(t.green).child(format!("+{added}")))
                    .child(div().text_color(t.red).child(format!("−{removed}")))
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("diff-mode")
                            .px(px(space::S))
                            .h(px(t.ty.row() - 4.))
                            .flex()
                            .items_center()
                            .border_1()
                            .border_color(t.line)
                            .cursor_pointer()
                            .hover(|d| d.bg(t.highlight))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.split = !this.split;
                                cx.notify();
                            }))
                            .child(label(
                                &t,
                                if self.split {
                                    "Unified"
                                } else {
                                    "Side by side"
                                },
                                t.muted,
                            )),
                    )
                    .child(
                        div()
                            .id("diff-reload")
                            .px(px(space::S))
                            .cursor_pointer()
                            .text_color(t.faint)
                            .hover(|d| d.text_color(t.fg))
                            .on_click(cx.listener(|this, _, _, cx| this.reload(cx)))
                            .child(icon(&t, Icon::Reload)),
                    ),
            )
            .children(
                self.error
                    .clone()
                    .map(|e| div().p(px(space::M)).text_color(t.red).child(e)),
            )
            .when(count == 0 && self.error.is_none(), |d| {
                d.child(
                    div()
                        .p(px(space::M))
                        .text_color(t.faint)
                        .child(if self.loading {
                            "Loading…"
                        } else {
                            "No changes."
                        }),
                )
            })
            .child(
                uniform_list(
                    "diff-rows",
                    count,
                    move |range: std::ops::Range<usize>, _, _| {
                        range
                            .map(|ix| match &rows[ix] {
                                Row::Header(i, h) => {
                                    let i = *i;
                                    let view = view.clone();
                                    div()
                                        .h(px(row_h))
                                        .w_full()
                                        .px(px(space::M))
                                        .flex()
                                        .items_center()
                                        .bg(t.surface)
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w(px(0.))
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_color(t.blue)
                                                .child(h.clone()),
                                        )
                                        .children(hunk_action.map(|text| {
                                            div()
                                                .id(("hunk", i))
                                                .px(px(space::S))
                                                .h(px(row_h - 4.))
                                                .flex()
                                                .items_center()
                                                .border_1()
                                                .border_color(t.line)
                                                .cursor_pointer()
                                                .hover(|d| d.bg(t.highlight))
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation()
                                                })
                                                .on_click(move |_, _, cx| {
                                                    let _ = view
                                                        .update(cx, |v, cx| v.apply_hunk(i, cx));
                                                })
                                                .child(label(&t, text, t.muted))
                                        }))
                                        .into_any_element()
                                }
                                Row::Unified(l) => {
                                    let sign = match l.kind {
                                        LineKind::Added => "+",
                                        LineKind::Removed => "-",
                                        LineKind::Context => " ",
                                    };
                                    div()
                                        .h(px(row_h))
                                        .w_full()
                                        .flex()
                                        .when_some(line_bg(&t, l.kind), |d, bg| d.bg(bg))
                                        .child(gutter(&t, l.old_no))
                                        .child(gutter(&t, l.new_no))
                                        .child(div().w(px(14.)).text_color(t.faint).child(sign))
                                        .child(
                                            div()
                                                .whitespace_nowrap()
                                                .text_color(t.fg)
                                                .child(l.text.replace('\t', "    ")),
                                        )
                                        .into_any_element()
                                }
                                Row::Split(l, r) => div()
                                    .h(px(row_h))
                                    .w_full()
                                    .flex()
                                    .child(half(&t, l.as_ref(), true))
                                    .child(div().w(px(1.)).h_full().bg(t.line))
                                    .child(half(&t, r.as_ref(), false))
                                    .into_any_element(),
                            })
                            .collect()
                    },
                )
                .track_scroll(&self.scroll)
                .flex_1(),
            )
    }
}
