# sai-rs

sai-rs is a native Rust rewrite of the sai code editor that runs in its own desktop window on macOS, Linux and Windows. It puts being lightweight, stable and fast first. The UI is utilitarian and dense, taking cues from Zed, delta and the "art craft" style: function over decoration.

## Install

Download the build for your platform from [Releases](https://github.com/darkharasho/sai-rs/releases/latest):

- **Linux:** the `.AppImage` (`chmod +x` it), or the tarball. Needs GTK 3 and WebKitGTK 4.1 from your distro.
- **Windows:** unzip and run `sai-rs.exe`. The exe is signed.
- **macOS:** open the `.dmg` and drag sai-rs to Applications. It's a universal build, notarized by Apple.

sai-rs updates itself. When a new release is out, the status bar shows `update <version> available`; click it, then click `restart to update`. To turn the check off, set `[update] check = false`. See [docs/RELEASING.md](docs/RELEASING.md) for how releases are cut.

## Development

Requires Rust 1.100 or newer.

```sh
cargo run -p sai-app [-- <dir|file>]              # open a project (default: current dir) or a file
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

## GitHub and settings sync

**Sign in** (title bar, or the `github: sign in` command) uses GitHub's device flow: the code is copied and the login page opens. Signed in, `settings.toml` syncs with a private `sai-rs-config` repo in your account (created on first sync): a new machine pulls, local edits push a few seconds after saving, and if both sides changed this machine's copy wins. The token is stored in `<data dir>/sai-rs/github.json` (mode 0600 on Unix); `github: sign out` deletes it.

## Agent tools

Chats with Claude and Codex get sai-rs tools over MCP: `render_html`, `render_mermaid`, `open_url`, `canvas_write` / `canvas_read` / `canvas_list` and `notify`. The app listens on a random localhost port with a per-run token; the provider CLI starts `sai-rs mcp-bridge`, which relays to it. Canvases are Markdown files in `<project>/.sai/canvas/` and open as live tabs with clickable checkboxes.

Debugging: `SAI_RS_PROVIDER_LOG=/tmp/provider.jsonl` appends every raw line the provider CLI prints; `SAI_RS_FRAME_STATS=1` prints editor row-build times.

Crates:
- `crates/app`: the `sai-rs` binary: workspace shell, title bar, command palette, keymap
- `crates/settings`: settings.toml loading, defaults and atomic writes
- `crates/chat`: provider adapters (Claude, Codex, Antigravity), transcript model, chat log
- `crates/syntax`: tree-sitter highlighting
- `crates/bridge`: the MCP server/relay that gives agents sai-rs tools
- `crates/ui`: shared widgets (text input, keycaps, labels, fuzzy matcher)
- `crates/theme`: colours and bundled fonts (Lilex, IBM Plex Sans; OFL)
- `crates/buffer`: rope-backed text buffer
- `crates/webview`: OS webview panes (wry) placed inside GPUI layout
