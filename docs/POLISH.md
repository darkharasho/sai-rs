# Polish and refinement backlog

These come from a read-through of the code at v0.2.2 (2026-12-16). Nothing was built or profiled, so measure the perf items before acting on them. Line numbers are from that commit and will drift.

Effort: **S** about an hour, **M** about a day, **L** several days. Tags: `UX` · `Stability` · `Perf` · `Platform` · `Infra` · `Code`.

---

## P0: lost work and broken basics

These go against the "stable, no lost work" goal. Fix them first.

- [x] **Quit and window close skip the unsaved-changes prompt.** `Stability` M
  `main.rs:175` calls `cx.quit()` directly. The title bar ✕ (`titlebar.rs:155`) and restart-to-update (`updater.rs:186`) skip the check too. Only `Host::close` (`host.rs:162`) prompts, and auto save is off by default. Send all four through one check for dirty buffers and running chats, then save the session.
- [x] **Auto save overwrites changes made on disk.** `Stability` S
  When a dirty file changes on disk, `editor_view.rs:428` only sets a status line. `schedule_auto_save` (`editor_view/save.rs:84`) then writes over the change, which is often the agent's edit. Set a `conflict` flag that stops auto save until the user picks reload, overwrite or diff.
- [x] **The external-change warning goes away and Save never checks the disk.** `Stability` M
  The next keystroke clears the status (`editor_view.rs:589`). `disk_mtime` has already been updated, so the conflict never comes back, and `write_to_disk` doesn't stat the file before writing. Show a badge that stays until resolved, and compare mtimes before every save.
- [x] **CRLF files get corrupted.** `Stability` M
  Right, Delete and Backspace move one char, so the cursor can land between `\r` and `\n` (`editor_view.rs:642-770`). Typing there writes `\rX\n`, and deleting leaves a lone CR. Treat `\r\n` as one unit in every motion and delete, using a `next_pos`/`prev_pos` helper on `Buffer`.
- [x] **A failed send loses the typed message.** `Stability` S
  `submit` clears the composer (`chat_view.rs:1315`) before `send_now` checks `ensure_session` (`:1507`). If the CLI is missing or won't start, the text is gone. Clear the composer only after the session starts, or put the text back on failure.
- [x] **Background chats drop queued messages without a word.** `Stability` S
  In `Parked::on_events` (`chat_view.rs:118-148`), a failed send or an exit clears `queued`. Record a notice that lists what wasn't sent, or keep the queue so it goes out when the chat is reopened.
- [x] **Per-chat state leaks or disappears when switching chats.** `Stability` S
  `new_chat` and `open_saved` throw away unsent comments and the comment draft (`chat_view.rs:906, 949`). `canvas_updates` is never parked, so ticks from chat A ride along with the next message in chat B. The composer text follows you between chats. Store this state per chat id (see the `ChatState` item under Code).
- [x] **Chat log write failures are ignored.** `Stability` S
  `ensure_log` and every `log.record` throw away their errors (`chat_view.rs:1298, 1913, 155`). On a full disk the chat looks fine but is gone after a restart. On the first failure, show an error that stays ("Chat isn't being saved: …").
- [x] **Release builds have no panic hook, crash log or log file.** `Stability` `Infra` M
  `main.rs` installs no hook. `eprintln!` output goes nowhere when the app is launched from Finder or a .desktop file. Write panics (message, backtrace, version, OS) to `<data_dir>/crash/` and offer them on the next launch. Add a small rotating log, and keep split debug info as a release artifact so crash backtraces can be symbolicated.
- [x] **Windows opens a console window with the app.** `Platform` S
  There is no `windows_subsystem` attribute in `main.rs`, and closing the console kills the editor. Add `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]`. Do the `CREATE_NO_WINDOW` item under Platform first, or child processes will start flashing consoles.

---

## Chat

### Stability
- [x] **Approval cards stay pending forever after an exit or reload.** S
  `TurnDone` resolves questions but not approvals, and `Exited` and `log::load` resolve neither (`transcript.rs:233`, `log.rs:160`). Clicking Allow with no session still shows "Allowed". Mark these cards **Expired** when the turn ends, the process exits or the log loads.
- [x] **A provider killed by a signal looks like a clean finish.** S
  `transcript.rs:237` treats `code == None` as clean, so an OOM kill or segfault just stops the spinner. Count it as unclean unless sai-rs stopped the process itself.
