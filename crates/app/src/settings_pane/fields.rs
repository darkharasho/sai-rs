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
}

pub struct Section {
    pub title: &'static str,
    pub hint: Option<&'static str>,
    pub fields: &'static [Field],
}

const fn field(section: &'static str, key: &'static str, label: &'static str, kind: Kind) -> Field {
    Field {
        section,
        key,
        label,
        hint: None,
        restart: false,
        kind,
    }
}

const fn num(min: f64, max: f64, step: f64) -> Kind {
    Kind::Number {
        min,
        max,
        step,
        int: false,
    }
}

const fn restart(mut f: Field) -> Field {
    f.restart = true;
    f
}

const MODEL: Kind = Kind::Text {
    placeholder: "CLI default",
};

// Limits match `Settings::sanitize`.
pub const SECTIONS: &[Section] = &[
    Section {
        title: "APPEARANCE",
        hint: None,
        fields: &[
            field("ui", "font_size", "Chat text size", num(8., 32., 0.5)),
            field("ui", "mono_size", "UI mono size", num(8., 32., 0.5)),
            restart(field(
                "ui",
                "custom_titlebar",
                "Custom title bar",
                Kind::Toggle,
            )),
        ],
    },
    Section {
        title: "EDITOR",
        hint: None,
        fields: &[
            field("editor", "font_size", "Font size", num(8., 48., 0.5)),
            field("editor", "line_height", "Line height", num(8., 96., 1.)),
            field(
                "editor",
                "tab_size",
                "Tab size",
                Kind::Number {
                    min: 1.,
                    max: 16.,
                    step: 1.,
                    int: true,
                },
            ),
            field(
                "editor",
                "font_family",
                "Font",
                Kind::Text {
                    placeholder: "Lilex",
                },
            ),
            field("editor", "soft_wrap", "Soft wrap", Kind::Toggle),
            field("editor", "line_numbers", "Line numbers", Kind::Toggle),
            field(
                "editor",
                "highlight_current_line",
                "Highlight current line",
                Kind::Toggle,
            ),
            field("editor", "inline_blame", "Inline blame", Kind::Toggle),
            field(
                "editor",
                "ruler",
                "Ruler column",
                Kind::Number {
                    min: 0.,
                    max: 400.,
                    step: 1.,
                    int: true,
                },
            ),
            field(
                "editor",
                "show_whitespace",
                "Show whitespace",
                Kind::Choice(&[("none", "NONE"), ("trailing", "TRAILING"), ("all", "ALL")]),
            ),
            field("editor", "auto_indent", "Auto indent", Kind::Toggle),
            field(
                "editor",
                "insert_spaces",
                "Indent with spaces",
                Kind::Toggle,
            ),
            field(
                "editor",
                "detect_indentation",
                "Detect indentation",
                Kind::Toggle,
            ),
            field(
                "editor",
                "trim_trailing_whitespace",
                "Trim trailing whitespace on save",
                Kind::Toggle,
            ),
            field(
                "editor",
                "insert_final_newline",
                "Final newline on save",
                Kind::Toggle,
            ),
            field("editor", "auto_save", "Auto save", Kind::Toggle),
        ],
    },
    Section {
        title: "CHAT",
        hint: None,
        fields: &[
            field(
                "chat",
                "provider",
                "Provider",
                Kind::Choice(&[
                    ("claude", "CLAUDE"),
                    ("codex", "CODEX"),
                    ("antigravity", "ANTIGRAVITY"),
                ]),
            ),
            field(
                "chat",
                "approvals",
                "Approvals",
                Kind::Choice(&[
                    ("ask", "ASK"),
                    ("auto-edits", "AUTO EDITS"),
                    ("bypass", "BYPASS"),
                ]),
            ),
            field(
                "chat",
                "send_while_busy",
                "Enter while the agent works",
                Kind::Choice(&[("queue", "QUEUE"), ("interrupt", "INTERRUPT")]),
            ),
            field(
                "chat",
                "notifications",
                "Desktop notifications",
                Kind::Choice(&[
                    ("off", "OFF"),
                    ("unfocused", "UNFOCUSED"),
                    ("always", "ALWAYS"),
                ]),
            ),
            field(
                "chat",
                "marquee_background_tasks",
                "Scroll long background tasks",
                Kind::Toggle,
            ),
            field("chat", "auto_title", "Summarized chat titles", Kind::Toggle),
            field("chat", "worktrees", "Run each chat in its own worktree", Kind::Toggle),
            field("chat", "claude_model", "Claude model", MODEL),
            field("chat", "claude_args", "Claude extra args", Kind::Args),
            field("chat", "codex_model", "Codex model", MODEL),
            field("chat", "codex_args", "Codex extra args", Kind::Args),
            field("chat", "antigravity_model", "Antigravity model", MODEL),
            field(
                "chat",
                "antigravity_args",
                "Antigravity extra args",
                Kind::Args,
            ),
        ],
    },
    Section {
        title: "LAYOUT",
        hint: Some("Defaults for projects without a saved layout"),
        fields: &[
            field("layout", "sidebar_visible", "Show sidebar", Kind::Toggle),
            field(
                "layout",
                "sidebar_width",
                "Sidebar width",
                num(120., 800., 10.),
            ),
            field("layout", "chat_share", "Chat share", num(0.2, 0.8, 0.05)),
            field("layout", "right_visible", "Show right pane", Kind::Toggle),
        ],
    },
    Section {
        title: "WEB PANES",
        hint: None,
        fields: &[restart(field(
            "webview",
            "backend",
            "Backend",
            Kind::Choice(&[("auto", "AUTO"), ("x11", "X11")]),
        ))],
    },
    Section {
        title: "UPDATES",
        hint: None,
        fields: &[field("update", "check", "Check for updates", Kind::Toggle)],
    },
];

