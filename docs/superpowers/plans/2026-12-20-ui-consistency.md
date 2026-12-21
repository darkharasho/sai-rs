# UI Consistency Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Every sai-rs panel uses one type scale anchored on `ui.font_size`, one font rule (Lilex nearly everywhere), bundled weights only, and one spacing grid, with a test that stops drift.

**Architecture:** `sai-theme` gains a `TypeScale` (sizes, row heights, prose measure from one anchor) carried on the `Theme` global, plus spacing constants. `apply_theme` sets the anchor from `ui.font_size`, so every view that already reads `Theme` gets live sizes. `sai-ui` gains a `TypeExt` trait (`.caption(t)`, `.body(t)`, `.prose(t)`, `.title(t)`, `.strong()`, `.prose_strong()`) that views call instead of `text_size`/`font_family`/`font_weight`. A source-scanning test in `sai-app` fails on hard-coded type, with a `PENDING` list each sweep task shrinks to empty.

**Tech Stack:** Rust 1.100, gpui 0.3, toml settings.

**Spec:** `docs/superpowers/specs/2026-12-20-ui-consistency-design.md`

## Global Constraints

- Build and test only inside the distrobox: `distrobox enter fedora44-build -- bash -c 'cd /var/home/mstephens/.local/share/sai-rs/worktrees/sai-rs-9ebe324f7772de1f/1945dbfe-bb20-4d70-9a0e-98161f8ff923 && cargo test -p <crate> -j 4'`. Below, `$B <cmd>` means that wrapper around `<cmd>`.
- GUI checks only on the hidden Xvfb: `SAI_HEADLESS_DISPLAY=:78 SAI_HEADLESS_DATA=/tmp/sai-data-ui SAI_HEADLESS_CONFIG=/tmp/sai-cfg-ui scripts/headless.sh start|key|click|shot|stop` (run through `$B`). Copy `/tmp/sai-cfg2` to `/tmp/sai-cfg-ui` first to skip onboarding. Never xdotool on the real display; never `pkill sai-rs` by name.
- Stage paths explicitly; never `git commit -a`. Commit messages end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Font rule: Lilex for all UI; Plex Sans only for settings field descriptions, modal dialog bodies (`prompt.rs`, confirmations) and onboarding body paragraphs.
- Scale (anchor `a` = `ui.font_size`): `xs = a − 2`, `sm = a − 1`, `base = a`, `lg = a + 2`. Defaults at a = 13: 11 / 12 / 13 / 15.
- Weights: Lilex Regular and Bold only; Plex Sans Regular and SemiBold only. No MEDIUM anywhere.
- Spacing grid: 2, 4, 8, 12, 16, 24 (24 only for page margins). Row 24 px (= a + 11), control 28 px (= a + 15). Radii 2 px; `rounded_full` only for status dots. Hairlines 1 px.
- `ui.font_size` default 13 (was 13.5); `ui.mono_size` removed, an existing key is ignored.
- Out of scope: colours, layout, `editor.*` text in the editor and terminal grid, the `sai-webview` crate.
- When done: `nice -n 19 python3 -I ~/.claude/scripts/cargo-trim.py <worktree>`.

## Review Focus

1. **Large anchor (`ui.font_size` = 20+):** rows, tabs and the status bar must grow with it, not clip text. Task 1 tests `row()`/`control()` at 20; Task 9 screenshots at 16 and 20.
2. **Small anchor (8, the clamp floor):** `xs` must not go below 7 px. Task 1 tests `xs()` at 8 returns ≥ 7.
3. **Live settings change:** editing `ui.font_size` in settings.toml must resize open windows without restart, even when the theme (dark/light) didn't change. `apply_theme` today only refreshes on `is_dark` change. Task 2 tests the comparison helper `Theme::differs`.
4. **Settings file a user edited:** a `font_size = 13.5` the user typed (any other comment, or none) must not be rewritten; nor must a file with a parse error. Task 2 tests both.
5. **Light theme:** Bold Lilex labels and the denser rows must still read on paper. Task 9 screenshots every panel in light.

