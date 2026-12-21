//! Follow tab: a live, read-only view of what the active chat's agent is
//! doing. It jumps to each file the agent touches, sweeps through the lines
//! it reads, and plays edits in place (old text tinted, then the new text
//! typed in). Steps come from [`crate::follow`].

use std::{
    collections::{HashMap, HashSet, VecDeque},
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use gpui::{
    Context, Hsla, Rgba, SharedString, StyledText, Task, TextRun, UniformListScrollHandle, Window,
    div, font, point, prelude::*, px, uniform_list,
};
use sai_buffer::Buffer;
use sai_chat::{ChatEvent, SubagentActivity};
use sai_syntax::{Span, Syntax};
use sai_theme::{FONT_MONO, Theme};
use sai_ui::label;
use serde_json::Value;

use crate::{
    app_settings::AppSettings,
    editor_view::{
        Editor, expand_tabs,
        wrap::{MAX_WRAP_LINES, Row, wrap_line},
    },
    follow::{self, Action, Step},
};

/// Space between the gutter and the text.
const TEXT_PAD: f32 = 14.;
/// Files bigger than this are skipped.
const MAX_BYTES: u64 = 4 << 20;
/// Not drawn for this long means the tab is hidden: a backlog would be stale.
const STALE: Duration = Duration::from_secs(1);
/// Where the line being read sits, as a share of the view's height.
const FOCUS_AT: f32 = 0.35;

/// A tool call or agent change reported by the active chat.
#[derive(Clone, Debug)]
pub enum ToolActivity {
    Start {
        id: String,
        name: String,
        input: Value,
        cwd: PathBuf,
        /// The subagent making the call; `None` for the main agent.
        agent: Option<String>,
    },
    End {
        id: String,
        is_error: bool,
        /// The call's result text (empty when the provider doesn't say).
        output: String,
    },
    /// Output a running call streamed so far (Codex's shell commands).
    Output {
        id: String,
        text: String,
    },
    /// A subagent started: what its pane is called.
    AgentStarted {
        agent: String,
        kind: String,
        description: String,
        background: bool,
    },
    AgentDone {
        agent: String,
    },
    /// The chat's turn began or ended.
    Turn {
        running: bool,
    },
    /// The provider process ended: nothing runs any more.
    Exited,
}

impl ToolActivity {
    /// What follow mode needs from a chat event, if anything.
    pub fn from_event(ev: &ChatEvent, cwd: &Path) -> Option<Self> {
        Some(match ev {
            ChatEvent::ToolStart { id, name, input } => ToolActivity::Start {
                id: id.clone(),
                name: name.clone(),
                input: input.clone(),
                cwd: cwd.to_path_buf(),
                agent: None,
            },
            ChatEvent::ToolEnd {
                id,
                is_error,
                output,
            } => ToolActivity::End {
                id: id.clone(),
                is_error: *is_error,
                output: output.clone(),
            },
            ChatEvent::ToolOutputDelta { id, text } => ToolActivity::Output {
                id: id.clone(),
                text: text.clone(),
            },
            ChatEvent::Subagent { agent, activity } => match activity {
                SubagentActivity::Started {
                    kind,
                    description,
                    background,
                } => ToolActivity::AgentStarted {
                    agent: agent.clone(),
                    kind: kind.clone(),
                    description: description.clone(),
                    background: *background,
                },
                SubagentActivity::ToolStart { id, name, input } => ToolActivity::Start {
                    id: id.clone(),
                    name: name.clone(),
                    input: input.clone(),
                    cwd: cwd.to_path_buf(),
                    agent: Some(agent.clone()),
                },
                SubagentActivity::ToolEnd { id, is_error } => ToolActivity::End {
                    id: id.clone(),
                    is_error: *is_error,
                    output: String::new(),
                },
                SubagentActivity::Done => ToolActivity::AgentDone {
                    agent: agent.clone(),
                },
            },
            ChatEvent::TurnStarted => ToolActivity::Turn { running: true },
            ChatEvent::TurnDone { .. } => ToolActivity::Turn { running: false },
            ChatEvent::Exited { .. } => ToolActivity::Exited,
            _ => return None,
        })
    }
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
    /// A shell command: typed after a prompt, then its output scrolls in.
    Term(Term),
}

struct Term {
    /// The tool call, to match the output that arrives for it.
    id: String,
    cmd: Vec<char>,
    typed: usize,
    dur: Duration,
    /// Lines of the command once typed (output starts below them).
    cmd_lines: usize,
    /// Shell highlighting of the whole command, per line, worked out once:
    /// a part-typed line takes the spans of its typed columns.
    cmd_spans: Vec<Vec<Span>>,
    /// Output received but not shown yet.
    pending: String,
    /// Output lines shown, and ones cut for length.
    shown: usize,
    cut: usize,
    /// Fractional lines owed to the reveal.
    owed: f32,
    /// The call ended (`Some(failed)`), and the playback time it caught up.
    ended: Option<bool>,
    caught_up: Option<Duration>,
    started: Instant,
}

impl Term {
    fn typing(&self) -> bool {
        self.typed < self.cmd.len()
    }

    /// Lines ready to show: complete ones, or all once the call ended.
    fn ready_lines(&self) -> usize {
        let n = self.pending.matches('\n').count();
        n + usize::from(self.ended.is_some() && !self.pending.is_empty())
    }
}

struct Scene {
    path: PathBuf,
    /// `path` as shown in the header: from the project folder, else `~/…`.
    label: String,
    wrap: WrapRows,
    buffer: Buffer,
    syntax: Option<Syntax>,
    syntax_version: u64,
    kind: Kind,
    /// Playback time (runs faster with a backlog).
    elapsed: Duration,
}

/// Display rows while soft wrap is on, like the editor's. Empty (rows are
/// lines) when it's off or the file is too long to wrap.
#[derive(Default)]
struct WrapRows {
    /// (buffer version, columns, tab size) the rows were built for.
    key: Option<(u64, usize, usize)>,
    rows: Vec<Row>,
    /// Index of each line's first row.
    first_row: Vec<usize>,
}

fn line_count(text: &str) -> usize {
    text.lines().count().max(1)
}

impl Scene {
    /// A terminal for a shell call (no file behind it), headed by the
    /// call's own description when it gave one.
    fn shell(path: PathBuf, id: String, command: &str, title: &str) -> Self {
        let command = follow::format_command(command, &path);
        let first = command.lines().next().unwrap_or("").trim();
        let label = if title.trim().is_empty() {
            let mut label: String = first.chars().take(80).collect();
            if label.len() < first.len() || command.contains('\n') {
                label.push('…');
            }
            label
        } else {
            title.trim().to_string()
        };
        let cmd: Vec<char> = command.chars().collect();
        let cmd_lines = cmd.iter().filter(|c| **c == '\n').count() + 1;
        let cmd_spans = sai_syntax::language_for(Path::new("command.sh"))
            .and_then(|config| {
                let text = Buffer::from_text(&command);
                let mut syntax = Syntax::new(config, text.rope())?;
                Some(syntax.highlight_lines(text.rope(), 0..cmd_lines))
            })
            .unwrap_or_default();
        let buffer = Buffer::from_text("");
        Self {
            path,
            label,
            wrap: WrapRows::default(),
            syntax_version: buffer.version(),
            buffer,
            syntax: None,
            kind: Kind::Term(Term {
                id,
                dur: follow::type_duration(cmd.len()),
                cmd_lines,
                cmd_spans,
                cmd,
                typed: 0,
                pending: String::new(),
                shown: 0,
                cut: 0,
                owed: 0.,
                ended: None,
                caught_up: None,
                started: Instant::now(),
            }),
            elapsed: Duration::ZERO,
        }
    }

    /// Output for a shell scene, queued to scroll in. A burst longer than
    /// the view keeps ([`follow::MAX_OUTPUT_LINES`]) loses its head.
    fn feed(&mut self, text: &str) {
        let Kind::Term(term) = &mut self.kind else {
            return;
        };
        term.pending.push_str(&follow::clean_output(text));
        let over = term
            .pending
            .matches('\n')
            .count()
            .saturating_sub(follow::MAX_OUTPUT_LINES);
        if over > 0
            && let Some((i, _)) = term.pending.match_indices('\n').nth(over - 1)
        {
            term.pending.drain(..=i);
            term.cut += over;
        }
    }

    /// The shell call ended.
    fn end(&mut self, failed: bool) {
        if let Kind::Term(term) = &mut self.kind
            && term.ended.is_none()
        {
            term.ended = Some(failed);
        }
    }

    /// A shell scene with nothing to animate until more output (or the
    /// end) arrives: no need to draw frames.
    fn waiting(&self) -> bool {
        matches!(&self.kind, Kind::Term(t) if !t.typing() && t.ended.is_none() && t.ready_lines() == 0)
    }

    /// Where the focus line sits, as a share of the view's height: a
    /// terminal keeps its newest line near the bottom.
    fn focus_at(&self) -> f32 {
        match self.kind {
            Kind::Term(_) => 0.85,
            _ => FOCUS_AT,
        }
    }

    fn is_term(&self) -> bool {
        matches!(self.kind, Kind::Term(_))
    }

    fn advance_term(&mut self, dt: Duration) {
        let Kind::Term(term) = &mut self.kind else {
            return;
        };
        self.elapsed += dt;
        let end = self.buffer.len_chars();
        if term.typing() {
            let p = (self.elapsed.as_secs_f32() / term.dur.as_secs_f32()).min(1.);
            let target = ((term.cmd.len() as f32 * p).ceil() as usize).min(term.cmd.len());
            if target > term.typed {
                let chunk: String = term.cmd[term.typed..target].iter().collect();
                let n = chunk.chars().count();
                self.buffer.edit(end..end, &chunk, end, end + n);
                term.typed = target;
            }
            return;
        }
        let ready = term.ready_lines();
        if ready > 0 {
            term.owed += follow::output_rate(ready) * dt.as_secs_f32();
            let n = (term.owed.floor() as usize).min(ready);
            if n > 0 {
                term.owed -= n as f32;
                let mut chunk = String::new();
                for _ in 0..n {
                    let cut = term
                        .pending
                        .find('\n')
                        .map_or(term.pending.len(), |i| i + 1);
                    let line: String = term.pending.drain(..cut).collect();
                    chunk.push('\n');
                    chunk.push_str(line.trim_end_matches('\n'));
                }
                let end = self.buffer.len_chars();
                let len = chunk.chars().count();
                self.buffer.edit(end..end, &chunk, end, end + len);
                term.shown += n;
                // Scrolled off the top: drop the oldest output lines.
                let over = term.shown.saturating_sub(follow::MAX_OUTPUT_LINES);
                if over > 0 {
                    let a = self.buffer.line_to_char(term.cmd_lines);
                    let b = self.buffer.line_to_char(term.cmd_lines + over);
                    self.buffer.edit(a..b, "", a, a);
                    term.shown -= over;
                    term.cut += over;
                }
            }
        } else {
            term.owed = 0.;
        }
        if term.ended.is_some() && term.ready_lines() == 0 && term.caught_up.is_none() {
            term.caught_up = Some(self.elapsed);
        }
    }

    fn build(step: Step, text: String, label: String) -> Self {
        if let Action::Shell { id, command, title } = &step.action {
            return Self::shell(step.path.clone(), id.clone(), command, title);
        }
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
            // `text` is the patch's own `before`.
            Action::Patch {
                at, old_chars, new, ..
            } => {
                let at = (*at).min(text.chars().count());
                let new: Vec<char> = new.chars().collect();
                let dur = follow::type_duration(new.len());
                let kind = Kind::Edit {
                    at,
                    old_chars: *old_chars,
                    new,
                    typed: 0,
                    removed: false,
                    dur,
                };
                (text, kind)
            }
            Action::Write => {
                let total = line_count(&text);
                let dur = follow::write_duration(total);
                (text, Kind::Write { total, dur })
            }
            Action::Shell { .. } => unreachable!("built by Scene::shell"),
        };
        let buffer = Buffer::from_text(&text);
        let syntax =
            sai_syntax::language_for(&step.path).and_then(|c| Syntax::new(c, buffer.rope()));
        Self {
            path: step.path,
            label,
            wrap: WrapRows::default(),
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
            Kind::Term(t) => t.caught_up.map_or(Duration::MAX, |at| at + follow::HOLD),
        }
    }

    fn done(&self) -> bool {
        self.elapsed >= self.total()
    }

    /// Move playback on by `dt` and apply what that changes to the text.
    fn advance(&mut self, dt: Duration) {
        if self.is_term() {
            return self.advance_term(dt);
        }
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
            Kind::Term(_) => self.buffer.line_count().saturating_sub(1) as f32,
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

    /// Wrap rows to `cols` columns (`None`: wrap is off). Rebuilt only when
    /// the text, width or tab size changed.
    fn layout(&mut self, cols: Option<usize>, tab: usize) {
        let Some(cols) = cols.filter(|_| self.buffer.line_count() <= MAX_WRAP_LINES) else {
            self.wrap = WrapRows::default();
            return;
        };
        let key = (self.buffer.version(), cols.max(8), tab);
        if self.wrap.key == Some(key) {
            return;
        }
        let n = self.buffer.line_count();
        let mut rows = Vec::with_capacity(n);
        let mut first_row = Vec::with_capacity(n);
        for line in 0..n {
            let (disp, _) = expand_tabs(&self.buffer.display_line(line), tab);
            first_row.push(rows.len());
            let spans = wrap_line(&disp, key.1);
            let last = spans.len() - 1;
            rows.extend(spans.into_iter().enumerate().map(|(i, r)| Row {
                line,
                start: r.start,
                end: r.end,
                last: i == last,
            }));
        }
        self.wrap = WrapRows {
            key: Some(key),
            rows,
            first_row,
        };
    }

    /// Display rows shown: `rows()` lines, split by wrapping.
    fn display_rows(&self) -> usize {
        let lines = self.rows();
        if self.wrap.key.is_none() {
            return lines;
        }
        let all = self.wrap.rows.len();
        self.wrap.first_row.get(lines).copied().unwrap_or(all)
    }

    fn row(&self, r: usize) -> Row {
        if let Some(row) = self.wrap.rows.get(r).filter(|_| self.wrap.key.is_some()) {
            return *row;
        }
        Row {
            line: r,
            start: 0,
            end: usize::MAX,
            last: true,
        }
    }

    /// The display row of a (fractional) line: a wrapped line's fraction
    /// spreads over its rows, so a sweep moves through them evenly.
    fn line_to_row(&self, line: f32) -> f32 {
        if self.wrap.key.is_none() {
            return line;
        }
        let l = line.max(0.).floor() as usize;
        let all = self.wrap.rows.len();
        let a = self.wrap.first_row.get(l).copied().unwrap_or(all) as f32;
        let b = self.wrap.first_row.get(l + 1).copied().unwrap_or(all) as f32;
        a + (b - a) * (line - l as f32)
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
            // The prompt's cursor, until output starts.
            Kind::Term(t) if t.ended.is_none() && t.shown == 0 => Some(self.buffer.len_chars()),
            _ => None,
        }
    }

    fn verb(&self) -> &'static str {
        match &self.kind {
            Kind::Read { touched: false, .. } => "Reading",
            Kind::Read { touched: true, .. } => "Changed",
            Kind::Edit { .. } => "Editing",
            Kind::Write { .. } => "Writing",
            Kind::Term(t) => match t.ended {
                None => "Running",
                Some(false) => "Ran",
                Some(true) => "Failed",
            },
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
            Kind::Term(t) if t.cut > 0 => format!("{} lines, last shown", t.shown + t.cut),
            Kind::Term(t) if t.ended.is_some() || t.shown > 0 => {
                format!("{} line{}", t.shown, if t.shown == 1 { "" } else { "s" })
            }
            Kind::Term(t) => format!("{}s", t.started.elapsed().as_secs()),
        }
    }
}

