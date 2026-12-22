# sai link: phone, tablet and desktop-to-desktop access to a running sai-rs

## Why

darkharasho wants to do everything sai-rs does from an iPhone, a foldable
iPhone or an iPad: chat with the agents, edit files, use terminals, git,
search and canvases. A phone can't run the agent CLIs, shells or git, so
those run on a sai-rs on a real computer, and the phone or tablet drives it.
The same connection should let one sai-rs desktop drive another, and let an
agent on one machine hand work to, or ask, an agent on another.

The original sai's phone app (Capacitor + the shared web UI + Tailwind,
direct HTTP over LAN/Tailscale) doesn't carry over: sai-rs has no web UI, and
darkharasho doesn't want Tailwind.

## Goals

- **One protocol, "link"**, through which a paired device sees a sai-rs
  desktop's live state and acts on it. The phone app, desktop-as-client and
  agent-to-agent tools all use it.
- **Works from anywhere.** Direct on the LAN when possible, through
  darkharasho's Cloudflare relay otherwise. No Tailscale, no port forwarding,
  no open HTTP port on the desktop.
- **End-to-end encrypted.** The relay forwards ciphertext it can't read.
- **Long-lived pairings** the desktop owner approves once and can revoke.
- **Mobile app** for iPhone, foldable iPhone and iPad that looks and feels
  like sai-rs: amber on dark, hairline borders, 0–2 px radius, uppercase mono
  labels, Lilex + IBM Plex Sans, dense. Layout adapts from phone to unfolded
  foldable to iPad split view and full screen.
- **Feature parity with sai-rs**, run on the desktop where the phone can't:
  - all three providers' chats, approvals, questions and queued messages
  - the editor, with highlighting, on large files
  - terminals
  - git
  - search
  - canvases
  - web panes and render_html
- **Desktop-to-desktop:** sai-rs can open a paired machine's workspace in a
  window and work in it as if local.
- **Agent-to-agent:** MCP tools let an agent on one machine start or continue
  a chat on another paired machine and read its result.

## Non-goals (v1)

- A standalone phone mode with no desktop: agents, shells and git always run
  on a desktop.
- Running sai-rs headless as a daemon. The desktop app must be running. It
  may keep serving link with all windows closed if that's cheap; this is the
  builder's call.
- Screen streaming.
- Multi-user sharing: pairings are darkharasho's own devices.
- Android release. Flutter makes it possible later, but v1 ships iOS/iPadOS.

## Anti-goals

- Any access to a desktop without a pairing its owner approved on that
  desktop.
- The relay, or anything but the two paired ends, being able to read traffic.
- A phone UI that reads as a generic mobile app (Material/Cupertino defaults,
  rounded cards, Tailwind-ish styling) instead of sai-rs.
- Anything on the phone that freezes or drops work on big files, long
  transcripts or a flaky connection. Stable, no lost work, applies here too.

## Approaches considered

### Mobile client

1. **Flutter (chosen).**
   - Flutter draws every pixel itself like GPUI, so matching the sai-rs look
     exactly is natural.
   - It has strong phone, foldable and iPad layout support, and Android is
     possible later.
   - It fits darkharasho's release-sync flow: Shorebird provides over-the-air
     updates, with FamChat as the reference.
   - The cost is a second UI codebase in Dart. That is kept thin by doing the
     heavy work on the desktop.
2. **SwiftUI + shared Rust core via UniFFI.**
   - It reuses sai-rs crates and has the most native iPad behaviour.
   - It is iOS only, with no over-the-air path, so every fix waits on App
     Store review. That breaks release sync.
3. **Expo/React Native with StyleSheet.**
   - It has over-the-air updates via EAS.
   - Editor and terminal performance on large content is weak, and it is the
     stack the abandoned `sai/sai-mobile` used.
4. **GPUI on iOS** was dropped: it isn't supported, so it would mean porting
   GPUI.

### Connecting

- **Live state sync (chosen).** The desktop exposes structured state with
  snapshots and change streams, and takes actions.
- **Screen streaming** (VNC-style) was dropped. It's unusable at phone sizes
  and can't adapt the layout.

## Design

### 1. Link protocol: `crates/link` (`sai-link`)

