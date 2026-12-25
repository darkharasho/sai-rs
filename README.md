<div align="center">

<img src="assets/logo.svg" width="96" height="96" alt="sai-rs logo: the kanji 才 on an amber block">

# sai-rs

**A chat-first code editor, written in Rust.**<br>
Claude, Codex and Antigravity in a native window, with a fast editor, git and a terminal beside them.

[![Latest release](https://img.shields.io/github/v/release/darkharasho/sai-rs?style=flat-square&color=c8943e&label=release)](https://github.com/darkharasho/sai-rs/releases/latest)
[![CI](https://img.shields.io/github/actions/workflow/status/darkharasho/sai-rs/ci.yml?branch=main&style=flat-square&label=ci)](https://github.com/darkharasho/sai-rs/actions/workflows/ci.yml)
![Platforms](https://img.shields.io/badge/platforms-linux%20%C2%B7%20macos%20%C2%B7%20windows-1a1408?style=flat-square)
![License](https://img.shields.io/badge/license-MIT-1a1408?style=flat-square)

[**Download**](https://github.com/darkharasho/sai-rs/releases/latest) · [Features](#features) · [Install](#install) · [Keys](#settings-and-keys) · [Development](#development)

<br>

<img src="docs/screenshots/hero.png" alt="sai-rs with a Claude chat in the middle, its reply in labelled sections with code and a table, and a Rust file open in the editor">

</div>

<br>

## Why sai-rs

AI coding happens in a chat, but most editors still treat the chat as a sidebar. sai-rs puts the conversation in the middle and builds the editor around it. Every file the agent touches is a click away, every change shows up in the gutter and the git panel, and nothing runs in a browser engine.

|  |  |
|---|---|
| **Native, not Electron** | One Rust codebase on GPUI, drawn on the GPU. It opens fast, uses little memory and scrolls large files smoothly. |
| **Three agents, one window** | Claude, Codex and Antigravity run through their own CLIs and logins. Switch with a click; sai-rs never sees your tokens. |
| **Dense by design** | Hairline borders, monospace labels, keycap hints and no animations. The UI takes after Zed, delta and the art craft style: function over decoration. |
| **Stable** | Chats are written to an append-only log as they stream. A crash loses at most the text still arriving. |

## Features

### Chat that shows its work

Runs of tool calls fold into one line, like "Read 2 files, ran 1 command, made 2 edits". Click it to see every call and its output. File paths in replies open in the editor at the right line. A live meter in the footer shows context used and cost. Hover any paragraph or code block to leave a comment on it, and your comments go to the agent with your next message.

### Git built in

<img src="docs/screenshots/diff.png" alt="The git panel listing a changed file, with its diff open showing added lines and Stage hunk buttons">

The Git panel lists changes, stages hunks, writes commit messages and pulls and pushes. Diffs open as tabs, inline or side by side. In the editor, changed lines are marked in the gutter and the cursor line shows its blame.

### Everything from the keyboard

<img src="docs/screenshots/palette.png" alt="The command palette open over the workspace, listing commands with their action ids and key bindings">

The command palette (`ctrl-shift-p`) lists every action with its id and key, and any of them can be rebound in `settings.toml`. Files, search, git, chats, plugins and the terminal each have their own key.

### Settings you can see

<img src="docs/screenshots/settings.png" alt="The settings pane on its Appearance section: theme, UI text size stepper and the title bar toggle">

Change settings in the settings pane or in a plain, commented `settings.toml`. Saved changes apply within a second. Sign in with GitHub and your settings sync to a private repo across machines.

### Also included

- **Editor:** a rope-backed buffer, tree-sitter highlighting, multiple cursors, find and replace, and soft wrap
- **Terminal:** scrollback search, clickable links and mouse support for htop, vim and tmux
- **Agent tools:** agents can render HTML and Mermaid diagrams in tabs, open web pages, follow GitHub Actions runs in live chat cards, and keep Markdown canvases with checkboxes you can tick
- **Workspaces:** several folders in one window, with search, `ctrl-p` and a git tab for each repo
- **Plugins:** browse, install and toggle Claude Code plugins from the sidebar
- **Self-updating:** the status bar tells you when a new release is out; one click restarts into it

## Install

Download the build for your platform from [**Releases**](https://github.com/darkharasho/sai-rs/releases/latest):

| Platform | Build | Notes |
|---|---|---|
| **macOS** | `.dmg` | Universal build, notarized by Apple. Drag sai-rs to Applications. |
| **Windows** | `-setup.exe` or `.zip` | Run the setup (no admin needed; adds a Start menu entry and an uninstaller), or unzip and run `sai-rs.exe`. Both are signed, and either way the app updates itself. |
| **Linux** | `.AppImage` or tarball | `chmod +x` the AppImage. Needs GTK 3 and WebKitGTK 4.1 from your distro. |
| **Linux (Flatpak)** | `.flatpak` | `flatpak install --user sai-rs-<version>-x86_64.flatpak` |

The Flatpak pulls the GNOME runtime from Flathub and runs your own tools from the host through `flatpak-spawn --host`: the provider CLIs, git and your login shell. It updates when you install each new bundle; it doesn't update itself.

The other builds update themselves. When a new release is out, the status bar shows `update <version> available`; click it, then click `restart to update`. To turn the check off, set `[update] check = false`. See [docs/RELEASING.md](docs/RELEASING.md) for how releases are cut.

## sai-assist: remote help for a friend

`sai-assist` is a small helper a friend runs so you can work on their computer from a sai-rs chat. It is one portable file: no installer, no admin rights, nothing left behind. Send them the link for their system:

- [Windows](https://github.com/darkharasho/sai-rs/releases/latest/download/sai-assist-windows.exe) (signed exe)
- [Linux](https://github.com/darkharasho/sai-rs/releases/latest/download/sai-assist-linux.AppImage) (`chmod +x`, then run)
- [macOS](https://github.com/darkharasho/sai-rs/releases/latest/download/sai-assist-macos.zip) (unzip and open `sai-assist.app`)

They open it and read you the code it shows. In sai-rs the agent connects with `remote_connect`. **Nothing happens until the friend clicks Allow.** They see every action as it runs, can turn on "Ask me before each action", and can end the session at any time (the End session button or closing the window); ending it stops anything still running. Commands run as their own user, never elevated. See the [design](docs/superpowers/specs/2026-12-21-remote-assist-design.md).

![sai-assist waiting for the friend to read out the code](docs/screenshots/assist-code.png)

## Signing in

The first launch asks you to sign in to GitHub (for settings sync) and then to at least one AI provider. Claude, Codex and Antigravity each sign in with their own CLI's login, which sai-rs runs for you: the page opens in your browser and the CLI keeps the token, so sai-rs never sees it. If Claude shows a code instead of returning to the app, copy it and click **Paste code**. The dot next to the provider in the chat footer shows whether it's signed in.

## Settings and keys

Settings live in `~/.config/sai-rs/settings.toml` (`%APPDATA%\sai-rs` on Windows, `~/Library/Application Support/sai-rs` on macOS). **Open Settings** (`ctrl-,` / `cmd-,`) opens the settings pane; **Edit settings.toml** in the pane opens the file, with a commented template on first use. Saved changes apply within a second. Mistakes show in red in the status bar, and the last good settings stay in effect.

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

In the editor: `ctrl-f` find, `ctrl-h` (`cmd-alt-f`) replace, `f3` / `shift-f3` next/previous match, `alt-z` soft wrap, `ctrl-d` select the next occurrence, `alt`-click or `ctrl-alt-up`/`down` to add cursors, `esc` back to one cursor.

In a terminal: `ctrl-shift-f` (`cmd-f`) searches the scrollback, `ctrl`/`cmd`-click opens links, `ctrl-shift-c` / `v` copy and paste. Apps that use the mouse (htop, vim, tmux) get it; hold `shift` to select text instead.

Rebind or add keys with `[[keymap]]` entries in settings.toml; the palette shows each action's id.

<details>
<summary><b>More: workspaces, plugins, GitHub sync and agent tools</b></summary>

### Workspaces

A window can hold several folders: **Add folder to workspace** in the palette adds one, and the × on its row in Files (or **Remove folder from workspace**) takes it out. The file tree, `ctrl-p` and project search cover every folder, and the agent may read and write them all (`--add-dir` for Claude and Antigravity, a writable root for Codex). When the folders are in different repos, the Git panel shows a tab for each. The project's session remembers the folders.

### Plugins

The Plugins sidebar (`ctrl-shift-x`) lists the Claude Code plugins that apply to this project, with the scope each comes from. Hover a row to update or uninstall it, or click On/Off. Below them are the plugins your marketplaces offer; filter and hover to install. It runs the `claude plugin` CLI, so changes are the same as doing it in a terminal, and new chats pick them up.

### GitHub and settings sync

**Sign in** (title bar, or the `github: sign in` command) uses GitHub's device flow: the code is copied and the login page opens. Once you're signed in, `settings.toml` syncs with a private `sai-rs-config` repo in your account (created on first sync). A new machine pulls, local edits push a few seconds after saving, and if both sides changed, this machine's copy wins. The token is stored in `<data dir>/sai-rs/github.json` (mode 0600 on Unix); `github: sign out` deletes it.

### Agent tools

Chats with Claude and Codex get sai-rs tools over MCP: `render_html`, `render_mermaid`, `open_url`, `watch_github_run`, `canvas_write` / `canvas_read` / `canvas_list` and `notify`. The app serves MCP over streamable HTTP on a random 127.0.0.1 port, with a per-run bearer token, and the provider CLI connects to it directly: no helper process starts per chat. Canvases are Markdown files in `<project>/.sai/canvas/` and open as live tabs with clickable checkboxes.

</details>

## Development

Requires Rust 1.100 or newer.

```sh
cargo run -p sai-app [-- <dir|file>]              # open a project (default: current dir) or a file
cargo run -p sai-app -- web                       # with the embedded web pane demo
cargo run -p sai-app -- open <file> [--bench]     # editor pane; --bench auto-scrolls and prints frame times
SAI_RS_X11=1 cargo run -p sai-app                 # Linux: run on XWayland so web panes embed (or set webview.backend = "x11")
```

Linux needs the WebKitGTK 4.1, GTK 3, xkbcommon-x11, Wayland, Vulkan and fontconfig development packages (see `.github/workflows/ci.yml` for the Debian/Ubuntu list). On immutable Fedora (Bazzite/Silverblue), build inside a toolbox/distrobox that has `webkit2gtk4.1-devel` and `libxkbcommon-x11-devel`.

Debugging: `SAI_RS_PROVIDER_LOG=/tmp/provider.jsonl` appends every raw line the provider CLI prints; `SAI_RS_FRAME_STATS=1` prints editor row-build times.

| Crate | What it does |
|---|---|
| `crates/app` | The `sai-rs` binary: workspace shell, title bar, command palette, keymap |
| `crates/settings` | settings.toml loading, defaults and atomic writes |
| `crates/chat` | Provider adapters (Claude, Codex, Antigravity), transcript model, chat log |
| `crates/syntax` | tree-sitter highlighting |
| `crates/bridge` | The MCP server/relay that gives agents sai-rs tools |
| `crates/ui` | Shared widgets (text input, keycaps, labels, fuzzy matcher) |
| `crates/theme` | Colours and bundled fonts (Lilex, IBM Plex Sans; OFL) |
| `crates/buffer` | Rope-backed text buffer |
| `crates/webview` | OS webview panes (wry) placed inside GPUI layout |

<div align="center">
<br>
<sub>MIT licensed · made by <a href="https://github.com/darkharasho">darkharasho</a></sub>
</div>
