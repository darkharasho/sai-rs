# UI consistency: one type scale, one font rule, one spacing grid

## Why

sai-rs doesn't feel as tight as Zed in everyday use. Nothing is broken, but
every panel was styled on its own, so they don't share a rhythm. A read of the
code at v0.5.3 found:

- About 20 text sizes coded in place: 9, 9.5, 10, 10.5, 11, 11.5, 12, 12.5,
  13, 15, 18 px, plus ad hoc multiples like `font_size * 0.92`. Most chrome
  ignores `ui.font_size`. Onboarding, chat cards, the chat footer and the
  plugins panel have the most of them.
- No rule for fonts. Lilex is used in 74 places and IBM Plex Sans in 16.
  Chat prose, the composer, the chat rail and onboarding happen to use Sans,
  and everything else uses Lilex.
- Font weights we don't ship. `label()` asks Lilex for MEDIUM and `card.rs`
  asks for SEMIBOLD, but we bundle only Lilex Regular, Bold and Italic, and
  only Plex Sans Regular and SemiBold. gpui fakes or substitutes the rest.
- Spacing is close to a grid but drifts (2, 3, 5, 14 and 22 px next to
  4/6/8/10/12). Row heights are 20, 22, 24, 26, 28, 30, 32, 34 or 36 px,
  depending on the panel.

Colours already come from `Theme` (only 5 raw colour literals), so they are
out of scope.

## Goals

- One type scale, worked out from `ui.font_size`, used by every panel. Changing
  that setting resizes the whole UI chrome, not just a few panels.
- One font rule (below) applied everywhere.
- Every weight we ask for is one we bundle.
- One spacing grid and a small set of row heights.
- Drift can't creep back: a test fails if new code hard-codes a size or font.
- The result looks right in both the dark and the light theme.

## Non-goals and anti-goals

- No colour, theme or palette changes.
- No layout changes: panels stay where they are with the same contents. This
  is about type, spacing and rhythm, not moving features around.
- The editor and terminal text keep their own settings (`editor.font_size`,
  `editor.line_height`). Only the chrome around them changes.
- No new fonts and no larger binary. We use the four bundled faces.
- Failure even if it "works": a UI that looks the same as before because tokens
  were added but not used, or panels that look worse at `ui.font_size` 16 than
  at the default.

## Approaches considered

- **A, tokens and then a full sweep (picked).** Add type, spacing and height
  tokens to `sai-theme`/`sai-ui`, then move every panel onto them. It's the
  biggest diff, but it's the only one that gives app-wide consistency and
  stops drift.
- **B, touch up each panel by eye, no tokens.** Faster visible wins, but the
  literals stay and drift returns with the next feature.
- **C, add tokens but adopt them only in new code.** Least risk, but almost no
  visible change for a long time.

Two font rules were mocked side by side, using real panels at the proposed
sizes:

- A: mono for data, Plex Sans for prose (the Zed approach).
- **B: Lilex nearly everywhere (picked).** This is closer to delta and the
  art-craft look.

## The font rule (decided)

**Lilex is the UI font.** Chat prose, user messages, the composer, chat titles,
lists, labels, keycaps, tool rows, cards, panels and the status bar are all
Lilex.

**Plex Sans is kept only for long explanatory text**:

- settings field descriptions
- modal dialog bodies (`prompt.rs`, confirmations)
- onboarding body copy (the explanatory paragraphs, not its labels or buttons)

Everything that uses `FONT_SANS` today outside those three moves to Lilex,
including chat messages, markdown prose (`markdown.rs:394, 1310`), chat cards,
the chat rail, the footer/composer, comments and the no-provider screen.

Live Markdown canvases (`canvas_view.rs`) share the renderer with chat and
follow the same rules: Lilex, compact headings. *(My call: the renderer needs no
per-caller style.)*

## Type scale (decided, values from the mockup)

The anchor is `ui.font_size`. Mono text sits one step below the anchor because
Lilex reads larger than Plex at the same pixel size.

| Token | Value | Default (anchor 13) | Used for |
|---|---|---|---|
| `xs` | anchor − 2 | 11 | uppercase labels, keycaps, status bar, metadata (provider, time), panel headers |
| `sm` | anchor − 1 | 12 | Lilex body: chat prose, user messages, list items, tool rows, inline code, inputs, buttons |
| `base` | anchor | 13 | Plex Sans body (settings descriptions, dialog text, onboarding copy) |
| `lg` | anchor + 2 | 15 | dialog and onboarding titles, the one big heading per screen |

- **One size control (decided).** `ui.font_size` is the only UI size setting;
  every label, list, body text and title scales from it. Remove `ui.mono_size`
  (the `Ui` field, its template line, the "UI mono size" field in the settings
  pane, and its reads in `shell/sidebar.rs:142` and `settings_pane.rs:600`).
  An existing `mono_size` key in a user's file is ignored, not an error.
