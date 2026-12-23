//! Follow mode's brain: turns the active chat's tool calls into steps the
//! follow tab plays (reading a range of a file, an edit landing, a file
//! being written), and the timing those animations use. No UI here.

use std::{
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use serde_json::Value;

/// Which lines a read covers (0-based, end exclusive).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lines {
    All,
    Range(Range<usize>),
    /// The last `n` lines (`tail`).
    Tail(usize),
}

impl Lines {
    /// Resolve against a file of `count` lines; never empty for a non-empty file.
    pub fn resolve(&self, count: usize) -> Range<usize> {
        let count = count.max(1);
        match self {
            Lines::All => 0..count,
            Lines::Range(r) => {
                let s = r.start.min(count - 1);
                s..r.end.clamp(s + 1, count)
            }
            Lines::Tail(n) => count.saturating_sub((*n).max(1))..count,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Read(Lines),
    /// `old` was replaced by `new` (played once the edit is on disk).
    Edit {
        old: String,
        new: String,
    },
    /// One hunk of a change seen by diffing the file around a tool call:
    /// `before` is the text it lands in, `at` its char offset there.
    Patch {
        before: Arc<str>,
        at: usize,
        old_chars: usize,
        new: String,
    },
    /// The whole file was written.
    Write,
    /// A shell command ran: shown as a read-only terminal (`path` is its
    /// working folder). Its output arrives separately, keyed by `id`.
    Shell {
        id: String,
        command: String,
        /// The call's description of itself (Claude's Bash), if any.
        title: String,
    },
    /// Lines changed, known from a diff (or not at all).
    Touched(Lines),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub path: PathBuf,
    pub action: Action,
}

impl Step {
    pub fn is_read(&self) -> bool {
        matches!(self.action, Action::Read(_))
    }
}

fn str_of<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| v.get(*k).and_then(Value::as_str))
        .filter(|s| !s.is_empty())
}

fn num_of(v: &Value, key: &str) -> Option<usize> {
    let x = v.get(key)?;
    x.as_u64()
        .or_else(|| x.as_str().and_then(|s| s.parse().ok()))
        .map(|n| n as usize)
}

fn resolve(cwd: &Path, p: &str) -> PathBuf {
    let p = Path::new(p);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    }
}

const PATH_KEYS: &[&str] = &[
    "file_path",
    "path",
    "filePath",
    "AbsolutePath",
    "TargetFile",
    "target_file",
    "file",
];

/// Steps to play as soon as a tool starts: reads.
pub fn on_start(name: &str, input: &Value, cwd: &Path) -> Vec<Step> {
    let path = || str_of(input, PATH_KEYS).map(|p| resolve(cwd, p));
    match name {
        "Read" => path()
            .map(|path| {
                let lines = match (num_of(input, "offset"), num_of(input, "limit")) {
                    (None, None) => Lines::All,
                    (off, lim) => {
                        let s = off.unwrap_or(1).saturating_sub(1);
                        Lines::Range(s..s + lim.unwrap_or(2000))
                    }
                };
                Step {
                    path,
                    action: Action::Read(lines),
                }
            })
            .into_iter()
            .collect(),
        "Bash" | "bash" | "shell" => str_of(input, &["command"])
            .map(|c| bash_reads(c, cwd))
            .unwrap_or_default(),
        _ => {
            let n = name.to_ascii_lowercase();
            if is_read_name(&n) {
                path()
                    .map(|path| {
                        let start = num_of(input, "StartLine").or(num_of(input, "start_line"));
                        let end = num_of(input, "EndLine").or(num_of(input, "end_line"));
                        let lines = match start {
                            Some(s) => {
                                let s = s.saturating_sub(1);
                                Lines::Range(s..end.unwrap_or(s + 200).max(s + 1))
                            }
                            None => Lines::All,
                        };
                        Step {
                            path,
                            action: Action::Read(lines),
                        }
                    })
                    .into_iter()
                    .collect()
            } else {
                Vec::new()
            }
        }
    }
}

/// The command of a shell tool call.
pub fn shell_command<'a>(name: &str, input: &'a Value) -> Option<&'a str> {
    matches!(name, "Bash" | "bash" | "shell")
        .then(|| str_of(input, &["command"]))
        .flatten()
}

/// Tool output made fit for a plain-text view: colour and cursor escapes
/// dropped, and a carriage-returned line (a progress bar) kept at its last
/// state.
pub fn clean_output(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.peek() {
                // CSI: parameters up to a final byte in @..~.
                Some('[') => {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC: up to BEL or ESC \.
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\x07' || (c == '\x1b' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                _ => {
                    chars.next();
                }
            },
            '\r' if chars.peek() == Some(&'\n') => {}
            '\r' => {
                let start = out.rfind('\n').map_or(0, |i| i + 1);
                out.truncate(start);
            }
            c if c.is_control() && c != '\n' && c != '\t' => {}
            c => out.push(c),
        }
    }
    out
}

/// How fast a shell's output scrolls in, in lines a second, with `pending`
/// lines still to show: a burst drains in about a second.
pub fn output_rate(pending: usize) -> f32 {
    (pending as f32 * 1.5).max(40.)
}

/// Most output lines a shell view keeps; older ones are cut.
pub const MAX_OUTPUT_LINES: usize = 2000;

fn is_read_name(n: &str) -> bool {
    (n.contains("read") || n.contains("view")) && !n.starts_with("mcp__")
}

fn is_write_name(n: &str) -> bool {
    ["edit", "write", "replace", "create", "patch"]
        .iter()
        .any(|w| n.contains(w))
        && !n.starts_with("mcp__")
}

