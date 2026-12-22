# sai link phase 2a (first TestFlight build) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A first TestFlight build of the sai-rs phone/tablet app. It can:

- pair with a desktop by QR code or typed code
- list every paired desktop's projects and chats
- run chats with approvals, questions and queueing
- browse files in a read-only, highlighted editor
- tick canvas checkboxes
- adapt its layout to phone, unfolded foldable and iPad

**Architecture:**

- The connection layer is the desktop's own `sai-link` crate, wrapped by a thin
  FFI crate (`crates/link-mobile`) and exposed to Dart with flutter_rust_bridge.
- Dart owns everything above the wire: the ops/topics JSON, transcript
  folding, and the UI. That keeps it patchable over the air through Shorebird.
- The desktop gains three link topics that phase 1 didn't have: files, a
  read-only buffer view with highlight spans, and canvases.
- On iOS, LAN discovery uses Bonjour from Dart. Rust's mDNS is off on iOS.
  The address Bonjour finds is passed to `dial_any` as the pairing's
  `lan_addr` hint.

**Tech Stack:**

- Rust: `sai-link`, `sai-syntax`, flutter_rust_bridge 2.x with cargokit.
- Flutter 3.47.9, pinned to match Shorebird and FamChat.
- Dart packages: flutter_riverpod 3, flutter_secure_storage, mobile_scanner,
  bonsoir (Bonjour browse), flutter_markdown or a small Markdown renderer.
- Release: Shorebird with release-sync, adapted from FamChat.

**Spec:** `docs/superpowers/specs/2026-12-22-sai-link-design.md` (§1, and §3 mobile
app; phases 2 and 2b are not in this plan). The protocol is
`docs/link-protocol.md`.

## Global Constraints

- **Look:** sai-rs, not a generic mobile app.
  - Amber accent `#c8943e` on dark, hairline borders, 0–2 px radius.
  - UPPERCASE mono labels, inverted active state, Lilex + IBM Plex Sans
    bundled from `assets/fonts/`.
  - No Material or Cupertino visual widgets. Use Flutter's widgets layer plus
    the app's own kit.
  - Native scroll physics, text selection, keyboard and haptics stay.
- **Theme:** colours, spacing and the type scale come only from the generated
  `mobile/lib/theme/tokens.g.dart`. CI fails if it is stale.
- **Layouts** are chosen by window width, not by device:
  - compact (< 600 dp)
  - medium (600–1023 dp; foldable unfolded, iPad portrait or split)
  - expanded (≥ 1024 dp)
  - On a foldable, read the hinge from `MediaQuery.displayFeatures` and keep
    content off it.
- **Identity key:** the private key lives in the iOS Keychain through
  `flutter_secure_storage`, with `first_unlock_this_device`. Rust never
  writes it to a file on the phone.
- **App identity:**
  - bundle id `com.project96.sairs`
  - display name `sai-rs`
  - a new App Store listing, separate from SAI's app
- **Version:** the app's version comes from the `v*` tag, the same version as
  the desktop. The build number is minutes since the Unix epoch.
- **Protocol:** additions are additive, behind `Hello.features` (`files`,
  `buffer`, `canvas`), and need no version bump. The doc and fixtures change
  in the same commit as the code.
- **Paths:** every path a device sends must resolve, after canonicalising,
  inside an open project root. Anything else gets an error.
- **Testing:**
  - vitest uses `--maxWorkers=2`.
  - Cargo uses `-j 4`.
  - sai-app builds in the `fedora44-build` distrobox.
  - GUI checks run only on hidden Xvfb via `scripts/headless.sh` (own display
    and scratch dirs).
- **Commits:**
  - Stage paths explicitly.
  - End messages with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
  - No real names anywhere.

## Review Focus

1. **A phone that's offline or backgrounded mid-reply.** It resumes and shows
   every event once, and there's no spinner stuck forever.
   - Test: `chat_controller_test.dart` `resumes_after_lost`.
