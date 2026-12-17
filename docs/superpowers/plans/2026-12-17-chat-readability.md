# Chat Readability Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make assistant replies scannable (lead, capped measure, dimmer body, labelled sections hanging off a tree spine) and set user messages on a full-width raised band. A setting controls a short instruction that asks providers for this shape.

**Architecture:** A pure layout module splits a reply's `markdown::blocks` into lead, pre-section body and headed sections, and classifies label tones. `ChatView::assistant_body` renders that layout and reuses the existing per-block markdown rendering, so comments, selection and hooks keep working. A dimmer body colour is applied by passing a `Theme` copy with `fg` swapped. A pure function in `sai-chat` adds the instruction to provider args.

**Tech Stack:** Rust, gpui, pulldown-cmark (via `sai_ui::markdown`), serde/toml settings.

**Spec:** `docs/superpowers/specs/2026-12-17-chat-readability-design.md`

## Global Constraints

- Builds run in the `fedora44-build` distrobox: `distrobox enter fedora44-build -- bash -c 'cd <worktree> && cargo build -j 4'` (same for `cargo test`).
- GUI checks only on the hidden display via `scripts/headless.sh` (use `SAI_HEADLESS_DISPLAY=:78` if :77 is busy), with scratch `XDG_CONFIG_HOME=/tmp/sai-cfg-rd XDG_DATA_HOME=/tmp/sai-data-rd`. Never xdotool the real desktop.
- Stage paths explicitly; never `git commit -a`. End commit messages with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Colours come only from `Theme` tokens. Labels: mono (`FONT_MONO`), 10.5px, uppercase, `faint` by default.
- The prose measure is about 62ch: `max_w(px(font_size * 34.))`. Code blocks and tables are not capped.
- The gap between blocks goes from 10px to 12px; consecutive list items stay at 3px.
- After finishing: `nice -n 19 python3 -I ~/.claude/scripts/cargo-trim.py <worktree>`.

## Review Focus

1. **A reply that is still streaming with a half-typed heading** (`## Ch`): it must render without panicking, and the label updates as the text arrives. Test in Task 1: `layout_handles_partial_heading`.
2. **A reply that starts with a heading** (no lead paragraph): there is no lead, and the spine starts at the top. Test in Task 1: `layout_heading_first_has_no_lead`.
3. **A lead that starts with a code span or link**, or a first "sentence" ending inside backticks (`` `a.b()` ``): bolding must not split inline code. Test in Task 1: `bold_lead_skips_periods_in_code`.
4. **The user already passes `--append-system-prompt`** in `chat.claude_args`: theirs is kept and ours is appended to it, not sent as a second flag. Test in Task 2: `claude_merges_user_append_prompt`.
5. **Comments on a block inside a section:** the `+` button and its comment cards still attach to the right `(item, block)` indices. This is checked in Task 3 by keeping the block-index loop and confirming with a headless screenshot after adding a comment.

---

### Task 1: Reply layout logic

**Files:**
- Create: `crates/app/src/reply_layout.rs`
- Modify: `crates/app/src/main.rs` (add `mod reply_layout;`)
- Test: in-file `#[cfg(test)] mod tests` in `reply_layout.rs`

**Interfaces:**
- Consumes: `sai_ui::markdown::{blocks, Block}`
- Produces:
  ```rust
  pub struct ReplyLayout {
      pub lead: Option<usize>,          // block index of the lead paragraph
      pub body: std::ops::Range<usize>, // blocks after the lead, before the first heading
      pub sections: Vec<Section>,
  }
  pub struct Section {
      pub label: String,                // heading text, markers and inline markdown stripped
      pub heading: usize,               // block index of the heading itself (not rendered as prose)
      pub blocks: std::ops::Range<usize>,
  }
  #[derive(Clone, Copy, Debug, PartialEq, Eq)]
  pub enum Tone { Plain, Good, Warn, Bad }
  pub fn layout(text: &str, blocks: &[Block]) -> ReplyLayout;
  pub fn tone(label: &str) -> Tone;
  pub fn bold_lead(src: &str) -> String;
  pub fn is_wide(src: &str) -> bool;   // code fence or table: exempt from the measure cap
  ```