---

### Task 1: Type scale and spacing tokens in `sai-theme`

**Files:**
- Modify: `crates/theme/src/lib.rs` (add `TypeScale`, `space`, `Theme::ty`, `Theme::differs`)

**Interfaces:**
- Produces:
  - `#[derive(Clone, Copy, Debug, PartialEq)] pub struct TypeScale { pub anchor: f32 }` with `pub const DEFAULT_ANCHOR: f32 = 13.;` and methods `xs()`, `sm()`, `base()`, `lg()`, `row()`, `control()`, `body_line()`, `prose_line()`, `measure()`, all `fn(&self) -> f32` (px).
  - `pub mod space { pub const XXS: f32 = 2.; pub const XS: f32 = 4.; pub const S: f32 = 8.; pub const M: f32 = 12.; pub const L: f32 = 16.; pub const XL: f32 = 24.; pub const RADIUS: f32 = 2.; }`
  - `Theme { …, pub ty: TypeScale }`; `dark()`/`light()` use `TypeScale { anchor: DEFAULT_ANCHOR }`.
  - `Theme::with_anchor(self, anchor: f32) -> Self` and `Theme::differs(&self, other: &Theme) -> bool` (true if `is_dark` or `ty` differs).

- [ ] **Step 0: Capture the baseline screenshots** (before any code change) of every panel listed in Task 9, step 1, dark theme, default settings, into `/tmp/ui-before/`. They are the "before" half of Task 9.

- [ ] **Step 1: Write failing tests** in the existing `#[cfg(test)]` module of `crates/theme/src/lib.rs`:

```rust
#[test]
fn type_scale_defaults_match_mockup() {
    let t = TypeScale { anchor: 13. };
    assert_eq!((t.xs(), t.sm(), t.base(), t.lg()), (11., 12., 13., 15.));
    assert_eq!((t.row(), t.control()), (24., 28.));
}
#[test]
fn type_scale_grows_rows_with_anchor() {
    let t = TypeScale { anchor: 20. };
    assert_eq!((t.row(), t.control()), (31., 35.));
}
#[test]
fn type_scale_floor() {
    assert!(TypeScale { anchor: 8. }.xs() >= 7.);
}
#[test]
fn measure_holds_76_mono_cells() {
    let t = TypeScale { anchor: 13. };
    assert_eq!(t.measure(), (76. * MONO_CELL_EM * t.sm()).round());
}
#[test]
fn differs_on_anchor_or_mode() {
    let d = Theme::dark();
    assert!(!d.differs(&Theme::dark()));
    assert!(d.differs(&Theme::dark().with_anchor(16.)));
    assert!(d.differs(&Theme::light()));
}
```

- [ ] **Step 2: Run** `$B cargo test -p sai-theme` — expected: compile errors (`TypeScale` not found).

- [ ] **Step 3: Implement.** `xs()` is `(anchor − 2).max(7.)`. `body_line()` = `(sm() * MONO_LINE_EM).round()`; `prose_line()` = `(sm() * 1.5).round()`; `measure()` = `(76. * MONO_CELL_EM * sm()).round()`. Update the `FONT_SANS` doc comment to "settings descriptions, dialog bodies and onboarding copy only".

- [ ] **Step 4: Run** `$B cargo test -p sai-theme` — expected: all pass.

- [ ] **Step 5: Commit** `crates/theme/src/lib.rs`: `theme: type scale and spacing tokens`.

---

### Task 2: One size setting, anchored theme, migration