2. **A 50k-line file.** It opens instantly and scrolls smoothly. Spans load
   only for the visible range.
   - Test: `buffer_spans_are_range_limited` (Task 2) and the editor widget
     test `paints_only_visible_lines` (Task 8).
3. **A device asking for `../../etc/passwd` or a symlink out of the project.**
   It gets an error.
   - Test: `fs_rejects_paths_outside_projects` (Task 2).
4. **The 75 s pause before tapping Matches over the relay.** Pairing still
   succeeds.
   - Test: `liveness_ignores_own_silence` (Task 1).
5. **A long transcript with huge tool outputs on a phone.** It doesn't stall
   the UI thread. Folding happens off the build path and cards collapse
   output by default.
   - Test: `transcript_fold_matches_fixtures` plus `large_tool_output_collapsed`
     (Task 7).

---

## File Structure

```
crates/link/src/ws.rs              Liveness fix (Task 1)
crates/app/src/link_host/files.rs  fs, buffer and canvas topics/ops (Task 2; new module)
crates/link-mobile/                FFI crate: pairing, client, identity-from-bytes (Task 3)
crates/theme/examples/export-dart.rs  tokens.g.dart generator (Task 4)
mobile/                            Flutter app (Tasks 4-9)
  pubspec.yaml, shorebird.yaml, ios/, rust_builder/ (cargokit)
  lib/main.dart, lib/app.dart
  lib/theme/tokens.g.dart, lib/theme/sai_theme.dart
  lib/kit/          sai-style widgets (label, hairline, button, chip, list row, sheet)
  lib/link/         FFI bindings wrapper, machines store, connection manager
  lib/pairing/      scan / type code / SAS confirm
  lib/inbox/        machines, projects, chats
  lib/chat/         transcript fold, chat screen, cards, composer
  lib/files/        tree, read-only editor, canvases
  lib/layout/       breakpoints, hinge-aware scaffold
  test/             unit and widget tests (fixtures read from crates/link/fixtures)
.github/workflows/mobile.yml       analyze + test on PRs and main
.github/workflows/release.yml      + iOS job (Shorebird release → TestFlight)
.github/workflows/patch.yml, submit.yml   release-sync, adapted from FamChat
scripts/asc-submit.py, store-check.py, review-required.sh, store-live-version.sh,
  native-release-targets.sh, shorebird-native-check.sh, shorebird-release-version.sh
```

---

### Task 1: Fix the relay liveness false positive

**Files:**

- Modify: `crates/link/src/ws.rs` (`Liveness`, around lines 32–60) and
  `crates/link/src/device.rs`, if the confirm path needs it.

**Interfaces:**

- Produces: unchanged public API.

**What to change:** `Liveness` declares a peer dead only after **our own
pings went unanswered**. That means at least two pings sent since
`last_heard`, with the last one older than `2.5 × KEEPALIVE`. A gap longer
than `KEEPALIVE` between the owner's `idle()` calls means the owner wasn't
reading. It is not evidence about the peer, so it resets the ping count
instead of counting as silence.

- [ ] **Step 1:** Write the failing tests in `ws.rs`:
  - `liveness_ignores_own_silence`: pause reads for 3 × the test keepalive
    (seam: short keepalive), then read against a peer that answers pings.
    Expect no `dead_peer`.
  - `liveness_detects_unanswered_pings`: a peer that never answers ends with
    `Closed` within 2.5 × keepalive + 1 s.
- [ ] **Step 2:** Run `cargo test -p sai-link -j 4 liveness`. Expect the
  first test to FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p sai-link -j 4`, then
  `SAI_LINK_RELAY=wss://sai-assist-relay.project96.workers.dev cargo test -p sai-link -j 4 -- --ignored --test-threads=1`.
  Expect PASS.
- [ ] **Step 5:** Commit `link: a quiet owner is not a dead peer`.

### Task 2: Desktop topics for files, buffers and canvases

**Files:**

