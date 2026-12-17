#![allow(dead_code)] // used by chat_view in the next change

//! Reading layout for an assistant reply: a lead paragraph, a body, then
//! heading-led sections. Pure logic over `markdown::blocks`; rendering lives
//! in `chat_view`.

use std::ops::Range;

use sai_ui::markdown::Block;

/// How a reply's blocks group for display.
#[derive(Debug, PartialEq, Eq)]
pub struct ReplyLayout {
    /// Block index of the lead paragraph.
    pub lead: Option<usize>,
    /// Blocks after the lead, before the first heading.
    pub body: Range<usize>,
    pub sections: Vec<Section>,
}

/// A heading and the blocks under it.
#[derive(Debug, PartialEq, Eq)]
pub struct Section {
    /// Heading text, markers and inline markdown stripped.
    pub label: String,
    /// Block index of the heading itself (not rendered as prose).
    pub heading: usize,
    pub blocks: Range<usize>,
}

/// Colour family a section label asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Plain,
    Good,
    Warn,
    Bad,
}

fn source<'a>(text: &'a str, block: &Block) -> &'a str {
    text[block.range.clone()].trim()
}

/// 1-6 `#` followed by whitespace or the end (so `#42` is not a heading).
fn is_heading(src: &str) -> bool {
    let hashes = src.chars().take_while(|&c| c == '#').count();
    (1..=6).contains(&hashes) && src[hashes..].chars().next().is_none_or(char::is_whitespace)
}

fn is_rule(src: &str) -> bool {
    let mut chars = src.chars().filter(|c| !c.is_whitespace());
    match chars.next() {
        Some(first @ ('-' | '*' | '_')) => src.chars().count() >= 3 && chars.all(|c| c == first),
        _ => false,
    }
}

/// A plain paragraph: not a heading, list item, fence, table, quote or rule.
fn is_plain_paragraph(src: &str, block: &Block) -> bool {
    !block.list_item && !is_heading(src) && !is_wide(src) && !src.starts_with('>') && !is_rule(src)
}

fn label_of(src: &str) -> String {
    let words: Vec<String> = src
        .trim_start_matches('#')
        .replace(['*', '`'], "")
        .split_whitespace()
        .map(|w| w.trim_matches('_').to_string())
        .filter(|w| !w.is_empty())
        .collect();
    words.join(" ")
}

/// Group `blocks` (from `markdown::blocks(text)`) into lead, body and sections.
pub fn layout(text: &str, blocks: &[Block]) -> ReplyLayout {
    let headings: Vec<usize> = (0..blocks.len())
        .filter(|&i| is_heading(source(text, &blocks[i])))
        .collect();
    let lead = blocks
        .first()
        .filter(|b| is_plain_paragraph(source(text, b), b))
        .map(|_| 0);
    let body_start = lead.map_or(0, |_| 1);
    let body_end = headings.first().copied().unwrap_or(blocks.len());
    let sections = headings
        .iter()
        .enumerate()
        .map(|(n, &h)| Section {
            label: label_of(source(text, &blocks[h])),
            heading: h,
            blocks: h + 1..headings.get(n + 1).copied().unwrap_or(blocks.len()),
        })
        .collect();
    ReplyLayout {
        lead,
        body: body_start..body_end.max(body_start),
        sections,
    }
}

/// Tone from a section label's first word.
pub fn tone(label: &str) -> Tone {
    let word = label
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_end_matches(':')
        .to_lowercase();
    match word.as_str() {
        "changed" | "fixed" | "done" | "tests" | "passed" => Tone::Good,
        "left" | "risk" | "risks" | "caveat" | "caveats" | "todo" | "note" | "notes" => Tone::Warn,
        "failed" | "failing" | "broken" => Tone::Bad,
        _ => Tone::Plain,
    }
}

/// Wrap the first sentence in `**…**` when the paragraph has more than one.
pub fn bold_lead(src: &str) -> String {
    if src.starts_with("**") {
        return src.to_string();
    }
    let mut in_code = false;
    let mut in_link = false;
    let mut chars = src.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match c {
            '`' => in_code = !in_code,
            '[' if !in_code => in_link = true,
            ']' if !in_code => in_link = false,
            '.' | '!' | '?' if !in_code && !in_link => {
                if chars.peek().is_some_and(|(_, n)| n.is_whitespace()) {
                    let end = i + c.len_utf8();
                    let rest = &src[end..];
                    if rest.trim().is_empty() {
                        return src.to_string();
                    }
                    if src[..end].contains("**") {
                        return src.to_string();
                    }
                    return format!("**{}**{}", &src[..end], rest);
                }
            }
            _ => {}
        }
    }
    src.to_string()
}