Rules:
- A block is a heading when its trimmed source starts with `#`.
- The lead is block 0 if it is a plain paragraph: not a heading, list item, fence, table, quote or rule.
- `tone` matches the first word, case-insensitively, with trailing `:` stripped. Good: changed, fixed, done, tests, passed. Warn: left, risk, risks, caveat, caveats, todo, note, notes. Bad: failed, failing, broken. Anything else is Plain.
- `bold_lead` wraps the first sentence in `**…**` only when the paragraph has more than one sentence. A sentence ends at `.`, `!` or `?` followed by whitespace, but never inside `` ` ``…`` ` `` or `[`…`]`. Return `src` unchanged if it already starts with `**` or contains no sentence boundary.
- `is_wide` is true when the trimmed source starts with ```` ``` ````, `~~~` or `|`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn layout_lead_body_sections() {
    let t = "Lead one. Two.\n\nMore body.\n\n## Cause\n\nWhy.\n\n## Changed\n\n- a\n- b\n";
    let b = blocks(t); let l = layout(t, &b);
    assert_eq!(l.lead, Some(0));
    assert_eq!(l.body, 1..2);
    assert_eq!(l.sections.len(), 2);
    assert_eq!(l.sections[0].label, "Cause");
    assert_eq!(l.sections[0].blocks, 3..4);
    assert_eq!(l.sections[1].label, "Changed");
    assert_eq!(l.sections[1].blocks, 5..7);
}
#[test] fn layout_no_headings_is_lead_and_body() {
    let t = "Just this.\n\nAnd that."; let l = layout(t, &blocks(t));
    assert_eq!(l.lead, Some(0)); assert_eq!(l.body, 1..2); assert!(l.sections.is_empty());
}
#[test] fn layout_heading_first_has_no_lead() {
    let t = "## Why\n\nBecause."; let l = layout(t, &blocks(t));
    assert_eq!(l.lead, None); assert_eq!(l.sections[0].label, "Why");
}
#[test] fn layout_list_first_has_no_lead() {
    let t = "- a\n- b"; assert_eq!(layout(t, &blocks(t)).lead, None);
}
#[test] fn layout_handles_partial_heading() {
    let t = "Lead.\n\n## Ch"; let l = layout(t, &blocks(t));
    assert_eq!(l.sections[0].label, "Ch"); assert!(l.sections[0].blocks.is_empty());
}
#[test] fn label_strips_inline_markdown() {
    let t = "x\n\n### **Tests** `ok`\n\ny"; assert_eq!(layout(t, &blocks(t)).sections[0].label, "Tests ok");
}
#[test] fn tones() {
    assert_eq!(tone("Changed"), Tone::Good); assert_eq!(tone("tests:"), Tone::Good);
    assert_eq!(tone("Left to do"), Tone::Warn); assert_eq!(tone("FAILED"), Tone::Bad);
    assert_eq!(tone("Why"), Tone::Plain);
}
#[test] fn bold_lead_first_sentence() {
    assert_eq!(bold_lead("It works. Here's why."), "**It works.** Here's why.");
    assert_eq!(bold_lead("Only one sentence."), "Only one sentence.");
    assert_eq!(bold_lead("**Already.** Bold."), "**Already.** Bold.");
}
#[test] fn bold_lead_skips_periods_in_code() {
    assert_eq!(bold_lead("Call `a.b() x` now. Then go."), "**Call `a.b() x` now.** Then go.");
    assert_eq!(bold_lead("See [v1. 2](u) here. Ok."), "**See [v1. 2](u) here.** Ok.");
}
#[test] fn wide_blocks() {
    assert!(is_wide("```rust\nx\n```")); assert!(is_wide("| a | b |")); assert!(!is_wide("text"));
}
```

- [ ] **Step 2: Run the tests and confirm they fail**

Run: `cargo test -p sai-app reply_layout` (in the distrobox)
Expected: compile errors, because the module doesn't exist yet.

- [ ] **Step 3: Implement the `reply_layout.rs` items listed under Interfaces**

For labels, strip leading `#`s and whitespace, then remove `*`, `_` and `` ` `` characters, and collapse runs of whitespace.

- [ ] **Step 4: Run the tests and confirm they pass**

Run: `cargo test -p sai-app reply_layout`
Expected: all pass.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/reply_layout.rs crates/app/src/main.rs
git commit -m "chat: reply layout (lead, body, headed sections, label tones)"
```