- Create: `crates/app/src/link_host/files.rs`. `link_host.rs` becomes
  `link_host/mod.rs` if that's needed to add the module, so move it.
- Modify: `crates/link/src/proto.rs` (consts), `docs/link-protocol.md`,
  `crates/link/fixtures/v1/` (new fixtures).

**Interfaces** (all JSON, documented in `docs/link-protocol.md` §10–12):

- `Hello.features` gains `files`, `buffer` and `canvas`.
- Op `fs.list {root, path}` returns
  `{entries: [{name, kind: "file"|"dir"|"symlink", size, modified}]}`.
  - Entries are sorted dirs first, then by name.
  - It hides the same things the desktop file tree hides: reuse its ignore
    logic in `crates/app/src/file_tree.rs`.
- Topic `buffer/<root>/<path>`:
  - **Snapshot:** `{path, version, lines: usize, text?: String (≤ 2 MiB, else omitted with "too_large": true), language}`.
  - **Events:** `{version, edits: [{range: [start_byte, end_byte], text}]}`.
    These are sent when the desktop editor or an agent changes the file. Edits
    come from an open desktop buffer when there is one. Otherwise it's a whole
    replacement after a disk change.
- Op `buffer.spans {root, path, from: usize, to: usize}` (lines, `to - from ≤ 400`)
  returns `{version, lines: [[[col_start, col_end, "keyword"|…]]]}`.
  - Highlights use `sai_syntax::Syntax::highlight_lines`.
  - Names are `Highlight` variants in snake_case.
  - Columns are char columns.
- Canvas:
  - op `canvas.list {root}` returns `{canvases: [{name, modified}]}`;
  - topic `canvas/<root>/<name>` sends the snapshot `{text}` and events
    `{text}` when the file changes;
  - op `canvas.toggle {root, name, line: usize, checked: bool}` flips one
    `- [ ]`/`- [x]` on that line and errors if the line isn't a task.
- The tick shows on the desktop the way a tick from the desktop canvas does,
  so the agent hears about it with the next message. Reuse the path
  `CanvasUpdate` uses.
- **Path rule:** after `canonicalize`, the path must start with a root from
  `Projects`. Anything else gets the error `outside project`.

- [ ] **Step 1:** Write the failing tests in `files.rs` (`#[gpui::test]`,
  pre-paired `LinkClient` as in `link_host` tests):
  - `fs_lists_dirs_first_and_hides_ignored`
  - `fs_rejects_paths_outside_projects`: covers `..`, an absolute path
    elsewhere, and a symlink that points out.
  - `buffer_snapshot_and_disk_change_event`
  - `buffer_spans_are_range_limited`: `to - from = 401` is an error; 400 is
    fine.
  - `buffer_too_large_has_no_text`
  - `canvas_toggle_flips_one_task_and_notifies_desktop`
- [ ] **Step 2:** Run `cargo test -p sai-app -j 4 link_host::files` in the
  distrobox. Expect FAIL.
- [ ] **Step 3:** Implement. Add fixtures `ev_buffer_snapshot.json`,
  `res_buffer_spans.json`, `res_fs_list.json` and `ev_canvas.json`, and
  update the doc.
- [ ] **Step 4:** Run `cargo test -p sai-app -j 4`, then
  `cargo test -p sai-link -j 4`. Expect PASS.
- [ ] **Step 5:** Commit `app: files, buffers and canvases over link`.

### Task 3: `crates/link-mobile` FFI crate

**Files:**

- Create: `crates/link-mobile/{Cargo.toml,src/lib.rs,src/api.rs}`.
- Modify: `crates/link/src/identity.rs` (`Identity::from_private`) and
  `crates/link/Cargo.toml` (feature `mdns`, default on).
- Under `target_os = "ios"`, build without `mdns`. Calls to advertise or
  browse then return "not found".

**Interfaces** (flutter_rust_bridge 2, `api.rs`; every call is sync-safe and
blocking I/O runs on Rust threads):

