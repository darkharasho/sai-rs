//! Gutter marks for lines changed since HEAD. The diff runs against the
//! buffer's live text (so unsaved edits show), off the main thread, a
//! moment after typing stops.

use std::{path::PathBuf, sync::Arc, time::Duration};

use gpui::Context;
use sai_git::LineMark;

use super::Editor;

/// Larger files skip marks; diffing them on every pause costs too much.
const MAX_CHARS: usize = 5_000_000;

impl Editor {
    /// Load the file's HEAD text, then schedule marks.
    pub(super) fn load_head(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.buffer.path().map(|p| p.to_path_buf()) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let head = cx
                .background_executor()
                .spawn(async move { sai_git::head_text(&path) })
                .await;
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
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            let Ok(Some((head, text, version))) = this.update(cx, |this, _| {
                // A rope clone shares its chunks; the copy to a string
                // happens off the UI thread.
                this.head
                    .clone()
                    .map(|h| (h, this.buffer.rope().clone(), this.buffer.version()))
            }) else {
                return;
            };
            let marks = cx
                .background_executor()
                .spawn(async move { sai_git::line_marks(&head, &text.to_string()) })
                .await;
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
        self.marks
            .get(i)
            .filter(|(r, _)| r.start <= line)
            .map(|(_, m)| *m)
    }

    /// Blame the cursor's line a moment after the cursor settles there.
    pub(super) fn schedule_blame(&mut self, cx: &mut Context<Self>) {
        if !self.blame_enabled() || self.head.is_none() || self.buffer.len_chars() > MAX_CHARS {
            return;
        }
        let line = self.buffer.char_to_line(self.cursor);
        let version = self.buffer.version();
        if self
            .blame
            .as_ref()
            .is_some_and(|(l, v, _)| *l == line && *v == version)
            || self.blame_for == Some((line, version))
        {
            return;
        }
        self.blame_for = Some((line, version));
        let Some(path) = self.buffer.path().map(|p| p.to_path_buf()) else {
            return;
        };
        self.blame_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(350))
                .await;
            let Ok(rope) = this.update(cx, |this, _| this.buffer.rope().clone()) else {
                return;
            };
            let r = cx
                .background_executor()
                .spawn(async move {
                    let text = rope.to_string();
                    let dir = path.parent()?.to_path_buf();
                    let root = sai_git::repo_root(&dir)?;
                    let real = std::fs::canonicalize(&path).unwrap_or(path.clone());
                    let real_root: PathBuf = std::fs::canonicalize(&root).unwrap_or(root.clone());
                    let rel = real
                        .strip_prefix(&real_root)
                        .ok()?
                        .to_string_lossy()
                        .replace('\\', "/");
                    sai_git::blame_line(&root, &rel, line + 1, &text).ok()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.blame = r.map(|b| (line, version, b));
                cx.notify();
            });
        }));
    }

    /// Text shown after the cursor line: "Author, 3 days ago · summary".
    pub(super) fn blame_text(&self, line: usize) -> Option<String> {
        let (l, v, b) = self.blame.as_ref()?;
        if *l != line || *v != self.buffer.version() || !self.blame_enabled() {
            return None;
        }
        if b.uncommitted {
            return Some("Not committed yet".into());
        }
        Some(format!("{}, {} · {}", b.author, ago(b.time), b.summary))
    }
}

fn ago(t: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(t);
    let s = (now - t).max(0);
    let plural = |n: i64, unit: &str| {
        if n == 1 {
            format!("1 {unit} ago")
        } else {
            format!("{n} {unit}s ago")
        }
    };
    match s {
        0..60 => "just now".into(),
        60..3600 => plural(s / 60, "minute"),
        3600..86400 => plural(s / 3600, "hour"),
        86400..2_592_000 => plural(s / 86400, "day"),
        2_592_000..31_536_000 => plural(s / 2_592_000, "month"),
        _ => plural(s / 31_536_000, "year"),
    }
}
