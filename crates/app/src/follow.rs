//! Follow mode's brain: turns the active chat's tool calls into steps the
//! follow tab plays (reading a range of a file, an edit landing, a file
//! being written), and the timing those animations use. No UI here.

use std::{
    ops::Range,
    path::{Path, PathBuf},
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
    /// The whole file was written.
    Write,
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
pub const MAX_QUEUE: usize = 12;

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
}