---

### Task 2: Style instruction for providers + setting

**Files:**
- Create: `crates/chat/src/style_hint.rs`
- Modify: `crates/chat/src/lib.rs` (`pub mod style_hint;`)
- Modify: `crates/settings/src/lib.rs` (`Chat.style_hint: bool`, default `true`, template line, test)
- Modify: `crates/app/src/settings_pane/fields.rs` (toggle field + value arm, next to `auto_title`)
- Modify: `crates/app/src/chat_view.rs:1238` (`ensure_session`: apply before `bridge_args`)

**Interfaces:**
- Produces:
  ```rust
  pub const STYLE_HINT: &str;
  pub fn with_style_hint(kind: ProviderKind, args: Vec<String>) -> Vec<String>;
  ```

Exact text for `STYLE_HINT`:
> Format replies for a narrow chat pane: open with a one-sentence answer, keep paragraphs short, and for longer replies put the detail under brief `##` headings of one or two words (for example Cause, Changed, Tests, Left).

Behaviour:
- Claude: if `args` contains `--append-system-prompt` followed by a value, replace that value with `"{value}\n\n{STYLE_HINT}"`. Otherwise push `--append-system-prompt` and `STYLE_HINT`.
- Codex: if any `-c` value starts with `developer_instructions=`, return `args` unchanged. Otherwise push `-c` and `developer_instructions=<STYLE_HINT as a TOML basic string>`, using `serde_json::to_string`, which `codex_overrides` already uses for TOML strings.
- Antigravity: return `args` unchanged.
- Settings template line: `style_hint = true     # ask the agent for a lead line and short ## sections`. Settings pane label: `"Structured replies"`.

- [ ] **Step 1: Write the failing tests** (in `style_hint.rs`)

```rust
#[test] fn claude_appends_hint() {
    let a = with_style_hint(ProviderKind::Claude, vec!["--x".into()]);
    assert_eq!(a, vec!["--x".to_string(), "--append-system-prompt".into(), STYLE_HINT.into()]);
}
#[test] fn claude_merges_user_append_prompt() {
    let a = with_style_hint(ProviderKind::Claude, vec!["--append-system-prompt".into(), "be terse".into()]);
    assert_eq!(a.iter().filter(|s| *s == "--append-system-prompt").count(), 1);
    assert_eq!(a[1], format!("be terse\n\n{STYLE_HINT}"));
}
#[test] fn codex_adds_developer_instructions() {
    let a = with_style_hint(ProviderKind::Codex, vec![]);
    assert_eq!(a[0], "-c"); assert!(a[1].starts_with("developer_instructions=\"Format replies"));
}
#[test] fn codex_respects_user_instructions() {
    let v = vec!["-c".to_string(), "developer_instructions=\"mine\"".into()];
    assert_eq!(with_style_hint(ProviderKind::Codex, v.clone()), v);
}
#[test] fn antigravity_untouched() {
    assert_eq!(with_style_hint(ProviderKind::Antigravity, vec!["a".into()]), vec!["a".to_string()]);
}
```

In `crates/settings/src/lib.rs` tests: `assert!(Chat::default().style_hint);`, plus confirm the default template parses with `style_hint = true` (follow the existing template round-trip test).

- [ ] **Step 2: Run the tests and confirm they fail**

Run: `cargo test -p sai-chat style_hint && cargo test -p sai-settings`
Expected: compile errors or failures.

- [ ] **Step 3: Implement `with_style_hint`, the setting, the pane field, and wire it in `ensure_session`**

Use `if settings.style_hint { extra_args = sai_chat::style_hint::with_style_hint(self.provider, extra_args) }` before extending with `bridge_args`. The setting is read when a session starts, so changing it affects new sessions only.

- [ ] **Step 4: Run the tests and confirm they pass**

Run: `cargo test -p sai-chat -p sai-settings -p sai-app`
Expected: all pass.

- [ ] **Step 5: Commit**

```bash
git add crates/chat/src/style_hint.rs crates/chat/src/lib.rs crates/settings/src/lib.rs crates/app/src/settings_pane/fields.rs crates/app/src/chat_view.rs
git commit -m "chat: ask providers for a lead line and short sections (chat.style_hint)"
```

---

### Task 3: Render replies with lead, measure and section spine