- [x] **The child mutex is held during `wait()`.** S
  The reader thread locks `Mutex<Child>` and blocks in `wait()` (`process.rs:159`). `kill()` needs the same lock on the UI thread (`:177`), so if a CLI closes stdout but keeps running, Stop freezes the UI. `auth.rs:197/220` does the same. Use `try_wait` polling, or signal by pid. Delete the dead `interrupt_signal`.
- [x] **Provider grandchildren (MCP servers, tool shells) outlive a killed chat.** `Platform` M
  `process.rs:75` doesn't create a process group. On Unix, spawn with `process_group(0)` and use `killpg`. On Windows, use a Job Object with `KILL_ON_JOB_CLOSE`. Also reap killed children so they don't stay as zombies (`host/src/lib.rs:114`).
- [x] **Skipping an oversized line has no memory limit.** S
  `process.rs:137` skips a line over 64 MB by reading the rest of it into a new `Vec` with no cap. Discard in chunks with `fill_buf`/`consume` and emit a notice.
- [x] **The "needs you" status only looks at the last 50 items.** S
  `waiting_on_user` (`chat_view.rs:978`) uses `.rev().take(50)`, but `pending_question` scans everything, so the two disagree in busy turns. Keep a count of pending items on `Transcript`.
- [x] **Codex and Antigravity can report a fake "Allowed".** `UX` S
  Codex `respond` returns `Ok` for unknown ids, and Antigravity's `respond` does nothing (`codex.rs:173`, `antigravity.rs:107`). Codex `requestUserInput` is answered with empty answers and never shown (`codex.rs:366`). Return errors for unknown ids and turn `requestUserInput` into a `ChatEvent::Question`.
- [x] **Antigravity prompts can go over the OS command-line limit.** M (medium confidence)
  The whole prompt is passed as `--print` (`antigravity.rs:65`), and Windows caps a command line at about 32K. Check the length first and show a clear error, or use stdin if agy supports it.
  Done: the prompt goes over stdin as one `{"event":"user","message":{"role":"user","content":…}}` line (`--input-format stream-json --print ""`, agy 1.5.32), so there's no limit to check.
- [x] **Antigravity replies only show once the turn ends, if at all.** S
  agy 1.5.32 streams replies as `step_update.text_delta` on `agent_response` steps, which the parser never read: the reply only came from the final `result.response`, all at once after every tool card, and was lost whenever a turn had no result (Stop, crash). Tool steps had no id, so a second tool replaced the first card; failed and output-less tools never finished; subagent steps were dropped; usage was the whole conversation's. Read the step frames as they come.
- [x] **The follow view's `pending` map only grows.** S
  Entries are removed only on `End` (`follow_view.rs:368, 412`). Clear it when a turn ends and on `RootChanged`.

### Perf
- [x] **The chat list reads every chat log on every render.** M
  `shell.rs:2290` calls `log::list(chats_dir())` from `chat_list()`. That opens every `.jsonl` file for every project and parses up to 200 lines of each. During a turn the 100 ms ticker (`chat_view.rs:1129`) makes this about 10 times a second. Cache the list in `Shell` and refresh it on `StatusChanged` or `TitleChanged`.
- [x] **Assistant markdown is re-parsed in full on every render.** M
  `assistant_body` (`chat_view.rs:2257`) runs `markdown::blocks` over the whole message, then a second parse per block (`markdown.rs:1025, 1131`). Total work grows with the square of the reply length. Cache blocks per item, keyed by item and text length, and re-parse only the last block while streaming.
  Done: blocks are cached per item and only the last block is split again while streaming; with the transcript cached (see the ticker item), items render only when the chat changes. Each block's own parse still runs when it's drawn, since it builds the elements.
- [x] **The ticker redraws the whole window.** S/M
  Have the 100 ms tick redraw only the live status line, not every visible message.
  Done: the transcript is a cached view and the tick notifies only the status line. GPUI still re-renders the notified view's ancestors (the shell), so caching the shell's other panes would cut the rest.
- [x] **Every turn end re-measures the whole transcript.** S
  `TurnDone` and `BackgroundTasks` set `target = Some(0)` (`chat_view.rs:1950`), which re-measures every item and can make the scroll position jump. Splice only the tool items that changed.
