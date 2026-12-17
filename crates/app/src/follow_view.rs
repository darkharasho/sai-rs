//! Follow tab: a live, read-only view of what the active chat's agent is
//! doing. It jumps to each file the agent touches, sweeps through the lines
//! it reads, and plays edits in place (old text tinted, then the new text
//! typed in). Steps come from [`crate::follow`].

use std::{
    collections::{HashMap, VecDeque},
    ops::Range,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use gpui::{
    Context, Hsla, Rgba, SharedString, StyledText, Task, TextRun, UniformListScrollHandle, Window,
    div, font, point, prelude::*, px, uniform_list,
};
use sai_buffer::Buffer;
use sai_syntax::{Span, Syntax};
use sai_theme::{FONT_MONO, Theme};
use sai_ui::label;
use serde_json::Value;

use crate::{
    app_settings::AppSettings,
    editor_view::{Editor, expand_tabs},
    follow::{self, Action, Step},
};

/// Files bigger than this are skipped.
const MAX_BYTES: u64 = 4 << 20;
/// Not drawn for this long means the tab is hidden: a backlog would be stale.
const STALE: Duration = Duration::from_secs(1);
/// Where the line being read sits, as a share of the view's height.
const FOCUS_AT: f32 = 0.35;

/// A tool call reported by the active chat.
#[derive(Clone, Debug)]
pub enum ToolActivity {
    Start {
        id: String,
        name: String,
        input: Value,
        cwd: PathBuf,
    },
    End {
        id: String,
        is_error: bool,
    },
}

enum Kind {
    Read {
        lines: Range<usize>,
        dur: Duration,
        /// Changed lines (from a diff) rather than read ones.
        touched: bool,
    },
    Edit {
        /// Char offset of the edit, and the old text's length in chars.
        at: usize,
        old_chars: usize,
        new: Vec<char>,
        typed: usize,
        removed: bool,
        dur: Duration,
    },
    Write {
        total: usize,
        dur: Duration,
    },
}

struct Scene {
    path: PathBuf,
    /// `path` as shown in the header: from the project folder, else `~/…`.
    label: String,
    buffer: Buffer,
    syntax: Option<Syntax>,
    syntax_version: u64,
    kind: Kind,
    /// Playback time (runs faster with a backlog).
    elapsed: Duration,
}

fn line_count(text: &str) -> usize {
    text.lines().count().max(1)
}

impl Scene {
    fn build(step: Step, text: String, label: String) -> Self {
        let read = |text: String, lines: &follow::Lines, touched: bool| {
            let r = lines.resolve(line_count(&text));
            let kind = Kind::Read {
                dur: follow::read_duration(r.len()),
                lines: r,
                touched,
            };
            (text, kind)
        };
        let (text, kind) = match &step.action {
            Action::Read(lines) => read(text, lines, false),
            Action::Touched(lines) => read(text, lines, true),
            Action::Edit { old, new } => match follow::before_edit(&text, old, new) {
                Some((before, at_byte)) => {
                    let at = before[..at_byte].chars().count();
                    let new: Vec<char> = new.chars().collect();
                    let dur = follow::type_duration(new.len());
                    let kind = Kind::Edit {
                        at,
                        old_chars: old.chars().count(),
                        new,
                        typed: 0,
                        removed: false,
                        dur,
                    };
                    (before, kind)
                }
                // Can't place it (changed again since): show the file.
                None => read(text, &follow::Lines::All, true),
            },
            Action::Write => {
                let total = line_count(&text);
                let dur = follow::write_duration(total);
                (text, Kind::Write { total, dur })
            }
        };
        let buffer = Buffer::from_text(&text);
        let syntax =
            sai_syntax::language_for(&step.path).and_then(|c| Syntax::new(c, buffer.rope()));
        Self {
            path: step.path,
            label,
            syntax_version: buffer.version(),
            buffer,
            syntax,
            kind,
            elapsed: Duration::ZERO,
        }
    }

    fn total(&self) -> Duration {
        match &self.kind {
            Kind::Read { dur, .. } | Kind::Write { dur, .. } => *dur + follow::HOLD,
            Kind::Edit { dur, .. } => follow::EDIT_LEAD + *dur + follow::HOLD,
        }
    }

    fn done(&self) -> bool {
        self.elapsed >= self.total()
    }

    /// Move playback on by `dt` and apply what that changes to the text.
    fn advance(&mut self, dt: Duration) {
        self.elapsed = (self.elapsed + dt).min(self.total());
        if let Kind::Edit {
            at,
            old_chars,
            new,
            typed,
            removed,
            dur,
        } = &mut self.kind
        {
            if self.elapsed < follow::EDIT_LEAD {
                return;
            }
            if !*removed {
                let info = self.buffer.edit(*at..*at + *old_chars, "", *at, *at);
                if let Some(syn) = self.syntax.as_mut() {
                    syn.edit(&info);
                }
                *removed = true;
            }
            let p = ((self.elapsed - follow::EDIT_LEAD).as_secs_f32() / dur.as_secs_f32()).min(1.);
            let target = ((new.len() as f32 * p).ceil() as usize).min(new.len());
            if target > *typed {
                let chunk: String = new[*typed..target].iter().collect();
                let ix = *at + *typed;
                let end = ix + chunk.chars().count();
                let info = self.buffer.edit(ix..ix, &chunk, ix, end);
                if let Some(syn) = self.syntax.as_mut() {
                    syn.edit(&info);
                }
                *typed = target;
            }
        }
    }

    fn progress(&self, dur: Duration, lead: Duration) -> f32 {
        let t = self.elapsed.saturating_sub(lead).as_secs_f32();
        (t / dur.as_secs_f32().max(0.001)).min(1.)
    }

    /// The line the view keeps in sight.
    fn focus_line(&self) -> f32 {
        match &self.kind {
            Kind::Read { lines, dur, .. } => {
                let p = follow::ease_out(self.progress(*dur, Duration::ZERO));
                lines.start as f32 + (lines.len().saturating_sub(1)) as f32 * p
            }
            Kind::Edit { at, typed, .. } => self
                .buffer
                .char_to_line((*at + *typed).min(self.buffer.len_chars()))
                as f32,
            Kind::Write { total, dur } => {
                let p = self.progress(*dur, Duration::ZERO);
                (*total as f32 * p).max(1.) - 1.
            }
        }
    }

    /// Rows shown (a file being written is revealed line by line).
    fn rows(&self) -> usize {
        match &self.kind {
            Kind::Write { total, dur } => {
                let p = self.progress(*dur, Duration::ZERO);
                ((*total as f32 * p).ceil() as usize).clamp(1, *total)
            }
            _ => self.buffer.line_count(),
        }
    }

    /// The lines an edit covers right now: the old text before it goes,
    /// then what's been typed of the new.
    fn edit_lines(&self) -> Option<(Range<usize>, bool)> {
        let Kind::Edit {
            at,
            old_chars,
            typed,
            removed,
            ..
        } = &self.kind
        else {
            return None;
        };
        let len = if *removed { *typed } else { *old_chars };
        let end = (*at + len).min(self.buffer.len_chars());
        let a = self.buffer.char_to_line(*at);
        let b = self
            .buffer
            .char_to_line(end.saturating_sub(usize::from(len > 0)).max(*at));
        Some((a..b + 1, *removed))
    }

    fn caret(&self) -> Option<usize> {
        match &self.kind {
            Kind::Edit {
                at, typed, removed, ..
            } if *removed => Some(*at + *typed),
            _ => None,
        }
    }

    fn verb(&self) -> &'static str {
        match &self.kind {
            Kind::Read { touched: false, .. } => "Reading",
            Kind::Read { touched: true, .. } => "Changed",
            Kind::Edit { .. } => "Editing",
            Kind::Write { .. } => "Writing",
        }
    }

    fn detail(&self) -> String {
        match &self.kind {
            Kind::Read { lines, .. } if lines.len() >= self.buffer.line_count() => {
                format!("{} lines", self.buffer.line_count())
            }
            Kind::Read { lines, .. } => format!("L{}–{}", lines.start + 1, lines.end),
            Kind::Edit { .. } => match self.edit_lines() {
                Some((r, _)) => format!("L{}", r.start + 1),
                None => String::new(),
            },
            Kind::Write { total, .. } => format!("{total} lines"),
        }
    }
}