/// Most panes shown at once; the rest wait behind a "+N more" note.
const MAX_PANES: usize = 4;
/// How long a finished agent's pane stays before it collapses.
const LINGER: Duration = Duration::from_secs(3);

/// A subagent, as announced when it started.
struct AgentInfo {
    /// Short type label for the chip (`explore`, `agent`…).
    chip: String,
    /// What it was asked to do.
    title: String,
    background: bool,
    done: bool,
}

/// One agent's playback: its own queue, scene and scroll.
struct Pane {
    /// `None` for the main agent.
    agent: Option<String>,
    /// Stable id for the pane's list element.
    serial: usize,
    queue: VecDeque<Step>,
    scene: Option<Scene>,
    loading: Option<Task<()>>,
    scroll: UniformListScrollHandle,
    /// Where auto-follow last put the view (px from the top).
    scroll_y: f32,
    /// The user scrolled: stop following until the next step.
    manual: bool,
    /// The agent finished and playback caught up: collapse after [`LINGER`].
    finished_at: Option<Instant>,
    linger: Option<Task<()>>,
    /// Redraws a terminal waiting on its command now and then.
    beat: Option<Task<()>>,
}

impl Pane {
    fn new(agent: Option<String>, serial: usize) -> Self {
        Self {
            agent,
            serial,
            queue: VecDeque::new(),
            scene: None,
            loading: None,
            scroll: UniformListScrollHandle::new(),
            scroll_y: 0.,
            manual: false,
            finished_at: None,
            linger: None,
            beat: None,
        }
    }