**Files:**
- Modify: `crates/theme/src/lib.rs` (add `pub body: Rgba` = `rgb(0xc4c7c9)` with doc "Assistant prose after the lead: a step below `fg`.")
- Modify: `crates/app/src/chat_view.rs:2249-2360` (`assistant_body`)

**Interfaces:**
- Consumes: `reply_layout::{layout, tone, bold_lead, is_wide, Tone, ReplyLayout}`; `Theme::body`.

Rendering decisions:
- Factor today's per-block element (the group div with the `+` button, followed by that block's comment cards and draft) into `fn reply_block(&mut self, ix, bi, src: String, theme: &Theme, font_size, hooks, cx) -> Vec<AnyElement>`, keeping its behaviour.
- Lead block: render `bold_lead(src)` with the normal theme. The comment quote stays the original `src`.
- Body and section blocks: render with `Theme { fg: t.body, ..t }`.
- Non-wide blocks get `max_w(px(font_size * 34.))`.
- Heading blocks are not rendered as prose. Each section renders as:
  ```
  div().relative().pl(px(16.)).mt(px(12. or 0. for first))
    .child(tick: absolute, left 0, top 9px, w 9px, border_t_1, line_strong)
    .child(label: FONT_MONO 10.5px uppercase, colour by tone: Plain→faint, Good→green, Warn→accent, Bad→red)
    .children(section blocks)
  ```
  All sections sit inside one spine container: `div().mt(px(10.)).ml(px(3.)).border_l_1().border_color(t.line_strong)`. Skip the spine when `sections` is empty.
- Gap between blocks: 12px; consecutive list items 3px, as today.
- Gpui's text styles don't offer letter-spacing, so leave it out; uppercase plus mono is enough.

- [ ] **Step 1: Add the `body` token and refactor `assistant_body` to the layout above**

- [ ] **Step 2: Build and run the existing tests**

Run: `cargo build -j 4 && cargo test -p sai-app`
Expected: builds; all tests pass.

- [ ] **Step 3: Visual check on the headless display**

Seed `/tmp/sai-data-rd/sai-rs/chats/` with a copy of a recent log from `~/.local/share/sai-rs/chats/` that has a long assistant reply (copy only, read-only on the source). Append one hand-written assistant reply that has a lead and `## Cause` / `## Changed` / `## Left` sections; follow an existing assistant event line in the log for the format. Then:
`XDG_CONFIG_HOME=/tmp/sai-cfg-rd XDG_DATA_HOME=/tmp/sai-data-rd scripts/headless.sh start`, open the chat, `scripts/headless.sh shot /tmp/rd-spine.png`, and view it.
Expected: the lead is bright, the body dimmer, the spine line has ticks and labels, and the green/amber labels match their tones. Hover a section block and add a comment; the card appears under that block.

- [ ] **Step 4: Commit**

```bash
git add crates/theme/src/lib.rs crates/app/src/chat_view.rs
git commit -m "chat: lead line, 62ch measure and section spine for replies"
```

---

### Task 4: User message band

**Files:**
- Modify: `crates/app/src/chat_view.rs:3077-3091` (`render_item` row) and `:2176` (`user_body`)

Decisions:
- In `render_item`, for `Item::User` the outer row gets `.bg(t.raised).border_t_1().border_b_1().border_color(t.line).py(px(10.)).mt(px(if ix == 0 { 0. } else { 14. }))` in place of `.pt(...)`. When `ix == 0`, drop the top border.
- `user_body` drops `.pl(10).border_l_2().border_color(line_strong)` and gains `max_w(px(font_size * 34.))`. Sent-comment quotes stay inside it, unchanged.
- The row after a user band (assistant) keeps `pt(12)`.

- [ ] **Step 1: Implement the band**

- [ ] **Step 2: Build, run the tests, and do a headless visual check**

Run: `cargo build -j 4 && cargo test -p sai-app`, then restart `headless.sh` with the same seeded chat and take a screenshot to `/tmp/rd-band.png`.
Expected: the user message spans the whole pane width on `raised` with hairlines, `YOU` stays in the gutter, and the first message has no top hairline. A user message with comments still lists them inside the band.

- [ ] **Step 3: Commit**

```bash
git add crates/app/src/chat_view.rs
git commit -m "chat: full-width raised band for user messages"
```