pub struct FollowView {
    queue: VecDeque<Step>,
    scene: Option<Scene>,
    /// Tool calls that started, kept until they end (edits play then).
    pending: HashMap<String, (String, Value, PathBuf)>,
    loading: Option<Task<()>>,
    /// The project folder, for short paths in the header.
    root: PathBuf,
    scroll: UniformListScrollHandle,
    /// Where auto-follow last put the view (px from the top).
    scroll_y: f32,
    /// The user scrolled: stop following until the next step.
    manual: bool,
    last_frame: Option<Instant>,
    last_render: Option<Instant>,
}

impl FollowView {
    pub fn new(root: PathBuf) -> Self {
        Self {
            queue: VecDeque::new(),
            scene: None,
            pending: HashMap::new(),
            loading: None,
            root,
            scroll: UniformListScrollHandle::new(),
            scroll_y: 0.,
            manual: false,
            last_frame: None,
            last_render: None,
        }
    }

    pub fn set_root(&mut self, root: PathBuf) {
        self.root = root;
    }

    pub fn on_tool(&mut self, ev: &ToolActivity, cx: &mut Context<Self>) {
        let steps = match ev {
            ToolActivity::Start {
                id,
                name,
                input,
                cwd,
            } => {
                // Some providers resend a call as it updates: play it once.
                let seen = self
                    .pending
                    .insert(id.clone(), (name.clone(), input.clone(), cwd.clone()))
                    .is_some();
                if seen {
                    return;
                }
                follow::on_start(name, input, cwd)
            }
            ToolActivity::End { id, is_error } => match self.pending.remove(id) {
                Some((name, input, cwd)) if !is_error => follow::on_end(&name, &input, &cwd),
                _ => Vec::new(),
            },
        };
        if steps.is_empty() {
            return;
        }
        // Hidden tab: only the latest steps matter when it's shown again.
        if self.last_render.is_none_or(|t| t.elapsed() > STALE) {
            self.queue.clear();
            self.scene = None;
        }
        self.queue.extend(steps);
        follow::trim_queue(&mut self.queue);
        self.next(cx);
        cx.notify();
    }

