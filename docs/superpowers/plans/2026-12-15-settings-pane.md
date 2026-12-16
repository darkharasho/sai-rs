# Settings Pane Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A full-screen settings view, opened from a gear entry on the rail or `Ctrl+,`, whose controls write straight to `settings.toml`.

**Architecture:** `sai-settings` gets a typed, comment-preserving setter. A pure-data field table (`settings_pane/fields.rs`) describes every editable setting: its section, key, label, control kind and limits. A GPUI view (`settings_pane.rs`) renders that table. `Shell` swaps the sidebar, chat and right pane for that view while `settings_open` is true.

**Tech Stack:** Rust, GPUI, `toml_edit`, existing `sai_ui::TextInput` and `sai_theme::Theme`.

**Spec:** `docs/superpowers/specs/2026-12-15-settings-pane-design.md`

## Global Constraints

- Build and test inside the `fedora44-build` distrobox: `distrobox enter fedora44-build -- cargo …`.
- GUI checks run only on hidden Xvfb through `scripts/headless.sh` (it sets its own `XDG_CONFIG_HOME=/tmp/sai-cfg2`). Never run xdotool on the real desktop, and never touch the user's real `~/.config/sai-rs`.
- Look: hairline borders (`t.line`), 0–2px radius, UPPERCASE mono labels (`FONT_MONO`), inverted active state (`bg t.fg`, `fg t.bg`), `t.accent` (#c8943e) for "on" state.
- Every change saves immediately, editing only that key and keeping comments, unknown keys and `[[keymap]]` entries. There is no Save button.
- Restart-only settings (`ui.custom_titlebar`, `webview.backend`) show a `RESTART` tag.
- The pane is native GPUI. No web view.
- After finishing, run `nice -n 19 python3 -I ~/.claude/scripts/cargo-trim.py .`.

## Review Focus

1. **`settings.toml` has a parse error.** The pane still opens, shows the error in a red banner with an "Edit settings.toml" link, and each control's write fails with a visible message. The file is never overwritten. Pinned by `set_on_unparseable_file_errors_and_leaves_file` (Task 1).
2. **The file doesn't exist yet.** The first change creates it from `TEMPLATE`, then sets the key. Pinned by `set_creates_file_from_template` (Task 1).
3. **Stepping a float** (e.g. 13.5 ± 0.5) never shows `13.499999` and never goes past the min/max that `sanitize` enforces. Pinned by `step_rounds_and_clamps` (Task 2).
4. **A text field is edited while the file reloads underneath** (the reload poll runs every second). The pane doesn't overwrite what you're typing. Covered in Task 3 step 3 and checked headless in Task 4.
5. **A field's section/key is misspelled in the table**, so the control writes a key nothing reads. Pinned by `every_field_round_trips` (Task 2).

---

### Task 1: Typed comment-preserving setter in `sai-settings`

**Files:**
- Modify: `crates/settings/src/lib.rs` (`set_string`, `set_string_in`, tests module)

**Interfaces:**
- Produces:
  - `pub enum SettingValue { Str(String), Bool(bool), Float(f64), Int(i64), List(Vec<String>) }` (derive `Clone, Debug, PartialEq`)
  - `impl SettingsFile { pub fn set(&mut self, section: &str, key: &str, value: SettingValue) -> io::Result<()> }`: same flow as `set_string` (ensure exists, edit, `write_atomic`, reload)
  - `pub fn set_in(text: &str, section: &str, key: &str, value: &SettingValue) -> Result<String, String>`: the generalised `set_string_in`. Keep the existing decor-preserving logic. Write `Float` with `toml_edit::Value::from(f64)` and `List` as an inline array of strings.
  - `set_string` stays, now a one-line wrapper over `set(…, SettingValue::Str(..))`.

- [ ] **Step 1: Write failing tests** in the existing `#[cfg(test)] mod tests`:

```rust
#[test]
fn set_bool_float_list_keep_comments_and_keymap() {
    let text = "[ui]\nfont_size = 13.5 # prose\n\n[[keymap]]\nkeys = \"ctrl-k\"\naction = \"x\"\n\n[extra]\nfoo = 1\n";
    let t = set_in(text, "ui", "font_size", &SettingValue::Float(15.0)).unwrap();
    let t = set_in(&t, "ui", "custom_titlebar", &SettingValue::Bool(false)).unwrap();
    let t = set_in(&t, "chat", "claude_args", &SettingValue::List(vec!["--a".into(), "b".into()])).unwrap();
    let t = set_in(&t, "editor", "tab_size", &SettingValue::Int(2)).unwrap();
    assert!(t.contains("# prose"));
    assert!(t.contains("[extra]") && t.contains("foo = 1"));
    let s = Settings::parse(&t).unwrap();
    assert_eq!(s.ui.font_size, 15.0);
    assert!(!s.ui.custom_titlebar);
    assert_eq!(s.chat.claude_args, vec!["--a", "b"]);
    assert_eq!(s.editor.tab_size, 2);
    assert_eq!(s.keymap.len(), 1);
}

#[test]
fn set_creates_file_from_template() {
    let dir = tempfile::tempdir().unwrap(); // add tempfile as a dev-dependency if absent
    let mut f = SettingsFile::load(dir.path().join("settings.toml"));
    f.set("editor", "tab_size", SettingValue::Int(2)).unwrap();
    assert_eq!(f.settings.editor.tab_size, 2);
    assert!(std::fs::read_to_string(&f.path).unwrap().starts_with("# sai-rs settings."));
}

#[test]
fn set_on_unparseable_file_errors_and_leaves_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.toml");
    std::fs::write(&path, "[ui\nbroken").unwrap();
    let mut f = SettingsFile::load(path.clone());
    assert!(f.set("ui", "font_size", SettingValue::Float(14.0)).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "[ui\nbroken");
}
```

- [ ] **Step 2: Run** `distrobox enter fedora44-build -- cargo test -p sai-settings`. Expected: compile FAIL (`SettingValue`, `set_in`, `set` not found).
- [ ] **Step 3: Implement** `SettingValue`, `set_in` and `SettingsFile::set` as in Interfaces. Keep `set_string_in`'s existing test passing by routing it through `set_in` or renaming it in the test.
- [ ] **Step 4: Run** the same command. Expected: all `sai-settings` tests PASS.
- [ ] **Step 5: Commit** `git commit -am "settings: typed comment-preserving setter"`

---

### Task 2: Field table for the pane

**Files:**
- Create: `crates/app/src/settings_pane/fields.rs`
- Create: `crates/app/src/settings_pane.rs` (for now only `pub mod fields;`; Task 3 fills it in)
- Modify: `crates/app/src/main.rs` (`mod settings_pane;`)

**Interfaces:**
- Consumes: `sai_settings::{Settings, SettingValue}` (Task 1).
- Produces:

```rust
pub enum Kind {
    Number { min: f64, max: f64, step: f64, int: bool },
    Toggle,
    Choice(&'static [(&'static str /*value written*/, &'static str /*LABEL*/)]),
    Text { placeholder: &'static str },
    /// Vec<String>, edited as one whitespace-separated line.
    Args,
}
pub struct Field { pub section: &'static str, pub key: &'static str, pub label: &'static str,
                   pub hint: Option<&'static str>, pub restart: bool, pub kind: Kind }
pub struct Section { pub id: &'static str, pub title: &'static str, pub fields: &'static [Field] }
pub const SECTIONS: &[Section];
pub fn current(field: &Field, s: &Settings) -> SettingValue;   // reads the live value
pub fn step(value: f64, kind: &Kind, dir: i32) -> f64;           // ±step, clamp to min..max, round to step
pub fn parse_args(text: &str) -> Vec<String>;                    // split_whitespace
```

The `SECTIONS` contents, with limits copied from `Settings::sanitize`:

| Section (title) | key | label | kind |
|---|---|---|---|
| APPEARANCE | `ui.font_size` | Chat text size | Number 8–32 step 0.5 |
| | `ui.mono_size` | UI mono size | Number 8–32 step 0.5 |
| | `ui.custom_titlebar` | Custom title bar | Toggle, restart |
| EDITOR | `editor.font_size` | Font size | Number 8–48 step 0.5 |
| | `editor.line_height` | Line height | Number 8–96 step 1 |
| | `editor.tab_size` | Tab size | Number 1–16 step 1 int |
| CHAT | `chat.provider` | Provider | Choice claude/CLAUDE, codex/CODEX, antigravity/ANTIGRAVITY |
| | `chat.approvals` | Approvals | Choice ask/ASK, auto-edits/AUTO EDITS, bypass/BYPASS |
| | `chat.{claude,codex,antigravity}_model` | Claude / Codex / Antigravity model | Text, placeholder "CLI default" |
| | `chat.{claude,codex,antigravity}_args` | … extra args | Args |
| LAYOUT (hint: "Defaults for projects without a saved layout") | `layout.sidebar_visible` | Show sidebar | Toggle |
| | `layout.sidebar_width` | Sidebar width | Number 120–800 step 10 |
| | `layout.chat_share` | Chat share | Number 0.2–0.8 step 0.05 |
| | `layout.right_visible` | Show right pane | Toggle |
| WEB PANES | `webview.backend` | Backend | Choice auto/AUTO, x11/X11, restart |
| UPDATES | `update.check` | Check for updates | Toggle |

ACCOUNT is not in the field table. Task 3 renders it from `GithubState`.

- [ ] **Step 1: Write failing tests** in `fields.rs`:

```rust
#[test]
fn every_field_round_trips() {
    for sec in SECTIONS { for f in sec.fields {
        let v = match &f.kind {
            Kind::Number { max, int: true, .. } => SettingValue::Int(*max as i64),
            Kind::Number { max, .. } => SettingValue::Float(*max),
            Kind::Toggle => match current(f, &Settings::default()) { SettingValue::Bool(b) => SettingValue::Bool(!b), _ => unreachable!() },
            Kind::Choice(opts) => SettingValue::Str(opts.last().unwrap().0.into()),
            Kind::Text { .. } => SettingValue::Str("zz".into()),
            Kind::Args => SettingValue::List(vec!["--zz".into()]),
        };
        let text = sai_settings::set_in("", f.section, f.key, &v).unwrap();
        let s = Settings::parse(&text).unwrap();
        assert_eq!(current(f, &s), v, "{}.{}", f.section, f.key);
    }}
}

#[test]
fn step_rounds_and_clamps() {
    let k = Kind::Number { min: 8.0, max: 32.0, step: 0.5, int: false };
    assert_eq!(step(13.5, &k, -1), 13.0);
    assert_eq!(step(13.3, &k, 1), 13.5);   // snaps to the grid
    assert_eq!(step(32.0, &k, 1), 32.0);
    assert_eq!(step(8.0, &k, -1), 8.0);
    let c = Kind::Number { min: 0.2, max: 0.8, step: 0.05, int: false };
    assert_eq!(step(0.5, &c, 1), 0.55);
}

#[test]
fn args_split_on_whitespace() {
    assert_eq!(parse_args("  --a  b\t--c "), vec!["--a", "b", "--c"]);
    assert!(parse_args("   ").is_empty());
}
```

Note: `current` returns the `Float` variant for non-int numbers (widen `f32` with `as f64`, and round the `f32→f64` widening, e.g. `(x as f64 * 1e4).round() / 1e4`, so `13.5f32` compares equal).

- [ ] **Step 2: Run** `distrobox enter fedora44-build -- cargo test -p sai-app settings_pane`. Expected: compile FAIL.
- [ ] **Step 3: Implement** `SECTIONS`, `current`, `step` and `parse_args` in `fields.rs`. For `step`: `((value / step).round() + dir) * step`, then clamp, then round to 4 decimals.
- [ ] **Step 4: Run** the same command. Expected: PASS.
- [ ] **Step 5: Commit** `git commit -am "settings pane: field table"`

---

### Task 3: `SettingsPane` view

**Files:**
- Modify: `crates/app/src/settings_pane.rs`
- Modify: `crates/app/src/actions.rs` (new `CloseSettings` action, `escape` bound in context `SettingsPane`)

**Interfaces:**
- Consumes: `fields::{SECTIONS, Field, Kind, current, step, parse_args}`, `SettingsFile::set`, `app_settings::{AppSettings, reapply}`, `account::{GithubState, SignIn, SignOut, SyncSettings}`, `actions::OpenSettingsFile` (declared in Task 4; declare it here in `actions.rs` if Task 3 lands first).
- Produces:
  - `pub struct SettingsPane`, with `impl Focusable` and `impl Render`
  - `pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self`
  - `pub fn shown(&mut self, window: &mut Window, cx: &mut Context<Self>)`, which syncs text inputs from the current settings
  - the `CloseSettings` action, handled by `Shell` in Task 4

- [ ] **Step 1: Layout.** Root `div().key_context("SettingsPane").track_focus(..)`. On the left is a fixed 180px column of section titles (UPPERCASE mono, active one inverted). Clicking one scrolls the form to it using a `ScrollHandle` and a child index per section. At the bottom of that column sits an "EDIT SETTINGS.TOML" link that dispatches `OpenSettingsFile`. On the right is a scrollable form, max width 760px. Each section has a `panel_header`-style title, then rows of `label (+ hint, faint) … control (+ RESTART tag)`, separated by `t.line` hairlines. If `AppSettings::problem(cx)` is `Some` (or `file.error`), show a red banner at the top of the form with the error and the same link.
- [ ] **Step 2: Controls.** Each control reads `current(field, AppSettings::get(cx))` on every render and calls `fn write(&mut self, field: &Field, v: SettingValue, cx)` on change. `write` runs `cx.update_global::<AppSettings,_>(|s,_| s.file.set(field.section, field.key, v))`, then `app_settings::reapply(cx)`. On `Err(e)` it stores `self.error = Some(format!("{}.{}: {e}", ..))` and shows it in the banner.
  - Number: `[ − ] 13.5 [ + ]`, where the buttons call `step(.., ±1)` and ints write `Int`.
  - Toggle: a two-cell `OFF | ON` segment, with the active cell inverted (ON uses `t.accent` bg / `t.accent_ink`).
  - Choice: a segmented row of the option labels, active one inverted.
- [ ] **Step 3: Text and Args.** Keep one `Entity<TextInput>` per Text/Args field, created in `new`, in a `Vec<(&'static Field, Entity<TextInput>)>`. Commit on `InputEvent::Submit` and when the input loses focus (`cx.on_blur`). Only write if the value differs from `current`. `shown()` and an `observe_global::<AppSettings>` subscription call `set_text` on each input **only when it isn't focused**, so a reload never clobbers what you're typing (Review Focus 4). Args are shown as `args.join(" ")` and written as `List(parse_args(text))`.
- [ ] **Step 4: Account section** (last). Signed in: "Signed in as @login", with `SYNC NOW` (dispatch `SyncSettings`) and `SIGN OUT` buttons, plus the `GithubState.status` line in faint text. Signed out: a `SIGN IN` button. Pending device code: show `pending.user_code`.
- [ ] **Step 5: Build** with `distrobox enter fedora44-build -- cargo build -p sai-rs`. Expected: builds with no new warnings.
- [ ] **Step 6: Commit** `git commit -am "settings pane: view and controls"`

---

### Task 4: Wire into `Shell` (rail gear, `Ctrl+,`, Esc)

**Files:**
- Modify: `crates/app/src/shell.rs` (`Shell` struct + `new`, `rail`, `render`, `open_settings`, `show`, status-bar problem click)
- Modify: `crates/app/src/actions.rs` (`OpenSettingsFile` action, palette entry. `secondary-,` stays bound to `OpenSettings`)

**Interfaces:**
- Consumes: `SettingsPane::{new, shown}`, `CloseSettings` (Task 3).
- Produces: `Shell.settings_open: bool` and `Shell.settings: Entity<SettingsPane>`. `OpenSettingsFile` runs the old `open_settings` body (`ensure_exists` + `open_file`).

- [ ] **Step 1: State and behaviour.**
  - `open_settings` toggles `settings_open`. On open, call `settings.update(|p| p.shown(..))` and focus the pane. On close, focus the chat composer (same as `focus_chat`).
  - `CloseSettings` sets it to false.
  - Any rail click while `settings_open` first closes settings, then **shows** that view (sidebar visible with that view) instead of toggling it off. Add a guard at the top of `show`: `if self.settings_open { self.settings_open = false; self.sidebar = view; self.sidebar_visible = true; … return-after-git/plugins-side-effects }`. The other `Show*` actions behave the same way.
  - `settings_open` isn't saved in the session.
- [ ] **Step 2: Rail gear.** After the `SidebarView` buttons, add a `div().flex_1()` spacer and then a 36×34 button showing `⚙` over `SET` in the same mono style. It's inverted while `settings_open` and dispatches `OpenSettings`. Add `.pb(px(8.))` to the rail.
- [ ] **Step 3: Render swap.** In the `Gate::Open` branch, when `settings_open`, render `rail` + `div().flex_1().min_w(px(0.)).h_full().child(self.settings.clone())` in place of sidebar/handle/chat/right pane. Skip the sidebar crosshair while `settings_open`.
- [ ] **Step 4: Status bar.** The red `settings-problem` segment keeps dispatching `OpenSettings`, which now opens the pane and shows the error banner.
- [ ] **Step 5: Run unit tests** with `distrobox enter fedora44-build -- cargo test -p sai-settings -p sai-app`. Expected: PASS.
- [ ] **Step 6: Headless check.**

```bash
distrobox enter fedora44-build -- cargo build -p sai-rs
rm -rf /tmp/sai-cfg2/sai-rs
distrobox enter fedora44-build -- scripts/headless.sh start
distrobox enter fedora44-build -- scripts/headless.sh key ctrl+comma
distrobox enter fedora44-build -- scripts/headless.sh shot /tmp/settings-open.png
```

Expected: `/tmp/settings-open.png` shows the rail plus the full-width settings view (look at it with Read). Then:
  - Click `+` on Chat text size. `/tmp/sai-cfg2/sai-rs/settings.toml` now exists, contains `font_size = 14.0` under `[ui]`, and keeps the template comments.
  - Type in Claude model, press Enter, and check the file.
  - Type in a model field, wait 2 s without pressing Enter (a reload tick happens), and check the text is still there (Review Focus 4).
  - Press Escape: back to the chat layout. Click the gear, then FIL: the Files sidebar is visible.
  - Write `[ui\n` into the file, reopen the pane, and check the red banner shows and clicking `+` doesn't change the file (Review Focus 1).
  - `scripts/headless.sh stop`.
  If `ctrl+comma` did nothing (the user said `Ctrl+,` "doesn't seem to work"), find out why with superpowers:systematic-debugging before going on.
- [ ] **Step 7: Commit** `git commit -am "settings pane: rail gear, ctrl-, and esc"`, then run `nice -n 19 python3 -I ~/.claude/scripts/cargo-trim.py .`.