- `pub fn new_identity() -> Vec<u8>` returns 32 private bytes.
- `pub fn public_of(private: Vec<u8>) -> Vec<u8>`
- `pub struct Device { private: Vec<u8>, dir: String /* app support dir for pairings.json */ }`
- `pub fn pair_code(dev: Device, relay: String, code: String, name: String, kind: String) -> Result<PairAttempt>`
  - `PairAttempt` is an opaque handle with `sas() -> String`,
    `matches() -> Result<PairingInfo>` and `cancel()`.
- `pub fn pair_qr(dev: Device, uri: String, name: String, kind: String, lan_hint: Option<String>) -> Result<PairAttempt>`
- `pub fn pairings(dev: Device) -> Result<Vec<PairingInfo>>`
  - `PairingInfo { desktop_id, name, public_b64, relay, lan_addr }`
- `pub fn forget(dev: Device, desktop_id: String) -> Result<()>`
- `pub fn connect(dev: Device, desktop_id: String, lan_hint: Option<String>) -> Result<Link>`
  - `Link` is an opaque handle with:
    - `request(op: String, args_json: String, timeout_ms: u32) -> Result<String>`
    - `subscribe(topic: String, args_json: String, sink: StreamSink<LinkEvent>)`
    - `unsubscribe(topic: String)`
    - `path() -> String` (`"lan"` or `"relay"`)
    - `is_refused() -> bool`, `retry()` and `close()`
  - `LinkEvent::{Snapshot(String), Event(String), Lost}`
  - A Dart `Link` that is garbage-collected or closed closes the Rust client.
- `sai_link::LinkClient`, `pair_with_code` and `pair_with_qr` take an
  `Identity` built with `Identity::from_private(&[u8;32])`. Add
  `LinkClient::connect_with(identity, store_dir, pairing)` if the current
  `connect(dir, p)` only loads from disk.

- [ ] **Step 1:** Write the failing tests: Rust tests in `link-mobile`
  (`pair_code_then_connect_roundtrip` against an in-process `LinkServer`
  over LAN loopback using the existing test seams, and
  `identity_from_private_matches_public`).
- [ ] **Step 2:** Run `cargo test -p sai-link-mobile -j 4`. Expect FAIL.
- [ ] **Step 3:** Implement. Run
  `flutter_rust_bridge_codegen generate` in Task 4's layout once `mobile/`
  exists. Until then, the crate stands alone.
- [ ] **Step 4:** Run `cargo test -p sai-link-mobile -j 4`,
  `cargo test -p sai-link -j 4` and
  `cargo build -p sai-link-mobile --target aarch64-apple-ios` (check only
  if the target is installed; otherwise CI covers it). Expect PASS.
- [ ] **Step 5:** Commit `link-mobile: FFI surface for the phone app`.

### Task 4: Flutter scaffold, theme export and widget kit

**Files:** create `mobile/` (Flutter 3.47.9 app `sai_rs`, iOS only plus a
Linux desktop target for local runs and tests),
`crates/theme/examples/export-dart.rs`, `mobile/lib/theme/*`,
`mobile/lib/kit/*`, `.github/workflows/mobile.yml`, and
`mobile/rust_builder` (cargokit, via
`flutter_rust_bridge_codegen integrate`).

- **`export-dart`:** writes `mobile/lib/theme/tokens.g.dart` with:
  - `SaiColors.dark` and `SaiColors.light`: every `Theme` field, including
    `ansi`;
  - `SaiSpace`;
  - `SaiType.fromAnchor(double anchor)`: xs/sm/base/lg/row/control, the same
    as the Rust `TypeScale`;
  - `SaiSyntax`: the `Highlight` → colour mapping from
    `crates/app/src/editor_view.rs:~1691`. Move that mapping into
    `sai-theme` as `Theme::highlight(Highlight)` so both sides share it.
