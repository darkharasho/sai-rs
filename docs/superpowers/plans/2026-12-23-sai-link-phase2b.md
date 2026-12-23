# sai link phase 2b Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The phone app can do what the desktop does for files, terminals, git and search, and it notifies the owner when an agent needs them:
- editing files (with save)
- terminals
- git: status, diffs, stage, commit, branches, pull and push
- project search
- push notifications for approval needed, question, agent done and error, while the app is closed

**Architecture:**
- **Desktop topics and ops.** The desktop gains link topics and ops for terminals, buffer edits, git and search, as spec'd in
  `docs/superpowers/specs/2026-12-22-sai-link-design.md` §1 (topics) and §2 (independent clients: each client gets its own terminals and buffers).
- **Phone views.** The phone gets views for each of them, in the existing shell. They replace the disabled TERMINAL / GIT / SEARCH entries.
- **Push.** Push goes through a `/v1/push` route on the sai-rs relay Worker. The route is modelled on `../sai/relay` (APNs, sealed payloads, D1 or Durable Object storage).
  - The desktop seals each notification for the phone and posts it.
  - The phone registers its APNs token and gives each paired desktop a send secret over link.

**Tech Stack:** Rust (sai-app, sai-link, sai-terminal, sai-git, sai-search), Flutter, a Cloudflare Worker (TypeScript), APNs.

**Spec:** `docs/superpowers/specs/2026-12-22-sai-link-design.md` (§1 topics, §2, §3 views, phase 2b push). The protocol is `docs/link-protocol.md`. Shipped context:
- `docs/superpowers/specs/2026-12-23-phone-short-screen-chat-design.md` (short layout, Duo trailing rail)
- `docs/superpowers/specs/2026-12-23-phone-attachments-icons-design.md` (Lucide icons, drawer)

## Global Constraints

- **Protocol additions are additive behind `Hello.features`:**
  - `term`
  - `buffer_edit`
  - `git`
  - `search`
  - `push`

  The phone hides a view whose feature is missing and shows "Update sai-rs on <machine> to …". The doc and fixtures change in the same commit as the code.
- **Paths:** every path must resolve inside an open project root, with the rules in `link_host/files.rs`.
- **The desktop is the authority.**
  - Buffer edits rebase per the spec (§1 `buffer/<path>`): shift ranges past intervening edits, and refuse on overlap so the client re-syncs.
  - Disk-conflict handling is the desktop editor's.
- **Terminals:**
  - A remote-created terminal is sized by the phone.
  - Attaching to a desktop-owned one shows it at the desktop's size, and the phone scrolls or zooms it.
  - A terminal's grid travels as row diffs from `sai-terminal`'s `Snapshot` (runs, cursor, title).
- **Push privacy:** the relay never sees notification content. It gets AES-256-GCM sealed blobs keyed between the phone and the desktop, like `../sai/relay`. APNs gets an alert that the Notification Service Extension decrypts on the device. If an extension is out of scope for this plan, the alert is generic ("sai-rs needs you") and the app shows the details when opened. Task 9 decides this and records the choice.
- **APNs key:** the 1Password item "APNs auth key XPT9Q7XBM2 (team YMPSC6RQ4F, FamChat + SAI push)". Set it as a Worker secret without printing it. The APNs topic is `com.project96.sairs`.
- **Phone UI:**
  - Lucide icons, the sai-rs look and the short layout.
  - The Duo trailing rail.
  - Sticky working line.
  - 44 pt targets.
  - Nothing under the status bar or cutout.
  - Heavy work off the UI isolate.
- **Builds and tests:**
  - Flutter builds and tests run in the `fedora44-build` distrobox; cargo uses `-j 4`; vitest uses `--maxWorkers=2`.
  - Native iOS changes ship through TestFlight. Dart-only changes can be Shorebird patches.
- **Commits:**
  - Publish only from your own worktree: `git fetch origin && git rebase origin/main && git push origin HEAD:main`.
  - Stage paths explicitly.
  - Commit messages end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
  - No real names anywhere.

## Review Focus

1. **Desktop and phone edit the same file at once.** Neither side loses keystrokes. An overlapping edit is refused and re-synced, not merged wrongly.
   - Test: `concurrent_edits_rebase_or_refuse` (Task 2).
2. **A terminal producing heavy output (`yes`, a big build).** The phone stays responsive, and the desktop coalesces diffs and doesn't flood the link.
   - Test: `term_output_is_coalesced` (Task 1).
3. **Pushing to a branch with no upstream, or git asking for credentials.** The phone shows the desktop's error text in plain words; no hang.
   - Test: `git_push_error_reaches_phone` (Task 3).
