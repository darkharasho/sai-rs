//! A short formatting instruction appended to the provider's system
//! prompt so replies read well in a narrow chat pane.

use crate::ProviderKind;

/// The instruction asking for a lead line and short `##` sections.
pub const STYLE_HINT: &str = "Format replies for a narrow chat pane: open with a one-sentence answer, keep paragraphs short, and for longer replies put the detail under brief `##` headings of one or two words (for example Cause, Changed, Tests, Left).";

/// Add [`STYLE_HINT`] to a provider's extra CLI args. Claude gets it
/// appended to any `--append-system-prompt` the user already set; Codex
/// gets a `developer_instructions` override unless the user set one;
/// Antigravity has no such hook and is left alone.
pub fn with_style_hint(kind: ProviderKind, mut args: Vec<String>) -> Vec<String> {
    match kind {
        ProviderKind::Claude => {
            let at = args.iter().position(|a| a == "--append-system-prompt");
            match at {
                Some(i) if i + 1 < args.len() => {
                    args[i + 1] = format!("{}\n\n{STYLE_HINT}", args[i + 1]);
                }
                _ => {
                    args.push("--append-system-prompt".into());
                    args.push(STYLE_HINT.into());
                }
            }
        }
        ProviderKind::Codex => {
            let set = args
                .windows(2)
                .any(|w| w[0] == "-c" && w[1].starts_with("developer_instructions="));
            if !set {
                let quoted = serde_json::to_string(STYLE_HINT).unwrap_or_default();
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
        assert_eq!(a, vec!["--x".to_string(), "--append-system-prompt".into(), STYLE_HINT.into()]);
    }
    #[test]
    fn claude_merges_user_append_prompt() {
        let a = with_style_hint(
            ProviderKind::Claude,
            vec!["--append-system-prompt".into(), "be terse".into()],
        );
        assert_eq!(a.iter().filter(|s| *s == "--append-system-prompt").count(), 1);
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
    fn antigravity_untouched() {
        assert_eq!(
            with_style_hint(ProviderKind::Antigravity, vec!["a".into()]),
            vec!["a".to_string()]
        );
    }
}
