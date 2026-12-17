# Chat readability: typography, nested section labels, user band

## Why

Long assistant replies render as one uniform block with ~95-character lines.
Nothing marks where the answer, the change and the caveat are, and the
user's own messages barely stand apart. Eyes glaze. The fix must stay
utilitarian and on-theme: hairlines, mono labels, no decoration.

## Goals

- Replies are easy to scan: lead answer first, then labelled sections.
- Sections read as belonging *to* the reply, folded under it, never as peers
  of the `YOU` / `CLAUDE` speaker labels.
- The user's messages are clearly distinct and mark where each turn starts.

## Non-goals / anti-goals

- No collapsing or hiding reply text (option D was rejected).
- No turn metadata rows or file chips (option C was rejected).
- No per-paragraph colour rails (option E was rejected).
- Must not break comments-on-blocks, text selection, links, code previews
  or run-in-terminal, which all hang off `markdown::blocks`.

## Approaches considered

Mocks A–E were compared, then three ways of placing labels, then three
user-message treatments. Picked:

- **A, typography**, as the base for every reply.
- **B, margin labels**, placed as a **tree spine** under the reply rather than
  in the speaker gutter. A sub-gutter column inside the reply was the
  alternative. The spine won because it matches "folded under the provider
  response" and reuses the connector look that thinking and tool output
  already use.
- **User band** (full-width raised strip). The alternatives were a raised box
  in the text column and a mono `›` prompt line. The band also marks where
  each turn starts.
- **Labels come from headings**, plus a short instruction that asks the
  model for that shape. Relying on headings alone would make labels rare.

## Design

**Typography (all assistant replies)**
- Prose column capped at about 62ch. Code blocks and tables may use the full
  width.
- Line height about 1.6, and roughly 12px between blocks. List items stay
  tight.
- The first paragraph of a reply is the *lead*: rendered in `fg`. Its
  first sentence is semibold when the paragraph has more than one sentence.
- The rest of the body is a step dimmer than `fg` (a new theme token
  between `fg` and `muted`).

**Section spine**
- Any heading in a reply (`#` to `###`) starts a section. Everything up to
  the first heading is the lead area and renders as it does today.
- Sections render inside the reply's body column, under a 1px `line_strong`
  vertical line that starts below the lead. Each section has a short
  horizontal tick to the line, with its label above the content.
- The label is the heading text in mono, about 10.5px, uppercase,
  letter-spaced, and `faint` by default. A few known words get a colour:
  Changed/Fixed/Done/Tests/Passed → `green`; Left/Risk/Caveat/Todo/Note →
  `accent`; Failed/Broken → `red`. The match is case-insensitive on the
  first word.
- Labels sit on their own line above the section, so a long label wraps;
  no truncation or hover tooltip is needed.
- A reply with no headings gets no spine, only the typography.
- Per-block comments (`+` button), selection and hooks keep working: each
  section's blocks are still `markdown::blocks` units.

**User band**
- A user row draws as a full-pane-width strip with a `raised` background and
  `line` hairlines above and below. The `YOU` label stays in the gutter and
  the text is `fg`, capped at 62ch.
- It replaces today's 2px left rule. Sent comment quotes stay inside the
  band.

**Instruction to the model**
- A short line asks for this shape: start with a one-sentence answer, keep
  paragraphs short, and for longer replies use brief `##` headings (one or
  two words) for sections.
- It is passed per provider: Claude via `--append-system-prompt` (merged
  into one the user set in extra args, not replacing it), Codex via
  `-c developer_instructions=...` (skipped if the user set their own).
  Antigravity has no verified flag, so it gets none.
- A setting turns it off (on by default).

## Left to the builder

- The exact name and value of the new dimmer body token.
- How the instruction combines with the user's own extra args per provider.
- Whether the spine also applies in the follow view if it reuses the chat
  renderer.