    fn playing(&self) -> bool {
        self.scene.as_ref().is_some_and(|s| !s.done())
    }

    /// Nothing playing, loading or queued.
    fn idle(&self) -> bool {
        !self.playing() && self.loading.is_none() && self.queue.is_empty()
    }
}

/// A tool call that started and hasn't ended.
struct Pending {
    agent: Option<String>,
    name: String,
    input: Value,
    cwd: PathBuf,
    /// Files the call may change, as they were before it ran (`None`: absent).
    snapshot: Vec<(PathBuf, Option<String>)>,
    /// When it started, less some slack: files written since then are its
    /// (a shell command changes files it never names).
    since: SystemTime,
}

/// How far before a call's start event a write still counts as the call's:
/// the event can arrive after the command has begun.
const SCAN_SLACK: Duration = Duration::from_secs(2);

/// Read the files a tool call may change. Runs on the UI thread as the call
/// starts, so it wins the race with the tool itself; sizes are capped.
fn take_snapshot(paths: Vec<PathBuf>) -> Vec<(PathBuf, Option<String>)> {
    let mut budget = 4 * follow::MAX_SNAPSHOT_BYTES;
    paths
        .into_iter()
        .map(|p| follow::real_path(&p))
        .filter_map(|p| match std::fs::metadata(&p) {
            Ok(m) if m.is_file() && m.len() <= follow::MAX_SNAPSHOT_BYTES && m.len() <= budget => {
                budget -= m.len();
                let text = std::fs::read_to_string(&p).ok()?;
                (!text.contains('\0')).then_some((p, Some(text)))
            }
            Ok(_) => None,
            Err(_) => Some((p, None)),
        })
        .collect()
}

/// Looking for files a shell command changed without naming them.
struct Scan {
    roots: Vec<PathBuf>,
    since: SystemTime,
    /// The last text seen of each file the agent changed.
    known: HashMap<PathBuf, Arc<str>>,
}

/// What a finished call changed: hunks typed in place for edited files, a
/// reveal for new ones. The snapshotted files diff against their snapshot;
/// with a `scan`, any other file written since the call began diffs against
/// its last seen text, else its committed one. Also returns each changed
/// file's new text, to remember.
fn changes(
    snapshot: Vec<(PathBuf, Option<String>)>,
    scan: Option<Scan>,
) -> (Vec<Step>, Vec<(PathBuf, Arc<str>)>) {
    let mut steps = Vec::new();
    let mut seen = Vec::new();
    let named: HashSet<PathBuf> = snapshot.iter().map(|(p, _)| p.clone()).collect();
    let mut found = |path: PathBuf, before: Option<String>, after: String| {
        match before {
            Some(before) if before == after => return,
            Some(before) => steps.extend(follow::diff_steps(&path, &before, &after)),
            None => steps.push(Step {
                path: path.clone(),
                action: Action::Write,
            }),
        }
        seen.push((path, Arc::from(after)));
    };
    for (path, before) in snapshot {
        if let Some(after) = read_text(&path) {
            found(path, before, after);
        }
    }
    if let Some(scan) = scan {
        for path in follow::modified_since(&scan.roots, scan.since) {
            if named.contains(&path) {
                continue;
            }
            let Some(after) = read_text(&path) else {
                continue;
            };
            let before = match scan.known.get(&path) {
                Some(t) => Some(t.to_string()),
                None => sai_git::head_text(&path),
            };
            found(path, before, after);
        }
    }
    (steps, seen)
}