- **Change the `ui.font_size` default from 13.5 to 13** so the defaults match the
  mockup that was picked. Update the template comment from "chat prose" to
  "UI text size; labels and titles scale from it".
- **Migrate the untouched template value.** Opening settings writes
  `font_size = 13.5` with the template comment, so most users have it saved
  without choosing it. On load, if `ui.font_size` is 13.5 *and* its line still
  carries the old `# chat prose` comment, rewrite it to 13 with the new comment.
  Any other value is the user's and is left alone. Cover this with tests.
  *(My call.)*
- Line height: `sm` and `base` body text uses about 1.5× for prose and 1.3× (the
  existing `MONO_LINE_EM`) for single-line rows. *(My call.)*
- Markdown headings inside chat replies use `sm`/`base` with Bold, not larger
  sizes. That keeps replies dense; the section spine from the chat-readability
  design already marks structure. *(My call.)*
- The chat prose column cap (62ch in the chat-readability design) was set for
  Sans; it is coded as `font_size * 34.` px. In Lilex that holds fewer
  characters, which is tight. Widen it so a line holds about 76 Lilex
  characters, roughly the same text as before. *(My call; check it in
  screenshots.)*

## Weights (decided)

- Lilex: Regular and Bold only.
- Plex Sans: Regular and SemiBold only.
- `label()` drops MEDIUM and uses Regular. The art-craft labels get their voice
  from uppercase, `xs` and letter spacing, not weight.
- Bold Lilex is for emphasis that has to pop: tool names in tool rows, the
  workspace name in the title bar, `**strong**` in markdown.
- Expose this as helpers (e.g. `strong()` picks Bold for mono and SemiBold for
  sans) so call sites never name a weight directly.

## Spacing and heights (decided)

- Spacing grid: **2, 4, 8, 12, 16, 24**. 6 and 10 are the common current values;
  each one rounds to its neighbour on the grid, whichever looks right. 24 is
  only for page-level margins (onboarding, settings, empty states).
- Row heights:
  - **24 px**: list rows (chat list, file tree, git and search results, palette
    items), tab strip, status bar, panel headers (today 30), title bar
    contents
  - **28 px**: controls that need a bigger hit target: buttons, text inputs,
    the composer's bottom bar
  - Anything taller (cards, messages) grows with its content.
- Radii: 2 px everywhere; `rounded_full` only for status dots.
- Hairlines stay 1 px `line` / `line_strong`.

Rows that scale with `ui.font_size`: heights are worked out from the anchor
(24 ≈ anchor + 11, 28 ≈ anchor + 15) so a larger font doesn't clip. *(My call.
The exact formula is the builder's, as long as the defaults are 24 and 28.)*

## Where the tokens live

- `sai-theme` gets a small `Type` (sizes from an anchor) and spacing/height
  constants. It has no gpui window context, so the anchor is passed in.
- `sai-ui` gets the helpers that views actually call, reading the anchor from
  `AppSettings` through the caller: text roles (`caption`, `body`, `prose`,
  `title`, `code`), `strong()`, and the existing `label`, `keycap` and
  `panel_header` rebuilt on the tokens.
- Views call roles, not sizes. A view should never write `text_size(px(…))` or
  `font_family(…)` itself.

How the anchor reaches `sai-ui` (a global, an argument, or a field on `Theme`) is
the builder's choice. It must update live when `ui.font_size` changes, as the
theme already does.

## Stopping drift

Add a test (in `sai-app` or a small `xtask`-style test) that scans
`crates/app/src` and `crates/ui/src` and fails on:

- `text_size(px(<number literal>` and computed ad hoc sizes like
  `px(font_size * 0.92)`
- `font_family(` outside `sai-ui`'s helpers
- `font_weight(` outside `sai-ui`'s helpers

with a short, explicit allowlist for real exceptions (for example the editor
gutter and the terminal, which follow `editor.*`; the webview crate is out of
scope). The failure message should say which helper to use instead.

## Verification

- Before/after screenshots of every panel on the hidden Xvfb
  (`scripts/headless.sh`, never the real desktop): chat with a long reply, chat
  list, files, git, search, terminal, plugins, settings, palette, onboarding,
  a dialog, diff view, follow view, a Markdown canvas.
- Each in the dark and light themes, and at `ui.font_size` 13 and 16.
- Nothing clips or overlaps at 16, and nothing at 13 looks looser than today.
- Existing tests and the web self-test pass.

## Left to the builder

- Order of the sweep (suggested: tokens and helpers, then shell chrome, then
  chat, then the other panels, then onboarding and dialogs) and how to split
  commits.
- Which grid neighbour each 6 and 10 rounds to, panel by panel, judged in
  screenshots.
- Exact helper names and signatures.
- The allowlist contents for the drift test.