**Files:**
- Modify: `crates/settings/src/lib.rs` (`Ui`, defaults, `sanitize`, `TEMPLATE`, `SettingsFile::reload`)
- Modify: `crates/app/src/app_settings.rs:76-89` (`apply_theme`)
- Modify: `crates/app/src/settings_pane/fields.rs:183-190` (drop the "UI mono size" field; relabel `font_size` "UI text size")
- Modify: `crates/app/src/shell/sidebar.rs:142`, `crates/app/src/settings_pane.rs:600` (read `t.ty` instead of `mono_size`)

**Interfaces:**
- Consumes: `Theme::with_anchor`, `Theme::differs`, `TypeScale` (Task 1).
- Produces: `pub fn migrate_template_font_size(text: &str) -> Option<String>` in `sai-settings` (returns rewritten text, or `None` if untouched). After this task `cx.global::<Theme>().ty.anchor == AppSettings::get(cx).ui.font_size` at all times.

- [ ] **Step 1: Write failing tests** in `crates/settings/src/lib.rs` tests:

```rust
#[test]
fn default_ui_font_size_is_13() { assert_eq!(Settings::default().ui.font_size, 13.); }
#[test]
fn mono_size_key_is_ignored() {
    assert!(Settings::parse("[ui]\nmono_size = 14\n").is_ok());
}
#[test]
fn migrates_untouched_template_value() {
    let old = "[ui]\nfont_size = 13.5      # chat prose, px\n";
    let new = migrate_template_font_size(old).unwrap();
    assert_eq!(Settings::parse(&new).unwrap().ui.font_size, 13.);
    assert!(new.contains("# UI text size; labels and titles scale from it"));
}
#[test]
fn leaves_user_values_alone() {
    assert_eq!(migrate_template_font_size("[ui]\nfont_size = 13.5\n"), None);
    assert_eq!(migrate_template_font_size("[ui]\nfont_size = 14      # chat prose, px\n"), None);
    assert_eq!(migrate_template_font_size("[ui]\nfont_size = 13.5 # mine\n"), None);
}
#[test]
fn reload_rewrites_template_value_on_disk() {
    // temp dir, write the old template line, SettingsFile::load, assert
    // settings.ui.font_size == 13. and the file on disk now holds 13.
}
#[test]
fn reload_does_not_rewrite_unparseable_file() {
    // temp dir, write "[ui]\nfont_size = 13.5      # chat prose, px\n[[[", load,
    // assert error is Some and the file bytes are unchanged.
}
```

Update existing tests that use `mono_size` (`lib.rs:779` uses `font_size`; check and fix any `mono_size` references).

- [ ] **Step 2: Run** `$B cargo test -p sai-settings` — expected: failures on the new tests.

- [ ] **Step 3: Implement.** Remove `Ui::mono_size`, its default, clamp and template line. Default `font_size: 13.`. Template line becomes `font_size = 13      # UI text size; labels and titles scale from it`. `migrate_template_font_size` matches only a `[ui]` `font_size = 13.5` line whose trailing comment is exactly `# chat prose, px`, reusing `set_in` to write the value. `reload` calls it after a *successful* parse and writes back with `write_atomic`, then updates `modified` so the poller doesn't loop.

- [ ] **Step 4: Run** `$B cargo test -p sai-settings` — expected: pass.

- [ ] **Step 5: Wire the anchor.** `apply_theme` builds `Theme::for_setting(..).with_anchor(ui.font_size)` and sets the global and refreshes windows when `differs` from the current global (not only on `is_dark`). Remove the `mono_size` field from the settings pane and replace the two `mono_size` reads with `t.ty.sm()`. Run `$B cargo build -j 4` — expected: builds with no `mono_size` references (`grep -rn mono_size crates` empty).

- [ ] **Step 6: Commit** the five files: `settings: one UI size control; theme follows ui.font_size`.

---

### Task 3: Text roles in `sai-ui` and the drift test

**Files:**
- Create: `crates/ui/src/text.rs` (`TypeExt`)
- Modify: `crates/ui/src/lib.rs` (export; rebuild `label`, `keycap`, `panel_header`), `crates/ui/src/button.rs`, `crates/ui/src/card.rs:62`, `crates/ui/src/tooltip.rs`, `crates/ui/src/text_input.rs`
- Create: `crates/app/tests/ui_tokens.rs`

