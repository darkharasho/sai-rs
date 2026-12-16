# sai-rs implementation plan (v4)

## Decisions
- **What it is:** a new app inspired by sai, built alongside it as a spinoff. It doesn't replace sai and doesn't read sai's config or history.
- **Order:** chat first, with Claude, Codex and Antigravity from day one.
- **Web content:** render_html, mermaid, canvas widgets, 3D models and browser tabs open in an **OS webview pane** (`wry`: WKWebView / WebView2 / WebKitGTK). The system browser is the fallback. The rest of the UI is native.
- **Config:** new and separate. TOML in `~/.config/sai-rs/`, with its own app id so it can be installed next to sai.
- **GitHub sign-in:** in scope (device-flow OAuth → settings sync).
- **GUI:** GPUI from the standalone repo `github.com/zed-industries/gpui`.
- **Linux webview:** the WebKitGTK dependency is accepted.
- **Mobile/remote relay:** out of scope for v1.
- **Theme:** as in the mock. Accent is **sai amber `#c8943e`**. Fonts: Lilex (mono) + IBM Plex Sans (prose), bundled.
- **LSP:** later, not v1.
- **Settings sync:** a new private `sai-rs-config` repo.

## Recommended stack
- **GUI:** GPUI (`zed-industries/gpui`, standalone; macOS / Windows / Linux)
- **Editor:** `ropey` + `tree-sitter`
- **Terminal:** `alacritty_terminal` + `portable-pty`
- **Git:** `gix`, plus the `git` CLI for push/pull/auth
- **Search:** ripgrep's `grep-searcher` + `ignore` crates
- **Providers:** run the CLIs as child processes, the same way sai does:
  - Claude: `claude --input-format stream-json --output-format stream-json`
  - Codex: `codex app-server` (JSON-RPC)
  - Antigravity: `--print --output-format stream-json`
  - ACP as the generic fallback adapter
- **Persistence:** atomic writes, crash-recovery swap files, append-only chat log on disk