- **CI drift check:** run the example and `git diff --exit-code mobile/lib/theme/tokens.g.dart`.
- **Fonts:** Lilex and IBM Plex Sans are declared in `pubspec.yaml` from
  `../assets/fonts` (copy the files into `mobile/assets/fonts` if
  `pubspec` can't reference parent paths).
- **Kit:** `SaiLabel` (uppercase mono), `Hairline`, `SaiButton` (primary
  amber, ghost, danger), `SaiChip` (inverted when active), `SaiRow`,
  `SaiSheet`, `KeycapHint` and `SaiTextField` (an `EditableText` wrapper).
  There is no `MaterialApp`: the root is `WidgetsApp` with sai-rs colours.
- **`Info.plist`:**
  - `NSLocalNetworkUsageDescription` = "Find sai-rs on computers on this
    network."
  - `NSBonjourServices` = `_sai-link._tcp`
  - `NSCameraUsageDescription` = "Scan the pairing code shown in sai-rs."
  - `ITSAppUsesNonExemptEncryption` = false
  - Deployment target iOS 16.
- **`mobile.yml`:** on `mobile/**`, `crates/link*/**`, `crates/theme/**`, run
  `flutter analyze`, `flutter test` (Linux, with the Rust lib built for
  Linux) and the tokens drift check.

- [ ] **Step 1:** Write the failing tests:
  - `test/theme_test.dart` `tokens_match_rust_dark_theme`: spot-check `bg`,
    `accent` (`0xffc8943e`) and `RADIUS` (2) from `tokens.g.dart`.
  - `test/kit_test.dart` `label_is_uppercase_mono`
  - `test/kit_test.dart` `chip_inverts_when_active`
  - `test/ffi_smoke_test.dart` `public_of_roundtrips`: calls the Rust lib.
- [ ] **Step 2:** Run `cd mobile && flutter test`. Expect FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `flutter analyze && flutter test`, then
  `cargo run -p sai-theme --example export-dart && git diff --exit-code mobile/lib/theme/tokens.g.dart`.
  Expect PASS.
- [ ] **Step 5:** Commit `mobile: Flutter app scaffold, theme tokens from sai-theme, widget kit`.

### Task 5: Machines, pairing and the connection manager

**Files:** `mobile/lib/link/*` and `mobile/lib/pairing/*`, with tests.

- **`MachineStore`:** keeps the identity private key in secure storage (made
  once, with key `sai.identity`). It lists pairings through `pairings()` and
  forgets them.
- **`Connections`** (Riverpod): one `Link` per paired desktop.
  - It connects on app start and on resume, and closes on background after
    30 s.
  - It exposes state `connecting | lan | relay | offline | not_paired` per
    machine.
  - The LAN hint comes from Bonjour (`bonsoir`). Browse `_sai-link._tcp`,
    match the TXT `id` to the desktop id, and pass `host:port`.
- **Pairing screens:**
  - Scan: `mobile_scanner`, QR only.
  - Type code: 9 digits grouped `### ### ###`, numeric keyboard.
  - Confirm: shows "Check that sai-rs shows" plus the SAS in large mono,
    with **Matches** and **Cancel**.
  - Result: "Paired with <desktop name>." or "That code didn't work. Start
    again on the computer to get a new one."
- **Device name and kind:** the name is the device's name. The kind is
  `tablet` when the shortest side is at least 600 dp, otherwise `phone`.

- [ ] **Step 1:** Write the failing tests (a fake `LinkApi` interface over the
  FFI, so widget tests don't need the network):
  - `pair_flow_shows_sas_then_success`
  - `wrong_code_shows_message`
  - `cancel_calls_cancel`
  - `connections_reconnect_on_resume`
  - `kind_is_tablet_on_wide_device`
- [ ] **Step 2:** Run `flutter test test/pairing test/link`. Expect FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `flutter test`. Also run one real pairing from the
  Linux build against a local sai-rs on hidden Xvfb (with the relay disabled,
  over LAN loopback) and record the result in the report. Expect PASS.
- [ ] **Step 5:** Commit `mobile: pairing and machines`.

### Task 6: Layout shell and inbox

**Files:** `mobile/lib/layout/*`, `mobile/lib/inbox/*` and `mobile/lib/app.dart`.

- **`SaiScaffold`:** picks compact, medium or expanded by width and avoids
  the hinge.
  - **Compact:**
    - top bar with the machine/project switcher and the view title
    - a left-edge swipe opens a drawer of projects, chats and files
    - a slim bottom strip switches between CHAT, FILES and CANVAS
    - TERMINAL, GIT and SEARCH appear disabled with "on the computer for now"
      until 2b
  - **Medium:** a list pane and a content pane.
  - **Expanded:** sidebar, tabbed centre and a chat pane. Hardware-keyboard
    shortcuts are ⌘N (new chat), ⌘K (switch project) and ⌘1–3 (views). A
    ⌘-hold overlay lists them.
- **Inbox (home):** for each paired machine, its connection state and path
  (LAN/RELAY chip) and its projects (from `workspaces`). Each project shows
  its chats with status dots. Pending approvals and questions sort first,
  from the `notify` topic.
- **Machines screen:** paired desktops, pair new, and forget, which asks
  "Forget <name>? You'll need to pair again."

- [ ] **Step 1:** Write the failing widget tests:
  - `compact_shows_bottom_strip`
  - `medium_shows_two_panes`
  - `expanded_shows_sidebar_and_chat_pane`
  - `hinge_content_avoids_display_feature`: a fake `DisplayFeature` hinge at
    the centre.
  - `inbox_sorts_pending_first`
  - `offline_machine_shows_state`
- [ ] **Step 2:** Run `flutter test test/layout test/inbox`. Expect FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `flutter test`, plus golden screenshots for
  phone (390×844), foldable unfolded (884×1104 with a hinge) and iPad
  landscape (1366×1024) in `test/goldens/`. Expect PASS.
- [ ] **Step 5:** Commit `mobile: adaptive layouts and inbox`.

### Task 7: Chat

**Files:** `mobile/lib/chat/*`.

- **`Transcript.fold`:** a Dart port of the folding rules in
  `docs/link-protocol.md` (the transcript section). It is tested against
  every chat fixture in `crates/link/fixtures/v1/`. Folding runs in a
  `compute`/isolate for batches over 200 events.
- **Chat screen:**
  - Subscribes to `chat/<id>` and pages back with `chat.page` on scroll to
    the top.
  - Items: user and assistant Markdown, thinking (collapsed), tool cards,
    approval cards and question cards.
    - Tool cards are collapsed, with output collapsed beyond 20 lines.
    - Approval cards have **Allow** and **Deny**, plus a haptic.
    - Question cards have options, multi-select and "type a reply".
    - The `Notice` and `Error` styles match the desktop.
  - **Composer:**
    - The provider and approval-mode picker shows on new chats only.
    - Send while busy queues. The queued list is shown with remove.
    - **Stop** sends `chat.interrupt`.
    - The composer follows the reply when the keyboard opens.
  - A new chat is created with `chat.new` (default approval `ask`).
  - On `Lost`: show "Reconnecting…" in the header and keep the screen. On
    the next snapshot, replace the transcript.

- [ ] **Step 1:** Write the failing tests:
  - `transcript_fold_matches_fixtures`: every fixture's events fold to its
    expected items.
  - `approval_allow_sends_respond`
  - `question_multiselect_answers`
  - `send_while_busy_queues`
  - `large_tool_output_collapsed`
  - `resumes_after_lost`
  - `pages_older_items_on_scroll_top`
- [ ] **Step 2:** Run `flutter test test/chat`. Expect FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `flutter test`. Then do a real chat from the Linux build
  against sai-rs on hidden Xvfb with Claude, and save screenshots. Expect
  PASS.
- [ ] **Step 5:** Commit `mobile: chats`.

### Task 8: Files, read-only editor and canvases

**Files:** `mobile/lib/files/*`.

- **File tree:** `fs.list`, lazy per folder.
- **Editor:**
  - A `CustomPainter`, virtualised: it paints only the visible lines.
  - Mono Lilex at the type scale, line numbers in `faint`.
  - Spans are requested per visible range in chunks of up to 400 lines and
    cached per version. Live edits arrive from `buffer/*` events.
  - Selection and copy use a long-press selection layer.
  - "too_large" files show "Too large to show here. Open it on the computer."
- **Canvases:**
  - A list, then a Markdown view with tickable checkboxes (`canvas.toggle`)
    that updates live.

- [ ] **Step 1:** Write the failing tests:
  - `paints_only_visible_lines`: 50k lines; the painter is asked for no more
    than the viewport plus 2 screens of lines.
  - `spans_requested_in_400_line_chunks`
  - `buffer_event_updates_text`
  - `too_large_message`
  - `canvas_tick_sends_toggle`
  - `tree_lazy_loads_folder`
- [ ] **Step 2:** Run `flutter test test/files`. Expect FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `flutter test`. Then open a large file from the Linux
  build against sai-rs and record the scroll smoothness. Expect PASS.
- [ ] **Step 5:** Commit `mobile: files, read-only editor and canvases`.

### Task 9: iOS build, Shorebird and TestFlight

**Files:**

- `mobile/shorebird.yaml`, `mobile/ios/*` (signing: automatic).
- `.github/workflows/release.yml`: add an `ios` job on `v*` tags.
- `.github/workflows/patch.yml` and `submit.yml`.
- `scripts/` from release-sync and FamChat, adapted.
- `docs/RELEASING.md` (new mobile section).

**Steps:**

- Follow `~/.claude/templates/release-sync/README.md` and FamChat's
  `release.yml`.
  - `runs-on: xcode-27`, Flutter 3.47.9, `shorebird release ios --no-codesign`
    with `--build-name` from the tag and `--build-number` = minutes since
    epoch.
  - Export with `xcodebuild -exportArchive -allowProvisioningUpdates` and the
    App Store Connect API key, then upload.
  - On success, tag `shorebird/ios/<version>+<build>`.
  - Then run `asc-submit.py reconcile`.
- `store-check.py appstore com.project96.sairs` skips the upload with a
  warning while the App Store Connect record doesn't exist.
- The native check for over-the-air patches: `shorebird-native-check.sh`
  refuses a patch when anything changed in `crates/link*`,
  `mobile/rust_builder`, `mobile/ios`, plugin versions in
  `mobile/pubspec.lock`, or `shorebird.yaml` since the target release.
  The Rust core and plugins are native.
- **Manual one-time steps for darkharasho**, listed in `docs/RELEASING.md`
  and in the final message:
  - Create the App Store Connect app record for `com.project96.sairs`.
  - Create the Shorebird app and put its `app_id` in `shorebird.yaml`.
  - Set the repo secrets `APP_STORE_CONNECT_KEY_ID`,
    `APP_STORE_CONNECT_ISSUER_ID`, `APP_STORE_CONNECT_KEY` (an Admin .p8),
    `APPLE_TEAM_ID` and `SHOREBIRD_TOKEN`. FamChat's are the same values.
- The desktop release jobs are unchanged. The iOS job doesn't block
  publishing the desktop release.

- [ ] **Step 1:** Do a manual run, Actions → release → Run workflow with
  `platforms: ios` and `store_upload: false`. It must archive and export
  unsigned or ad-hoc, and the IPA appears as an artifact.
- [ ] **Step 2:** Fix the workflow until Step 1 is green.
- [ ] **Step 3:** Commit
  `release: iOS build with Shorebird, TestFlight upload and review reconcile`.
- [ ] **Step 4:** Report what darkharasho must do before the next `v*` tag
  reaches TestFlight.