- [x] **Tool output has no size limit.** S/M
  `ToolOutputDelta` keeps appending (`transcript.rs:117`). Each render runs `lines().collect()` over all of it just to show the last 6 lines (`chat_view.rs:3394`). Track the line count and tail as output arrives, cap storage at about 256 KB with a "truncated" marker, and add "open in tab" for the full output.
- [x] **Blocking work runs on the UI thread.** M
  `log::load` when opening a chat (`chat_view.rs:933`), `git worktree list` on the first send (`:1361` → `worktree.rs:84`), and `Scene::build` doing a full parse of files up to 4 MB in follow mode (`follow_view.rs:457`). Move each to the background executor.
  Done: `log::load` and the worktree claim. Left: `Scene::build` (part of the follow-mode redesign).

### UX
- [x] **Approvals have no keyboard controls.** S
  Allow and Deny are mouse-only (`chat_view.rs:3495`). Add `AllowPending` and `DenyPending` actions for the newest card and show their keycaps.
- [x] **Pressing Stop on Antigravity shows a red error.** S
  `interrupt` kills the process, then `finish` emits `Error "agy exited (signal)"` (`antigravity.rs:101, 269`). Set a `stopped` flag so `finish` emits only `TurnDone`.
- [x] **Error cards don't help the user recover.** S
  The wording varies ("Provider exited" vs "agy exited"), and auth errors say to run `agy` in a terminal even though the app has its own Sign in bar. Write all error messages in one helper, point auth failures at the in-app sign-in, and add Retry and Copy buttons.
- [x] **The empty state shows a fake clock and no key hints.** S
  Replace the hard-coded `[00:00.0] READY` (`chat_view.rs:3947`) with a dense row of keycaps: send, queue or interrupt (per `send_while_busy`), cycle provider, stop.

---

## Editor

### Stability
- [x] **Atomic save replaces symlinks and drops owner and xattrs.** S/M
  `rename(tmp, path)` (`buffer/src/lib.rs:403`) turns a symlinked dotfile into a regular file, breaks hard links, and fails when the directory isn't writable. Canonicalize the path first, and write in place when the file has several links or the directory isn't writable.
- [x] **Opening files blocks the UI and fails on non-UTF-8 or binary files.** M
  `Rope::from_reader` and a full tree-sitter parse run on the UI thread (`buffer/src/lib.rs:100`, `shell.rs:949`). Load in the background behind a placeholder tab, sniff for NUL bytes and BOMs, and fall back to lossy, read-only text for invalid UTF-8.
- [x] **ropey's line breaks may not match git, ripgrep or tree-sitter.** S (check this)
  If ropey's default features treat FF, VT, NEL, U+2028 and U+2029 as line breaks, search hits and gutter marks land on the wrong line. Consider `default-features = false, features = ["simd"]`.
- [x] **Replace All stops at 10,000 matches without saying so.** S
  `find.rs:16, 199` acts on the capped match list. Run it uncapped inside `begin_batch`/`end_batch`.
- [x] **Project-wide Replace edits files under dirty editors and hides errors.** M
  `search/src/lib.rs:138` writes to disk directly. The next save of an open editor undoes the replacement, per-file errors are `.ok()`'d away, and the temp file drops the extension and isn't fsynced. Send open files through their `Buffer` as one undo step and report failures.

### Feel
- [x] **Undo groups never break during steady typing.** S
  `group_until` moves forward on every edit (`buffer/src/lib.rs:328`), so a minute of typing becomes one undo step. Also break groups on word and line boundaries, when switching between insert and delete, and after 2-3 s.
- [x] **Reloading from disk wipes undo history.** M
  `reload` (`buffer/src/lib.rs:436`) replaces the whole rope. Apply it as one recorded edit, ideally a minimal diff, so you can undo back to your version.
- [x] **No bracket or quote auto-close, no matching-bracket highlight, and naive indenting.** M
  Enter between `{|}` doesn't split the pair, and the `:` indent rule fires in every language (`editor_view.rs:790`). Add a per-language pairs table with skip-over, split on Enter, and a bounded matching-bracket highlight.
- [x] **Lines over 1024 chars are cut off, and the caret falls back to column 0.** M/L
  `display_line` truncates the line (`buffer/src/lib.rs:172`), and a missing map entry falls back to column 0 (`editor_view.rs:1276`). Render the visible horizontal window instead of a fixed prefix, and clamp the fallback to `map.last()`.