/// Steps to play once a tool finished without error: edits and writes.
pub fn on_end(name: &str, input: &Value, cwd: &Path) -> Vec<Step> {
    let path = str_of(input, PATH_KEYS).map(|p| resolve(cwd, p));
    match (name, path) {
        ("Edit", Some(path)) => match (str_of(input, &["old_string"]), input.get("new_string")) {
            (Some(old), Some(Value::String(new))) => vec![Step {
                path,
                action: Action::Edit {
                    old: old.to_string(),
                    new: new.clone(),
                },
            }],
            _ => vec![Step {
                path,
                action: Action::Touched(Lines::All),
            }],
        },
        ("MultiEdit", Some(path)) => input
            .get("edits")
            .and_then(Value::as_array)
            .map(|edits| {
                edits
                    .iter()
                    .filter_map(|e| {
                        Some(Step {
                            path: path.clone(),
                            action: Action::Edit {
                                old: str_of(e, &["old_string"])?.to_string(),
                                new: e.get("new_string")?.as_str()?.to_string(),
                            },
                        })
                    })
                    .collect()
            })
            .unwrap_or_default(),
        ("Write", Some(path)) => vec![Step {
            path,
            action: Action::Write,
        }],
        // Codex's file changes: a list of {path, diff}.
        ("Edit", None) => patch_steps(input, cwd),
        (_, path) => {
            let n = name.to_ascii_lowercase();
            match path {
                Some(path) if is_write_name(&n) => vec![Step {
                    path,
                    action: Action::Touched(Lines::All),
                }],
                _ => Vec::new(),
            }
        }
    }
}

fn patch_steps(input: &Value, cwd: &Path) -> Vec<Step> {
    let changes: Vec<&Value> = match input {
        Value::Array(a) => a.iter().collect(),
        Value::Object(o) => o.values().collect(),
        _ => return Vec::new(),
    };
    changes
        .into_iter()
        .filter_map(|c| {
            let path = resolve(cwd, str_of(c, PATH_KEYS)?);
            let lines = str_of(c, &["diff", "unified_diff"])
                .and_then(first_hunk)
                .map(Lines::Range)
                .unwrap_or(Lines::All);
            Some(Step {
                path,
                action: Action::Touched(lines),
            })
        })
        .collect()
}

// ---- snapshots ------------------------------------------------------------

/// Files a tool call may change, to snapshot before it runs and diff after:
/// its path arguments, and for shell commands every path-like word (python
/// rewrites, heredocs, `sed -i` and redirects all name their files).
pub fn write_candidates(name: &str, input: &Value, cwd: &Path) -> Vec<PathBuf> {
    let n = name.to_ascii_lowercase();
    let mut out: Vec<PathBuf> = Vec::new();
    if matches!(n.as_str(), "bash" | "shell") {
        if let Some(cmd) = str_of(input, &["command"]) {
            out = shell_paths(cmd, cwd);
        }
    } else if n.starts_with("mcp__") {
        return Vec::new();
    } else if is_write_name(&n) {
        if let Some(p) = str_of(input, PATH_KEYS) {
            out.push(resolve(cwd, p));
        }
        // Codex's file changes: a list (or map) of {path, diff}.
        let changes: Vec<&Value> = match input {
            Value::Array(a) => a.iter().collect(),
            Value::Object(o) if !o.contains_key("file_path") => o.values().collect(),
            _ => Vec::new(),
        };
        out.extend(
            changes
                .into_iter()
                .filter_map(|c| str_of(c, PATH_KEYS).map(|p| resolve(cwd, p))),
        );
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|p| !skip_path(p, cwd) && seen.insert(p.clone()));
    out.truncate(MAX_SNAPSHOT_FILES);
    out
}

/// Most files snapshotted for one tool call.
pub const MAX_SNAPSHOT_FILES: usize = 24;
/// Largest file snapshotted.
pub const MAX_SNAPSHOT_BYTES: u64 = 1 << 20;

/// Build output, logs and system or scratch paths outside the project:
/// never worth showing.
fn skip_path(p: &Path, cwd: &Path) -> bool {
    let s = p.to_string_lossy();
    (!p.starts_with(cwd)
        && ["/tmp/", "/dev/", "/proc/", "/sys/"]
            .iter()
            .any(|pre| s.starts_with(pre)))
        || p.components().any(|c| {
            matches!(
                c.as_os_str().to_str(),
                Some("target" | "node_modules" | ".git")
            )
        })
        || matches!(
            p.extension().and_then(|e| e.to_str()),
            Some("log" | "out" | "lock" | "tmp")
        )
}

/// Folders a shell command `cd`s into, as a scan for what it changed
/// should cover them too (the chat's folder may be a worktree while the
/// command works in the main checkout). Leaves out `/`, home and anything
/// above `cwd`: walking those would take long and find unrelated files.
pub fn shell_dirs(cmd: &str, cwd: &Path) -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut dir = cwd.to_path_buf();
    let mut out: Vec<PathBuf> = Vec::new();
    for seg in split_segments(cmd) {
        let w = words(&seg);
        if w.first().map(String::as_str) != Some("cd") {
            continue;
        }
        let Some(d) = w.get(1) else { continue };
        dir = match d.strip_prefix("~/") {
            Some(rest) => match &home {
                Some(h) => h.join(rest),
                None => continue,
            },
            None => resolve(&dir, d),
        };
        dir = lexical(&dir);
        let broad = dir.parent().is_none()
            || home.as_ref().is_some_and(|h| same_dir(h, &dir))
            || cwd.starts_with(&dir);
        if !broad && dir.is_dir() && !out.contains(&dir) {
            out.push(dir.clone());
        }
    }
    out
}

/// `p` with `.` and `..` worked out from its words, as the shell's own `cd`
/// does (`/repo/..` is `/`, whether or not `/repo` exists).
fn lexical(p: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                // `..` of the root is the root.
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => out.push(c),
            },
            c => out.push(c),
        }
    }
    out
}

