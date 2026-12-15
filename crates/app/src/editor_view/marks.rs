//! Gutter marks for lines changed since HEAD. The diff runs against the
//! buffer's live text (so unsaved edits show), off the main thread, a
//! moment after typing stops.

use std::{sync::Arc, time::Duration};

use gpui::Context;
use sai_git::LineMark;

use super::Editor;

/// Larger files skip marks; diffing them on every pause costs too much.
const MAX_CHARS: usize = 5_000_000;

impl Editor {
    /// Load the file's HEAD text, then schedule marks.
    pub(super) fn load_head(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.buffer.path().map(|p| p.to_path_buf()) else { return };
        cx.spawn(async move |this, cx| {
            let head = cx.background_executor().spawn(async move { sai_git::head_text(&path) }).await;
            let _ = this.update(cx, |this, cx| {
                let head = head.map(Arc::<str>::from);
                if head.as_deref() != this.head.as_deref() {
                    this.head = head;
                    this.marks_version = u64::MAX; // Recompute against the new base.
                    if this.head.is_none() {
                        this.marks.clear();
                    }
                    this.schedule_marks(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Recompute marks if the text changed since the last diff.
    pub(super) fn schedule_marks(&mut self, cx: &mut Context<Self>) {
        if self.head.is_none()
            || self.marks_task.is_some()
            || self.buffer.version() == self.marks_version
            || self.buffer.len_chars() > MAX_CHARS
        {
            return;
        }
        self.marks_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(250)).await;
            let Ok(Some((head, text, version))) = this.update(cx, |this, _| {
                this.head.clone().map(|h| (h, this.buffer.rope().to_string(), this.buffer.version()))
            }) else {
                return;
            };
            let marks = cx.background_executor().spawn(async move { sai_git::line_marks(&head, &text) }).await;
            let _ = this.update(cx, |this, cx| {
                this.marks = marks;
                this.marks_version = version;
                this.marks_task = None;
                cx.notify();
                // Edits made while diffing get their own pass.
                this.schedule_marks(cx);
            });
        }));
    }

    pub(super) fn mark_for(&self, line: usize) -> Option<LineMark> {
        let i = self.marks.partition_point(|(r, _)| r.end <= line);
        self.marks.get(i).filter(|(r, _)| r.start <= line).map(|(_, m)| *m)
    }
}