## Design language
Drawn from artcraft, delta.dev and zed.dev:
- **Surfaces:** cool near-black neutrals with low chroma (delta's ramp is oklch 14–23% L, hue ~240). Panels are separated by **1px hairlines, not shadows**, with corner radius 0–2px.
- **Grid motifs:** small `+` crosshair marks where panel borders meet (zed/delta). A ruler-tick strip on the scrollbar shows diagnostics and search hits (artcraft's right-edge ruler).
- **Three type voices:**
  - Monospace for code and the UI's structure (Lilex or Geist Mono)
  - 11px **UPPERCASE tracked labels** (~0.15em) for panel headers, tabs and status (artcraft nav)
  - A proportional font for chat prose (iA Writer Quattro / IBM Plex Sans)
  - A serif (IBM Plex Serif) only on empty states and headings
- **Active state = inversion:** a light block with dark text (artcraft's `HOME` pill, delta's red `HOME`). No glows or gradients.
- **Keycaps on actions:** small boxed shortcut letters inside buttons (`Download [D]` on both delta and zed). They make the app keyboard-first.
- **Numbered sections** (`01/ CHAT`, `02/ FILES`) in the sidebar and settings.
- **One accent colour.** Everything else is neutral.
- **Fonts:** all of the above are OFL, so they can be bundled (~1–2 MB).

## Phases
- [ ] **0. Spikes:**
  - [x] A GPUI window rendering the theme (GPUI 0.3 from crates.io; needs Rust ≥ 1.100)
  - [x] A `wry` webview in a GPUI pane on Linux/X11: renders, follows resizes. Native Wayland can't embed (see below)
  - [x] Real mouse and keyboard input inside the webview (checked by hand on XWayland)
  - [x] 100 MB / 2.9M-line file: opens in ~90 ms; scrolls at 120 fps (p99 8.4 ms) on X11
  - [x] Same scroll check on native Wayland, focused: p50 8.34 ms (120 fps), p95 8.71, but p99 24.9 / max 41.9 ms. Look into the occasional dropped frames when the real editor lands (phase 3)
  - [x] CI builds: Linux and Windows green; macOS waiting on a free GitHub runner
- [x] **1. Shell + theme:** layout, hairline grid, command palette, keybindings, TOML settings (live reload), resizable panes, custom title bar (CSD on Linux, caption areas on Windows, traffic lights on macOS), placeholder `S/` logo
  - [x] Final logo + app icon (kanji 才 on amber, `assets/logo.svg`)
- [x] **2. Chat:**
  - [x] Provider trait + Claude/Codex/Antigravity adapters (protocols checked against claude 2.1, codex 0.172, agy 1.5)
  - [x] Streamed markdown and tool-call cards
  - [x] Approvals (Claude control protocol, Codex server requests), queue, usage/context meters
  - [x] Session history and crash-safe log, resume after restart
  - [x] Multi-line composer (Shift+Enter; done in phase 3)
  - [x] Antigravity live test (agy 1.5 signed in; a turn streams and finishes)
- [x] **3. Editor:** buffer, undo, tree-sitter, tabs, file explorer
  - [x] Rope buffer with grouped undo/redo, atomic save, reload on external change
  - [x] Tree-sitter: 15 languages, incremental reparse, viewport-only highlight queries
  - [x] Editing: cursor/selection, word motions, smart home, auto-indent, tab/outdent, comment toggle, duplicate/delete line, clipboard, IME, mouse select (word/line on double/triple click)
  - [x] Tabs with dirty markers and save prompt, gitignore-aware file tree, quick open (ctrl-p)
  - [x] Multi-line chat composer (wraps, Shift+Enter)
  - [ ] Diff view → moved to phase 6 (needs git)
  - [x] Find/replace in file (ctrl-F / ctrl-H): highlights, count, case toggle, replace one/all as one undo step
  - [x] Soft wrap (alt-Z): wraps at spaces to the pane width; motion, clicks, selection and find work per row; off for files over 20k lines
  - [x] Multi-cursor: alt-click, ctrl-alt-↑/↓, ctrl-D next occurrence; typing, paste, deletes, Enter, Tab and motions at every cursor; one undo step per keystroke; Esc collapses
  - [ ] Recheck the 100 MB bench: this run showed 60 fps, but the app's own row work is 0.01–0.1 ms/frame and Sunshine was capturing the screen
- [x] **4. Webview panes:** render_html / mermaid / canvas / browser tabs, plus the MCP tool bridge that feeds them
  - [x] MCP bridge: app listens on localhost with a token; providers run `sai-rs mcp-bridge` (Claude via --mcp-config, Codex via -c overrides)
  - [x] Tools: render_html, render_mermaid, open_url, canvas_write/read/list, notify; sai-rs's own tools are auto-allowed
  - [x] Canvas tabs: live Markdown in .sai/canvas (compatible with sai), clickable checkboxes write back
  - [x] Web tabs hide while inactive or under the palette (native webviews draw on top)
  - [ ] Antigravity: needs `agy mcp add` (persistent), not wired yet
  - [x] Address bar for browser tabs: back/forward/reload, URL or search, follows page navigation
  - [x] "[Canvas update]" lines: ticking canvas tasks queues them for the next chat message (ticking back cancels)
- [x] **5. Terminal:** alacritty_terminal PTY + grid, colours (16/256/truecolor), bold/italic/inverse/dim, alt screen (less/vim), scrollback, selection + copy/paste (ctrl-shift-c/v), bracketed paste, resize-to-fit, shell keys (ctrl-w/l/p…) go to the shell
  - [x] Mouse reporting for TUI apps (SGR/UTF-8/legacy; shift selects)
  - [x] Links: ctrl/cmd-click opens OSC 8 hyperlinks and plain http(s) URLs
  - [x] Search in scrollback (ctrl-shift-F / cmd-F): select + scroll to matches, wraps around
- [x] **6. Git + search:** stage/commit/push, AI commit messages, project search and replace
  - [x] Git sidebar via the git CLI: branch, ahead/behind, staged/unstaged, stage/unstage/discard, commit, push/pull; status bar branch
  - [x] Diff tabs: unified and side-by-side
  - [x] "Write message": Claude (haiku) drafts a commit message from the staged diff
  - [x] Project search on ripgrep's libraries: streaming, smart case, regex, whole word, gitignore-aware; click to jump; replace all
  - [x] Gutter change marks vs HEAD (live, unsaved edits included)
  - [x] Branch switching: click the branch in the git panel or "Switch Branch"
  - [x] Hunk staging: Stage / Unstage hunk buttons in diff tabs (git apply --cached)
  - [x] Inline blame for the cursor line (author, age, summary; live buffer via git blame --contents)
- [x] **7. Workspaces:** multiple projects, GitHub sign-in + settings sync
  - [x] One window per project: `sai-rs <dir|file>`, Open Folder (ctrl-o), Open Recent (ctrl-shift-o), New Window; window titles per project
  - [x] Agent tool calls open tabs in the window whose chat made them
  - [x] GitHub device-flow sign-in (sai's OAuth app), token in a 0600 file, title-bar account button
  - [x] Settings sync to private `sai-rs-config`: pull on new machines, push on edits, conflict keeps local
  - [ ] Not exercised live yet: sign-in and the first sync create/touch your GitHub repo, so that's yours to click
  - [x] Meta workspaces: add/remove folders per window; tree, quick open, search and the agent span them all; kept in the session
  - [x] Git panel: one tab per repo when the workspace's folders span several
  - [x] Plugin management: Plugins sidebar (ctrl-shift-X) for Claude Code plugins: enable/disable, update, uninstall, filter and install from marketplaces (via `claude plugin`)
  - [x] Confirm dialogs drawn in the app's style on Linux (Enter = first button, Esc = cancel); macOS/Windows keep native dialogs
- [ ] **8. Release:** `release.yml` on `v*` tags; publishes only after every platform builds and passes its signing check
  - [x] Windows zip, exe signed via Azure Artifact Signing (verify prints status only); icon + version info embedded
  - [x] macOS universal `.app` (x86_64 + arm64), Developer ID signed, notarized, stapled; `.dmg` + `.zip`
  - [x] Linux AppImage + tarball (uses the system's GTK/WebKitGTK); `.desktop` file and icons
  - [x] Auto-update: checks GitHub releases on start and every 6 h, sha256-verified download, in-place swap, "restart to update" chip; `[update] check = false` turns it off
  - [x] Repo secrets: Azure + Apple signing secrets on `sai-rs`
  - [x] Dry run of `release.yml`: Windows signature `Valid`; macOS app + dmg notarized, stapled, Gatekeeper accepted
  - [x] Tag v0.1.0: published with all six assets
  - [x] Live update test (Linux tarball): download, sha256 check, swap, restart into the new binary
  - [x] Updater fix: an inherited `$APPIMAGE` no longer points it at another app's AppImage (fixed in v0.1.1)
  - [x] Tag v0.1.1: published; real v0.1.0 → v0.1.1 upgrade verified (footer chip → install → restart)
  - [x] Flatpak (release bundle `sai-rs-<version>-x86_64.flatpak`, host tools via flatpak-spawn)
  - [x] Final logo (kanji 才; icons regenerated from `assets/logo.svg`)
- [x] **Sign-in gate:** first launch requires GitHub, then at least one AI provider; each provider signs in through its own CLI's OAuth (no terminal), with status dots and a sign-in bar in chat
- [x] **Layout:** collapsible right pane (ctrl-J, » / «); project switcher on the title-bar project name (ctrl-shift-O)
- [x] **Conversation:** speaker gutter, tool runs fold into one activity line, comment on any block of a reply (pending until sent, linked to the answer)
- [x] **Sessions:** each project's tabs, active tab, chat and layout come back on reopen; desktop launches reopen the last project
- [x] **Editor fixes:** undo back to the saved text clears the unsaved dot

## Spike findings
- **Linux build:** happens in the `fedora44-build` distrobox (WebKitGTK and xkbcommon-x11 headers). The binary runs on the host.
- **Webview, X11:** GPUI's X11 backend gives an XCB handle, and wry only takes Xlib, so a small adapter translates it. WebKit's DMA-BUF renderer shows a blank page under XWayland, so it's switched off automatically.
- **Webview, Wayland (decided):** WebKitGTK can't be parented to GPUI's Wayland surface. Native Wayland is the default and web panes there show an OPEN IN BROWSER button (HTML content goes through a temp file). `SAI_RS_X11=1` runs on XWayland so panes embed; it becomes a real setting once config exists. Offscreen WPE rendered as a GPUI texture is parked for later.
- **macOS:** GPUI 0.3 has a `NativeView` API that composites a WKWebView *inside* the GPUI scene, so overlays can cover it. Better than a plain child view.
- **Size and memory:** release binary 24.9 MiB. GTK now starts only when a webview embeds. Idle on native Wayland: RSS 202 MiB, but the app's own (anonymous) memory is 43 MiB; most of the rest is shared NVIDIA/Mesa driver libraries. XWayland with a live webview: RSS 260 MiB.

## Remaining open questions
- [x] **Wayland web panes:** native + browser fallback by default, XWayland opt-in, WPE later.
- [ ] **Delta link:** `delta.dev/deltad` returns a 404. Did you mean `/deltadb`?