/// Path-like words in a shell command, resolved from the cwd and any `cd`.
fn shell_paths(cmd: &str, cwd: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![cwd.to_path_buf()];
    for seg in split_segments(cmd) {
        let w = words(&seg);
        if w.first().map(String::as_str) == Some("cd")
            && let Some(d) = w.get(1)
        {
            let d = resolve(dirs.last().unwrap_or(&dirs[0]), d);
            dirs.push(d);
        }
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut out = Vec::new();
    let path_char = |c: char| c.is_alphanumeric() || "_-./~+@".contains(c);
    for tok in cmd.split(|c: char| !path_char(c)) {
        let tok = tok.trim_end_matches('.');
        if tok.len() < 3 || tok.starts_with('-') || tok.contains("..") && !tok.contains('/') {
            continue;
        }
        let file = tok.rsplit('/').next().unwrap_or(tok);
        let has_ext = file.rsplit_once('.').is_some_and(|(a, e)| {
            !e.is_empty()
                && e.chars().all(char::is_alphanumeric)
                && (!a.is_empty() || file.len() > 1)
        });
        if !(has_ext || tok.contains('/')) || file.is_empty() {
            continue;
        }
        if let Some(rest) = tok.strip_prefix("~/") {
            if let Some(h) = &home {
                out.push(h.join(rest));
            }
            continue;
        }
        if Path::new(tok).is_absolute() {
            out.push(PathBuf::from(tok));
        } else {
            out.extend(dirs.iter().map(|d| d.join(tok)));
        }
    }
    out
}

/// Steps that play a file's change from `before` to `after`: each changed
/// stretch typed in place, in order. Too many stretches are merged so a big
/// rewrite still plays in a few steps.
pub fn diff_steps(path: &Path, before: &str, after: &str) -> Vec<Step> {
    use similar::{DiffOp, TextDiff};
    if before == after {
        return Vec::new();
    }
    let diff = TextDiff::configure()
        .algorithm(similar::Algorithm::Patience)
        .diff_lines(before, after);
    // Byte offsets of each line start, on both sides.
    let starts = |t: &str| -> Vec<usize> {
        let mut v = vec![0];
        v.extend(t.match_indices('\n').map(|(i, _)| i + 1));
        if *v.last().unwrap() != t.len() {
            v.push(t.len());
        }
        v
    };
    let (os, ns) = (starts(before), starts(after));
    let line_at = |v: &[usize], i: usize| v.get(i).copied().unwrap_or(*v.last().unwrap());
    // Changed line ranges (old, new), merging ones a line or two apart.
    let mut hunks: Vec<(Range<usize>, Range<usize>)> = Vec::new();
    for op in diff.ops() {
        let (o, n) = match *op {
            DiffOp::Equal { .. } => continue,
            DiffOp::Delete {
                old_index,
                old_len,
                new_index,
            } => (old_index..old_index + old_len, new_index..new_index),
            DiffOp::Insert {
                old_index,
                new_index,
                new_len,
            } => (old_index..old_index, new_index..new_index + new_len),
            DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => (
                old_index..old_index + old_len,
                new_index..new_index + new_len,
            ),
        };
        match hunks.last_mut() {
            Some((lo, ln)) if o.start <= lo.end + 2 => {
                lo.end = o.end;
                ln.end = n.end;
            }
            _ => hunks.push((o, n)),
        }
    }
    while hunks.len() > MAX_HUNKS {
        // Merge the pair with the smallest gap.
        let i = (0..hunks.len() - 1)
            .min_by_key(|&i| hunks[i + 1].0.start - hunks[i].0.end)
            .unwrap_or(0);
        let (o, n) = hunks.remove(i + 1);
        hunks[i].0.end = o.end;
        hunks[i].1.end = n.end;
    }
    let mut cur = before.to_string();
    let mut shift: isize = 0;
    let mut out = Vec::new();
    for (o, n) in hunks {
        let (ob, oe) = (line_at(&os, o.start), line_at(&os, o.end));
        let (nb, ne) = (line_at(&ns, n.start), line_at(&ns, n.end));
        let (mut old, mut new) = (&before[ob..oe], &after[nb..ne]);
        // Type only what differs inside the changed lines.
        let pre: usize = old
            .chars()
            .zip(new.chars())
            .take_while(|(a, b)| a == b)
            .map(|(a, _)| a.len_utf8())
            .sum();
        old = &old[pre..];
        new = &new[pre..];
        let suf: usize = old
            .chars()
            .rev()
            .zip(new.chars().rev())
            .take_while(|(a, b)| a == b)
            .map(|(a, _)| a.len_utf8())
            .sum();
        old = &old[..old.len() - suf];
        new = &new[..new.len() - suf];
        let start = (ob + pre).wrapping_add_signed(shift);
        if old.is_empty() && new.is_empty() {
            continue;
        }
        let snapshot: Arc<str> = Arc::from(cur.as_str());
        out.push(Step {
            path: path.to_path_buf(),
            action: Action::Patch {
                at: cur[..start].chars().count(),
                before: snapshot,
                old_chars: old.chars().count(),
                new: new.to_string(),
            },
        });
        cur.replace_range(start..start + old.len(), new);
        shift += new.len() as isize - old.len() as isize;
    }
    out
}

/// Most separate stretches played for one file per tool call.
pub const MAX_HUNKS: usize = 5;

/// New-side lines of a unified diff's first hunk (`@@ -a,b +c,d @@`).
pub fn first_hunk(diff: &str) -> Option<Range<usize>> {
    let line = diff.lines().find(|l| l.starts_with("@@"))?;
    let plus = line.split_whitespace().find(|w| w.starts_with('+'))?;
    let mut it = plus[1..].split(',');
    let start: usize = it.next()?.parse().ok()?;
    let len: usize = it.next().and_then(|n| n.parse().ok()).unwrap_or(1);
    let s = start.saturating_sub(1);
    Some(s..s + len.max(1))
}

/// Files a shell command reads with cat/head/tail/sed -n/nl, in order.
/// Understands `cd dir &&` prefixes; anything fancier is ignored.
pub fn bash_reads(cmd: &str, cwd: &Path) -> Vec<Step> {
    let mut dir = cwd.to_path_buf();
    let mut out = Vec::new();
    for seg in split_segments(cmd) {
        let words = words(&seg);
        let Some(first) = words.first() else { continue };
        // Redirects and heredocs write files rather than read them.
        if words.iter().any(|w| w.starts_with("<<") || w.contains('>')) {
            continue;
        }
        let args = &words[1..];
        let mut push = |path: PathBuf, lines: Lines| {
            out.push(Step {
                path,
                action: Action::Read(lines),
            })
        };
        match first.as_str() {
            "cd" => {
                if let Some(d) = args.first() {
                    dir = resolve(&dir, d);
                }
            }
            "cat" | "nl" | "bat" | "less" => {
                for f in file_args(args, &dir) {
                    push(f, Lines::All);
                }
            }
            "head" | "tail" => {
                let mut n = 10;
                let mut rest = Vec::new();
                let mut it = args.iter();
                while let Some(a) = it.next() {
                    if a == "-n" {
                        n = it.next().and_then(|v| v.parse().ok()).unwrap_or(n);
                    } else if let Some(v) = a.strip_prefix("-n").and_then(|v| v.parse().ok()) {
                        n = v;
                    } else if let Some(v) = a.strip_prefix('-').and_then(|v| v.parse().ok()) {
                        n = v;
                    } else {
                        rest.push(a.clone());
                    }
                }
                for f in file_args(&rest, &dir) {
                    let lines = if first == "head" {
                        Lines::Range(0..n.max(1))
                    } else {
                        Lines::Tail(n)
                    };
                    push(f, lines);
                }
            }
            "sed" if args.iter().any(|a| a == "-n") => {
                // sed -n 'A,Bp' FILE…: the script is the first non-flag word.
                let mut rest = args.iter().filter(|a| *a != "-n");
                let Some(script) = rest.next() else { continue };
                let Some(lines) = sed_range(script) else {
                    continue;
                };
                let rest: Vec<String> = rest.cloned().collect();
                for f in file_args(&rest, &dir) {
                    push(f, lines.clone());
                }
            }
            _ => {}
        }
    }
    out
}

fn file_args(args: &[String], dir: &Path) -> Vec<PathBuf> {
    args.iter()
        .filter(|a| !a.starts_with('-') && !a.contains(['<', '>', '*', '$']))
        .map(|a| resolve(dir, a))
        .collect()
}

/// `A,Bp` / `Ap` (first range of a `;`-separated script) as 0-based lines.
fn sed_range(script: &str) -> Option<Lines> {
    let first = script.split(';').next()?.trim();
    let body = first.strip_suffix('p')?;
    let mut it = body.split(',');
    let a: usize = it.next()?.trim().parse().ok()?;
    let b: usize = match it.next() {
        Some(b) if b.trim() == "$" => usize::MAX,
        Some(b) => b.trim().parse().ok()?,
        None => a,
    };
    let s = a.saturating_sub(1);
    Some(Lines::Range(s..b.max(a)))
}

/// Split on `&&`, `||`, `;` and `|` outside quotes.
fn split_segments(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = cmd.chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => {
                quote = None;
                cur.push(c);
            }
            (Some(_), c) => cur.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                cur.push(c);
            }
            (None, ';' | '|' | '\n') => {
                if c == '|' && chars.peek() == Some(&'|') {
                    chars.next();
                }
                out.push(std::mem::take(&mut cur));
            }
            (None, '&') if chars.peek() == Some(&'&') => {
                chars.next();
                out.push(std::mem::take(&mut cur));
            }
            (None, c) => cur.push(c),
        }
    }
    out.push(cur);
    out.into_iter().filter(|s| !s.trim().is_empty()).collect()
}