/// The text of the project's uncommitted files: what a file changed without
/// being named diffs against when the agent hasn't touched it yet (a clean
/// file diffs against HEAD). Bounded like the snapshots.
fn dirty_texts(root: &Path) -> Vec<(PathBuf, Arc<str>)> {
    let Some(repo) = sai_git::repo_root(root) else {
        return Vec::new();
    };
    let Ok(status) = sai_git::status(&repo) else {
        return Vec::new();
    };
    let mut budget = 4 * follow::MAX_SNAPSHOT_BYTES;
    status
        .files
        .iter()
        .filter(|f| {
            ![&f.staged, &f.unstaged]
                .iter()
                .any(|c| matches!(c, Some(sai_git::Change::Deleted)))
        })
        .take(200)
        .filter_map(|f| {
            let path = follow::real_path(&repo.join(&f.path));
            let len = std::fs::metadata(&path).ok()?.len();
            if len > follow::MAX_SNAPSHOT_BYTES || len > budget {
                return None;
            }
            let text = read_text(&path)?;
            budget -= len;
            Some((path, Arc::from(text)))
        })
        .collect()
}

/// A shell call's output so far.
#[derive(Default)]
struct Feed {
    text: String,
    /// Output came in pieces (so the end's full copy is a repeat).
    streamed: bool,
    ended: Option<bool>,
}

pub struct FollowView {
    /// Main agent first, then subagents in the order they began file work.
    panes: Vec<Pane>,
    next_serial: usize,
    agents: HashMap<String, AgentInfo>,
    /// Tool calls that started, kept until they end (edits play then).
    pending: HashMap<String, Pending>,
    /// Output of shell calls shown as terminals, until their scene takes it.
    feeds: HashMap<String, Feed>,
    /// Last seen text of files the agent changed (see [`changes`]).
    known: follow::Known,
    /// The chat's turn is running.
    main_running: bool,
    /// The project folder, for short paths in the header.
    root: PathBuf,
    last_frame: Option<Instant>,
    last_render: Option<Instant>,
}

impl FollowView {
    pub fn new(root: PathBuf) -> Self {
        Self {
            panes: vec![Pane::new(None, 0)],
            next_serial: 1,
            agents: HashMap::new(),
            pending: HashMap::new(),
            feeds: HashMap::new(),
            known: follow::Known::default(),
            main_running: false,
            root,
            last_frame: None,
            last_render: None,
        }
    }

    pub fn set_root(&mut self, root: PathBuf) {
        self.root = root;
    }

    /// Another chat (or folder) is shown: start over.
    pub fn reset(&mut self, cx: &mut Context<Self>) {
        self.panes = vec![Pane::new(None, 0)];
        self.agents.clear();
        self.pending.clear();
        self.feeds.clear();
        self.known.clear();
        self.main_running = false;
        cx.notify();
    }

    pub fn on_tool(&mut self, ev: &ToolActivity, cx: &mut Context<Self>) {
        let (agent, steps) = match ev {
            ToolActivity::Start {
                id,
                name,
                input,
                cwd,
                agent,
            } => {
                if agent.is_none() {
                    self.main_running = true;
                }
                // Some providers resend a call as it updates: play it once.
                if self.pending.contains_key(id) {
                    return;
                }
                let snapshot = take_snapshot(follow::write_candidates(name, input, cwd));
                self.pending.insert(
                    id.clone(),
                    Pending {
                        agent: agent.clone(),
                        name: name.clone(),
                        input: input.clone(),
                        cwd: cwd.clone(),
                        snapshot,
                        since: SystemTime::now() - SCAN_SLACK,
                    },
                );
                let mut steps = follow::on_start(name, input, cwd);
                // A command that isn't just reading files: show it running.
                if steps.is_empty()
                    && let Some(command) = follow::shell_command(name, input)
                {
                    self.feeds.insert(id.clone(), Feed::default());
                    steps.push(Step {
                        path: cwd.clone(),
                        action: Action::Shell {
                            id: id.clone(),
                            command: command.to_string(),
                            title: input
                                .get("description")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                        },
                    });
                }
                (agent.clone(), steps)
            }
            ToolActivity::Output { id, text } => {
                if let Some(f) = self.feeds.get_mut(id) {
                    f.text.push_str(text);
                    f.streamed = true;
                    cx.notify();
                }
                return;
            }
            ToolActivity::End {
                id,
                is_error,
                output,
            } => {
                if let Some(f) = self.feeds.get_mut(id) {
                    if !f.streamed {
                        f.text.push_str(output);
                    }
                    f.ended = Some(*is_error);
                    cx.notify();
                }
                let Some(p) = self.pending.remove(id) else {
                    return;
                };
                // Diff off the UI thread; fall back to the call's own
                // arguments if nothing on disk moved (it ran before the
                // snapshot, or wrote somewhere unnamed).
                let is_error = *is_error;
                let scan = follow::shell_command(&p.name, &p.input).map(|cmd| {
                    let mut roots = vec![self.root.clone()];
                    for d in std::iter::once(p.cwd.clone()).chain(follow::shell_dirs(cmd, &p.cwd)) {
                        if !roots.iter().any(|r| d.starts_with(r)) {
                            roots.push(d);
                        }
                    }
                    Scan {
                        roots,
                        since: p.since,
                        known: self.known.snapshot(),
                    }
                });
                cx.spawn(async move |this, cx| {
                    let Pending {
                        agent,
                        name,
                        input,
                        cwd,
                        snapshot,
                        ..
                    } = p;
                    let (mut steps, seen) = cx
                        .background_executor()
                        .spawn(async move { changes(snapshot, scan) })
                        .await;
                    if seen.is_empty() && !is_error {
                        steps = follow::on_end(&name, &input, &cwd);
                    }
                    let _ = this.update(cx, |this, cx| {
                        // Calls that overlap find each other's changes:
                        // play each one once.
                        let played: HashSet<PathBuf> = seen
                            .iter()
                            .filter(|(p, t)| this.known.get(p) == Some(t))
                            .map(|(p, _)| p.clone())
                            .collect();
                        steps.retain(|s| !played.contains(&s.path));
                        for (p, t) in seen {
                            this.known.insert(p, t);
                        }
                        this.enqueue(agent, steps, cx)
                    });
                })
                .detach();
                return;
            }
            ToolActivity::AgentStarted {
                agent,
                kind,
                description,
                background,
            } => {
                self.agents.insert(
                    agent.clone(),
                    AgentInfo {
                        chip: follow::agent_chip(kind),
                        title: description.clone(),
                        background: *background,
                        done: false,
                    },
                );
                cx.notify();
                return;
            }
            ToolActivity::AgentDone { agent } => {
                self.agent_done(agent);
                cx.notify();
                return;
            }
            ToolActivity::Turn { running } => {
                self.main_running = *running;
                if *running {
                    self.refresh_known(cx);
                }
                if !running {
                    // Foreground agents end with the turn; background ones
                    // carry on (their calls stay pending).
                    let ended: Vec<String> = self
                        .agents
                        .iter()
                        .filter(|(_, a)| !a.background)
                        .map(|(id, _)| id.clone())
                        .collect();
                    for a in &ended {
                        self.agent_done(a);
                    }
                    let agents = &self.agents;
                    self.pending.retain(|_, p| {
                        p.agent
                            .as_ref()
                            .is_some_and(|a| agents.get(a).is_some_and(|a| !a.done))
                    });
                    self.end_orphan_feeds();
                }
                cx.notify();
                return;
            }
            ToolActivity::Exited => {
                self.main_running = false;
                let all: Vec<String> = self.agents.keys().cloned().collect();
                for a in &all {
                    self.agent_done(a);
                }
                self.pending.clear();
                self.end_orphan_feeds();
                cx.notify();
                return;
            }
        };
        self.enqueue(agent, steps, cx);
    }