UI-free crate with the protocol types, the secure session and the transports.
It is used by the desktop host, by desktop-as-client and by the agent tools.
The Flutter app reuses this crate for pairing, encryption and transport,
through a thin FFI crate (`crates/link-mobile`, flutter_rust_bridge). Dart
handles the app-level JSON (ops, topics, transcript folding) against
`docs/link-protocol.md`, so screens and chat handling still update over the
air; a change to the connection layer itself needs an App Store build
(decided by darkharasho on 2026-12-22, replacing a pure-Dart
reimplementation: no maintained Dart SPAKE2 exists, and hand-written crypto
is the riskiest code to get subtly wrong). Fixtures go in
`crates/link/fixtures/*.json`, and both Rust and Dart tests decode them.

**Identity and pairing**

- Each install (desktop or phone) has a long-term X25519 static key, kept in
  the OS keychain where available. On the phone that's the iOS Keychain.
- To pair, the desktop's Settings › Devices shows **Pair a device**: a QR code
  plus a 9-digit code, valid for 10 minutes. The QR carries the desktop id
  (a hash of its public key), the desktop's public key, a one-time pairing
  secret and its relay URL. The phone scans it. Typing the code instead goes
  through the relay pairing room, the same as remote assist's code flow.
- The handshake is **Noise XX** (the `snow` crate in Rust,
  `cryptography`-based or a Noise package in Dart), bound to the pairing
  secret through the prologue/PSK.
- After the handshake, both sides show a 6-character short authentication
  string, and the desktop owner clicks **Allow** on the desktop. Only then is
  the pairing stored: device name, public key, kind (phone/tablet/desktop),
  added date and last seen.
- **Typed-code pairing (my call):** the 9-digit code is too weak to be a
  plain secret, so both sides first run **SPAKE2** (the `spake2` crate; a
  Dart port) through the relay pairing room using the code as the password.
  The resulting key is the PSK for `Noise_XXpsk3_25519_ChaChaPoly_BLAKE2s`, so an eavesdropping or
  meddling relay gets one online guess per code and no offline brute force.
  Both screens show the short authentication string. The phone user taps
  **Matches** and the desktop owner clicks **Allow**; either can cancel. The
  QR flow uses the same handshake with the QR's random secret as the
  password.
- Later connections use **Noise IK** with pinned keys. An unknown key is
  refused.
- Settings › Devices lists pairings with **Revoke**. Revoking drops the live
  connection at once.
- Desktop-to-desktop pairing is the same flow. The client desktop enters the
  code or opens a pairing link, since desktops can't scan.

**Transports.** Both carry the same Noise-encrypted frames.

- **Direct LAN:**
  - The desktop listens on a TCP port with a WebSocket.
  - It advertises over mDNS/Bonjour as `_sai-link._tcp`, with its desktop id
    in the TXT record.
  - The iOS app declares `NSLocalNetworkUsageDescription` and
    `NSBonjourServices`.
- **Relay:**
  - The existing `relay/` Worker gains link routes on a new Durable Object
    class `LinkRoom`, keyed by desktop id.
  - The desktop holds `wss://…/v1/link/host/<desktop id>` open while link is
    enabled.
  - Clients open `wss://…/v1/link/client/<desktop id>`. The DO multiplexes
    several clients onto the host's one socket, tagging frames with a
    per-client channel number.
  - The relay authenticates nothing itself (Noise does) and rate-limits
    connects per IP.
  - It uses WebSocket hibernation and never logs frame contents.
- A client tries the LAN (resolved by mDNS, or the last known address) and the
  relay in parallel and keeps whichever connects first. If the LAN path drops,
  it falls back to the relay without losing subscriptions (see Resume).

**Framing**

- Inside Noise there are JSON messages, which matches remote assist and stays
  debuggable.
- Noise caps a message at 64 KiB, so larger payloads are chunked.
- Messages:
  - `{"t":"req","id":N,"op":"…",…}` and the reply
    `{"t":"res","id":N,"ok":…,"data"|"error"}`.
  - `{"t":"sub","id":N,"topic":"…",…}` subscribes. Events arrive as
    `{"t":"ev","sub":N,"seq":S,…}`, and `{"t":"unsub","sub":N}` ends one.
  - `{"t":"hello",…}` opens the session: protocol version, desktop name, OS
    and sai-rs version, and the list of features the desktop supports. The
    client hides what's unsupported. That lets older phones talk to newer
    desktops and vice versa.
