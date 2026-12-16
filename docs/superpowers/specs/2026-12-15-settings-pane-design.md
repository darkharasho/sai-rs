# Settings pane — design

## Intent
Editing `settings.toml` by hand doesn't work for the user. They want a dedicated
settings screen with real controls, reached from its own rail entry, that takes
the whole workspace area.

## Goals
- Gear entry on the left rail (bottom). Selecting it replaces sidebar + chat +
  right pane with a full-width settings view. Rail, title bar and status bar stay.
- Leaving: click any other rail entry, or press Esc; the previous layout returns.
- `Ctrl+,` (`OpenSettings`) opens the pane instead of the file.
- Sections: Appearance, Editor, Chat, Layout, Web panes, Updates, Account — a
  section list on the left that scrolls the form on the right.
- Controls: steppers for numbers, toggles for bools, segmented pickers for
  enums (provider, approvals, webview backend), text inputs for models and
  extra CLI args.
- Every change saves immediately, editing only that key in `settings.toml`
  via `toml_edit` (comments preserved), so live reload and GitHub sync keep
  working. No Save button. Restart-only settings (custom title bar, webview
  backend) are labelled "restart".
- An "Edit settings.toml" link opens the raw file (for keymap and anything else).

## Non-goals
- Keymap editor (stays in the file for now).
- Config import from sai.

## Anti-goals
- Losing or mangling the user's file (comments, unknown keys, keymap entries).
- Web-rendered UI for this pane.

## Approaches
- **Native GPUI view (picked):** matches the other panels, works on native Wayland,
  stays lightweight.
- HTML form in a web pane: quicker, but opens in the browser on native Wayland
  and goes against the native/lightweight goal.
- Tab in the right pane: not full-screen, which the user asked for.

## Constraints
- Values are clamped by `Settings::sanitize`; controls use the same ranges.
- Extend `SettingsFile::set_string` into a typed setter (string, bool, float,
  int, string array).

## Left to the builder
- Exact rail icon, section scroll mechanics, stepper increments, and whether
  `Ctrl+,` toggles the pane closed when already open.
- Whether `Ctrl+,` was broken for the user (they said "doesn't seem to work");
  check while wiring it.