- [x] **Wide and combined characters misalign the cursor and clicks.** M
  `expand_tabs` counts every char as one column (`editor_view.rs:249`). Use `unicode-width` and move by grapheme, as `TextInput` already does.
- [x] **The IME candidate window shows in the wrong place.** S
  `bounds_for_range` ignores the range and soft wrap (`editor_view.rs:1556`), `new_selected` is ignored, and every composition step goes into undo.
- [x] **Drag-select stops at the viewport edge, and horizontal scroll has no right limit.** S/M
  `editor_view.rs:1103`. Track the drag on the root element with autoscroll, and clamp `scroll_x`.
- [x] **`TextInput` has no undo or redo.** M
  The composer, commit message and comments can't recover from select-all-and-type (`ui/src/text_input.rs:50`). Add a snapshot stack, shift-home/end, shift-word selection, and double-click to select a word.

### Perf
- [x] **The status bar compiles a tree-sitter query on every shell render.** S
  `Editor::language()` → `language_name` → `language_for` → `Query::new` (`syntax/src/lib.rs:84, 195`). It runs on every keystroke and is worst for JS/TS. Store the name on the editor and cache compiled `LanguageConfig`s in a `OnceLock`.
- [x] **The wrap map is rebuilt on every keystroke.** M
  The cache key includes the buffer version (`editor_view/wrap.rs:63`). Rebuild only the lines that changed, and do a full rebuild only when the width or tab size changes.
- [x] **The find bar rescans the whole file on every edit.** S/M
  `find.rs:107` also clones the query each frame and folds case for ASCII only. Debounce the search, rescan only the touched lines, and compare the key without cloning.
- [x] **Git marks and blame copy the whole buffer on the UI thread.** S
  `rope().to_string()` (`editor_view/marks.rs:58, 108`). Send `rope().clone()`, which shares structure, to the background task and convert it there.
- [x] **Syntax reparse runs inside `render`.** M
  `editor_view.rs:622`. Parse on a background thread (a tree-sitter `Tree` is `Send`) and show the last highlights until it finishes. Also check whether `set_match_limit(256)` drops highlights.
- [x] **The diff view runs git on the UI thread and clones every hunk each frame.** S/M
  `diff_view.rs:94, 159`. Load in the background and cache the rows. Later, add word-level change highlighting, delta style.

---

## Terminal

- [x] **Alt+F and Ctrl+Alt combos are sent without the ESC prefix.** `UX` S
  `!key.starts_with('f')` (`terminal/src/lib.rs:625`) also excludes the letter `f`. Exclude only `f1`-`f12`. Alt-screen wheel scrolling should also send SS3 when `APP_CURSOR` is set (`terminal_view.rs:530`).
- [x] **No IME or dead-key input.** `UX` M
  `terminal_view.rs:240` reads only `key_char`. Register a minimal `EntityInputHandler` that writes committed text to the PTY.
- [x] **Exit or Title events can be dropped under heavy output.** `Stability` S (medium confidence)
  A bounded channel of 256 with `try_send` (`terminal/src/lib.rs:68, 218`). Merge wakeups into one dirty flag and send Exit, Title and Copy on their own unbounded channel.

---

## Shell, panels and settings

### Stability
- [x] **Git push, pull and "Write message" can hang forever.** M
  `Command::output()` has no timeout (`git_panel.rs:188`, `git/src/lib.rs:209, 347`), and SSH prompts can still block. Add a timeout and a Cancel button, and set `GIT_SSH_COMMAND="ssh -o BatchMode=yes"`.
- [x] **Git operations can overlap.** S
  `GitPanel::run` doesn't check `busy`, so double-clicking Push races on `index.lock`. Return early when busy and draw the buttons disabled. `PluginsPanel::run` already does this.
- [x] **The close-tab prompt uses a tab index that can go stale.** S
  `close_tab_at` (`shell.rs:1546`) uses the index after the async prompt returns. Look the tab up again by entity id.
- [x] **Settings sync isn't debounced and can drop edits.** S
  Every change schedules its own sync, and changes made during a sync never get pushed (`account.rs:59, 161`). Keep one pending flag and run again after the current sync finishes.
- [x] **Each window overwrites `open-workspaces.json`.** S
  `host.rs:224` writes only that window's shells. Save the union across all windows, and save on close and quit.