    /// Start the next step once the current one is done.
    fn next(&mut self, cx: &mut Context<Self>) {
        if self.loading.is_some() || self.scene.as_ref().is_some_and(|s| !s.done()) {
            return;
        }
        let Some(step) = self.queue.pop_front() else {
            return;
        };
        let path = step.path.clone();
        let root = self.root.clone();
        self.loading = Some(cx.spawn(async move |this, cx| {
            let text = cx
                .background_executor()
                .spawn(async move { read_text(&path).map(|t| (t, short_path(&root, &path))) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.loading = None;
                match text {
                    Some((text, label)) => {
                        let scene = Scene::build(step, text, label);
                        let same_file = this.scene.as_ref().is_some_and(|s| s.path == scene.path);
                        this.scene = Some(scene);
                        this.manual = false;
                        if !same_file {
                            this.snap_scroll();
                        }
                    }
                    // Missing, binary or huge: skip it.
                    None => this.next(cx),
                }
                cx.notify();
            });
        }));
    }

    fn row_h(cx: &gpui::App) -> f32 {
        AppSettings::get(cx).editor.line_height
    }

    /// Jump straight to the new file's focus line (no slide across files).
    fn snap_scroll(&mut self) {
        self.last_frame = None;
        self.scroll_y = f32::NAN;
    }