    /// A turn began: start over with the uncommitted files as they are now
    /// (the user may have changed them since), each kept unless a call
    /// already recorded a newer copy.
    fn refresh_known(&mut self, cx: &mut Context<Self>) {
        self.known.clear();
        let root = self.root.clone();
        cx.spawn(async move |this, cx| {
            let files = cx
                .background_executor()
                .spawn(async move { dirty_texts(&root) })
                .await;
            let _ = this.update(cx, |this, _| {
                for (p, t) in files {
                    if this.known.get(&p).is_none() {
                        this.known.insert(p, t);
                    }
                }
            });
        })
        .detach();
    }

    /// Shell calls that will never report an end (the turn or the provider
    /// stopped): finish their terminals.
    fn end_orphan_feeds(&mut self) {
        for (id, f) in self.feeds.iter_mut() {
            if f.ended.is_none() && !self.pending.contains_key(id) {
                f.ended = Some(false);
            }
        }
    }

    /// Forget output for terminals that will never play (dropped from a
    /// queue, or cleared with a stale tab).
    fn gc_feeds(&mut self) {
        let panes = &self.panes;
        let wanted = |id: &str| {
            panes.iter().any(|p| {
                p.queue
                    .iter()
                    .any(|s| matches!(&s.action, Action::Shell { id: i, .. } if i == id))
                    || p.loading.is_some()
                    || matches!(p.scene.as_ref().map(|s| &s.kind), Some(Kind::Term(t)) if t.id == id)
            })
        };
        self.feeds.retain(|id, f| f.ended.is_none() || wanted(id));
    }

    /// Queue `steps` on `agent`'s pane (made when it first does file work).
    fn enqueue(&mut self, agent: Option<String>, steps: Vec<Step>, cx: &mut Context<Self>) {
        if steps.is_empty() {
            return;
        }
        // Hidden tab: only the latest steps matter when it's shown again.
        let stale = self.last_render.is_none_or(|t| t.elapsed() > STALE);
        let ix = match self.panes.iter().position(|p| p.agent == agent) {
            Some(ix) => ix,
            None => {
                // A pane appears when an agent starts doing file work.
                self.panes.push(Pane::new(agent, self.next_serial));
                self.next_serial += 1;
                self.panes.len() - 1
            }
        };
        let pane = &mut self.panes[ix];
        if stale {
            pane.queue.clear();
            pane.scene = None;
        }
        pane.finished_at = None;
        pane.linger = None;
        pane.queue.extend(steps);
        follow::trim_queue(&mut pane.queue);
        self.next(ix, cx);
        self.gc_feeds();
        cx.notify();
    }

    fn agent_done(&mut self, agent: &str) {
        if let Some(a) = self.agents.get_mut(agent) {
            a.done = true;
        } else {
            // Unannounced (or already gone): remember it ended.
            self.agents.insert(
                agent.to_string(),
                AgentInfo {
                    chip: follow::agent_chip(""),
                    title: String::new(),
                    background: false,
                    done: true,
                },
            );
        }
    }

    fn agent_running(&self, pane: &Pane) -> bool {
        match &pane.agent {
            None => self.main_running,
            Some(a) => self.agents.get(a).is_none_or(|a| !a.done),
        }
    }

    /// Start pane `ix`'s next step once its current one is done. The file
    /// is read and the scene (buffer, syntax tree) built off the UI thread.
    fn next(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(pane) = self.panes.get_mut(ix) else {
            return;
        };
        if pane.loading.is_some() || pane.playing() {
            return;
        }
        let Some(step) = pane.queue.pop_front() else {
            return;
        };
        let serial = pane.serial;
        let root = self.root.clone();
        pane.loading = Some(cx.spawn(async move |this, cx| {
            let scene = cx
                .background_executor()
                .spawn(async move {
                    // A patch carries the text it lands in.
                    let text = match &step.action {
                        Action::Patch { before, .. } => before.to_string(),
                        Action::Shell { .. } => String::new(),
                        _ => read_text(&step.path)?,
                    };
                    let label = short_path(&root, &step.path);
                    Some(Scene::build(step, text, label))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(ix) = this.panes.iter().position(|p| p.serial == serial) else {
                    return;
                };
                let pane = &mut this.panes[ix];
                pane.loading = None;
                match scene {
                    Some(scene) => {
                        let same_file = !scene.is_term()
                            && pane
                                .scene
                                .as_ref()
                                .is_some_and(|s| !s.is_term() && s.path == scene.path);
                        pane.scene = Some(scene);
                        pane.manual = false;
                        if !same_file {
                            // Jump straight to the new file's focus line.
                            pane.scroll_y = f32::NAN;
                        }
                    }
                    // Missing, binary or huge: skip it.
                    None => this.next(ix, cx),
                }
                cx.notify();
            });
        }));
    }

    fn row_h(cx: &gpui::App) -> f32 {
        AppSettings::get(cx).editor.line_height
    }

