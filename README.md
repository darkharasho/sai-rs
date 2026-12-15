# sai-rs

sai-rs is a native Rust rewrite of the sai code editor that runs in its own desktop window on macOS, Linux and Windows. It puts being lightweight, stable and fast first. The UI is utilitarian and dense, taking cues from Zed, delta and the "art craft" style: function over decoration.

## Development

Requires Rust 1.100 or newer.

```sh
cargo run -p sai-app                              # the workspace
cargo run -p sai-app -- web                       # with the embedded web pane demo
cargo run -p sai-app -- open <file> [--bench]     # editor pane; --bench auto-scrolls and prints frame times
SAI_RS_X11=1 cargo run -p sai-app                 # Linux: run on XWayland so web panes embed (or set webview.backend = "x11")
```

Linux needs the WebKitGTK 4.1, GTK 3, xkbcommon-x11, Wayland, Vulkan and fontconfig development packages (see `.github/workflows/ci.yml` for the Debian/Ubuntu list). On immutable Fedora (Bazzite/Silverblue), build inside a toolbox/distrobox that has `webkit2gtk4.1-devel` and `libxkbcommon-x11-devel`.

## Settings and keys

Settings live in `~/.config/sai-rs/settings.toml` (`%APPDATA%\sai-rs` on Windows, `~/Library/Application Support/sai-rs` on macOS). **Open Settings** (`ctrl-,` / `cmd-,`) creates a commented template. Saved changes apply within a second; mistakes show in red in the status bar and the last good settings stay in effect.

| Keys (cmd on macOS) | Action |
|---|---|
| `ctrl-shift-p`, `f1` | Command palette |
| `ctrl-b` | Toggle sidebar |
| `ctrl-l` | Focus chat |
| `ctrl-shift-e` / `g` / `f` / `c`, ``ctrl-` `` | Files / Git / Search / Chats / Terminal |
| `ctrl-,` | Open settings |
| `ctrl-q` | Quit |

Rebind or add keys with `[[keymap]]` entries in settings.toml; the palette shows each action's id.

Crates:
- `crates/app`: the `sai-rs` binary: workspace shell, title bar, command palette, keymap
- `crates/settings`: settings.toml loading, defaults and atomic writes
- `crates/ui`: shared widgets (text input, keycaps, labels, fuzzy matcher)
- `crates/theme`: colours and bundled fonts (Lilex, IBM Plex Sans; OFL)
- `crates/buffer`: rope-backed text buffer
- `crates/webview`: OS webview panes (wry) placed inside GPUI layout
