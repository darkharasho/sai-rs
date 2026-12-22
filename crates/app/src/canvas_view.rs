//! Canvas tabs: live Markdown pages in `<project>/.sai/canvas/<name>.md`
//! (same layout as sai, so canvases carry over). Agents write them through
//! the MCP bridge; the user ticks task boxes, which writes back to the file.

use std::{
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, SystemTime},
};

use gpui::{Context, EventEmitter, ScrollHandle, Task, Window, div, prelude::*, px};
use sai_theme::{Theme, space};
use sai_ui::markdown;

/// The user changed a canvas (agents hear about it with the next message).
pub enum CanvasEvent {
    TaskToggled {
        canvas: String,
        task: String,
        done: bool,
    },
}

impl EventEmitter<CanvasEvent> for CanvasView {}

pub struct CanvasView {
    path: PathBuf,
    content: String,
    mtime: Option<SystemTime>,
    scroll: ScrollHandle,
    _watch: Task<()>,
}

pub fn canvas_dir(root: &Path) -> PathBuf {
    root.join(".sai").join("canvas")
}

/// Canvas names become file names; keep them tame.
pub fn sanitize(name: &str) -> String {
    let s: String = name
        .trim()
        .trim_end_matches(".md")
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    if s.is_empty() { "canvas".into() } else { s }
}

/// A canvas's title: its first `# ` heading, else its file name.
pub fn title_of(content: &str, path: &Path) -> String {
    content
        .lines()
        .find_map(|l| l.strip_prefix("# "))
        .map(|t| t.trim().to_string())
        .unwrap_or_else(|| {
            path.file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

impl CanvasView {
    pub fn new(path: PathBuf, cx: &mut Context<Self>) -> Self {
        let content = std::fs::read_to_string(&path).unwrap_or_default();
        let watch_path = path.clone();
        let watch = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(700))
                    .await;
                let now = mtime(&watch_path);
                let alive = this.update(cx, |this, cx| {
                    if now != this.mtime {
                        this.reload(cx);
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        Self {
            mtime: mtime(&path),
            path,
            content,
            scroll: ScrollHandle::new(),
            _watch: watch,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn title(&self) -> String {
        title_of(&self.content, &self.path)
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.content = std::fs::read_to_string(&self.path).unwrap_or_default();
        self.mtime = mtime(&self.path);
        cx.notify();
    }

    /// Flip the task marker whose `[` is at `offset`.
    fn toggle_task(&mut self, offset: usize, cx: &mut Context<Self>) {
        let bytes = self.content.as_bytes();
        if bytes.get(offset) != Some(&b'[') || bytes.get(offset + 2) != Some(&b']') {
            return;
        }
        let new = match bytes[offset + 1] {
            b' ' => "x",
            b'x' | b'X' | b'!' => " ",
            _ => return,
        };
        self.content.replace_range(offset + 1..offset + 2, new);
        if sai_settings::write_atomic(&self.path, self.content.as_bytes()).is_ok() {
            self.mtime = mtime(&self.path);
        }
        // The task's text: the rest of its line after "[x]".
        let rest = &self.content[offset + 3..];
        let task = rest.lines().next().unwrap_or("").trim().to_string();
        cx.emit(CanvasEvent::TaskToggled {
            canvas: self.title(),
            task,
            done: new == "x",
        });
        cx.notify();
    }
}

impl Render for CanvasView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Theme>();
        let size = t.ty.sm();
        let entity = cx.entity().downgrade();
        let on_task: markdown::TaskToggle = Rc::new(move |offset, _, cx| {
            let _ = entity.update(cx, |this, cx| this.toggle_task(offset, cx));
        });
        div()
            .id("canvas-scroll")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .bg(t.bg)
            .child(div().max_w(px(860.)).px(px(28.)).py(px(space::XL)).child(
                markdown::render_interactive(&self.content, "canvas", size, &t, Some(on_task)),
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::sanitize;

    #[test]
    fn names_are_sanitized() {
        assert_eq!(sanitize("My plan.md"), "My-plan");
        assert_eq!(sanitize("../etc/passwd"), "---etc-passwd");
        assert_eq!(sanitize(""), "canvas");
    }
}
