# sai-rs

sai-rs is a native Rust rewrite of the sai code editor that runs in its own desktop window on macOS, Linux and Windows. It puts being lightweight, stable and fast first. The UI is utilitarian and dense, taking cues from Zed, delta and the "art craft" style: function over decoration.

## Install

Download the build for your platform from [Releases](https://github.com/darkharasho/sai-rs/releases/latest):

- **Linux:** the `.AppImage` (`chmod +x` it), or the tarball. Needs GTK 3 and WebKitGTK 4.1 from your distro.
- **Linux (Flatpak):** `flatpak install --user sai-rs-<version>-x86_64.flatpak` (pulls the GNOME runtime from Flathub). It runs your own tools from the host through `flatpak-spawn --host`: the provider CLIs, git and your login shell. It updates with each new bundle you install, not by itself.
- **Windows:** unzip and run `sai-rs.exe`. The exe is signed.
- **macOS:** open the `.dmg` and drag sai-rs to Applications. It's a universal build, notarized by Apple.

The other builds update themselves. When a new release is out, the status bar shows `update <version> available`; click it, then click `restart to update`. To turn the check off, set `[update] check = false`. See [docs/RELEASING.md](docs/RELEASING.md) for how releases are cut.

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
| `ctrl-shift-e` / `g` / `f` / `c` / `x`, ``ctrl-` `` | Files / Git / Search / Chats / Plugins / Terminal |
| `ctrl-j` | Show or hide the editor/terminal pane |
| `ctrl-shift-o` | Switch project (or click the project name in the title bar) |
| `ctrl-p` | Open a file |
| `ctrl-,` | Open settings |
| `ctrl-q` | Quit |

In the editor: `ctrl-f` find, `ctrl-h` (`cmd-alt-f`) replace, `f3` / `shift-f3` next/previous match, `alt-z` soft wrap, `ctrl-d` select the next occurrence, `alt`-click or `ctrl-alt-up`/`down` to add cursors, `esc` back to one cursor. Changed lines are marked in the gutter and the cursor line shows its blame.

In a terminal: `ctrl-shift-f` (`cmd-f`) searches the scrollback, `ctrl`/`cmd`-click opens links, `ctrl-shift-c` / `v` copy and paste. Apps that use the mouse (htop, vim, tmux) get it; hold `shift` to select text instead.

Rebind or add keys with `[[keymap]]` entries in settings.toml; the palette shows each action's id.

## Plugins

The Plugins sidebar (`ctrl-shift-x`) lists the Claude Code plugins that apply to this project, with the scope each comes from. Hover a row to update or uninstall it, or click On/Off. Below them are the plugins your marketplaces offer; filter and hover to install. It runs the `claude plugin` CLI, so changes are the same as doing it in a terminal, and new chats pick them up.

## Workspaces

A window can hold several folders: **Add folder to workspace** in the palette adds one, and the × on its row in Files (or **Remove folder from workspace**) takes it out. The file tree, `ctrl-p` and project search cover every folder, and the agent may read and write them all (`--add-dir` for Claude and Antigravity, a writable root for Codex). When the folders are in different repos, the Git panel shows a tab for each. The project's session remembers the folders.

## Signing in

The first launch asks you to sign in to GitHub (for settings sync) and then to at least one AI provider. Claude, Codex and Antigravity each sign in with their own CLI's login, which sai-rs runs for you: the page opens in your browser and the CLI keeps the token, so sai-rs never sees it. If Claude shows a code instead of returning to the app, copy it and click **Paste code**. The dot next to the provider in the chat footer shows whether it's signed in.

## Chat

Runs of tool calls fold into one line ("Read 3 files, ran 1 command"); click it to see them. Hover any paragraph, list item or code block of a reply and click the `+` in the gutter to comment on it. Comments, and canvas tasks you tick, go to the agent with your next message (or **Send now**), and each comment links to the reply that answered it.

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