/// Whitespace-split words with simple quote removal.
fn words(seg: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut any = false;
    for c in seg.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => cur.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                any = true;
            }
            (None, c) if c.is_whitespace() => {
                if !cur.is_empty() || any {
                    out.push(std::mem::take(&mut cur));
                }
                any = false;
            }
            (None, c) => cur.push(c),
        }
    }
    if !cur.is_empty() || any {
        out.push(cur);
    }
    out
}

/// The chip on a subagent's pane: its type, or just "agent" when that says
/// nothing (`general-purpose`, none given).
pub fn agent_chip(kind: &str) -> String {
    match kind.trim() {
        "" | "general-purpose" => "agent".into(),
        k => k.split(':').next_back().unwrap_or(k).to_string(),
    }
}

// ---- timing ---------------------------------------------------------------

/// How long sweeping `lines` lines takes at normal speed.
pub fn read_duration(lines: usize) -> Duration {
    Duration::from_millis((lines as u64 * 14).clamp(350, 1800))
}

/// How long typing `chars` characters takes at normal speed.
pub fn type_duration(chars: usize) -> Duration {
    Duration::from_millis((chars as u64 * 6).clamp(250, 1500))
}

/// How long revealing a written file of `lines` lines takes.
pub fn write_duration(lines: usize) -> Duration {
    Duration::from_millis((lines as u64 * 8).clamp(300, 1500))
}

/// Pause on an edit's old text before it goes, and after the new text lands.
pub const EDIT_LEAD: Duration = Duration::from_millis(320);
pub const HOLD: Duration = Duration::from_millis(260);