    /// Advance playback and slide the view toward the focus line.
    fn tick(&mut self, row_h: f32, window: &mut Window, cx: &mut Context<Self>) {
        let now = Instant::now();
        let dt = self
            .last_frame
            .map(|t| now - t)
            .unwrap_or_default()
            .min(Duration::from_millis(50));
        self.last_frame = Some(now);
        let speed = follow::speed(self.queue.len());
        let mut animating = false;
        if let Some(scene) = self.scene.as_mut() {
            if !scene.done() {
                scene.advance(dt.mul_f32(speed));
                animating = true;
            }
            if scene.syntax_version != scene.buffer.version() {
                if let Some(s) = scene.syntax.as_mut() {
                    s.reparse(scene.buffer.rope());
                }
                scene.syntax_version = scene.buffer.version();
            }
        }
        if self.scene.as_ref().is_some_and(Scene::done) && !self.queue.is_empty() {
            self.next(cx);
        }

        // Follow: the user scrolling (offset moved off ours) pauses it.
        let handle = self.scroll.0.borrow().base_handle.clone();
        let actual = -f32::from(handle.offset().y);
        if !self.scroll_y.is_nan() && (actual - self.scroll_y).abs() > 1. {
            self.manual = true;
        }
        if let (Some(scene), false) = (self.scene.as_ref(), self.manual) {
            let view_h = f32::from(handle.bounds().size.height).max(row_h);
            let max = (scene.rows() as f32 * row_h - view_h).max(0.);
            let target = ((scene.focus_line() * row_h) - view_h * FOCUS_AT).clamp(0., max);
            let y = if self.scroll_y.is_nan() {
                target
            } else {
                let k = 1. - (-dt.as_secs_f32() * 12.).exp();
                self.scroll_y + (target - self.scroll_y) * k
            };
            let y = if (target - y).abs() < 0.5 { target } else { y };
            animating |= y != target;
            handle.set_offset(point(px(0.), px(-y)));
            self.scroll_y = y;
        } else {
            self.scroll_y = actual;
        }
        if animating || self.loading.is_some() {
            window.request_animation_frame();
        } else {
            self.last_frame = None;
        }
    }
}

/// `p` relative to the project folder `root`, else with `~` for home. Either
/// side may be spelled through a symlink (/home -> /var/home on Fedora
/// Atomic), so the real paths are tried too. Touches the disk: call it off
/// the UI thread.
fn short_path(root: &Path, p: &Path) -> String {
    let real = |x: &Path| std::fs::canonicalize(x).unwrap_or_else(|_| x.to_path_buf());
    let (root_real, p_real) = (real(root), real(p));
    for r in [root, root_real.as_path()] {
        for q in [p, p_real.as_path()] {
            if let Ok(rest) = q.strip_prefix(r)
                && !rest.as_os_str().is_empty()
            {
                return rest.to_string_lossy().into_owned();
            }
        }
    }
    crate::workspace::display_path(p)
}

fn read_text(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    (!text.contains('\0')).then_some(text)
}

fn tint(c: Rgba, a: f32) -> Rgba {
    Rgba { a, ..c }
}

/// Per-row look, worked out once per frame.
#[derive(Clone)]
struct RowLook {
    bg: Option<Rgba>,
    /// The line being read: accent bar in the gutter.
    head: bool,
    /// Caret column (chars into the line).
    caret: Option<usize>,
}