- [x] **Update downloads fail after 30 s.** S
  The shared client sets `timeout_global(30s)` (`github/src/lib.rs:37`). Give downloads a client with a connect timeout and a stall timeout instead, and stream to a file while hashing.
- [x] **The updater uses a predictable `/tmp` path.** S
  `update.rs:267` uses `/tmp/sai-rs-update-{version}`. Use a random private directory or one under the cache dir.
- [x] **The token file is briefly world-readable.** S
  `write_atomic` sets 0600 only after the rename (`github/src/lib.rs:211`, `settings/src/lib.rs:467`). Create the file with `mode(0o600)`, and retry the rename once on Windows.
- [x] **The bridge has no read timeout or line limit, and a failed `serve()` is silent.** S
  `bridge/src/lib.rs:139-164`, `main.rs:186`. Add `set_read_timeout`, `take(4096)` on the hello line, and a status-bar notice when it fails.

### Perf
- [x] **Ctrl+P walks the whole project on the UI thread.** M
  `shell.rs:589` walks up to 100k files. Open the picker at once and fill it from a background walk or a cached index.
- [x] **Git subprocesses run on the UI thread.** S
  `repo_root()` runs from `GitPanel::new`, `set_cwd` and `set_folders`, and the branch picker runs `git branch` (`git_panel.rs:92-134`, `shell.rs:771`). Switching chats stalls on this.
- [x] **The git panel keeps refreshing while hidden.** S
  Only `show()` updates `visible` (`shell.rs:1677`). `toggle_sidebar` and `set_shown` don't, so hidden workspaces keep running `git status` every 3 s. Work out visibility in one helper.
- [x] **Git file rows aren't virtualized.** M
  `git_panel.rs:478, 624` builds every row on each render. Use `uniform_list`, as the file tree does.
- [x] **Startup restores every tab synchronously and shows a blank screen while checking sign-ins.** M
  `restore_session` (`shell.rs:441`) and `Gate::Checking` (`:2822`). Load tabs when first activated, and show a "checking sign-ins…" line.

### UX
- [x] **File-open errors overwrite the backend label in the status bar.** S
  `shell.rs:955, 1011, 1772` write into `self.backend`. Use `set_notice()` instead.
- [x] **One rule for errors.** M
  Today the panels show errors in at least four ways, and a git error is never cleared by a later successful refresh (`git_panel.rs:177`). Proposed rule: errors stay inline in their panel until fixed, and confirmations use the timed status-bar message. Also check how `editor.status` ranks against other status messages (`shell.rs:2613`).
- [x] **Git actions are declared but not wired up.** S
  `Commit`, `Push`, `Pull`, `Refresh` and `GenerateCommitMessage` (`git_panel.rs:17`) have no handlers or bindings, so they don't appear in the palette. Wire them up and add keycaps.
- [x] **Hiding the sidebar leaves focus inside it.** S
  `toggle_sidebar` (`shell.rs:1659`). Move focus to the composer, as `toggle_right_pane` already does.
- [x] **The rail has no tooltips, and its numbers suggest keys that don't exist.** S
  "01 CHT … 04 SRC" (`shell.rs:2061`) looks like Ctrl+1…6, but the real keys are secondary-shift-letter. Add tooltips with keycaps from `keys_for`, or bind secondary-1…6.
- [x] **The status bar always shows a "Normal" mode pill.** S
  `shell.rs:2597` shows it, but there is no modal editing. Remove it, or use the slot for something real.
- [x] **Number settings only have +/− buttons.** S
  Moving the sidebar width from 120 to 800 takes about 68 clicks (`settings_pane.rs:151`). Let the field take typed numbers.