/// Round away f32 noise (13.5f32 widens exactly, 0.55f32 doesn't).
fn widen(x: f32) -> SettingValue {
    SettingValue::Float((x as f64 * 1e4).round() / 1e4)
}

/// The live value of `field` in `s`.
pub fn current(field: &Field, s: &Settings) -> SettingValue {
    use SettingValue::*;
    match (field.section, field.key) {
        ("ui", "font_size") => widen(s.ui.font_size),
        ("ui", "mono_size") => widen(s.ui.mono_size),
        ("ui", "custom_titlebar") => Bool(s.ui.custom_titlebar),
        ("editor", "font_size") => widen(s.editor.font_size),
        ("editor", "line_height") => widen(s.editor.line_height),
        ("editor", "tab_size") => Int(s.editor.tab_size as i64),
        ("editor", "font_family") => Str(s.editor.font_family.clone()),
        ("editor", "soft_wrap") => Bool(s.editor.soft_wrap),
        ("editor", "line_numbers") => Bool(s.editor.line_numbers),
        ("editor", "highlight_current_line") => Bool(s.editor.highlight_current_line),
        ("editor", "inline_blame") => Bool(s.editor.inline_blame),
        ("editor", "ruler") => Int(s.editor.ruler as i64),
        ("editor", "show_whitespace") => Str(s.editor.show_whitespace.clone()),
        ("editor", "auto_indent") => Bool(s.editor.auto_indent),
        ("editor", "insert_spaces") => Bool(s.editor.insert_spaces),
        ("editor", "detect_indentation") => Bool(s.editor.detect_indentation),
        ("editor", "trim_trailing_whitespace") => Bool(s.editor.trim_trailing_whitespace),
        ("editor", "insert_final_newline") => Bool(s.editor.insert_final_newline),
        ("editor", "auto_save") => Bool(s.editor.auto_save),
        ("chat", "provider") => Str(s.chat.provider.clone()),
        ("chat", "approvals") => Str(s.chat.approvals.clone()),
        ("chat", "send_while_busy") => Str(s.chat.send_while_busy.clone()),
        ("chat", "notifications") => Str(s.chat.notifications.clone()),
        ("chat", "marquee_background_tasks") => Bool(s.chat.marquee_background_tasks),
        ("chat", "auto_title") => Bool(s.chat.auto_title),
        ("chat", "worktrees") => Bool(s.chat.worktrees),
        ("chat", "claude_model") => Str(s.chat.claude_model.clone()),
        ("chat", "codex_model") => Str(s.chat.codex_model.clone()),
        ("chat", "antigravity_model") => Str(s.chat.antigravity_model.clone()),
        ("chat", "claude_args") => List(s.chat.claude_args.clone()),
        ("chat", "codex_args") => List(s.chat.codex_args.clone()),
        ("chat", "antigravity_args") => List(s.chat.antigravity_args.clone()),
        ("layout", "sidebar_visible") => Bool(s.layout.sidebar_visible),
        ("layout", "sidebar_width") => widen(s.layout.sidebar_width),
        ("layout", "chat_share") => widen(s.layout.chat_share),
        ("layout", "right_visible") => Bool(s.layout.right_visible),
        ("webview", "backend") => Str(match s.webview.backend {
            WebviewBackend::Auto => "auto",
            WebviewBackend::X11 => "x11",
        }
        .into()),
        ("update", "check") => Bool(s.update.check),
        (sec, key) => unreachable!("no setting {sec}.{key}"),
    }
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
    fn args_split_on_whitespace() {
        assert_eq!(parse_args("  --a  b\t--c "), vec!["--a", "b", "--c"]);
        assert!(parse_args("   ").is_empty());
    }
}
