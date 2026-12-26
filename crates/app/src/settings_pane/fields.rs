//! The settings the pane edits: section, key, label, control and limits.

use sai_settings::{SettingValue, Settings, WebviewBackend};

pub enum Kind {
    Number {
        min: f64,
        max: f64,
        step: f64,
        int: bool,
    },
    Toggle,
    /// (value written, LABEL shown).
    Choice(&'static [(&'static str, &'static str)]),
    Text {
        placeholder: &'static str,
    },
    /// A list of strings, edited as one whitespace-separated line.
    Args,
}

pub struct Field {
    pub section: &'static str,
    pub key: &'static str,
    pub label: &'static str,
    pub hint: Option<&'static str>,
    /// Takes effect after a restart.
    pub restart: bool,
    pub kind: Kind,
    /// Reads the live value.
    get: Get,
}

/// How a field reads its value from [`Settings`].
enum Get {
    Bool(fn(&Settings) -> bool),
    Float(fn(&Settings) -> f32),
    Int(fn(&Settings) -> i64),
    Str(fn(&Settings) -> String),
    List(fn(&Settings) -> Vec<String>),
}

pub struct Section {
    pub title: &'static str,
    pub hint: Option<&'static str>,
    pub fields: &'static [Field],
}

impl Field {
    /// Whether the field matches a lowercase filter `q`.
    pub fn matches(&self, section: &Section, q: &str) -> bool {
        let has = |s: &str| s.to_lowercase().contains(q);
        has(self.label)
            || has(&format!("{}.{}", self.section, self.key))
            || self.hint.is_some_and(has)
            || has(section.title)
    }
}

// One constructor per control. Adding a setting to the pane is one line in
// `SECTIONS` (the setting itself lives in `sai_settings`).

const fn field(
    section: &'static str,
    key: &'static str,
    label: &'static str,
    kind: Kind,
    get: Get,
) -> Field {
    Field {
        section,
        key,
        label,
        hint: None,
        restart: false,
        kind,
        get,
    }
}

pub(super) const fn toggle(
    section: &'static str,
    key: &'static str,
    label: &'static str,
    get: fn(&Settings) -> bool,
) -> Field {
    field(section, key, label, Kind::Toggle, Get::Bool(get))
}

const fn number(
    section: &'static str,
    key: &'static str,
    label: &'static str,
    (min, max, step): (f64, f64, f64),
    get: fn(&Settings) -> f32,
) -> Field {
    let kind = Kind::Number {
        min,
        max,
        step,
        int: false,
    };
    field(section, key, label, kind, Get::Float(get))
}

const fn int(
    section: &'static str,
    key: &'static str,
    label: &'static str,
    (min, max): (f64, f64),
    get: fn(&Settings) -> i64,
) -> Field {
    let kind = Kind::Number {
        min,
        max,
        step: 1.,
        int: true,
    };
    field(section, key, label, kind, Get::Int(get))
}

const fn choice(
    section: &'static str,
    key: &'static str,
    label: &'static str,
    opts: &'static [(&'static str, &'static str)],
    get: fn(&Settings) -> String,
) -> Field {
    field(section, key, label, Kind::Choice(opts), Get::Str(get))
}

pub(super) const fn text(
    section: &'static str,
    key: &'static str,
    label: &'static str,
    placeholder: &'static str,
    get: fn(&Settings) -> String,
) -> Field {
    field(
        section,
        key,
        label,
        Kind::Text { placeholder },
        Get::Str(get),
    )
}

const fn args(
    section: &'static str,
    key: &'static str,
    label: &'static str,
    get: fn(&Settings) -> Vec<String>,
) -> Field {
    field(section, key, label, Kind::Args, Get::List(get))
}

const fn restart(mut f: Field) -> Field {
    f.restart = true;
    f
}

pub(super) const fn hint(mut f: Field, hint: &'static str) -> Field {
    f.hint = Some(hint);
    f
}

const MODEL: &str = "CLI default";

// Limits match `Settings::sanitize`.
pub const SECTIONS: &[Section] = &[
    Section {
        title: "APPEARANCE",
        hint: None,
        fields: &[
            choice(
                "ui",
                "theme",
                "Theme",
                &[("dark", "DARK"), ("light", "LIGHT"), ("system", "SYSTEM")],
                |s| s.ui.theme.clone(),
            ),
            number("ui", "font_size", "UI text size", (8., 32., 0.5), |s| {
                s.ui.font_size
            }),
            restart(toggle("ui", "custom_titlebar", "Custom title bar", |s| {
                s.ui.custom_titlebar
            })),
            hint(
                toggle("ui", "tray", "Keep running in the tray", |s| s.ui.tray),
                "Closing the last window leaves sai-rs running with an icon in the \
                 system tray: chats keep working and paired devices stay connected. \
                 The icon brings the windows back; quit from its menu.",
            ),
            hint(
                toggle("ui", "launch_at_login", "Start when you log in", |s| {
                    s.ui.launch_at_login
                }),
                "Starts in the tray when that's on, otherwise with its windows.",
            ),
        ],
    },
    Section {
        title: "EDITOR",
        hint: None,
        fields: &[
            number("editor", "font_size", "Font size", (8., 48., 0.5), |s| {
                s.editor.font_size
            }),
            number("editor", "line_height", "Line height", (8., 96., 1.), |s| {
                s.editor.line_height
            }),
            int("editor", "tab_size", "Tab size", (1., 16.), |s| {
                s.editor.tab_size as i64
            }),
            text("editor", "font_family", "Font", "Lilex", |s| {
                s.editor.font_family.clone()
            }),
            toggle("editor", "soft_wrap", "Soft wrap", |s| s.editor.soft_wrap),
            toggle("editor", "line_numbers", "Line numbers", |s| {
                s.editor.line_numbers
            }),
            toggle(
                "editor",
                "highlight_current_line",
                "Highlight current line",
                |s| s.editor.highlight_current_line,
            ),
            toggle("editor", "inline_blame", "Inline blame", |s| {
                s.editor.inline_blame
            }),
            hint(
                int("editor", "ruler", "Ruler column", (0., 400.), |s| {
                    s.editor.ruler as i64
                }),
                "0 hides it",
            ),
            choice(
                "editor",
                "show_whitespace",
                "Show whitespace",
                &[("none", "NONE"), ("trailing", "TRAILING"), ("all", "ALL")],
                |s| s.editor.show_whitespace.clone(),
            ),
            toggle("editor", "auto_indent", "Auto indent", |s| {
                s.editor.auto_indent
            }),
            toggle("editor", "insert_spaces", "Indent with spaces", |s| {
                s.editor.insert_spaces
            }),
            toggle("editor", "detect_indentation", "Detect indentation", |s| {
                s.editor.detect_indentation
            }),
            toggle(
                "editor",
                "trim_trailing_whitespace",
                "Trim trailing whitespace on save",
                |s| s.editor.trim_trailing_whitespace,
            ),
            toggle(
                "editor",
                "insert_final_newline",
                "Final newline on save",
                |s| s.editor.insert_final_newline,
            ),
            toggle("editor", "auto_save", "Auto save", |s| s.editor.auto_save),
        ],
    },
    Section {
        title: "CHAT",
        hint: None,
        fields: &[
            choice(
                "chat",
                "provider",
                "Provider",
                &[
                    ("claude", "CLAUDE"),
                    ("codex", "CODEX"),
                    ("antigravity", "ANTIGRAVITY"),
                ],
                |s| s.chat.provider.clone(),
            ),
            choice(
                "chat",
                "approvals",
                "Approvals",
                &[
                    ("ask", "ASK"),
                    ("auto-edits", "AUTO EDITS"),
                    ("bypass", "BYPASS"),
                ],
                |s| s.chat.approvals.clone(),
            ),
            choice(
                "chat",
                "send_while_busy",
                "Enter while the agent works",
                &[
                    ("queue", "QUEUE"),
                    ("inject", "INJECT"),
                    ("interrupt", "INTERRUPT"),
                ],
                |s| s.chat.send_while_busy.clone(),
            ),
            choice(
                "chat",
                "notifications",
                "Desktop notifications",
                &[
                    ("off", "OFF"),
                    ("unfocused", "UNFOCUSED"),
                    ("always", "ALWAYS"),
                ],
                |s| s.chat.notifications.clone(),
            ),
            toggle(
                "chat",
                "marquee_background_tasks",
                "Background tasks and jobs in one cycling line",
                |s| s.chat.marquee_background_tasks,
            ),
            toggle(
                "chat",
                "resume_after_restart",
                "Resume working chats after a restart",
                |s| s.chat.resume_after_restart,
            ),
            hint(
                choice(
                    "chat",
                    "swarm",
                    "Paired computers as agents",
                    &[("prefer", "PREFER"), ("suggest", "SUGGEST"), ("off", "OFF")],
                    |s| s.chat.swarm.clone(),
                ),
                "Tells agents which paired computers are online. Prefer: they hand \
                 subagent-sized work (tasks, reviews, long test runs, other OSes) to \
                 them by default. Suggest: they decide.",
            ),
            toggle("chat", "auto_title", "Summarized chat titles", |s| {
                s.chat.auto_title
            }),
            hint(
                int(
                    "chat",
                    "auto_archive_days",
                    "Archive idle chats after (days)",
                    (0., 365.),
                    |s| i64::from(s.chat.auto_archive_days),
                ),
                "Chats untouched for this long move to the Archived list. 0 = never.",
            ),
            toggle("chat", "style_hint", "Structured replies", |s| {
                s.chat.style_hint
            }),
            toggle(
                "chat",
                "worktrees",
                "Run each chat in its own worktree",
                |s| s.chat.worktrees,
            ),
            text("chat", "claude_model", "Claude model", MODEL, |s| {
                s.chat.claude_model.clone()
            }),
            args("chat", "claude_args", "Claude extra args", |s| {
                s.chat.claude_args.clone()
            }),
            text("chat", "codex_model", "Codex model", MODEL, |s| {
                s.chat.codex_model.clone()
            }),
            args("chat", "codex_args", "Codex extra args", |s| {
                s.chat.codex_args.clone()
            }),
            text(
                "chat",
                "antigravity_model",
                "Antigravity model",
                MODEL,
                |s| s.chat.antigravity_model.clone(),
            ),
            args("chat", "antigravity_args", "Antigravity extra args", |s| {
                s.chat.antigravity_args.clone()
            }),
        ],
    },
    Section {
        title: "LAYOUT",
        hint: Some("Defaults for projects without a saved layout"),
        fields: &[
            toggle("layout", "sidebar_visible", "Show sidebar", |s| {
                s.layout.sidebar_visible
            }),
            number(
                "layout",
                "sidebar_width",
                "Sidebar width",
                (120., 800., 10.),
                |s| s.layout.sidebar_width,
            ),
            number(
                "layout",
                "chat_share",
                "Chat share",
                (0.2, 0.8, 0.05),
                |s| s.layout.chat_share,
            ),
            toggle("layout", "right_visible", "Show right pane", |s| {
                s.layout.right_visible
            }),
        ],
    },
    Section {
        title: "WEB PANES",
        hint: None,
        fields: &[restart(choice(
            "webview",
            "backend",
            "Backend",
            &[("auto", "AUTO"), ("x11", "X11")],
            |s| {
                match s.webview.backend {
                    WebviewBackend::Auto => "auto",
                    WebviewBackend::X11 => "x11",
                }
                .into()
            },
        ))],
    },
    Section {
        title: "GIT",
        hint: None,
        fields: &[hint(
            text(
                "git",
                "commit_model",
                "Commit message model",
                "haiku",
                |s| s.git.commit_model.clone(),
            ),
            "Claude model for Write message",
        )],
    },
    Section {
        title: "UPDATES",
        hint: None,
        fields: &[
            toggle("update", "check", "Check for updates", |s| s.update.check),
            hint(
                toggle("update", "auto", "Update automatically when idle", |s| {
                    s.update.auto
                }),
                "For a computer left on its own: when no chat or terminal is working, \
                 nothing is unsaved and nobody has used sai-rs for 10 minutes, it installs \
                 new versions and restarts. Not for Flatpak installs.",
            ),
        ],
    },
];

/// Round away f32 noise (13.5f32 widens exactly, 0.55f32 doesn't).
fn widen(x: f32) -> SettingValue {
    SettingValue::Float((x as f64 * 1e4).round() / 1e4)
}

/// The live value of `field` in `s`.
pub fn current(field: &Field, s: &Settings) -> SettingValue {
    match field.get {
        Get::Bool(f) => SettingValue::Bool(f(s)),
        Get::Float(f) => widen(f(s)),
        Get::Int(f) => SettingValue::Int(f(s)),
        Get::Str(f) => SettingValue::Str(f(s)),
        Get::List(f) => SettingValue::List(f(s)),
    }
}

/// Parse a typed number for `kind`: snapped to whole numbers for int
/// fields, clamped to the range. `None` if it isn't a number.
pub fn parse_number(text: &str, kind: &Kind) -> Option<f64> {
    let Kind::Number { min, max, int, .. } = *kind else {
        return None;
    };
    let v: f64 = text.trim().parse().ok().filter(|v: &f64| v.is_finite())?;
    let v = if int { v.round() } else { v };
    Some(((v.clamp(min, max)) * 1e4).round() / 1e4)
}

/// One step up (`dir` > 0) or down from `value`, snapped to the step grid
/// and clamped to the field's range.
pub fn step(value: f64, kind: &Kind, dir: i32) -> f64 {
    let Kind::Number { min, max, step, .. } = *kind else {
        return value;
    };
    let q = value / step;
    let n = if dir > 0 {
        (q + 1e-6).floor() + 1.
    } else {
        (q - 1e-6).ceil() - 1.
    };
    let v = (n * step).clamp(min, max);
    (v * 1e4).round() / 1e4
}

/// Split a line into args, shell-style: whitespace separates, `"…"` and
/// `'…'` group, and a backslash escapes the next character (not in `'…'`).
pub fn parse_args(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut started = false;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if started {
                    out.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            '\'' => {
                started = true;
                cur.extend(chars.by_ref().take_while(|&c| c != '\''));
            }
            '"' => {
                started = true;
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => cur.extend(chars.next()),
                        c => cur.push(c),
                    }
                }
            }
            '\\' => {
                started = true;
                cur.extend(chars.next());
            }
            c => {
                started = true;
                cur.push(c);
            }
        }
    }
    if started {
        out.push(cur);
    }
    out
}