**Interfaces:**
- Consumes: `Theme::ty`, `space` (Task 1).
- Produces:
  - `pub trait TypeExt: Styled + Sized` with
    `fn caption(self, t: &Theme) -> Self` (Lilex, `xs`, line height `xs * MONO_LINE_EM`),
    `fn body(self, t: &Theme) -> Self` (Lilex, `sm`, `body_line`),
    `fn prose(self, t: &Theme) -> Self` (Plex Sans, `base`, line height `base * 1.5`),
    `fn title(self, t: &Theme) -> Self` (Lilex Bold, `lg`),
    `fn strong(self) -> Self` (Bold, for Lilex),
    `fn prose_strong(self) -> Self` (SemiBold, for Plex Sans). Re-exported as `sai_ui::TypeExt`.
  - `label(t: &Theme, text, color) -> Div` — **signature gains `t`**; uppercase, `caption`, Regular, letter-spaced. All callers updated in this task (it's a mechanical signature change).
  - `keycap`, `panel_header` keep their signatures; built on `caption`, `row()` height, `space::*`.
  - Drift test `fn offends(line: &str) -> Option<&'static str>` and `const PENDING: &[&str]` (repo-relative file paths not yet swept).

- [ ] **Step 1: Write failing role tests** in `crates/ui/src/text.rs`:

```rust
#[test]
fn roles_follow_the_scale() {
    let t = Theme::dark().with_anchor(13.);
    let mut d = div().body(&t);
    let s = &d.style().text;
    assert_eq!(s.font_size, Some(px(12.).into()));
    assert_eq!(s.font_family.as_deref(), Some(FONT_MONO));
    let mut d = div().prose(&t);
    assert_eq!(d.style().text.font_family.as_deref(), Some(FONT_SANS));
    assert_eq!(div().caption(&t).style().text.font_size, Some(px(11.).into()));
    assert_eq!(div().title(&t).style().text.font_weight, Some(FontWeight::BOLD));
}
```

- [ ] **Step 2: Write the drift test** `crates/app/tests/ui_tokens.rs`. It walks `crates/app/src` and `crates/ui/src` (via `CARGO_MANIFEST_DIR/..`), skips files in `ALLOW` and `PENDING`, and fails listing `path:line: reason` for every line where `offends` is `Some`. `offends` flags:
  - `text_size(` whose argument contains a numeric literal (e.g. `px(11.)`, `px(font_size * 0.92)`), but not `px(t.ty.sm())`-style calls with no literal;
  - `line_height(` with a numeric literal;
  - `font_family(` and `font_weight(` anywhere.
  The reason string names the fix: "use TypeExt (.caption/.body/.prose/.title/.strong)".

```rust
#[test]
fn offends_examples() {
    assert!(offends(".text_size(px(11.))").is_some());
    assert!(offends(".text_size(px(font_size * 0.92))").is_some());
    assert!(offends(".font_family(FONT_MONO)").is_some());
    assert!(offends(".font_weight(FontWeight::BOLD)").is_some());
    assert!(offends(".text_size(px(t.ty.sm()))").is_none());
    assert!(offends("// text_size(px(11.)) in a comment").is_none());
}
```

  `ALLOW` (with a one-line reason each): `crates/ui/src/text.rs` (the roles), `crates/ui/src/markdown.rs` (builds `Font`s for runs), `crates/app/src/editor_view.rs` and `crates/app/src/editor_view/` (`editor.*` settings), `crates/app/src/terminal_view.rs` (terminal grid follows `editor.*`). `PENDING`: every other file that currently offends (generate it by running the test once with `PENDING` empty and copying the paths). Add a test `pending_is_shrinking` that asserts `PENDING.len() <= <count at creation>` so nobody adds to it.

- [ ] **Step 3: Run** `$B cargo test -p sai-ui text` and `$B cargo test -p sai-app --test ui_tokens` — expected: role test fails to compile; drift test lists offenders.

- [ ] **Step 4: Implement** `TypeExt`, rebuild `label` (drop MEDIUM), `keycap`, `panel_header` (height `row()`, `px(space::M)` padding), `button`, `card` (SemiBold → `.strong()`), `tooltip`, `text_input` on the roles, update `label` callers. Fill `PENDING` from the test output; `crates/ui/src/*` (except the two allowed) must not be in it.

- [ ] **Step 5: Run** both commands again — expected: pass. `$B cargo build -j 4` builds.

- [ ] **Step 6: Commit** the ui files and the test: `ui: text roles on the type scale; drift test`.

---

### Task 4: Markdown in Lilex with compact headings

**Files:**
- Modify: `crates/ui/src/markdown.rs` (`run_font` :393, heading sizes :460-464, root :1306-1314, inline-code and table literal sizes :514, :577, :734, :831, :880)
- Modify: callers passing `base_size`: `crates/app/src/chat_view/messages.rs`, `crates/app/src/chat_view/cards.rs`, `crates/app/src/canvas_view.rs:143-155`

**Interfaces:**
- Consumes: `TypeScale::sm`, `body_line`, `prose_line`, `measure` (Task 1).
- Produces: `render*` keep their signatures; callers pass `t.ty.sm()` as `base_size`.

- [ ] **Step 1: Write failing tests** in `markdown.rs` `block_tests`: a paragraph run's `Font.family` is `FONT_MONO`; an `# H1` run renders at `base_size` (not 1.45×) with `FontWeight::BOLD`; the root div's `font_family` is `FONT_MONO`.
- [ ] **Step 2: Run** `$B cargo test -p sai-ui markdown` — expected: those fail.
- [ ] **Step 3: Implement.** All runs use `FONT_MONO`; code spans keep their background to stand out. Headings: H1/H2 at `base_size + 1`, H3+ at `base_size`, all Bold. Replace the `10.` literals with `base_size - 1.` (labels) and multiples with `base_size`. Prose line height `base_size * 1.5`. In `messages.rs` and `cards.rs`, replace `max_w(px(font_size * 34.))` with `max_w(px(t.ty.measure()))` (cards keep their `GUTTER + 44.` offset).
- [ ] **Step 4: Run** `$B cargo test -p sai-ui` and `$B cargo test -p sai-app` — expected: pass.
- [ ] **Step 5: Commit**: `markdown: Lilex prose, compact headings, wider measure`.

---

### Tasks 5–8: Sweep the panels

Each sweep task has the same shape, so it's written once here; the tasks differ only in files.

**Per-file rules:**
- Every `text_size`/`font_family`/`font_weight`/literal `line_height` → a `TypeExt` role. Pick by what the text *is*: labels, metadata, keycaps, status, panel headers → `caption`; everything else in Lilex → `body`; the three Plex Sans places → `prose`; one heading per screen/dialog → `title`; emphasis → `strong`.
- Every `FONT_SANS` outside the three Plex Sans places becomes Lilex (via `body`).
- `gap/px/py/p*` values → nearest `space::*`; 6 and 10 round to 4/8 or 8/12, whichever matches the screenshot better. 3 → 2 or 4; 5 → 4; 14 → 12 or 16; 22 → 24.
- Fixed row heights (`h(px(20|22|26|28|30))` on rows, tabs, headers, status bar) → `t.ty.row()`; buttons, inputs, composer bar → `t.ty.control()`. Content-sized things stay unsized.
- `rounded(px(1.))` → `space::RADIUS`.

**Per-task steps:**
- [ ] **Step 1:** Remove the task's files from `PENDING` in `crates/app/tests/ui_tokens.rs`.
- [ ] **Step 2: Run** `$B cargo test -p sai-app --test ui_tokens` — expected: FAIL listing exactly the lines in those files.
- [ ] **Step 3:** Apply the per-file rules.
- [ ] **Step 4: Run** `$B cargo test -p sai-app` — expected: pass.
- [ ] **Step 5:** Build, start headless, `shot` each panel the task touched at default settings into `/tmp/ui-after/`, and compare with `/tmp/ui-before/` (Read both images). Expected: same layout, Lilex everywhere except the Plex places, no clipped text, rows aligned.
- [ ] **Step 6: Commit** the task's files plus `ui_tokens.rs`.

### Task 5: Shell chrome
Files: `crates/app/src/shell/{title_bar,sidebar,status_bar,panes,pickers,worktree_tabs,bridge_tools}.rs`, `crates/app/src/titlebar.rs`, `crates/app/src/palette.rs`, `crates/app/src/shell.rs`. Commit: `shell: chrome on the type scale`.

### Task 6: Chat
Files: `crates/app/src/chat_view.rs`, `crates/app/src/chat_view/{messages,cards,footer,rail,comments,no_provider,attach,worktree,watch}.rs`. The composer (`footer.rs:534-536`) becomes `body` (Lilex, was Plex at `ui.font_size`). Commit: `chat: Lilex and the type scale`.

### Task 7: Tool panels
Files: `crates/app/src/{git_panel,search_panel,plugins_panel,follow_view,diff_view,image_view,canvas_view,file_tree}.rs`, the chrome in `crates/app/src/editor_view/{find,save}.rs` and `terminal_view.rs` (find bar, save prompt, terminal header — not the text grids; if a chrome line sits in an `ALLOW`ed file, use the roles anyway). Commit: `panels: tool panels on the type scale`.

### Task 8: Settings, dialogs, onboarding
Files: `crates/app/src/settings_pane.rs`, `crates/app/src/settings_pane/fields.rs`, `crates/app/src/prompt.rs`, `crates/app/src/onboarding.rs`, and any file still in `PENDING`. Field descriptions, dialog bodies and onboarding paragraphs use `prose`; their titles use `title`; everything else `body`/`caption`. At the end, delete `PENDING` and the `pending_is_shrinking` test. Commit: `settings, dialogs, onboarding on the type scale; drift list empty`.

---

### Task 9: Full verification pass

**Files:** none unless fixes are needed (fix in the owning file, same rules).

- [ ] **Step 1:** Screenshot on the hidden Xvfb: chat with a long Markdown reply (headings, list, code, table), chat list, files, git, search, terminal, plugins, settings, palette, onboarding (start with an empty `/tmp/sai-cfg-ui-onb`), a confirm dialog (close a dirty tab), diff view, follow view, a Markdown canvas. Run each in dark and light (`ui.theme`), at `ui.font_size` 13 and 16, and the chat, status bar and settings at 20.
- [ ] **Step 2:** Compare against `/tmp/ui-before/` and check: no clipped or overlapping text at 16/20; no panel looser than before at 13; Plex Sans appears only in settings descriptions, dialog bodies and onboarding paragraphs; no faux-bold; chat lines hold about 76 characters.
- [ ] **Step 3: Run** `$B cargo test --workspace -j 4` and `$B cargo clippy --workspace -j 4 -- -D warnings` and `$B cargo fmt --check` — expected: all clean. Run the web self-test the same way CI does (`grep -n selftest .github/workflows/*.yml` for the command).
- [ ] **Step 4:** Update `docs/screenshots/{hero,settings,palette,diff}.png` from the 13/dark set, at the same sizes as the old ones.
- [ ] **Step 5:** Run `nice -n 19 python3 -I ~/.claude/scripts/cargo-trim.py <worktree>`.
- [ ] **Step 6: Commit** the screenshots and any fixes: `docs: refresh screenshots for the type scale`.
