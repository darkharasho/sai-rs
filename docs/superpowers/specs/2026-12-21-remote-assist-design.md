# Remote assist: sai-rs agents helping on a friend's computer

## Why

Friends ask darkharasho for tech help. Today he relays what they see to the
agent and relays the agent's commands back. Remote assist lets the agent in a
sai-rs chat work on the friend's computer directly, with the friend's explicit
consent, so the relaying stops.

## Goals

- A small, portable helper app (`sai-assist`) the friend downloads and runs.
  No installer, no admin rights, no autostart, nothing left behind.
- The friend sees a code, reads it to darkharasho, and must click **Allow**
  before anything happens. They see every action live and can end the session
  at any time (button or closing the window).
- In sai-rs the agent gets `remote_*` MCP tools: run a command, read/write/list
  files, get system info.

## Non-goals (v1)

- Screen viewing or mouse/keyboard control.
- Elevation (admin). Commands run as the friend's user.
- Unattended access, saved pairings, reconnecting after the session ends.
- End-to-end encryption beyond TLS to darkharasho's own relay.

## Anti-goals

- Anything that runs without the friend having the window open and having
  clicked Allow for this session.
- Anything that looks or behaves like malware: hiding, persisting, installing.

## Approaches considered

1. **Relay (chosen).** Both sides connect out over WSS to a Cloudflare Worker +
   Durable Object that pairs them by code. Works behind any home router;
   darkharasho already runs Workers relays (`axidps-relay`).
2. Direct P2P / port forwarding: fails behind NAT and needs firewall prompts.
3. Wrap an existing tool (SSH, Tailscale, RustDesk): heavy installs for friends
   and no agent-native tool surface.

## Parts

### 1. Relay — `relay/` in the sai-rs repo (Worker `sai-assist-relay`)

TypeScript Worker + Durable Object `Room` (SQLite class), modelled on
`axidps-spec-conditions/cloud/relay`. Endpoint
`wss://sai-assist-relay.project96.workers.dev`.

- `GET /v1/helper` (WebSocket upgrade): Worker picks a random 9-digit code,
  routes to the DO `idFromName(code)` (retry if the room is taken). DO accepts
  and sends `{"t":"relay.code","code":"482913557","expires_in":900}`.
- `GET /v1/tech/<code>` (WebSocket upgrade): rate limited 10/min per IP. DO
  rejects (HTTP 404 before upgrade) if there is no waiting helper or the room
  is already paired. On accept: sends helper `{"t":"relay.peer_joined"}`.
- Every other text frame is forwarded verbatim to the other side. Frames whose
  `t` starts with `relay.` from peers are dropped. Max frame 1 MiB.
- When either side closes, the other gets `{"t":"relay.peer_left"}` and is
  closed. The room is single-use: once paired and ended, it never accepts again.
- Unpaired helper rooms close after 15 min; paired sessions after 4 h (alarm).
- Use WebSocket hibernation. No observability/logging of frame contents.
- Tests with `@cloudflare/vitest-plugin`, `vitest run --maxWorkers=2`.

### 2. `crates/remote` (`sai-remote`): protocol, helper core, tech client

No UI. Blocking `tungstenite` with rustls. Relay URL constant
`DEFAULT_RELAY` overridable by env `SAI_REMOTE_RELAY` (used by tests).

App protocol (JSON text frames over the relay):

- helper → tech after consent: `{"t":"hello","hostname","user","os","os_version","arch","shell"}`
- helper → tech if denied: `{"t":"denied"}` then close.
- tech → helper: `{"t":"req","id":N,"op":"run","command","cwd"?,"timeout_s"?}`,
  `op` also `read_file {path, offset?, max_bytes?}`, `write_file {path, content}`,
  `list_dir {path}`, `system_info {}`.
- helper → tech: `{"t":"res","id":N,"ok":true,"output":{...}}` or
  `{"t":"res","id":N,"ok":false,"error":"..."}`. If the friend declines a
  request: error `"the user declined this request"`.
- either: `{"t":"bye","reason"}`.

Helper side (`sai_remote::helper`): `HelperSession::start()` connects, yields
events on a channel (`Code`, `PeerJoined`, `Request{summary}`, `Done{summary,ok}`,
`Ended{reason}`), and takes `allow()/deny()`, `set_confirm_each(bool)`,
`approve(id)/decline(id)`, `end()`. Executor: Windows runs
`powershell.exe -NoProfile -NonInteractive -Command` with UTF-8 output;
elsewhere `sh -c`. Default timeout 60 s, max 600 s; output capped at 100 KB per
stream (with a truncation note). File reads capped at 256 KB per call.

Tech side (`sai_remote::tech`): process-global single session.
`connect(code)` blocks until hello/denied (2 min timeout); `request(op)`
blocks for the response; `disconnect()`; `status()`.

### 3. Bridge wiring (sai-rs)

`sai-bridge` advertises `remote_connect {code}`, `remote_run {command, cwd?, timeout_s?}`,
`remote_read_file {path, offset?}`, `remote_write_file {path, content}`,
`remote_list_dir {path}`, `remote_system_info`, `remote_status`,
`remote_disconnect`. These are handled on the bridge's connection thread by
calling `sai_remote::tech` directly, never on the UI thread (they block). The
MCP `instructions` mention remote assist. Tool descriptions tell the agent the
friend sees every action, commands run as the friend's user, and Windows runs
PowerShell.

### 4. Helper app — `crates/assist` (binary `sai-assist`)

GPUI window using `sai-theme`/`sai-ui`, small (about 420×520), three states:

1. **Code**: "Read this code to the person helping you: 482 913 557". Expires
   countdown. Cancel.
2. **Consent** (after peer joins): "Someone with your code wants to work on this
   computer. They will be able to run commands and read and change your files
   as <user>. You will see everything they do and can stop at any time."
   **Allow** / **Deny**.
3. **Connected**: live activity log (each request with its result), a checkbox
   "Ask me before each action" (off by default), **End session**.

Closing the window ends the session. Ended state shows why and offers nothing
but Close.

### 5. Release

`release.yml` builds `sai-assist` for each platform alongside sai-rs and ships
portable files that run with a double-click, no install:

- Windows: `sai-assist-<v>-windows-x86_64.exe`, one signed portable exe (signed
  and verified like sai-rs.exe, without echoing the signer), with an icon.
- Linux: `sai-assist-<v>-x86_64.AppImage`, built the same way as sai-rs's.
- macOS: `sai-assist-<v>-macos-universal.zip` containing `sai-assist.app`.

Release notes say what it is.

### UI quality

The helper is the first thing a non-technical friend sees from darkharasho, so
it has to look trustworthy and polished, not like a debug panel: the sai-rs
look (amber on dark, the 才 mark), large readable code digits grouped in
threes, clear plain-language copy, an obvious green/red session state, and a
readable activity log with per-action status. Still no animations beyond what
the state changes need.

## Left to the builder

Visual details of the helper within the sai-rs look; exact log formatting;
crate choices for system info.