    /// Advance pane `ix`'s playback by `dt` and slide its view toward the
    /// focus line. True while it still animates.
    fn tick(
        &mut self,
        ix: usize,
        dt: Duration,
        row_h: f32,
        wrap: (Option<usize>, usize),
        cx: &mut Context<Self>,
    ) -> bool {
        let pane = &mut self.panes[ix];
        let speed = follow::speed(pane.queue.len());
        let mut animating = false;
        // A terminal takes the output that came in for it.
        if let Some(scene) = pane.scene.as_mut()
            && let Kind::Term(term) = &scene.kind
            && let Some(feed) = self.feeds.get_mut(&term.id)
        {
            let text = std::mem::take(&mut feed.text);
            let ended = feed.ended;
            if ended.is_some() {
                let id = term.id.clone();
                self.feeds.remove(&id);
            }
            scene.feed(&text);
            if let Some(failed) = ended {
                scene.end(failed);
            }
        }
        if let Some(scene) = pane.scene.as_mut() {
            if !scene.done() {
                scene.advance(dt.mul_f32(speed));
                // Waiting on a command: no frames until something arrives,
                // just a slow beat for its clock.
                animating = !scene.waiting();
                if scene.waiting() && pane.beat.is_none() {
                    pane.beat = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(Duration::from_millis(500))
                            .await;
                        let _ = this.update(cx, |this, cx| {
                            for p in &mut this.panes {
                                p.beat = None;
                            }
                            cx.notify();
                        });
                    }));
                }
            }
            if scene.syntax_version != scene.buffer.version() {
                if let Some(s) = scene.syntax.as_mut() {
                    s.reparse(scene.buffer.rope());
                }
                scene.syntax_version = scene.buffer.version();
            }
        }
        if pane.scene.as_ref().is_some_and(Scene::done) && !pane.queue.is_empty() {
            self.next(ix, cx);
        }
        let pane = &mut self.panes[ix];
        if let Some(scene) = pane.scene.as_mut() {
            scene.layout(wrap.0, wrap.1);
        }

        // Follow: the user scrolling (offset moved off ours) pauses it.
        let handle = pane.scroll.0.borrow().base_handle.clone();
        let actual = -f32::from(handle.offset().y);
        if !pane.scroll_y.is_nan() && (actual - pane.scroll_y).abs() > 1. {
            pane.manual = true;
        }
        if let (Some(scene), false) = (pane.scene.as_ref(), pane.manual) {
            let view_h = f32::from(handle.bounds().size.height).max(row_h);
            let max = (scene.display_rows() as f32 * row_h - view_h).max(0.);
            let focus = scene.line_to_row(scene.focus_line());
            let target = (focus * row_h - view_h * scene.focus_at()).clamp(0., max);
            let y = if pane.scroll_y.is_nan() {
                target
            } else {
                let k = 1. - (-dt.as_secs_f32() * 12.).exp();
                pane.scroll_y + (target - pane.scroll_y) * k
            };
            let y = if (target - y).abs() < 0.5 { target } else { y };
            animating |= y != target;
            handle.set_offset(point(px(0.), px(-y)));
            pane.scroll_y = y;
        } else {
            pane.scroll_y = actual;
        }
        animating || pane.loading.is_some()
    }

    /// Drop subagent panes whose agent finished a while ago; start the
    /// clock on ones that just went quiet.
    fn collapse_finished(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let done: Vec<bool> = self.panes.iter().map(|p| !self.agent_running(p)).collect();
        let mut keep = done.iter();
        self.panes.retain(|p| {
            let done = *keep.next().unwrap_or(&false);
            p.agent.is_none()
                || !(done && p.idle() && p.finished_at.is_some_and(|t| now - t >= LINGER))
        });
        let gone: Vec<String> = self
            .agents
            .iter()
            .filter(|(id, a)| {
                a.done
                    && !self
                        .panes
                        .iter()
                        .any(|p| p.agent.as_deref() == Some(id.as_str()))
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in gone {
            self.agents.remove(&id);
        }
        for ix in 1..self.panes.len() {
            let running = self.agent_running(&self.panes[ix]);
            let pane = &mut self.panes[ix];
            if running || !pane.idle() || pane.finished_at.is_some() {
                continue;
            }
            pane.finished_at = Some(now);
            pane.linger = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(LINGER).await;
                let _ = this.update(cx, |_, cx| cx.notify());
            }));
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
    /// Text colour where the syntax gives none (terminal output is dimmer).
    fg: Option<Rgba>,
    /// Gutter text in place of the line number (a terminal's prompt).
    gutter: Option<&'static str>,
}

/// What every pane draws with this frame.
struct Look {
    t: Theme,
    mono: gpui::Font,
    font_size: f32,
    row_h: f32,
    char_w: f32,
    tab: usize,
    soft_wrap: bool,
}

impl FollowView {
    fn gutter_w(scene: Option<&Scene>, font_size: f32) -> f32 {
        scene.map_or(0., |s| {
            (s.buffer.line_count().to_string().len().max(3) as f32) * font_size * 0.62 + 22.
        })
    }

    /// Soft wrap: fit rows to the pane's text area (one frame behind a resize).
    fn wrap_cols(pane: &Pane, look: &Look) -> Option<usize> {
        look.soft_wrap.then(|| {
            let gutter_w = Self::gutter_w(pane.scene.as_ref(), look.font_size);
            let w = f32::from(pane.scroll.0.borrow().base_handle.bounds().size.width);
            let w = if w > 0. { w } else { 600. };
            ((w - gutter_w - TEXT_PAD - 2. * look.char_w) / look.char_w).max(8.) as usize
        })
    }

