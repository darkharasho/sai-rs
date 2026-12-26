//! A short formatting instruction appended to the provider's system
//! prompt so replies read well in a narrow chat pane.

use crate::ProviderKind;

/// The instruction asking for a lead line and short `##` sections.
pub const STYLE_HINT: &str = "Format replies for a narrow chat pane: open with a one-sentence answer, keep paragraphs short, and for longer replies put the detail under brief `##` headings of one or two words (for example Cause, Changed, Tests, Left).";

/// What the agent should know about the editor it runs in. Clients list
/// MCP tools by name only until they look one up, so without this agents
/// write a checklist to a file the user then has to find.
pub const EDITOR_HINT: &str = "You are in a chat pane of the sai-rs editor, and its `sai-rs` MCP tools act on the editor beside the chat (look their schemas up if they aren't loaded). When the user should follow, tick or keep a checklist, plan or list of steps, write it with canvas_write, not to a .md file: it opens as a live page they can tick. When they ask to see or open a file, or you want them to look at a place in one, call open_file. In replies write file references as `path/from/project/root.ext:line`; they open in the editor when clicked.";

/// Add [`STYLE_HINT`] to a provider's extra CLI args. Claude gets it
/// appended to any `--append-system-prompt` the user already set; Codex
/// gets a `developer_instructions` override unless the user set one;
/// Antigravity has no such hook and is left alone.
pub fn with_style_hint(kind: ProviderKind, args: Vec<String>) -> Vec<String> {
    with_system_text(kind, args, STYLE_HINT)
}

/// Add `text` to the provider's system prompt the way [`with_style_hint`]
/// adds its hint. Call once with everything sai-rs adds (Codex takes one
/// `developer_instructions`).
pub fn with_system_text(kind: ProviderKind, mut args: Vec<String>, text: &str) -> Vec<String> {
    match kind {
        ProviderKind::Claude => {
            const FLAG: &str = "--append-system-prompt";
            let at = args
                .iter()
                .position(|a| a == FLAG || a.starts_with("--append-system-prompt="));
            match at {
                Some(i) if args[i] != FLAG => {
                    args[i] = format!("{}\n\n{text}", args[i]);
                }
                Some(i) if i + 1 < args.len() => {
                    args[i + 1] = format!("{}\n\n{text}", args[i + 1]);
                }
                _ => {
                    args.push("--append-system-prompt".into());
                    args.push(text.into());
                }
            }
        }
        ProviderKind::Codex => {
            const KEY: &str = "developer_instructions=";
            let set = args
                .windows(2)
                .any(|w| (w[0] == "-c" || w[0] == "--config") && w[1].starts_with(KEY))
                || args.iter().any(|a| {
                    a.strip_prefix("--config=")
                        .or_else(|| a.strip_prefix("-c="))
                        .is_some_and(|v| v.starts_with(KEY))
                });
            if !set {
                let quoted = serde_json::to_string(text).unwrap_or_default();
                args.push("-c".into());
                args.push(format!("developer_instructions={quoted}"));
            }
        }
        ProviderKind::Antigravity => {}
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_appends_hint() {
        let a = with_style_hint(ProviderKind::Claude, vec!["--x".into()]);
        assert_eq!(
            a,
            vec![
                "--x".to_string(),
                "--append-system-prompt".into(),
                STYLE_HINT.into()
            ]
        );
    }
    #[test]
    fn claude_merges_user_append_prompt() {
        let a = with_style_hint(
            ProviderKind::Claude,
            vec!["--append-system-prompt".into(), "be terse".into()],
        );
        assert_eq!(
            a.iter().filter(|s| *s == "--append-system-prompt").count(),
            1
        );
        assert_eq!(a[1], format!("be terse\n\n{STYLE_HINT}"));
    }
    #[test]
    fn codex_adds_developer_instructions() {
        let a = with_style_hint(ProviderKind::Codex, vec![]);
        assert_eq!(a[0], "-c");
        assert!(a[1].starts_with("developer_instructions=\"Format replies"));
    }
    #[test]
    fn codex_respects_user_instructions() {
        let v = vec!["-c".to_string(), "developer_instructions=\"mine\"".into()];
        assert_eq!(with_style_hint(ProviderKind::Codex, v.clone()), v);
    }
    #[test]
    fn claude_merges_user_append_prompt_eq_form() {
        let a = with_style_hint(
            ProviderKind::Claude,
            vec!["--append-system-prompt=be terse".into()],
        );
        let hits: Vec<_> = a
            .iter()
            .filter(|s| s.starts_with("--append-system-prompt"))
            .collect();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].ends_with(STYLE_HINT));
        assert!(hits[0].contains("be terse"));
    }
    #[test]
    fn codex_respects_user_config_long_flag() {
        let v = vec![
            "--config".to_string(),
            "developer_instructions=\"mine\"".into(),
        ];
        assert_eq!(with_style_hint(ProviderKind::Codex, v.clone()), v);
        let v = vec!["--config=developer_instructions=\"mine\"".to_string()];
        assert_eq!(with_style_hint(ProviderKind::Codex, v.clone()), v);
    }
    #[test]
    fn antigravity_untouched() {
        assert_eq!(
            with_style_hint(ProviderKind::Antigravity, vec!["a".into()]),
            vec!["a".to_string()]
        );
    }
}