- [x] **Hard-coded values that should follow settings or the theme.** M
  - The theme is fixed to `Theme::dark()` (`main.rs:166`); there is no light theme. (Done: `Theme::light()`, warm paper and ink with a deepened amber, AA-checked by tests; `ui.theme = "dark" | "light" | "system"` applies live, and the terminal's ANSI colours and the dialog scrim come from the theme.)
  - The Mermaid page copies theme hex values and loads the library from a CDN, so diagrams fail offline (`shell.rs:2903`). Bundle it and take colors from `Theme`. (Done without bundling, to keep the binary small: colours come from `Theme`, and offline it says so and shows the source.)
  - The commit-message model is hard-coded to `"haiku"` (`git_panel.rs:320`). Add `git.commit_model`.
  - "Open Web Demo" shows up in the release palette (`actions.rs:59`).
- [x] **Sign-in blocks the whole editor, GitHub included.** M
  `onboarding.rs:56`. Offline users can't open a file. Make GitHub optional ("local settings only"), and allow the editor to open with chat disabled until a provider is signed in.
  Done: "Local only" skips GitHub and "Continue without chat" skips the providers. Passing the screen once is remembered (`onboarded`), so later launches open the editor at once and never wait on the sign-in checks. With no provider signed in, the chat pane shows which CLIs were found with a Sign in button each, and the composer comes back once one signs in. "Write message" in git is disabled with a reason, and the follow tab says chat is off.

---

## Platform

- [x] **Set `CREATE_NO_WINDOW` in `sai_host::command` instead of at each call site.** S
  It's missing for the commit-message `claude` call, `title.rs:73, 87`, `gh auth token` (`runs.rs:108`) and updater `tar` (`update.rs:320`). Routing `gh` through `sai_host` also makes it work inside the Flatpak.
- [x] **The Windows updater runs whatever `tar` is first on PATH.** S
  GNU tar from Git-for-Windows can't read zip. Call `%SystemRoot%\System32\tar.exe`, or use a zip crate.
- [x] **WebView2 data probably lands next to the exe.** S (check this)
  `webview/src/lib.rs:656` passes no `WebContext`. Use `data_dir()/webview`.
- [x] **Flatpak binary lookup runs a login shell on the UI thread and caches misses forever.** S
  `host/src/lib.rs:128`. Look it up in the background with a timeout, and cache only hits.
- [x] **The Wayland scale probe blocks startup with no timeout and falls back to scale 2.** S
  `wayland_env.rs:100`. Add a deadline, and fall back to 1 or to GPUI's scale.
- [ ] **Every Linux launch links GTK and WebKitGTK.** L (measure first)
  This costs startup time and memory, and the AppImage won't start without WebKitGTK 4.1. If `LD_DEBUG=statistics` shows real cost, move webviews into a helper process or behind a cargo feature.
  Measured (release build, warm cache, Fedora 44): an empty C program linked against WebKitGTK 4.1 and GTK 3 takes 42.8 ms to start and exit and peaks at 43 MB RSS, against 0.7 ms and 1.3 MB unlinked. The dynamic loader alone is about 16M cycles (55k relocations, 165 libraries); the rest is library constructors and page faults. `sai-rs mcp-bridge`, which exits at once, took 50 ms and 47 MB, so these libraries are most of the app's load cost, and every provider's bridge process paid it too. Not restructured: moving webviews into a helper process or loading WebKitGTK with `dlopen` touches every webview path.
  Bridge cost removed: the app now serves MCP over streamable HTTP on its 127.0.0.1 listener (bearer token, `/mcp/<window>`), and Claude (`--mcp-config` `type: http`) and Codex (`mcp_servers.<name>.url` + `bearer_token_env_var`) connect to it directly, so `sai-rs mcp-bridge` and its GTK load are gone. Per chat (debug build, Fedora 44) that is one process and about 49 MB RSS less: before, a Claude or Codex chat had a `sai-rs mcp-bridge` child at 49.3–49.6 MB; after, none. The Flatpak shares the host network (`--share=network`), so host CLIs reach the sandbox's listener the same way. Antigravity gets no sai-rs tools, as before: `agy` takes HTTP MCP servers, but only through the persistent `agy mcp add`. The app itself still links GTK and WebKitGTK.
- [x] **Opening files from the OS.** S/M
  `Exec=sai-rs %F` passes several files, but only the first is read (`main.rs:118`). There's no single-instance handoff, so each open starts a new process. `Info.plist` has no `CFBundleDocumentTypes`.
  Done: every file argument opens, and macOS gets `CFBundleDocumentTypes` plus the open-documents event. Not done: single-instance handoff on Linux and Windows (each open still starts a new process).

## Webview perf

- [x] **The GLib pump and the per-pane frame timers wake every 8 ms forever.** M
  `webview/src/lib.rs:122, 721`. Stop the pump when no panes are left, and pause timers for hidden panes.
- [x] **Offscreen frames are copied twice and reallocated on every damage.** M
  `offscreen/frame.rs:82`. Reuse the surface and buffer, cap the copy rate at 60 Hz, and use the damage rect.
  Done: one allocation and one copy per frame (cairo paints into the frame's own buffer), at most 60 a second. Not done: reusing a buffer or copying only the damage rect, since GPUI images are immutable and every frame needs a new buffer anyway.

---

## Infra and release

- [x] **CI has no fmt or clippy gate.** S
  Add `cargo fmt --check` and `cargo clippy --workspace --all-targets -- -D warnings` (`ci.yml:41`).
  Done: a `lint` job on Linux runs both alongside the build matrix. The tree was formatted and clippy-clean when it landed; clippy only sees Linux code, so macOS- and Windows-only code isn't linted.
- [x] **CI never runs the web selftest, never tests macOS arm64, and has no size limit.** M
  Add a weston job that runs `scripts/headless-wayland.sh`, an arm64 test job, and a binary-size threshold that fails the build.
- [x] **Release profile and dependencies.** S
  Try `lto = "fat"`. Remove duplicate crate versions (`sha2` 0.10/0.11, `base64` 0.22/0.23, `dirs` 6/7). Add a `rust-toolchain.toml`, and test the declared `rust-version` in CI.
- [x] **Release supply chain.** S
  Scope `contents: write` to the publish job only and pin actions to commit SHAs (`release.yml:15`). Pin and checksum `appimagetool` (`:80`). Consider signing `SHA256SUMS` with minisign and having the updater verify it.
- [x] **RELEASING.md is missing the Flatpak asset from its table.** S
  Done, but not run in CI yet: the weston selftest step and the arm64 job (pushes to main only, since arm64 runners queue) are unverified until the first run. Size limits: Linux 48 MiB; macOS and Windows a loose 64 MiB until measured.
  Done: fat LTO (43.5 vs 47.3 MB, about 80 s more per warm release build); sha2 0.10 dropped. base64 0.22 (alacritty_terminal) and dirs 6 (zed-font-kit) stay, since our crates aren't their only users. `rust-toolchain.toml` pins 1.100, and CI checks it equals `rust-version`, so every CI build tests the MSRV.
  Done: `contents: write` only on the publish job, actions pinned to commits, appimagetool 1.9.1 and the type2 runtime pinned and checksummed. Not done: minisign. It needs a signing key kept as a secret, the public key built into the app, and verification in the updater; worth doing, but it's a design change, not a quick fix.

---

## Code health

- [x] **Extract a `ChatState` struct.** M
  `Parked` copies `ChatView`'s fields one by one in four places and has already missed some (`chat_view.rs:74, 897, 933, 1046`). Swap the struct with `mem::replace`. This fixes the per-chat state item in P0.
- [x] **Split `chat_view.rs` (4,250 lines).** M/L
  Move cards, footer, watch, comments and worktree code into `chat_view/*`. `watch_card` calls `ensure_watch` during render (`:2732`), which starts polling tasks from inside render. Start watches from `on_events` and on load instead. (Done in polish/chat: watches start from events and when a chat is shown.)
  Done: `chat_view/` has state, cards, messages, comments, watch, worktree and footer (with attach from before).
- [x] **Split `shell.rs` (2,966 lines).** L
  Move out `handle_tool` → `bridge_tools.rs`, the pickers → `pickers.rs`, worktree tabs, the region renderers → `shell/`, and the Mermaid and URL helpers.
  Done: `shell/` has bridge_tools, pickers, worktree_tabs, title_bar, sidebar (rail, file and chat lists), panes, status_bar and web.
- [x] **One auto-allow helper for sai-rs tools.** S
  The `mcp__sai-rs__` check appears three times, each slightly different (`chat_view.rs:106, 1907, 1990`).
- [x] **Shared widgets in `sai_ui`.** M
  There are four button implementations at three heights (`git_panel.rs:350`, `plugins_panel.rs:225`, `onboarding.rs:94`, `settings_pane.rs:328`). Selected rows are styled differently in different places. Small leftovers: the crosshair hard-codes `32.` instead of `titlebar::HEIGHT` (`shell.rs:2829`), the hint string "ctrl-`" is hard-coded (`:2156`), and `SidebarView::Terminal` looks unreachable. (Buttons, segments and tooltips now come from `sai_ui`; list-row selection styles were left as they are.)