4. **The phone's APNs token changes, or the phone is revoked.** Pushes stop going to a dead token, and a revoked phone gets none.
   - Test: `revoked_phone_gets_no_push` (Task 9).
5. **The keyboard on a short screen while editing or typing in a terminal.** The cursor line stays visible above the keyboard and the key row.
   - Test: `editor_cursor_stays_above_keyboard_short` (Task 5).

---

### Task 1: Terminals over link (desktop)

**Files:**
- `crates/app/src/link_host/term.rs` (new)
- `crates/app/src/project_model.rs` (terminals held per project, reference-counted like buffers)
- `docs/link-protocol.md` and fixtures

**Interfaces:**
- **Topic `term/<id>`:**
  - Snapshot: `{id, cols, rows, title, cursor:[r,c], lines:[[run…]], owner:"desktop"|"device"}`.
    - Runs are `{text, fg?, bg?, bold?, italic?, underline?, inverse?}`.
    - Colours are ANSI indices or `#rrggbb`.
  - Events: `{rows:{"<r>":[run…]}, cursor, title?}`, plus scrollback appends as `{scroll:[[run…]]}`.
  - Diffs are coalesced to at most one event per 33 ms per terminal.
- **Ops:**
  - `term.list {root}` returns `[{id,title,owner}]`.
  - `term.create {root, cwd?, cols, rows}` returns `{id}`.
  - `term.input {id, data}` (UTF-8 bytes, base64 for control codes).
  - `term.resize {id, cols, rows}` (device-owned only).
  - `term.close {id}` (device-owned only).
- A device-created terminal lives in `ProjectModel` with a lease, like chats. It is closed when its creator disconnects for longer than `PARK_TTL`, or on `term.close`.

- [ ] **Step 1:** Write the failing tests:
  - `term_create_input_echoes`
  - `term_snapshot_then_row_diffs`
  - `term_output_is_coalesced` (1 MB of output in a burst produces at most 30 events per second)
  - `attach_desktop_terminal_read_only_size`
  - `term_close_and_lease`
  - `features_include_term`