impl Render for FollowView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Theme>();
        let cfg = AppSettings::get(cx).editor.clone();
        let (font_size, row_h) = (cfg.font_size, Self::row_h(cx));
        let font_name: SharedString = if cfg.font_family.is_empty() {
            FONT_MONO.into()
        } else {
            cfg.font_family.clone().into()
        };
        self.last_render = Some(Instant::now());
        self.tick(row_h, window, cx);

        let header = div()
            .flex_none()
            .h(px(28.))
            .px(px(12.))
            .flex()
            .items_center()
            .gap(px(10.))
            .border_b_1()
            .border_color(t.line)
            .font_family(FONT_MONO)
            .text_size(px(12.))
            .child(
                div()
                    .px(px(6.))
                    .py(px(1.))
                    .bg(if self.scene.as_ref().is_some_and(|s| !s.done()) {
                        t.accent
                    } else {
                        t.raised
                    })
                    .child(label(
                        self.scene.as_ref().map_or("Follow", Scene::verb),
                        if self.scene.as_ref().is_some_and(|s| !s.done()) {
                            t.accent_ink
                        } else {
                            t.muted
                        },
                    )),
            )
            .children(self.scene.as_ref().map(|s| {
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_color(t.fg)
                    .child(s.label.clone())
            }))
            .children(
                self.scene
                    .as_ref()
                    .map(|s| div().text_color(t.faint).child(s.detail())),
            )
            .when(self.scene.is_none(), |d| d.child(div().flex_1()))
            .when(!self.queue.is_empty(), |d| {
                d.child(
                    div()
                        .text_color(t.faint)
                        .child(format!("+{}", self.queue.len())),
                )
            })
            .when(self.manual, |d| {
                d.child(
                    div()
                        .id("follow-resume")
                        .px(px(6.))
                        .border_1()
                        .border_color(t.line)
                        .cursor_pointer()
                        .hover(|d| d.bg(t.highlight))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.manual = false;
                            this.scroll_y =
                                -f32::from(this.scroll.0.borrow().base_handle.offset().y);
                            cx.notify();
                        }))
                        .child(label("Resume", t.muted)),
                )
            });

        let root = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.bg)
            .font_family(font_name.clone())
            .text_size(px(font_size))
            .line_height(px(row_h))
            .child(header);

        let Some(scene) = self.scene.as_mut() else {
            return root.child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(t.faint)
                    .font_family(FONT_MONO)
                    .text_size(px(12.))
                    .child("Waiting for the agent to open a file…"),
            );
        };

        let rows = scene.rows();
        let playing = !scene.done();
        let focus = scene.focus_line().round() as usize;
        let edit = scene.edit_lines();
        let caret = scene.caret().map(|c| {
            scene
                .buffer
                .char_to_line_col(c.min(scene.buffer.len_chars()))
        });
        let read = match &scene.kind {
            Kind::Read { lines, touched, .. } => Some((lines.clone(), *touched)),
            _ => None,
        };
        let look = move |ix: usize| -> RowLook {
            let mut l = RowLook {
                bg: None,
                head: false,
                caret: None,
            };
            if let Some((lines, touched)) = &read
                && lines.contains(&ix)
            {
                let swept = ix <= focus;
                let base = if *touched { t.green } else { t.accent };
                l.bg = Some(tint(base, if swept { 0.07 } else { 0.03 }));
                l.head = playing && ix == focus && !touched;
                if l.head {
                    l.bg = Some(tint(base, 0.2));
                }
            }
            if let Some((lines, typed)) = &edit
                && lines.contains(&ix)
            {
                l.bg = Some(if *typed { t.diff_add_bg } else { t.diff_del_bg });
            }
            if let Some((line, col)) = caret
                && line == ix
                && playing
            {
                l.caret = Some(col);
            }
            l
        };
        let gutter_w =
            (scene.buffer.line_count().to_string().len().max(3) as f32) * font_size * 0.62 + 22.;
        let mono = font(font_name);
        let tab = cfg.tab_size as usize;
        let char_w = window
            .text_system()
            .advance(window.text_system().resolve_font(&mono), px(font_size), 'm')
            .map(|s| f32::from(s.width))
            .unwrap_or(font_size * 0.6);
        root.child(
            uniform_list(
                "follow-lines",
                rows,
                cx.processor(move |this, range: Range<usize>, _, _| {
                    let Some(scene) = this.scene.as_mut() else {
                        return Vec::new();
                    };
                    let spans = match scene.syntax.as_mut() {
                        Some(s) => s.highlight_lines(scene.buffer.rope(), range.clone()),
                        None => vec![Vec::new(); range.len()],
                    };
                    range
                        .clone()
                        .map(|ix| {
                            let raw = scene.buffer.display_line(ix).into_owned();
                            let sp = spans
                                .get(ix - range.start)
                                .map(Vec::as_slice)
                                .unwrap_or(&[]);
                            render_row(
                                ix,
                                &raw,
                                sp,
                                &look(ix),
                                &t,
                                &mono,
                                tab,
                                char_w,
                                row_h,
                                gutter_w,
                            )
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(&self.scroll)
            .flex_1(),
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn render_row(
    ix: usize,
    raw: &str,
    spans: &[Span],
    look: &RowLook,
    t: &Theme,
    mono: &gpui::Font,
    tab: usize,
    char_w: f32,
    row_h: f32,
    gutter_w: f32,
) -> gpui::AnyElement {
    let (disp, map) = expand_tabs(raw, tab.max(1));
    let fg: Hsla = t.fg.into();
    let mut runs: Vec<TextRun> = Vec::new();
    let mut span_i = 0;
    let mut disp_iter = disp.char_indices().peekable();
    for (ci, ch) in raw.chars().enumerate() {
        while span_i < spans.len() && spans[span_i].cols.end <= ci {
            span_i += 1;
        }
        let color = spans
            .get(span_i)
            .filter(|s| s.cols.start <= ci && ci < s.cols.end)
            .map(|s| Editor::color(t, s.highlight))
            .unwrap_or(fg);
        let width = if ch == '\t' { map[ci + 1] - map[ci] } else { 1 };
        let mut bytes = 0;
        for _ in 0..width {
            if let Some((_, c)) = disp_iter.next() {
                bytes += c.len_utf8();
            }
        }
        match runs.last_mut() {
            Some(r) if r.color == color => r.len += bytes,
            _ => runs.push(TextRun {
                len: bytes,
                font: mono.clone(),
                color,
                background_color: None,
                underline: None,
                strikethrough: None,
            }),
        }
    }
    let caret_x = look.caret.map(|c| {
        map.get(c)
            .copied()
            .unwrap_or(map.last().copied().unwrap_or(0)) as f32
            * char_w
    });
    div()
        .id(ix)
        .h(px(row_h))
        .w_full()
        .flex()
        .when_some(look.bg, |d, bg| d.bg(bg))
        .child(
            div()
                .flex_none()
                .w(px(gutter_w))
                .pr(px(10.))
                .relative()
                .flex()
                .justify_end()
                .border_r_1()
                .border_color(t.line)
                .text_color(if look.head { t.accent } else { t.faint })
                .when(look.head, |d| {
                    d.child(
                        div()
                            .absolute()
                            .left_0()
                            .top_0()
                            .h_full()
                            .w(px(3.))
                            .bg(t.accent),
                    )
                })
                .child(SharedString::from((ix + 1).to_string())),
        )
        .child(
            div()
                .flex_1()
                .h_full()
                .relative()
                .overflow_hidden()
                .pl(px(14.))
                .whitespace_nowrap()
                .child(StyledText::new(SharedString::from(disp)).with_runs(runs))
                .children(caret_x.map(|x| {
                    div()
                        .absolute()
                        .top(px(1.))
                        .h(px(row_h - 2.))
                        .left(px(14. + x - 1.))
                        .w(px(2.))
                        .bg(t.accent)
                })),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::short_path;
    use std::path::Path;

    #[test]
    fn short_path_is_from_the_project_folder() {
        let root = Path::new("/repo");
        assert_eq!(short_path(root, Path::new("/repo/src/a.rs")), "src/a.rs");
        assert_eq!(
            short_path(root, Path::new("/elsewhere/b.rs")),
            "/elsewhere/b.rs"
        );
    }

    #[cfg(unix)]
    #[test]
    fn short_path_sees_through_symlinks() {
        let base = std::env::temp_dir().join(format!("sai-follow-{}", std::process::id()));
        let real = base.join("real");
        std::fs::create_dir_all(real.join("src")).unwrap();
        std::fs::write(real.join("src/a.rs"), "").unwrap();
        let link = base.join("link");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&real, &link).unwrap();
        // Root through the link, path through the real folder, and back.
        assert_eq!(short_path(&link, &real.join("src/a.rs")), "src/a.rs");
        assert_eq!(short_path(&real, &link.join("src/a.rs")), "src/a.rs");
        std::fs::remove_dir_all(&base).unwrap();
    }
}