/// Playback speed for a backlog of `queued` steps: drains a burst quickly.
pub fn speed(queued: usize) -> f32 {
    1. + queued as f32 * 0.75
}

/// Ease-out: fast start, gentle landing.
pub fn ease_out(p: f32) -> f32 {
    let p = p.clamp(0., 1.);
    1. - (1. - p) * (1. - p)
}

/// The text before an edit, given the file after it: `new`'s first
/// occurrence put back to `old`. Also returns where it sits (byte offset).
pub fn before_edit(after: &str, old: &str, new: &str) -> Option<(String, usize)> {
    if new.is_empty() {
        return None;
    }
    let at = after.find(new)?;
    let mut s = String::with_capacity(after.len() + old.len());
    s.push_str(&after[..at]);
    s.push_str(old);
    s.push_str(&after[at + new.len()..]);
    Some((s, at))
}

/// Largest backlog kept; older reads are dropped past it (edits stay).
pub const MAX_QUEUE: usize = 16;

/// Drop the oldest reads until the queue fits.
pub fn trim_queue(q: &mut std::collections::VecDeque<Step>) {
    while q.len() > MAX_QUEUE {
        match q.iter().position(Step::is_read) {
            Some(i) => {
                q.remove(i);
            }
            None => {
                q.pop_front();
            }
        }
    }
}

// ---- unnamed changes ------------------------------------------------------

/// `p` with symlinks resolved (its folder, when the file doesn't exist), so
/// paths named by a tool and paths found on disk compare equal.
pub fn real_path(p: &Path) -> PathBuf {
    if let Ok(r) = std::fs::canonicalize(p) {
        return r;
    }
    match (p.parent().map(std::fs::canonicalize), p.file_name()) {
        (Some(Ok(dir)), Some(name)) => dir.join(name),
        _ => p.to_path_buf(),
    }
}

/// Most entries walked when looking for files a command changed.
pub const MAX_SCAN: usize = 50_000;

/// Files under `roots` written at or after `since`, newest first: what a
/// command changed without naming it (`cargo fmt`, `git checkout`, a script
/// picking its own outputs). Ignored files and the paths [`skip_path`] rules
/// out are left out, and the walk stops after [`MAX_SCAN`] entries.
pub fn modified_since(roots: &[PathBuf], since: std::time::SystemTime) -> Vec<PathBuf> {
    let mut hits: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    let mut walked = 0;
    for root in roots {
        let walk = ignore::WalkBuilder::new(root)
            .hidden(false)
            .filter_entry(|e| e.file_name() != ".git")
            .build();
        for e in walk.flatten() {
            walked += 1;
            if walked > MAX_SCAN {
                break;
            }
            if !e.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            let Ok(meta) = e.metadata() else { continue };
            let Ok(at) = meta.modified() else { continue };
            if at >= since && meta.len() <= MAX_SNAPSHOT_BYTES && !skip_path(e.path(), root) {
                hits.push((at, real_path(e.path())));
            }
        }
    }
    hits.sort_by_key(|h| std::cmp::Reverse(h.0));
    let mut seen = std::collections::HashSet::new();
    hits.into_iter()
        .map(|(_, p)| p)
        .filter(|p| seen.insert(p.clone()))
        .take(MAX_SNAPSHOT_FILES)
        .collect()
}

/// Bytes of file text [`Known`] keeps.
pub const KNOWN_BYTES: usize = 16 << 20;

/// The last text seen of files the agent changed, so a change found by
/// scanning the disk diffs against what was there before it. Oldest entries
/// go first past [`KNOWN_BYTES`].
#[derive(Default)]
pub struct Known {
    map: std::collections::HashMap<PathBuf, Arc<str>>,
    order: std::collections::VecDeque<PathBuf>,
    bytes: usize,
}

impl Known {
    pub fn get(&self, p: &Path) -> Option<&Arc<str>> {
        self.map.get(p)
    }