- [ ] **Step 2:** Run `cargo test -p sai-app -j 4 link_host::term` in the distrobox. Expect FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p sai-app -j 4` and `cargo test -p sai-link -j 4`. Expect PASS.
- [ ] **Step 5:** Commit `app: terminals over link`.

### Task 2: Buffer edits and save (desktop)

**Files:**
- `crates/app/src/link_host/files.rs`
- `crates/app/src/project_model.rs` (buffers shared by path, reference-counted between desktop editors and remote clients, as spec §2 says)
- docs and fixtures

**Interfaces:**
- `buffer.edit {root, path, base_version, edits:[{range:[start_byte,end_byte], text}]}` returns `{version}`.
  - Edits made on an older version are rebased, shifting their ranges past the edits made since.
  - An overlap is refused with `conflict`, and the client re-syncs that region from the next event or snapshot.
- `buffer.save {root, path, version}` returns `{saved:true}`.
  - It uses the desktop editor's disk-conflict guard. If the file changed on disk, it returns `{saved:false, conflict:"disk"}`.
- Remote edits show live in an open desktop editor.
- A buffer opened only by a device lives in `ProjectModel` and is dropped when no one holds it. Unsaved device edits survive a reconnect within `PARK_TTL`.

- [ ] **Step 1:** Write the failing tests:
  - `edit_applies_and_bumps_version`
  - `concurrent_edits_rebase_or_refuse` (a desktop typing and a phone edit interleave)
  - `edit_shows_in_open_desktop_editor`
  - `save_writes_file`
  - `save_detects_disk_change`
  - `utf8_ranges_with_emoji`
  - `features_include_buffer_edit`
- [ ] **Step 2–4:** Same flow as Task 1.
- [ ] **Step 5:** Commit `app: buffer edits and save over link`.

### Task 3: Git over link (desktop)

**Files:** `crates/app/src/link_host/git.rs` (new), docs and fixtures.

**Interfaces:**
- Topic `git/<root>`:
  - Snapshot: `sai_git::status` (branch, ahead/behind, files with index/worktree state).
  - The snapshot is re-sent when the repository changes, using the desktop git panel's watcher.
- Ops:
  - `git.diff {root, path, staged:bool}` returns hunks.
  - `git.stage {root, paths}` and `git.unstage {root, paths}`.
  - `git.commit {root, message}`.
  - `git.branches {root}`.
  - `git.switch {root, branch}`.
  - `git.pull {root}` and `git.push {root}`.
  - Errors return the git CLI's message trimmed to its first useful line.
- Long ops (pull, push) run off the UI thread and time out after 120 s with "git didn't finish".

- [ ] **Step 1:** Write the failing tests (on a temp repo):
  - `status_snapshot_and_change`
  - `diff_hunks`
  - `stage_commit_roundtrip`
  - `switch_branch`
  - `git_push_error_reaches_phone` (no upstream)
  - `features_include_git`
- [ ] **Step 2–4:** Same flow as Task 1.
- [ ] **Step 5:** Commit `app: git over link`.

### Task 4: Search over link (desktop)

**Files:** `crates/app/src/link_host/search.rs` (new), docs and fixtures.

**Interfaces:**
- Topic `search/<root>` with args `{query, case?, regex?, whole_word?}` (the desktop's `Query`).
- Events are `{matches:[{path, line, col, preview}]}` batches, then `{done:true, total}`.
- Unsubscribing cancels the search, using the search crate's cancel flag.
- At most 2000 matches.

- [ ] **Step 1:** Write the failing tests:
  - `search_streams_matches`
  - `unsubscribe_cancels`
  - `match_cap`
  - `bad_regex_error`
  - `features_include_search`
- [ ] **Step 2–4:** Same flow as Task 1.
- [ ] **Step 5:** Commit `app: search over link`.

### Task 5: Editable editor (phone)

**Files:**
- `mobile/lib/files/editor_view.dart` and `buffer_text.dart` (turn the read-only view into an editor)
- the editor's text input client
- `mobile/lib/files/files_data.dart`

**What to build:**
- **Text input:** a custom `TextInputClient` on the virtualised painter, with selection handles, long-press and the iOS edit menu.
- **Key row:** above the keyboard — tab, `{}` `()` `[]` `""`, arrows, undo and redo.
- **Undo:** kept per client.
- **Edit sync:** edits are sent with `buffer.edit` and debounced to 150 ms. Unacked edits are kept locally and re-applied over incoming events.
  - On `conflict`, re-sync and keep the local text in an undo entry.
- **Save:**
  - Save sits in the editor header (Lucide `save`), and ⌘S saves on iPad.
  - On a disk conflict, a sheet offers "Keep mine" (overwrite) or "Reload".
- **Editing starts read-only:** a pencil toggles editing, which avoids accidental edits while scrolling.
- **Older desktops:** the toggle is hidden without `buffer_edit`.

- [ ] **Step 1:** Write the failing tests:
  - `typing_sends_debounced_edits`
  - `unacked_edits_survive_incoming_change`
  - `conflict_resyncs_keeps_undo`
  - `save_and_disk_conflict_sheet`
  - `editor_cursor_stays_above_keyboard_short` (466×678 with the rail)
  - `edit_toggle_hidden_without_feature`
- [ ] **Step 2:** Run `flutter test test/files` in the distrobox. Expect FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `flutter test` and `flutter analyze`, and render a probe on the Duo cover with the keyboard up.
- [ ] **Step 5:** Commit `mobile: edit and save files`.

### Task 6: Terminal (phone)

**Files:** `mobile/lib/terminal/*` (new).

**What to build:**
- **Grid painter:** Lilex monospace; ANSI colours come from `SaiColors.ansi`. It shows a cursor and keeps a scrollback buffer.
- **Key row:** esc, ctrl (sticky), alt, tab, arrows, `|` `~` `/` `-`. The hardware keyboard works on iPad.
- **Terminal list:** shows the project's terminals and has a "+ New terminal" action.
  - A device-owned terminal is sized to fit the view and resized on rotate.
  - A desktop-owned terminal is read-only-sized and pans.
- **Disconnect:** "Reconnecting…" shows, and the terminal resumes with a snapshot.
- **Navigation:** it replaces the disabled TERMINAL entry when the desktop has `term`.

- [ ] **Step 1:** Write the failing tests:
  - `renders_runs_with_ansi_colours`
  - `key_row_sends_control_codes` (ctrl-c gives `\x03`)
  - `new_terminal_sized_to_view`
  - `desktop_terminal_pans_not_resizes`
  - `heavy_output_stays_responsive` (simulated 30 events per second for 5 s; frame budget holds)
- [ ] **Step 2–4:** Same flow as Task 5, with a probe of the Duo cover with the keyboard up.
- [ ] **Step 5:** Commit `mobile: terminals`.

### Task 7: Git and search (phone)

**Files:** `mobile/lib/git/*` and `mobile/lib/search/*` (new).

**Git:**
- Status list grouped Staged / Changes / Untracked, each with a swipe or button to stage or unstage.
- Tapping a file opens a diff view with hunks, coloured `diff_add_bg` / `diff_del_bg`.
- A commit box with message and Commit; branch switcher; Pull and Push with progress and plain errors.

**Search:**
- A query field with case, regex and word toggles.
- Streamed results grouped by file; tapping one opens the editor at that line.

**Navigation:** both replace the disabled entries when the features exist.

- [ ] **Step 1:** Write the failing tests:
  - `git_status_groups`
  - `stage_and_commit`
  - `diff_view_colours`
  - `push_error_shown`
  - `search_streams_and_opens_line`
  - `views_hidden_without_features`
- [ ] **Step 2–4:** Same flow as Task 5, with probes.
- [ ] **Step 5:** Commit `mobile: git and search`.

### Task 8: Push relay (Worker)

**Files:**
- `relay/src/push.ts` (new)
- `relay/src/index.ts` (routes)
- `relay/wrangler.jsonc` (a storage binding — D1 like `../sai/relay`, or a Durable Object; your call, note it — and `PUSH_LIMITER` / `REGISTER_LIMITER`)
- `relay/test/push.test.ts`

**Routes** follow `../sai/relay/README.md`:
- `POST/DELETE /v1/register` takes `{apnsToken, env, pushId?, ownerToken?}`.
- `POST/DELETE /v1/secrets` gives one send secret per paired desktop.
- `POST /v1/push {pushId, sendSecret, sealed, kind?}` sends to APNs topic `com.project96.sairs`.

**Behaviour:**
- `410` from APNs deletes the registration.
- Limits are 30 pushes per minute per pushId and 10 registers per minute per IP.
- No logging of content.

**Secrets:** set `APNS_KEY_ID` (XPT9Q7XBM2), `APNS_TEAM_ID` (YMPSC6RQ4F) and `APNS_KEY_P8` from 1Password with `wrangler secret put`, piping the key in and never printing it. **Do not deploy.** The controller deploys after review.

- [ ] **Step 1:** Write the failing tests, with APNs mocked:
  - `register_then_push`
  - `bad_secret_401`
  - `apns_410_deletes`
  - `rate_limits`
  - `sealed_over_limit_413`
  - `revoked_secret_stops`
- [ ] **Step 2:** Run `cd relay && npx vitest run --maxWorkers=2`. Expect FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run the tests again and `npx wrangler deploy --dry-run`. Expect PASS.
- [ ] **Step 5:** Commit `relay: APNs push route for the phone app`.

### Task 9: Push end to end (desktop and phone)

**Files:**
- Desktop: `crates/app/src/link_host/push.rs` (new)
- Phone: `mobile/lib/push/*`
- iOS: an entitlement (`aps-environment`), plus `AppDelegate` registration through a small channel or a maintained plugin
- docs and fixtures

**Flow:**
1. The phone registers with APNs. On first pair, or when the token changes, it calls the relay's `/v1/register`.
2. For each paired desktop, it gets a send secret from `/v1/secrets` and a fresh AES key, and gives both to the desktop with a new link op: `push.enable {push_id, send_secret, key}`. The desktop stores them per pairing.
3. Disable comes from the phone's settings or from revoking the pairing. Revoking deletes the secret through the phone, or the desktop forgets it.

**When the desktop pushes:**
- It sends on `ProjectEvent::Notify` (done / approval / question / error) when that phone has no live link connection, or its app is in the background.
- The phone tells the desktop its lifecycle with `push.state {foreground:bool}`.
- The payload is sealed with the key and posted to the relay.

**On the phone:**
- **Content:** decide here between a Notification Service Extension that decrypts the payload into a rich alert, and a generic alert with details shown in the app. Prefer the extension if it fits the timebox; record the choice.
- **Tap:** opens that chat.
- **Settings:** a "Notifications" toggle in Machines, one per desktop.

**Tests:**
- Desktop: `notify_pushes_only_when_phone_not_foreground`, `revoked_phone_gets_no_push`, `payload_is_sealed` (the relay mock never sees plaintext).
- Phone: `enable_flow_registers_and_sends_secret`, `tap_opens_chat`.

**Steps:**
- [ ] **Step 1–4:** TDD as above, then run the desktop and phone suites.
- [ ] **Step 5:** Commit `push: notifications from the desktop to the phone`.

### Task 10: Ship

**Steps:**
- The controller deploys the relay. CI runs an iOS-only build (entitlements, plugins, the service extension if any). Then the version is bumped and tagged, and the build goes to TestFlight.
- Update `docs/RELEASING.md` for the push secrets.
- Note for the owner: the App Store version 0.7.0 is still in review, so newer builds go to TestFlight.