    fn resume_button(&self, serial: usize, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id(("follow-resume", serial))
            .px(px(6.))
            .border_1()
            .border_color(t.line)
            .cursor_pointer()
            .hover(|d| d.bg(t.highlight))
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(p) = this.panes.iter_mut().find(|p| p.serial == serial) {
                    p.manual = false;
                    p.scroll_y = -f32::from(p.scroll.0.borrow().base_handle.offset().y);
                }
                cx.notify();
            }))
            .child(label(t, "Resume", t.muted))
    }

    /// The one-agent header: what's playing, the file, its lines.
    fn single_header(&self, pane: &Pane, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let playing = pane.playing();
        div()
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
                    .bg(if playing { t.accent } else { t.raised })
                    .child(label(
                        t,
                        pane.scene.as_ref().map_or("Follow", Scene::verb),
                        if playing { t.accent_ink } else { t.muted },
                    )),
            )
            .children(pane.scene.as_ref().map(|s| {
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_color(t.fg)
                    .child(s.label.clone())
            }))
            .children(
                pane.scene
                    .as_ref()
                    .map(|s| div().text_color(t.faint).child(s.detail())),
            )
            .when(pane.scene.is_none(), |d| d.child(div().flex_1()))
            .when(!pane.queue.is_empty(), |d| {
                d.child(
                    div()
                        .text_color(t.faint)
                        .child(format!("+{}", pane.queue.len())),
                )
            })
            .when(pane.manual, |d| {
                d.child(self.resume_button(pane.serial, t, cx))
            })
    }

    /// A stacked pane's header: which agent, what it's on, running or done.
    fn pane_header(&self, pane: &Pane, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let playing = pane.playing();
        let running = self.agent_running(pane);
        let (chip, title) = match &pane.agent {
            None => ("main".to_string(), String::new()),
            Some(a) => self
                .agents
                .get(a)
                .map(|a| (a.chip.clone(), a.title.clone()))
                .unwrap_or_else(|| (follow::agent_chip(""), String::new())),
        };
        let status = match (&pane.agent, running) {
            (_, true) => "running",
            (None, false) => "idle",
            (Some(_), false) => "done",
        };
        div()
            .flex_none()
            .h(px(24.))
            .px(px(10.))
            .flex()
            .items_center()
            .gap(px(8.))
            .border_b_1()
            .border_color(t.line)
            .font_family(FONT_MONO)
            .text_size(px(11.5))
            .child(
                div()
                    .flex_none()
                    .px(px(5.))
                    .bg(if playing { t.accent } else { t.raised })
                    .child(label(t, chip, if playing { t.accent_ink } else { t.muted })),
            )
            .when(!title.is_empty(), |d| {
                d.child(
                    div()
                        .max_w(px(260.))
                        .min_w(px(0.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_color(t.muted)
                        .child(title),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_color(t.fg)
                    .children(pane.scene.as_ref().map(|s| s.label.clone())),
            )
            .children(pane.scene.as_ref().map(|s| {
                div()
                    .flex_none()
                    .text_color(t.faint)
                    .child(format!("{} {}", s.verb(), s.detail()))
            }))
            .when(!pane.queue.is_empty(), |d| {
                d.child(
                    div()
                        .flex_none()
                        .text_color(t.faint)
                        .child(format!("+{}", pane.queue.len())),
                )
            })
            .when(pane.manual, |d| {
                d.child(self.resume_button(pane.serial, t, cx))
            })
            .child(
                div()
                    .flex_none()
                    .child(label(t, status, if running { t.fg } else { t.faint })),
            )
    }

    /// Pane `ix`'s text, or a waiting note.
    fn pane_body(&mut self, ix: usize, look: &Look, cx: &mut Context<Self>) -> gpui::AnyElement {
        let t = look.t;
        let pane = &mut self.panes[ix];
        let serial = pane.serial;
        let Some(scene) = pane.scene.as_mut() else {
            let chat_off = crate::provider_auth::chat_ready(cx) == Some(false);
            let note = match &pane.agent {
                None if chat_off => "Chat is off: sign in to a provider in the chat pane",
                None => "Waiting for the agent to open a file…",
                Some(_) => "Waiting…",
            };
            return div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(t.faint)
                .font_family(FONT_MONO)
                .text_size(px(12.))
                .child(note)
                .into_any_element();
        };
        let gutter_w = Self::gutter_w(Some(scene), look.font_size);
        let rows = scene.display_rows();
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
        // A terminal: the command after a prompt, its output dimmer.
        let term = match &scene.kind {
            Kind::Term(term) => Some(term.cmd_lines),
            _ => None,
        };
        let row_look = move |ix: usize| -> RowLook {
            let mut l = RowLook {
                bg: None,
                head: false,
                caret: None,
                fg: None,
                gutter: None,
            };
            if let Some(cmd_lines) = term {
                l.gutter = Some(if ix == 0 { "$" } else { "" });
                if ix >= cmd_lines {
                    l.fg = Some(t.muted);
                }
            }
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
        let (mono, tab, char_w, row_h) = (look.mono.clone(), look.tab, look.char_w, look.row_h);
        uniform_list(
            ("follow-lines", serial),
            rows,
            cx.processor(move |this, range: Range<usize>, _, _| {
                let Some(scene) = this
                    .panes
                    .iter_mut()
                    .find(|p| p.serial == serial)
                    .and_then(|p| p.scene.as_mut())
                else {
                    return Vec::new();
                };
                if range.is_empty() {
                    return Vec::new();
                }
                // Highlight the lines these rows show.
                let lo = scene.row(range.start).line;
                let hi = scene.row(range.end - 1).line + 1;
                // A terminal: the command highlighted as shell, the output
                // tinted where a line reads as an error, warning or pass.
                let cmd_lines = match &scene.kind {
                    Kind::Term(term) => Some(term.cmd_lines),
                    _ => None,
                };
                let spans = match (&scene.kind, scene.syntax.as_mut()) {
                    (Kind::Term(term), _) => (lo..hi)
                        .map(|l| term.cmd_spans.get(l).cloned().unwrap_or_default())
                        .collect(),
                    (_, Some(s)) => s.highlight_lines(scene.buffer.rope(), lo..hi),
                    _ => vec![Vec::new(); hi - lo],
                };
                range
                    .map(|r| {
                        let row = scene.row(r);
                        let raw = scene.buffer.display_line(row.line).into_owned();
                        let sp = spans.get(row.line - lo).map(Vec::as_slice).unwrap_or(&[]);
                        let mut look = row_look(row.line);
                        if cmd_lines.is_some_and(|n| row.line >= n)
                            && let Some(tone) = follow::output_tone(&raw)
                        {
                            look.fg = Some(match tone {
                                follow::Tone::Error => t.red,
                                follow::Tone::Warn => t.yellow,
                                follow::Tone::Good => t.green,
                            });
                        }
                        render_row(
                            r, row, &raw, sp, &look, &t, &mono, tab, char_w, row_h, gutter_w,
                        )
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&pane.scroll)
        .flex_1()
        .into_any_element()
    }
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
        let mono = font(font_name.clone());
        let char_w = window
            .text_system()
            .advance(window.text_system().resolve_font(&mono), px(font_size), 'm')
            .map(|s| f32::from(s.width))
            .unwrap_or(font_size * 0.6);
        let look = Look {
            t,
            mono,
            font_size,
            row_h,
            char_w,
            tab: (cfg.tab_size as usize).max(1),
            soft_wrap: cfg.soft_wrap,
        };

        let now = Instant::now();
        let dt = self
            .last_frame
            .map(|t| now - t)
            .unwrap_or_default()
            .min(Duration::from_millis(50));
        self.last_frame = Some(now);
        self.collapse_finished(cx);
        let shown = self.panes.len().min(MAX_PANES);
        let mut animating = false;
        for ix in 0..shown {
            let cols = Self::wrap_cols(&self.panes[ix], &look);
            animating |= self.tick(ix, dt, row_h, (cols, look.tab), cx);
        }
        if animating {
            window.request_animation_frame();
        } else {
            self.last_frame = None;
        }

        let root = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.bg)
            .font_family(font_name)
            .text_size(px(font_size))
            .line_height(px(row_h));

        // One agent: a single view, as it always was.
        if self.panes.len() == 1 {
            let header = self.single_header(&self.panes[0], &t, cx);
            let body = self.pane_body(0, &look, cx);
            return root.child(header).child(body);
        }

        // Several: stacked panes, main on top, a hairline between them.
        let mut root = root;
        for ix in 0..shown {
            let header = self.pane_header(&self.panes[ix], &t, cx);
            // Nothing opened yet (the main agent only delegating): just the
            // header line, leaving the room to the agents that are.
            let empty = self.panes[ix].scene.is_none();
            let body = (!empty).then(|| self.pane_body(ix, &look, cx));
            root = root.child(
                div()
                    .map(|d| {
                        if empty {
                            d.flex_none()
                        } else {
                            d.flex_1().min_h(px(0.))
                        }
                    })
                    .flex()
                    .flex_col()
                    .when(ix > 0, |d| d.border_t_1().border_color(t.line))
                    .child(header)
                    .children(body),
            );
        }
        let more = self.panes.len() - shown;
        root.when(more > 0, |d| {
            d.child(
                div()
                    .flex_none()
                    .h(px(22.))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .border_t_1()
                    .border_color(t.line)
                    .child(label(
                        &t,
                        format!("+{more} more agent{}", if more == 1 { "" } else { "s" }),
                        t.faint,
                    )),
            )
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn render_row(
    ix: usize,
    row: Row,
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
    let fg: Hsla = look.fg.unwrap_or(t.fg).into();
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
    // A wrapped row shows only its span of the line.
    let (disp, runs) = if row.end == usize::MAX {
        (disp, runs)
    } else {
        slice_row(&disp, runs, row.start..row.end)
    };
    let caret_x = look
        .caret
        .map(|c| {
            map.get(c)
                .copied()
                .unwrap_or(map.last().copied().unwrap_or(0))
        })
        .filter(|&c| c >= row.start && (c < row.end || row.last))
        .map(|c| (c - row.start) as f32 * char_w);
    let first_piece = row.start == 0;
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
                .text_color(if look.head || look.gutter.is_some() {
                    t.accent
                } else {
                    t.faint
                })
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
                .when(first_piece, |d| {
                    d.child(match look.gutter {
                        Some(g) => SharedString::from(g),
                        None => SharedString::from((row.line + 1).to_string()),
                    })
                }),
        )
        .child(
            div()
                .flex_1()
                .h_full()
                .relative()
                .overflow_hidden()
                .pl(px(TEXT_PAD))
                .whitespace_nowrap()
                .child(StyledText::new(SharedString::from(disp)).with_runs(runs))
                .children(caret_x.map(|x| {
                    div()
                        .absolute()
                        .top(px(1.))
                        .h(px(row_h - 2.))
                        .left(px(TEXT_PAD + x - 1.))
                        .w(px(2.))
                        .bg(t.accent)
                })),
        )
        .into_any_element()
}

/// Display columns `cols` of a row's text, with its colour runs cut to match.
fn slice_row(disp: &str, runs: Vec<TextRun>, cols: Range<usize>) -> (String, Vec<TextRun>) {
    let byte = |col: usize| disp.char_indices().nth(col).map_or(disp.len(), |(b, _)| b);
    let (b0, b1) = (byte(cols.start), byte(cols.end));
    let mut out = Vec::new();
    let mut at = 0;
    for run in runs {
        let (s, e) = (at.max(b0), (at + run.len).min(b1));
        if s < e {
            out.push(TextRun { len: e - s, ..run });
        }
        at += run.len;
    }
    (disp[b0..b1].to_string(), out)
}

#[cfg(test)]
mod tests {
    use super::{Kind, Scene, short_path, slice_row};
    use gpui::{TextRun, font, hsla};
    use std::{path::Path, time::Duration};

    /// Play a scene for `secs` in 16ms frames.
    fn play(scene: &mut Scene, secs: f32) {
        for _ in 0..(secs / 0.016) as usize {
            scene.advance(Duration::from_millis(16));
        }
    }

    #[test]
    fn terminal_formats_and_highlights_the_command() {
        let mut s = Scene::shell(
            "/r".into(),
            "t3".into(),
            "cd /r && grep -rn \"needle\" crates --include=*.rs | grep -v target | sort -u | head -30",
            "Find the needle",
        );
        assert_eq!(s.label, "Find the needle");
        play(&mut s, 2.);
        assert_eq!(
            s.buffer.rope().to_string(),
            "grep -rn \"needle\" crates --include=*.rs |\n  grep -v target |\n  sort -u |\n  head -30"
        );
        let Kind::Term(term) = &s.kind else {
            panic!("a terminal")
        };
        assert_eq!(term.cmd_lines, 4);
        assert!(
            term.cmd_spans[0].iter().any(|sp| sp.cols.start == 9),
            "the quoted string is highlighted: {:?}",
            term.cmd_spans[0]
        );
    }

    #[test]
    fn terminal_types_the_command_then_scrolls_output_in() {
        let mut s = Scene::shell("/r".into(), "t1".into(), "cargo test\n", "");
        assert_eq!(s.verb(), "Running");
        play(&mut s, 1.);
        assert_eq!(s.buffer.rope().to_string(), "cargo test");
        assert!(s.waiting(), "nothing to do until output comes");
        assert!(!s.done());
        // Partial lines wait for the rest, then the end flushes them.
        s.feed("\x1b[32mok\x1b[0m 1\nok 2\npart");
        assert!(!s.waiting());
        play(&mut s, 1.);
        assert_eq!(s.buffer.rope().to_string(), "cargo test\nok 1\nok 2");
        assert!(s.waiting());
        s.feed("ial");
        s.end(true);
        play(&mut s, 1.);
        assert_eq!(
            s.buffer.rope().to_string(),
            "cargo test\nok 1\nok 2\npartial"
        );
        assert_eq!(s.verb(), "Failed");
        assert_eq!(s.detail(), "3 lines");
        assert!(s.done());
        assert!(matches!(&s.kind, Kind::Term(t) if t.cmd_lines == 1));
    }

    #[test]
    fn terminal_keeps_only_the_newest_output() {
        let mut s = Scene::shell("/r".into(), "t2".into(), "yes", "");
        let lines: String = (0..crate::follow::MAX_OUTPUT_LINES + 50)
            .map(|i| format!("{i}\n"))
            .collect();
        s.feed(&lines);
        s.end(false);
        play(&mut s, 5.);
        assert!(s.done());
        let text = s.buffer.rope().to_string();
        assert!(text.starts_with("yes\n50\n"), "{}", &text[..20]);
        assert_eq!(s.buffer.line_count(), crate::follow::MAX_OUTPUT_LINES + 1);
        assert!(s.detail().contains("last shown"));
    }

    #[test]
    fn slice_row_cuts_text_and_runs() {
        let run = |len, l| TextRun {
            len,
            font: font("Lilex"),
            color: hsla(0., 0., l, 1.),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        // "let x" in one colour, " = 1;" in another; take columns 3..7.
        let (text, runs) = slice_row("let x = 1;", vec![run(5, 0.1), run(5, 0.9)], 3..7);
        assert_eq!(text, " x =");
        assert_eq!(runs.iter().map(|r| r.len).collect::<Vec<_>>(), vec![2, 2]);
        // Multi-byte text: columns are chars, runs are bytes.
        let (text, runs) = slice_row("héllo", vec![run(6, 0.5)], 1..3);
        assert_eq!(text, "él");
        assert_eq!(runs[0].len, 3);
    }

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