/// The inverse of [`parse_args`]: args with spaces or quotes are quoted.
pub fn join_args(args: &[String]) -> String {
    args.iter()
        .map(|a| {
            if !a.is_empty() && !a.chars().any(|c| c.is_whitespace() || "\"'\\".contains(c)) {
                a.clone()
            } else {
                format!("\"{}\"", a.replace('\\', "\\\\").replace('"', "\\\""))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_field_round_trips() {
        for sec in SECTIONS {
            for f in sec.fields {
                let v = match &f.kind {
                    Kind::Number { max, int: true, .. } => SettingValue::Int(*max as i64),
                    Kind::Number { max, .. } => SettingValue::Float(*max),
                    Kind::Toggle => match current(f, &Settings::default()) {
                        SettingValue::Bool(b) => SettingValue::Bool(!b),
                        _ => unreachable!(),
                    },
                    Kind::Choice(opts) => SettingValue::Str(opts.last().unwrap().0.into()),
                    Kind::Text { .. } => SettingValue::Str("zz".into()),
                    Kind::Args => SettingValue::List(vec!["--zz".into()]),
                };
                let text = sai_settings::set_in("", f.section, f.key, &v).unwrap();
                let s = Settings::parse(&text).unwrap();
                assert_eq!(current(f, &s), v, "{}.{}", f.section, f.key);
            }
        }
    }

    #[test]
    fn step_rounds_and_clamps() {
        let k = Kind::Number {
            min: 8.0,
            max: 32.0,
            step: 0.5,
            int: false,
        };
        assert_eq!(step(13.5, &k, -1), 13.0);
        assert_eq!(step(13.3, &k, 1), 13.5);
        assert_eq!(step(32.0, &k, 1), 32.0);
        assert_eq!(step(8.0, &k, -1), 8.0);
        let c = Kind::Number {
            min: 0.2,
            max: 0.8,
            step: 0.05,
            int: false,
        };
        assert_eq!(step(0.5, &c, 1), 0.55);
    }

    #[test]
    fn args_with_spaces_round_trip() {
        let args = vec![
            "--append-system-prompt".to_string(),
            "be terse".into(),
            "Bash(git log:*)".into(),
            "it's".into(),
        ];
        assert_eq!(parse_args(&join_args(&args)), args);
        assert_eq!(parse_args(r#"--a "b c" 'd e'"#), vec!["--a", "b c", "d e"]);
        assert_eq!(join_args(&["--x".into(), "y".into()]), "--x y");
    }

    #[test]
    fn typed_numbers_clamp_and_round() {
        let k = Kind::Number {
            min: 120.,
            max: 800.,
            step: 10.,
            int: false,
        };
        assert_eq!(parse_number(" 333 ", &k), Some(333.));
        assert_eq!(parse_number("9000", &k), Some(800.));
        assert_eq!(parse_number("abc", &k), None);
        assert_eq!(parse_number("NaN", &k), None);
        let i = Kind::Number {
            min: 1.,
            max: 16.,
            step: 1.,
            int: true,
        };
        assert_eq!(parse_number("3.6", &i), Some(4.));
    }

    #[test]
    fn keys_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for f in SECTIONS.iter().flat_map(|s| s.fields) {
            assert!(seen.insert((f.section, f.key)), "{}.{}", f.section, f.key);
        }
    }

    #[test]
    fn args_split_on_whitespace() {
        assert_eq!(parse_args("  --a  b\t--c "), vec!["--a", "b", "--c"]);
        assert!(parse_args("   ").is_empty());
    }
}