/// Code fences and tables are exempt from the reading-measure cap.
pub fn is_wide(src: &str) -> bool {
    let s = src.trim();
    s.starts_with("```") || s.starts_with("~~~") || s.starts_with('|')
}

#[cfg(test)]
mod tests {
    use super::*;
    use sai_ui::markdown::blocks;

    #[test]
    fn layout_lead_body_sections() {
        let t = "Lead one. Two.\n\nMore body.\n\n## Cause\n\nWhy.\n\n## Changed\n\n- a\n- b\n";
        let b = blocks(t);
        let l = layout(t, &b);
        assert_eq!(l.lead, Some(0));
        assert_eq!(l.body, 1..2);
        assert_eq!(l.sections.len(), 2);
        assert_eq!(l.sections[0].label, "Cause");
        assert_eq!(l.sections[0].blocks, 3..4);
        assert_eq!(l.sections[1].label, "Changed");
        assert_eq!(l.sections[1].blocks, 5..7);
    }

    #[test]
    fn layout_no_headings_is_lead_and_body() {
        let t = "Just this.\n\nAnd that.";
        let l = layout(t, &blocks(t));
        assert_eq!(l.lead, Some(0));
        assert_eq!(l.body, 1..2);
        assert!(l.sections.is_empty());
    }

    #[test]
    fn layout_heading_first_has_no_lead() {
        let t = "## Why\n\nBecause.";
        let l = layout(t, &blocks(t));
        assert_eq!(l.lead, None);
        assert_eq!(l.sections[0].label, "Why");
    }

    #[test]
    fn layout_list_first_has_no_lead() {
        let t = "- a\n- b";
        assert_eq!(layout(t, &blocks(t)).lead, None);
    }

    #[test]
    fn layout_handles_partial_heading() {
        let t = "Lead.\n\n## Ch";
        let l = layout(t, &blocks(t));
        assert_eq!(l.sections[0].label, "Ch");
        assert!(l.sections[0].blocks.is_empty());
    }

    #[test]
    fn label_strips_inline_markdown() {
        let t = "x\n\n### **Tests** `ok`\n\ny";
        assert_eq!(layout(t, &blocks(t)).sections[0].label, "Tests ok");
    }

    #[test]
    fn hash_word_is_not_heading() {
        let t = "#42 is the PR\n\n#hashtag";
        let l = layout(t, &blocks(t));
        assert!(l.sections.is_empty());
        assert_eq!(l.lead, Some(0));
        assert!(is_heading("##"));
        assert!(!is_heading("####### seven"));
    }

    #[test]
    fn label_keeps_inner_underscores() {
        let t = "x\n\n## snake_case_fn and _em_";
        assert_eq!(
            layout(t, &blocks(t)).sections[0].label,
            "snake_case_fn and em"
        );
    }

    #[test]
    fn tones() {
        assert_eq!(tone("Changed"), Tone::Good);
        assert_eq!(tone("tests:"), Tone::Good);
        assert_eq!(tone("Left to do"), Tone::Warn);
        assert_eq!(tone("FAILED"), Tone::Bad);
        assert_eq!(tone("Why"), Tone::Plain);
    }

    #[test]
    fn bold_lead_first_sentence() {
        assert_eq!(
            bold_lead("It works. Here's why."),
            "**It works.** Here's why."
        );
        assert_eq!(bold_lead("Only one sentence."), "Only one sentence.");
        assert_eq!(bold_lead("**Already.** Bold."), "**Already.** Bold.");
    }

    #[test]
    fn bold_lead_leaves_existing_bold() {
        assert_eq!(bold_lead("Fixed **it**. More."), "Fixed **it**. More.");
    }

    #[test]
    fn bold_lead_skips_periods_in_code() {
        assert_eq!(
            bold_lead("Call `a.b() x` now. Then go."),
            "**Call `a.b() x` now.** Then go."
        );
        assert_eq!(
            bold_lead("See [v1. 2](u) here. Ok."),
            "**See [v1. 2](u) here.** Ok."
        );
    }

    #[test]
    fn wide_blocks() {
        assert!(is_wide("```rust\nx\n```"));
        assert!(is_wide("| a | b |"));
        assert!(!is_wide("text"));
    }
}