    pub fn insert(&mut self, p: PathBuf, text: Arc<str>) {
        if let Some(old) = self.map.insert(p.clone(), text.clone()) {
            self.bytes -= old.len();
            self.order.retain(|q| q != &p);
        }
        self.bytes += text.len();
        self.order.push_back(p);
        while self.bytes > KNOWN_BYTES {
            let Some(q) = self.order.pop_front() else {
                break;
            };
            if let Some(t) = self.map.remove(&q) {
                self.bytes -= t.len();
            }
        }
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// A copy to diff against off the UI thread (the texts are shared).
    pub fn snapshot(&self) -> std::collections::HashMap<PathBuf, Arc<str>> {
        self.map.clone()
    }
}

// ---- shell display --------------------------------------------------------

/// Width past which a one-line command is broken at its `&&`, `||`, `;`
/// and `|`.
pub const COMMAND_WRAP: usize = 72;

/// Top-level `&&`, `||`, `|` and `;` in a command line (outside quotes,
/// backticks, `$(…)`/subshells and `for`/`while`/`if`/`case`/`{ }` bodies):
/// each one's byte range and text.
fn separators(line: &str) -> Vec<(Range<usize>, &'static str)> {
    let b = line.as_bytes();
    let mut out = Vec::new();
    let (mut i, mut depth, mut quote, mut tick) = (0, 0usize, None::<u8>, false);
    // Open compound commands, and whether the next word starts a command
    // (only there is `for` or `done` a keyword).
    let (mut block, mut cmd_start) = (0usize, true);
    while i < b.len() {
        let c = b[i];
        if let Some(q) = quote {
            if c == b'\\' && q == b'"' {
                i += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        let next = b.get(i + 1).copied();
        let top = block == 0 && depth == 0 && !tick;
        match c {
            b'\\' => {
                cmd_start = false;
                i += 2;
                continue;
            }
            b'\'' | b'"' => {
                quote = Some(c);
                cmd_start = false;
            }
            b'`' => tick = !tick,
            b'(' => {
                depth += 1;
                cmd_start = true;
            }
            b')' => depth = depth.saturating_sub(1),
            c if c.is_ascii_whitespace() => {}
            b'&' if next == Some(b'&') => {
                if top {
                    out.push((i..i + 2, "&&"));
                }
                cmd_start = true;
                i += 2;
                continue;
            }
            b'|' if next == Some(b'|') => {
                if top {
                    out.push((i..i + 2, "||"));
                }
                cmd_start = true;
                i += 2;
                continue;
            }
            // `>|` is a redirect, not a pipe.
            b'|' if i > 0 && b[i - 1] == b'>' => {}
            b'|' => {
                if top {
                    out.push((i..i + 1, "|"));
                }
                cmd_start = true;
            }
            // `;;` ends a case arm.
            b';' if next == Some(b';') => {
                cmd_start = true;
                i += 2;
                continue;
            }
            b';' => {
                if top {
                    out.push((i..i + 1, ";"));
                }
                cmd_start = true;
            }
            b'{' | b'}'
                if cmd_start && next.is_none_or(|n| n.is_ascii_whitespace() || n == b';') =>
            {
                if c == b'{' {
                    block += 1;
                } else {
                    block = block.saturating_sub(1);
                }
                cmd_start = c == b'{';
            }
            c if c.is_ascii_alphabetic() => {
                let end = b[i..]
                    .iter()
                    .position(|c| !(c.is_ascii_alphanumeric() || *c == b'_'))
                    .map_or(b.len(), |n| i + n);
                let word = &line[i..end];
                if cmd_start {
                    match word {
                        "for" | "while" | "until" | "if" | "case" | "select" => block += 1,
                        "done" | "fi" | "esac" => block = block.saturating_sub(1),
                        _ => {}
                    }
                }
                cmd_start = matches!(word, "do" | "then" | "else" | "elif" | "time") && cmd_start;
                i = end;
                continue;
            }
            _ => cmd_start = false,
        }
        i += 1;
    }
    out
}

fn same_dir(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| p.components().collect::<PathBuf>();
    norm(a) == norm(b)
        || matches!(
            (std::fs::canonicalize(a), std::fs::canonicalize(b)),
            (Ok(x), Ok(y)) if x == y
        )
}

/// A shell command laid out for the follow terminal. A leading `cd` into the
/// folder it already runs in is dropped, and a long one-liner is broken
/// after each `&&`, `||` and `|` (continuations indented) and at each `;`.
/// The result is still valid shell, so it highlights as such.
pub fn format_command(cmd: &str, cwd: &Path) -> String {
    let mut cmd = cmd.trim();
    while let Some(target) = cmd.lines().next().and_then(|l| l.strip_prefix("cd ")) {
        let Some((r, sep)) = separators(cmd.lines().next().unwrap_or(""))
            .into_iter()
            .next()
        else {
            break;
        };
        let dir = words(&target[..r.start - 3]);
        if !matches!(sep, "&&" | ";") || dir.len() != 1 || !same_dir(&resolve(cwd, &dir[0]), cwd) {
            break;
        }
        cmd = cmd[r.end..].trim_start();
    }
    if cmd.contains('\n') || cmd.chars().count() <= COMMAND_WRAP {
        return cmd.to_string();
    }
    let mut out = String::new();
    let mut at = 0;
    let mut cont = false;
    for (r, sep) in separators(cmd) {
        if cont {
            out.push_str("  ");
        }
        out.push_str(cmd[at..r.start].trim());
        if sep != ";" {
            out.push(' ');
            out.push_str(sep);
        }
        out.push('\n');
        cont = sep != ";";
        at = r.end;
    }
    if cont {
        out.push_str("  ");
    }
    out.push_str(cmd[at..].trim());
    out.trim_end().to_string()
}

/// How a line of command output reads at a glance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Error,
    Warn,
    Good,
}

/// Errors, warnings and passes in command output (compilers, test runners,
/// git), by how the line starts or ends.
pub fn output_tone(line: &str) -> Option<Tone> {
    let l = line.trim();
    let starts = |ps: &[&str]| ps.iter().any(|p| l.starts_with(p));
    if starts(&[
        "error", "Error", "ERROR", "FAIL", "fatal:", "panicked", "✗", "×",
    ]) || l.contains("panicked at")
        || l.ends_with("... FAILED")
        || l.starts_with("test result: FAILED")
    {
        Some(Tone::Error)
    } else if starts(&["warning", "Warning", "WARN"]) {
        Some(Tone::Warn)
    } else if l.ends_with("... ok") || starts(&["test result: ok", "✓", "✔", "PASS", "Finished "])
    {
        Some(Tone::Good)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cwd() -> PathBuf {
        PathBuf::from("/repo")
    }

    #[test]
    fn claude_read_with_range() {
        let s = on_start(
            "Read",
            &json!({"file_path": "/repo/a.rs", "offset": 10, "limit": 5}),
            &cwd(),
        );
        assert_eq!(
            s,
            vec![Step {
                path: "/repo/a.rs".into(),
                action: Action::Read(Lines::Range(9..14)),
            }]
        );
        let s = on_start("Read", &json!({"file_path": "b.rs"}), &cwd());
        assert_eq!(s[0].path, PathBuf::from("/repo/b.rs"));
        assert_eq!(s[0].action, Action::Read(Lines::All));
    }

    #[test]
    fn bash_reads_sed_head_cat_and_cd() {
        let s = bash_reads(
            "cd crates && sed -n '120,180p' app/src/x.rs; head -n 40 y.rs | cat z.rs",
            &cwd(),
        );
        assert_eq!(
            s,
            vec![
                Step {
                    path: "/repo/crates/app/src/x.rs".into(),
                    action: Action::Read(Lines::Range(119..180)),
                },
                Step {
                    path: "/repo/crates/y.rs".into(),
                    action: Action::Read(Lines::Range(0..40)),
                },
                Step {
                    path: "/repo/crates/z.rs".into(),
                    action: Action::Read(Lines::All),
                },
            ]
        );
        assert!(bash_reads("grep -n foo src/*.rs", &cwd()).is_empty());
        assert!(bash_reads("cat <<EOF > out.txt", &cwd()).is_empty());
        assert_eq!(
            bash_reads("tail -20 log.txt", &cwd())[0].action,
            Action::Read(Lines::Tail(20))
        );
    }

    #[test]
    fn edits_and_writes_play_at_end() {
        let s = on_end(
            "Edit",
            &json!({"file_path": "/repo/a.rs", "old_string": "a", "new_string": "b"}),
            &cwd(),
        );
        assert_eq!(
            s[0].action,
            Action::Edit {
                old: "a".into(),
                new: "b".into()
            }
        );
        assert!(on_start("Edit", &json!({"file_path": "/repo/a.rs"}), &cwd()).is_empty());
        let m = on_end(
            "MultiEdit",
            &json!({"file_path": "/repo/a.rs", "edits": [
                {"old_string": "a", "new_string": "b"},
                {"old_string": "c", "new_string": "d"}
            ]}),
            &cwd(),
        );
        assert_eq!(m.len(), 2);
        let w = on_end(
            "Write",
            &json!({"file_path": "n.rs", "content": "x"}),
            &cwd(),
        );
        assert_eq!(w[0].action, Action::Write);
    }

    #[test]
    fn codex_changes_use_their_hunks() {
        let s = on_end(
            "Edit",
            &json!([{"path": "src/a.rs", "kind": {"type": "update"},
                     "diff": "--- a\n+++ b\n@@ -3,2 +5,4 @@\n x"}]),
            &cwd(),
        );
        assert_eq!(
            s,
            vec![Step {
                path: "/repo/src/a.rs".into(),
                action: Action::Touched(Lines::Range(4..8)),
            }]
        );
    }

    /// Play `steps` over `before` and check they land on `after`.
    fn replay(before: &str, steps: &[Step]) -> String {
        let mut text = before.to_string();
        for s in steps {
            let Action::Patch {
                before,
                at,
                old_chars,
                new,
            } = &s.action
            else {
                panic!("not a patch: {s:?}");
            };
            assert_eq!(
                **before, *text,
                "each step starts from the last one's result"
            );
            let chars: Vec<char> = text.chars().collect();
            let mut next: String = chars[..*at].iter().collect();
            next.push_str(new);
            next.extend(&chars[at + old_chars..]);
            text = next;
        }
        text
    }

    #[test]
    fn diffs_play_as_typed_hunks() {
        let before = "fn a() {\n    1\n}\n\nfn b() {}\n\n\n\nfn c() { \"é\" }\n";
        let after = "fn a() {\n    2\n}\n\nfn b() {}\n\n\n\nfn c() { \"ü\" }\nfn d() {}\n";
        let s = diff_steps(Path::new("/r/x.rs"), before, after);
        assert_eq!(s.len(), 2, "{s:?}");
        assert!(matches!(&s[0].action, Action::Patch { old_chars: 1, new, .. } if new == "2"));
        assert_eq!(replay(before, &s), after);
        assert!(diff_steps(Path::new("/r/x.rs"), "same", "same").is_empty());
        // Many scattered changes merge down to a few steps.
        let before: String = (0..100).map(|i| format!("line {i}\n")).collect();
        let after = before.replace("line 1", "LINE 1").replace('5', "five");
        let s = diff_steps(Path::new("/r/x.txt"), &before, &after);
        assert!(s.len() <= MAX_HUNKS);
        assert_eq!(replay(&before, &s), after);
        // Deleting everything and writing into an empty file.
        assert_eq!(
            replay("a\nb\n", &diff_steps(Path::new("/r/x"), "a\nb\n", "")),
            ""
        );
        assert_eq!(
            replay("", &diff_steps(Path::new("/r/x"), "", "new\n")),
            "new\n"
        );
    }

    #[test]
    fn shell_commands_name_the_files_they_write() {
        let c = write_candidates(
            "Bash",
            &json!({"command": "cd crates && python3 - <<'EOF'\np='app/src/a.rs'\ns=open(p).read()\nEOF\nsed -i 's/x/y/' ../README.md && cargo build > build.log 2>&1"}),
            &cwd(),
        );
        assert!(
            c.contains(&PathBuf::from("/repo/crates/app/src/a.rs")),
            "{c:?}"
        );
        assert!(
            c.contains(&PathBuf::from("/repo/crates/../README.md")),
            "{c:?}"
        );
        assert!(!c.iter().any(|p| p.ends_with("build.log")), "{c:?}");
        assert!(!c.iter().any(|p| p.ends_with("1")), "{c:?}");
        let e = write_candidates("Edit", &json!({"file_path": "a.rs"}), &cwd());
        assert_eq!(e, vec![PathBuf::from("/repo/a.rs")]);
        let x = write_candidates("Edit", &json!([{"path": "b.rs", "diff": ""}]), &cwd());
        assert_eq!(x, vec![PathBuf::from("/repo/b.rs")]);
        assert!(write_candidates("Read", &json!({"file_path": "a.rs"}), &cwd()).is_empty());
    }

    #[test]
    fn shell_output_is_cleaned_for_display() {
        assert_eq!(
            clean_output("\x1b[1;32mok\x1b[0m\r\nbar 10%\rbar 100%\n\x1b]0;title\x07done"),
            "ok\nbar 100%\ndone"
        );
        assert_eq!(shell_command("Bash", &json!({"command": "ls"})), Some("ls"));
        assert_eq!(shell_command("Read", &json!({"command": "ls"})), None);
    }

    #[test]
    fn line_ranges_clamp_to_the_file() {
        assert_eq!(Lines::Range(90..120).resolve(100), 90..100);
        assert_eq!(Lines::Range(200..220).resolve(100), 99..100);
        assert_eq!(Lines::Tail(10).resolve(5), 0..5);
        assert_eq!(Lines::All.resolve(0), 0..1);
    }

    #[test]
    fn edit_is_reversed_from_the_file_on_disk() {
        let (before, at) = before_edit("fn a() { 2 }", "1", "2").unwrap();
        assert_eq!(before, "fn a() { 1 }");
        assert_eq!(at, 9);
        assert!(before_edit("x", "y", "").is_none());
        assert!(before_edit("x", "y", "z").is_none());
    }

    #[test]
    fn agent_chips() {
        assert_eq!(agent_chip("general-purpose"), "agent");
        assert_eq!(agent_chip(""), "agent");
        assert_eq!(agent_chip("Explore"), "Explore");
        assert_eq!(
            agent_chip("code-simplifier:code-simplifier"),
            "code-simplifier"
        );
    }

    #[test]
    fn backlog_drops_reads_first() {
        let mut q: std::collections::VecDeque<Step> = (0..MAX_QUEUE + 3)
            .map(|i| Step {
                path: format!("/{i}").into(),
                action: if i == 0 {
                    Action::Write
                } else {
                    Action::Read(Lines::All)
                },
            })
            .collect();
        trim_queue(&mut q);
        assert_eq!(q.len(), MAX_QUEUE);
        assert_eq!(q[0].action, Action::Write);
    }

    #[test]
    fn commands_drop_the_cd_into_their_own_folder() {
        assert_eq!(
            format_command("cd /repo && cargo test", &cwd()),
            "cargo test"
        );
        assert_eq!(format_command("cd /repo/ ; ls", &cwd()), "ls");
        // Somewhere else: kept.
        assert_eq!(format_command("cd /other && ls", &cwd()), "cd /other && ls");
        // A heredoc after the cd survives intact.
        assert_eq!(
            format_command("cd /repo && cat > a.rs <<'EOF'\nfn a() {}\nEOF", &cwd()),
            "cat > a.rs <<'EOF'\nfn a() {}\nEOF"
        );
    }

    #[test]
    fn long_commands_break_at_their_operators() {
        let cmd = "grep -rn \"a && b | c\" crates --include=*.rs | grep -v target | head -30 && echo done; ls";
        assert_eq!(
            format_command(cmd, &cwd()),
            "grep -rn \"a && b | c\" crates --include=*.rs |\n  grep -v target |\n  head -30 &&\n  echo done\nls"
        );
        // Short ones stay on one line; `$(…)` and `||` are respected.
        assert_eq!(format_command("a | b", &cwd()), "a | b");
        let seps: Vec<&str> = separators("x $(a | b) || y >| z")
            .into_iter()
            .map(|(_, s)| s)
            .collect();
        assert_eq!(seps, vec!["||"]);
        // Loops and groups stay whole; `echo done` is no keyword.
        let seps: Vec<&str> = separators(
            "for f in a b; do echo $f; done && { x; y; } | z; echo done; if t; then u; fi",
        )
        .into_iter()
        .map(|(_, s)| s)
        .collect();
        assert_eq!(seps, vec!["&&", "|", ";", ";"]);
    }

    #[test]
    fn shell_dirs_are_its_cd_targets() {
        let tmp = std::env::temp_dir();
        // `..` is worked out as the shell does, so `/repo/..` is the root
        // (on Windows too, where `C:\repo\..` is a folder even without
        // `C:\repo`).
        let cmd = format!(
            "cd {0} && ls; cd / && ls; cd /repo/.. && ls; cd {0}/nope/.. && ls",
            tmp.display()
        );
        assert_eq!(shell_dirs(&cmd, &cwd()), vec![tmp]);
    }

    #[test]
    fn output_lines_get_a_tone() {
        assert_eq!(
            output_tone("error[E0308]: mismatched types"),
            Some(Tone::Error)
        );
        assert_eq!(output_tone("test a::b ... FAILED"), Some(Tone::Error));
        assert_eq!(output_tone("warning: unused variable"), Some(Tone::Warn));
        assert_eq!(output_tone("test a::b ... ok"), Some(Tone::Good));
        assert_eq!(output_tone("test result: ok. 3 passed"), Some(Tone::Good));
        assert_eq!(output_tone("src/main.rs:3: let error = 1;"), None);
    }

    #[test]
    fn known_texts_forget_the_oldest_past_the_budget() {
        let mut k = Known::default();
        let big: Arc<str> = Arc::from("x".repeat(KNOWN_BYTES / 2 + 1));
        k.insert("/a".into(), big.clone());
        k.insert("/b".into(), big.clone());
        assert!(k.get(Path::new("/a")).is_none());
        assert!(k.get(Path::new("/b")).is_some());
        // Replacing an entry doesn't count it twice.
        k.insert("/b".into(), Arc::from("y"));
        k.insert("/c".into(), big);
        assert!(k.get(Path::new("/b")).is_some());
    }

    #[test]
    fn scan_finds_files_written_since_a_time() {
        let dir = std::env::temp_dir().join(format!("sai-follow-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("target")).unwrap();
        std::fs::write(dir.join("src/old.rs"), "old").unwrap();
        let since = std::time::SystemTime::now();
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(dir.join("src/new.rs"), "new").unwrap();
        std::fs::write(dir.join("target/out.rs"), "build").unwrap();
        let found = modified_since(std::slice::from_ref(&dir), since);
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].ends_with("src/new.rs"));
    }
}
