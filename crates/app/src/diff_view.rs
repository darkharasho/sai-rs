//! Diff tab: one file's changes, unified or side by side.

use std::path::PathBuf;

use gpui::{Context, SharedString, UniformListScrollHandle, Window, div, prelude::*, px, uniform_list};
use sai_git::{DiffLine, Hunk, LineKind};
use sai_theme::{FONT_MONO, Theme};
use sai_ui::label;

use crate::app_settings::AppSettings;

enum Row {
    Header(SharedString),
    Unified(DiffLine),
    Split(Option<DiffLine>, Option<DiffLine>),
}

pub struct DiffView {
    root: PathBuf,
    pub path: PathBuf,
    staged: bool,
    untracked: bool,
    hunks: Vec<Hunk>,
    error: Option<String>,
    split: bool,
    scroll: UniformListScrollHandle,
}

impl DiffView {
    pub fn new(root: PathBuf, path: PathBuf, staged: bool, untracked: bool) -> Self {
        let mut this = Self {
            root,
            path,
            staged,
            untracked,
            hunks: Vec::new(),
            error: None,
            split: false,
            scroll: UniformListScrollHandle::new(),
        };
        this.reload();
        this
    }

    pub fn reload(&mut self) {
        let rel = self.path.strip_prefix(&self.root).unwrap_or(&self.path).to_string_lossy().into_owned();
        match sai_git::diff_text(&self.root, &rel, self.staged, self.untracked) {
            Ok(text) => {
                self.hunks = sai_git::parse_diff(&text);
                self.error = None;
            }
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    pub fn title(&self) -> String {
        let name = self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        format!("Δ {name}{}", if self.staged { " (staged)" } else { "" })
    }

    fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        for h in &self.hunks {
            rows.push(Row::Header(h.header.clone().into()));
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
        .pr(px(8.))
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
        .child(div().whitespace_nowrap().text_color(t.fg).child(line.map(|l| l.text.replace('\t', "    ")).unwrap_or_default()))
}

impl Render for DiffView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Theme>();
        let ed = &AppSettings::get(cx).editor;
        let (size, row_h) = (ed.font_size, ed.line_height);
        let rows = self.rows();
        let count = rows.len();
        let added: usize = self.hunks.iter().flat_map(|h| &h.lines).filter(|l| l.kind == LineKind::Added).count();
        let removed: usize = self.hunks.iter().flat_map(|h| &h.lines).filter(|l| l.kind == LineKind::Removed).count();
        let rel = self.path.strip_prefix(&self.root).unwrap_or(&self.path).to_string_lossy().into_owned();
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.bg)
            .font_family(FONT_MONO)
            .text_size(px(size))
            .line_height(px(row_h))
            .child(
                div()
                    .flex_none()
                    .h(px(28.))
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .border_b_1()
                    .border_color(t.line)
                    .child(div().text_color(t.fg).child(rel))
                    .child(div().text_color(t.green).child(format!("+{added}")))
                    .child(div().text_color(t.red).child(format!("−{removed}")))
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("diff-mode")
                            .px(px(8.))
                            .h(px(20.))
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
                            .child(label(if self.split { "Unified" } else { "Side by side" }, t.muted)),
                    )
                    .child(
                        div()
                            .id("diff-reload")
                            .px(px(6.))
                            .cursor_pointer()
                            .text_color(t.faint)
                            .hover(|d| d.text_color(t.fg))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.reload();
                                cx.notify();
                            }))
                            .child("↻"),
                    ),
            )
            .children(self.error.clone().map(|e| div().p(px(12.)).text_color(t.red).child(e)))
            .when(count == 0 && self.error.is_none(), |d| d.child(div().p(px(12.)).text_color(t.faint).child("No changes.")))
            .child(
                uniform_list("diff-rows", count, move |range: std::ops::Range<usize>, _, _| {
                    range
                        .map(|ix| match &rows[ix] {
                            Row::Header(h) => div()
                                .h(px(row_h))
                                .px(px(12.))
                                .bg(t.surface)
                                .text_color(t.blue)
                                .whitespace_nowrap()
                                .child(h.clone())
                                .into_any_element(),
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
                                    .child(div().whitespace_nowrap().text_color(t.fg).child(l.text.replace('\t', "    ")))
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
                })
                .track_scroll(&self.scroll)
                .flex_1(),
            )
    }
}