- **Versioning (my call):** `hello` carries an integer protocol version.
  A desktop serves the current and previous version. Additive changes, like
  new ops, topics or optional fields, don't bump it and are gated by feature
  flags. Unknown fields and event kinds are ignored on both sides. Older
  peers get a clear "update sai-rs on <machine>" or "update the app"
  message, never a broken view. Fixtures are kept per version, and both test
  suites decode the previous version's.
- **Resume.** Each subscription has a sequence number. On reconnect the client
  re-subscribes with `since: S`. The desktop replays from a bounded buffer if
  it can, or sends a fresh snapshot.

**Topics and ops (v1).** The desktop is always the authority.

- `workspaces`
  - Lists open projects (`ProjectModel`s) and recent projects.
  - Ops: open a project, close one.
- `workspace/<id>`
  - Snapshot of the tabs, the active tab and the sidebar chat list
    (`ChatSummary`).
  - Ops: open a file or tab, close a tab.
- `chat/<id>`
  - The snapshot is the transcript rebuilt from the chat log (`log::load`)
    plus the live state.
  - Events are `ChatEvent`, which already derives serde.
  - Ops: new chat (provider, approval mode, worktree), send, queue, inject,
    interrupt, respond to an approval, answer questions, set the approval
    mode.
  - Long transcripts are paged from the end (`before: item index`).
- `fs`
  - Ops: list a directory (the project tree), stat, and create, rename or
    delete a file.
  - A `fs/<root>` topic carries changes from the desktop's watcher.
- `buffer/<path>`
  - Snapshot of the text and version, delivered in chunks for big files.
  - Highlight spans are computed **on the desktop** with `sai-syntax` and
    sent for a requested line range, so the client renders large files
    without parsing them. The client asks for spans as it scrolls.
  - Events carry edits from other places, such as the desktop editor or
    agents' writes, as `{version, edits:[{range, text}]}` plus new spans for
    affected visible lines.
  - Ops: `edit {base_version, edits}` and `save`.
  - Concurrent edits: the desktop rebases a client edit made against an older
    version by shifting its ranges past the intervening edits. On overlap it
    rejects the edit, and the client re-syncs that region. Undo history stays
    per client.
  - Disk conflicts use the same guard as the desktop editor.
- `term/<id>`
  - Create a terminal (cwd, cols, rows) or attach to an existing one.
  - Snapshots and events are grid diffs from `sai-terminal`'s `Snapshot`:
    changed rows as runs, cursor and title. Ops: input bytes, resize, close.
  - A terminal created by the remote side is sized by the remote side.
    Attaching to a desktop-owned terminal shows it at the desktop's size, and
    the client scrolls or zooms it.
- `git/<root>`
  - Snapshot of status (`sai-git::status`), with a topic for changes.
  - Ops: diff a file (hunks), stage or unstage, commit, branch list and
    switch, pull, push.
- `search`
  - Op: start a query (the same `Query` as the desktop). It streams
    `FileMatches` as events, and can be cancelled.
- `canvas/<project>`
  - Lists canvases; per canvas, a topic of Markdown text.
  - Ops: write, and toggle a checkbox.
- `web`
  - render_html, Mermaid and canvases opened by agents appear as tabs. The
    client gets their HTML or URL and shows them in its own WebView.
  - Desktop-local URLs (`localhost` dev servers) are proxied through link as
    an HTTP tunnel op. This is **phase 4**: v1 shows "open on desktop" for
    those.
- `notify`
  - Agent-done, approval-needed, question and error events across all chats,
    for the phone's inbox and badges.
- `settings`
  - Read; write a phone-relevant subset (theme, font size, default provider,
    approval mode).

Types crossing the wire get `serde` derives in their crates (`sai-buffer`,
`sai-terminal`, `sai-git`, `sai-search`, `Transcript`/`Item` where needed),
behind a `serde` feature if a crate wants to stay lean.

### 2. Desktop host (in `crates/app`)

**Independent clients (decided by darkharasho).** A remote client works on
the same projects, files and chats as the desktop, but keeps its own tabs,
open buffers and terminals. Nothing the phone opens pops up on the desktop.
Chats are shared: a chat started from the phone appears in the desktop's
sidebar, and vice versa. Link works with no desktop window open, as long as
sai-rs is running.

This means phase 1 separates per-project state from the windows:

- A per-project `ProjectModel`, owned by the app rather than a Shell, holds
  - the chat sessions (`ChatState` minus view state)
  - the open buffers, shared by path and reference-counted across desktop
    editors and remote clients, so an edit on either side shows on both
  - the terminals
- Desktop Shells and link clients are both views on a `ProjectModel`.
- A remote client opening a project that has no desktop window creates the
  model without a window.
- This is the first slice of the phase 3 `Backend` split. Phase 1's plan
  inventories what moves out of `Shell` and `ChatView`.

- A `link` module starts the listener, the relay connection and the session
  handling on background threads.
- Ops and subscriptions that need app state go to the UI thread as messages,
  the way `crates/bridge` sends `ToolCall`s today. They are answered from
  GPUI entities: the Shell, ChatView/ChatState, Editor buffers and
  TerminalView.
- Pure work (git, search, file listing, highlighting) runs off the UI thread.
- Chat events fan out to remote subscribers at the same point where they feed
  the transcript.
- **The desktop UI shows remote activity.** A status-bar chip shows connected
  devices. Chats started or messaged remotely are labelled with the device
  name. Remote edits appear live in open editors.
- Link is **off until the first pairing**. Settings › Devices has an on/off
  switch.

### 3. Mobile app: `mobile/` in this repo (Flutter)

It lives in this repo so one `v*` tag builds desktop and mobile at one
version.

**Theme**

- Tokens are generated from `crates/theme`. A small export binary,
  `cargo run -p sai-theme --example export-dart`, writes
  `mobile/lib/theme/tokens.g.dart`. It covers the dark and light palettes,
  the type scale from a 13 px anchor (adjustable), the spacing constants and
  the syntax colour mapping. CI fails if the file is stale.
- Lilex and IBM Plex Sans are bundled.
- The app uses no Material or Cupertino visual widgets. Instead it has its own
  small widget set in sai-rs style: hairline dividers, 2 px radius, uppercase
  mono labels, inverted active state, keycap hints.
- Native behaviours are kept where people expect them: scroll physics, text
  selection handles, the keyboard and haptics on approvals.

**Layouts** follow window width, not device:

- **Compact (phone, folded):**
  - One pane at a time.
  - Top bar: workspace switcher, then the current view's title.
  - Left-edge swipe opens a drawer of workspaces, chats and files.
  - A slim bottom strip switches Chat, Files, Terminal, Git and Search.
- **Medium (unfolded foldable, iPad portrait or split):**
  - A list pane (chats or files) plus a content pane.
  - On a foldable, the hinge is read from `MediaQuery.displayFeatures` so no
    content straddles it.
- **Expanded (iPad landscape, Stage Manager):**
  - The desktop arrangement: sidebar, tabbed centre and a chat pane.
  - Hardware-keyboard shortcuts mirror sai-rs, with a ⌘-hold overlay listing
    them.
- "iPhone duo" is read as the foldable iPhone. Any dual-screen or foldable
  device is handled by the same width breakpoints plus hinge avoidance.

**Views**

- **Chat:** the transcript with tool cards, diffs, thinking, approvals,
  questions and queued messages, like sai-rs's chat. It has a composer, a
  provider and approval-mode picker, and stop/send. The view follows the
  reply when the keyboard opens.
- **Editor:**
  - A custom, virtualised line renderer (not `TextField`) that paints only
    visible lines, using desktop-sent highlight spans.
  - Editing goes through a custom text-input client.
  - It has a keyboard accessory row (tab, brackets, arrows, undo) and
    find/replace.
  - A cached version is shown instantly while it re-syncs.
- **Terminal:** a grid painter with a key row: esc, ctrl, alt, tab, arrows,
  `|`, `~`, `/`.
- **Files, Git (status, diff, stage, commit, push), Search:** native lists and
  views.
- **Canvases:** rendered Markdown with tickable checkboxes.
- **Web/render_html:** a WebView tab.
- **Inbox (home):** every paired desktop's workspaces and chats, with status
  dots and pending approvals first.
- **Machines:** paired desktops, connection state and path (LAN/relay), and
  pairing with the QR scanner or a typed code.

**Notifications**

- APNs push for approval needed, question, agent done and error, while the
  app is backgrounded.
- Payloads are sealed end-to-end like sai's push relay: the relay maps a push
  id to the device token and can't read content. This is added to the same
  Worker as a `/v1/push` route, modelled on `sai/relay`.
- This is **phase 2b**. The app works without it, but it's the main reason to
  carry a phone.

**Release**

- Flutter + Shorebird per `~/.claude/templates/release-sync/README.md`, with
  FamChat as the reference: one `v*` tag, Dart-only changes shipped over the
  air, App Store reconciliation and the native check.
- It is a new App Store listing, separate from SAI's phone app, which keeps
  serving the Electron sai (decided by darkharasho). Bundle id
  `com.project96.sairs`; the display name is "sai-rs" (my call).
- CI builds on GitHub-hosted macOS like sai's `ios.yml`. darkharasho creates
  the App Store Connect record and the Shorebird app once.
- Phase 2 also brings sai-rs's desktop release workflow into the
  release-sync flow (desktop_release input, `asc-submit.py reconcile`).

### 4. Desktop-as-client (phase 3)

- sai-rs gets **Connect to machine…**, listing paired desktops. Choosing a
  workspace opens a window whose Shell is backed by link instead of the local
  machine.
- To make that possible, the Shell's dependencies on the local machine sit
  behind a `Backend` trait with `Local` and `Link` implementations:
  - file system read/write/watch
  - buffer open/save
  - git
  - search
  - chat session start/send (a `Session` impl that proxies to the remote)
  - terminal PTY (a remote PTY)
  - the canvas store
- The UI code stays the same. Remote windows show the machine name in the
  title and status bar.
- The phase 3 plan inventories every local call site first. The size of that
  refactor is the main risk of this phase.

### 5. Agent-to-agent (phase 4)

- `sai-bridge` gains `peer_*` MCP tools:
  - `peer_list` lists paired desktops that are online, with their projects.
  - `peer_chat_start {machine, project, provider, prompt, approval_mode?}`
    returns a chat id.
  - `peer_chat_send {machine, chat_id, message}`.
  - `peer_chat_read {machine, chat_id, wait_s?}` returns new transcript
    items, or waits for the turn to finish.
  - `peer_chat_stop`.
- Pairings between desktops are **mutual** (one pairing, either side can
  connect), with **per-direction permissions** each owner sets on their own
  machine: "may open my workspaces" and "may let its agents start chats
  here", both off by default (my call).
- Approvals in a peer-started chat stay with the target machine's owner, on
  its desktop or a paired phone. They are never answered by the asking
  agent. `peer_chat_read` reports `waiting_for_approval` with a summary, so
  the asking agent can tell its user (my call).
- Peer-started chats show in the target's sidebar labelled
  `from <machine> · agent`. The target's approval settings apply. An
  agent-started chat never gets more autonomy than the target's default
  approval mode.
- The `web` tunnel op also lands in phase 4.

## Phases

1. **Link core + desktop host:** `sai-link` (Noise, framing, transports,
   pairing), relay `LinkRoom`, Settings › Devices, and the chat, workspace and
   notify topics. A Rust test client drives everything end to end against the
   local relay (`wrangler dev`) and LAN.
2. **Mobile app v1:** pairing, inbox, chat, files plus the read-only editor,
   canvases, and the compact/medium/expanded layouts, with TestFlight via the
   release-sync flow. Then the editable editor, terminal, git and search
   topics and views. **2b:** push notifications.
3. **Desktop-as-client:** the `Backend` trait and the remote window.
4. **Agent-to-agent tools**, plus the localhost web tunnel.

Each phase gets its own implementation plan.

## Testing

- `sai-link` has unit tests for framing, chunking, resume and Noise
  handshakes, and for pairing approve/deny/revoke.
- Protocol fixtures are shared with the Dart tests.
- Relay tests use `@cloudflare/vitest-plugin` with `vitest run
  --maxWorkers=2`.
- Desktop host tests run e2e on hidden Xvfb via `scripts/headless.sh`, with a
  Rust test client.
- Flutter has widget tests per layout size (phone, foldable unfolded, iPad
  portrait and landscape) and golden screenshots for the sai-rs look.
- An integration test runs the app against a fake desktop that speaks link.
  The iOS build and signing run in CI on macOS.

## Left to the builder

- Exact message field names beyond those above.
- The chunk size, resume buffer size and reconnect backoff.
- How the FFI surface of `crates/link-mobile` is shaped.
- Visual detail of each mobile view within the sai-rs look.
- Whether link keeps serving with every window closed.
- How highlight-span requests are batched.
