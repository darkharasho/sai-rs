# sai link phase 1 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A paired device can securely reach a running sai-rs, either on the
LAN or through the relay, then list its projects and run chats in them. Chat
state no longer lives in windows, so this works with no window open. Settings
› Devices manages pairings.

**Architecture:**
- A new UI-free crate, `sai-link`, holds:
  - identity and pairing storage
  - SPAKE2 for typed codes
  - Noise sessions (`XXpsk3` to pair, `IK` after)
  - chunked encrypted framing
  - the JSON protocol
  - the LAN and relay transports
  - a generic server and client
- The relay Worker gains a `LinkRoom` Durable Object that multiplexes clients
  onto a host socket.
- In `sai-app`, chat sessions move from `ChatView` into a per-project
  `ProjectModel` entity. A `link_host` module answers link ops and
  subscriptions from those models on the UI thread, the same way the MCP
  bridge's `ToolCall`s are answered.
- Open buffers and terminals move into `ProjectModel` in phase 2, together
  with their topics. Phase 1 moves only chats, since those are the only
  topics it serves.

**Tech Stack:**
- Rust 2024 crates: `snow` (Noise), `spake2` with `curve25519-dalek`
  (RustCrypto), `tungstenite` 0.30 with rustls (as in `sai-remote`),
  `mdns-sd`, `qrcode`, `serde_json`, `blake2`, `base32` and `rand`.
- GPUI 0.3.
- The relay: Cloudflare Workers + Durable Objects (TypeScript), tested with
  `@cloudflare/vitest-plugin`.

**Spec:** `docs/superpowers/specs/2026-12-22-sai-link-design.md`

## Global Constraints

- Noise patterns: pairing `Noise_XXpsk3_25519_ChaChaPoly_BLAKE2s` (PSK slot
  3); later connections `Noise_IK_25519_ChaChaPoly_BLAKE2s`. Max Noise
  message 65535 bytes. Larger app frames are chunked.
- Pairing codes:
  - The typed code is 9 digits, shown grouped `482 913 557`, and is valid
    10 minutes.
  - The short authentication string (SAS) is 6 characters of Crockford
    base32, taken from the handshake hash.
  - Both sides must confirm: the phone taps **Matches**, the desktop clicks
    **Allow**.
- An unknown static key on an IK connection is refused. Revoking a pairing
  closes its live connections at once.
- The relay never logs frame contents and has observability off. Link
  connects are limited to 30/min per IP. A host takes at most 8 clients.
- Protocol:
  - JSON frames tagged `t`: `hello | req | res | sub | ev | unsub`.
  - The integer `version` is `1`, and a desktop serves `version` and
    `version - 1`.
  - Unknown fields and event kinds are ignored on both sides.
- Link is off until the first pairing. The setting is `link.enabled`, default
  `false`. Completing a pairing turns it on.
- mDNS service `_sai-link._tcp.local.`, TXT record `id=<desktop id>`.
- Relay URL: `wss://sai-assist-relay.project96.workers.dev`, overridable with
  env `SAI_LINK_RELAY`. Tests use it to point at `wrangler dev`.
- vitest always runs with `--maxWorkers=2`.
- GUI checks only on hidden Xvfb via `scripts/headless.sh`, never on the real
  desktop.
- Commits stage paths explicitly (never `git commit -a`) and end with
  `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. No real name
  appears in any text.
- After the final task, run
  `nice -n 19 python3 -I ~/.claude/scripts/cargo-trim.py <repo>`.

## Review Focus

1. **Connection drops mid-stream** (Wi-Fi to cellular, relay hiccup). The
   client reconnects and re-subscribes with `since`, and the user sees every
   chat event exactly once. Covered by
   `client::tests::resume_replays_missed_events` (Task 7).
2. **Desktop restarts while paired.** The identity key and pairings load from
   disk, so the same phone reconnects without re-pairing. Covered by
   `identity::tests::persists_across_loads` (Task 1) and
   `server::tests::ik_reconnect_after_restart` (Task 7).
3. **Wrong or expired typed code.** Pairing fails with a plain "That code
   didn't work" and stores nothing. The relay rejects the room after one
   failed attempt. Covered by `pake::tests::wrong_code_fails_handshake`
   (Task 3) and the relay test `pair room is single use` (Task 5).
4. **A huge transcript or tool output** (a multi-MB file read). Chunking
   carries it, and chat snapshots are paged from the end. Covered by
   `channel::tests::chunks_large_frames` (Task 2) and
   `link_host::tests::chat_snapshot_pages_from_end` (Task 9).
5. **The phone sends to a chat whose agent was stopped or whose window was
   closed.** The ProjectModel restarts the session and resumes. Covered by
   `project_model::tests::send_restarts_stopped_session` (Task 8).

---

## File Structure

```
crates/link/                      sai-link (new)
  Cargo.toml
  src/lib.rs                      re-exports, DEFAULT_RELAY, relay_url()
  src/identity.rs                 Identity (keypair), DesktopId, PairingStore
  src/pake.rs                     SPAKE2 over the 9-digit code → 32-byte psk
  src/noise.rs                    handshakes (XXpsk3 pair, IK connect), SAS
  src/wire.rs                     Wire trait (binary frames) + in-memory pair for tests
  src/channel.rs                  SecureChannel: encrypt/decrypt + chunking
  src/proto.rs                    Msg, Hello, version, ops/topics constants
  src/lan.rs                      TCP+WebSocket listener/dialer, mDNS advertise/browse
  src/relay.rs                    relay host (demux) and client dial, pairing room
  src/server.rs                   LinkServer + Host trait, per-client session loop
  src/client.rs                   LinkClient with reconnect + resume
  fixtures/v1/*.json              protocol fixtures (shared with Dart later)
  examples/linkctl.rs             CLI test client: pair / list / chat
docs/link-protocol.md             the wire protocol, normative
relay/src/index.ts                + /v1/link/* routes; Room forwards binary
relay/src/link.ts                 LinkRoom DO (new)
relay/test/link.test.ts           (new)
relay/wrangler.jsonc              + LINK binding, v2 migration, LINK_LIMITER
crates/chat/src/transcript.rs     + serde on Item, ToolStatus, ApprovalState
crates/chat/src/log.rs            + Header.origin: Option<String>
crates/app/src/chat_core.rs       ChatCore: the session-owning half of ChatState (new)
crates/app/src/project_model.rs   ProjectModel entity + Projects global (new)
crates/app/src/chat_view.rs       views ChatCores via ProjectModel
crates/app/src/chat_view/state.rs ChatState keeps view-only fields
crates/app/src/link_host.rs       Host impl, UI-thread dispatch, fan-out (new)
crates/app/src/settings_pane/devices.rs  Devices page (new)
crates/app/src/shell/status_bar.rs       connected-devices chip
scripts/link-e2e.sh               wrangler dev + ignored relay tests
```

---

### Task 1: `sai-link` crate, identity and pairing store

**Files:**
- Create: `crates/link/Cargo.toml`, `crates/link/src/lib.rs`, `crates/link/src/identity.rs`
- Modify: `Cargo.toml` (workspace deps: `sai-link = { path = "crates/link" }`)

**Interfaces:**
- Produces:
  - `pub const DEFAULT_RELAY: &str = "wss://sai-assist-relay.project96.workers.dev";`
  - `pub fn relay_url() -> String` (honours `SAI_LINK_RELAY`)
  - `pub struct Identity { pub private: [u8;32], pub public: [u8;32] }`
  - `Identity::load_or_create(dir: &Path) -> io::Result<Identity>`. It writes
    `dir/identity.key` (64 bytes, mode 0600 on unix).
  - `pub struct DesktopId(pub String)`: the first 26 chars of lowercase
    unpadded base32 of `blake2s256(public)`.
  - `DesktopId::of(public: &[u8;32]) -> DesktopId`
  - `pub enum PeerKind { Phone, Tablet, Desktop }` (serde snake_case)
  - `pub struct Pairing { pub name: String, pub public: [u8;32] /* serde as base64 */, pub kind: PeerKind, pub added: u64, pub last_seen: Option<u64>, pub relay: Option<String>, pub lan_addr: Option<String>, pub may_open_workspaces: bool, pub may_start_agent_chats: bool }`
  - `pub struct PairingStore`: a JSON file `dir/pairings.json`, written
    atomically (temp file plus rename). Methods:
    - `load(dir) -> io::Result<Self>`
    - `list() -> &[Pairing]`
    - `find(public:&[u8;32]) -> Option<&Pairing>`
    - `add(Pairing) -> io::Result<()>`: replaces the entry with the same
      public key.
    - `revoke(public) -> io::Result<bool>`
    - `touch(public, now) -> io::Result<()>`
  - The desktop's directory is `sai_settings::data_dir().join("sai-rs/link")`.
    Callers pass it, so tests use a temp dir.

- [ ] **Step 1: Write the failing tests** in `identity.rs`:
  - `persists_across_loads`: two `load_or_create(tmp)` calls return the same
    public key, and on unix the file mode is `0o600`.
  - `desktop_id_is_stable_and_26_chars`: `DesktopId::of(&[7;32])` called
    twice gives equal results, `len()==26`, and only `[a-z2-7]`.
  - `pairing_store_add_find_revoke_roundtrip`: add two, reload from disk,
    find one, revoke it, and reload. One remains, and `revoke` of an unknown
    key returns `Ok(false)`.
  - `corrupt_pairings_file_is_an_error_not_a_wipe`: write `{` to
    `pairings.json`. `load` returns `Err`, and the file is unchanged.
- [ ] **Step 2: Run** `cargo test -p sai-link identity`. Expected: FAIL (crate
  or functions missing).
- [ ] **Step 3: Implement.** Generate keys with
  `snow::Builder::new("Noise_IK_25519_ChaChaPoly_BLAKE2s".parse()?).generate_keypair()`.
- [ ] **Step 4: Run** `cargo test -p sai-link identity`. Expected: PASS.
- [ ] **Step 5: Commit** `link: sai-link crate with identity and pairing store`.

### Task 2: Wire, Noise handshakes, SAS and SecureChannel

**Files:**
- Create: `crates/link/src/wire.rs`, `crates/link/src/noise.rs`, `crates/link/src/channel.rs`

**Interfaces:**
- Consumes: `Identity` (Task 1).
- Produces:
  - `pub trait Wire: Send { fn send(&mut self, frame: &[u8]) -> io::Result<()>; fn recv(&mut self, timeout: Option<Duration>) -> io::Result<Option<Vec<u8>>>; fn close(&mut self); }`.
    `Ok(None)` means a timeout; an `Err` of kind `ConnectionAborted` means
    the peer closed.
  - `pub fn mem_pair() -> (MemWire, MemWire)` (std channels; public for tests
    in other crates)
  - `pub struct Paired { pub channel: SecureChannel, pub sas: String, pub remote_public: [u8;32] }`
  - `noise::pair_initiator(w: Box<dyn Wire>, id: &Identity, psk: &[u8;32]) -> io::Result<Paired>`
    and `noise::pair_responder(...)`, using the same arguments
  - `noise::connect_initiator(w, id, remote_public: &[u8;32]) -> io::Result<SecureChannel>`
  - `noise::connect_responder(w, id, is_known: &dyn Fn(&[u8;32]) -> bool) -> io::Result<(SecureChannel, [u8;32])>`:
    returns `Err(PermissionDenied)` for an unknown key **before** finishing
    the handshake
  - `pub fn sas(handshake_hash: &[u8]) -> String`: the first 30 bits as 6
    Crockford base32 chars (`0123456789ABCDEFGHJKMNPQRSTVWXYZ`)
  - `SecureChannel::{send(&mut self, msg: &[u8]) -> io::Result<()>, recv(&mut self, timeout) -> io::Result<Option<Vec<u8>>>, close(&mut self)}`

**Chunking.** It is not determined by the signatures, so here it is:

- Each plaintext is split into pieces of at most 65519 bytes (65535 minus a
  16-byte tag) minus 1 header byte.
- The header byte is `0x01` for "more follows" and `0x00` for the last piece.
- `recv` reassembles pieces and rejects a reassembled message over 64 MiB
  with `InvalidData`.

- [ ] **Step 1: Write the failing tests:**
  - `noise::tests::pair_both_sides_agree_on_sas_and_keys`: over `mem_pair`
    (each side on its own thread), both get the same `sas` (6 chars) and each
    other's public keys.
  - `noise::tests::pair_with_different_psk_fails`: `Err` on at least one
    side, with no panic.
  - `noise::tests::ik_known_key_connects_and_unknown_is_refused`:
    `is_known = |_| false` gives `Err(kind == PermissionDenied)` on the
    responder.
  - `channel::tests::chunks_large_frames`: a 5 MiB random payload round-trips
    byte-equal, and a 70 KiB one also.
  - `channel::tests::rejects_oversize_reassembly`: hand-feed 1025 pieces of
    65 KiB marked "more". Expect `InvalidData`.
- [ ] **Step 2: Run** `cargo test -p sai-link noise channel`. Expected: FAIL.
- [ ] **Step 3: Implement** with
  `snow::Builder::new(..).local_private_key(..)?.psk(3, psk)?` and
  `.remote_public_key(..)?` for IK. After `into_transport_mode()`, the
  handshake hash comes from `get_handshake_hash()`, taken before the
  transition.
- [ ] **Step 4: Run** the same command. Expected: PASS.
- [ ] **Step 5: Commit** `link: Noise pairing and IK handshakes, chunked secure channel`.

### Task 3: SPAKE2 typed-code exchange

**Files:**
- Create: `crates/link/src/pake.rs`

**Interfaces:**
- Produces:
  - `pub fn code() -> String`: 9 random digits from the OS RNG, leading
    zeros allowed
  - `pub fn exchange(w: &mut dyn Wire, code: &str, side: Side) -> io::Result<[u8;32]>`
    where `pub enum Side { Desktop, Device }`
    - Symmetric SPAKE2 with identity `b"sai-link pair v1"`.
    - The desktop is side A.
    - One message is sent each way.
    - The psk is `blake2s256(spake_key)`.

- [ ] **Step 1: Write the failing tests:**
  - `pake::tests::same_code_same_psk` over `mem_pair`.
  - `pake::tests::wrong_code_fails_handshake`: different codes give
    different psks, and then `noise::pair_initiator`/`pair_responder` with
    them both return `Err`.
  - `pake::tests::code_is_nine_digits`.
- [ ] **Step 2: Run** `cargo test -p sai-link pake`. Expected: FAIL.
- [ ] **Step 3: Implement** with the `spake2` crate
  (`Spake2::<Ed25519Group>::start_a/start_b`).
- [ ] **Step 4: Run** the same command. Expected: PASS.
- [ ] **Step 5: Commit** `link: SPAKE2 typed-code exchange`.

### Task 4: Protocol types, fixtures and `docs/link-protocol.md`

**Files:**
- Create: `crates/link/src/proto.rs`, `crates/link/fixtures/v1/*.json`, `docs/link-protocol.md`
- Modify: `crates/chat/src/transcript.rs` (add `Serialize, Deserialize` to
  `Item`, `ToolStatus`, `ApprovalState` and their field types, with
  `#[serde(tag = "kind", rename_all = "snake_case")]` on enums); and
  `crates/chat/src/log.rs`. In `log.rs`, `Header` gains
  `#[serde(default, skip_serializing_if = "Option::is_none")] pub origin: Option<String>`,
  the device or machine name of a chat started remotely.

**Interfaces:**
- Produces:
  - `pub const VERSION: u32 = 1;`
  - `#[serde(tag = "t", rename_all = "snake_case")] pub enum Msg`:
    - `Hello { version: u32, min_version: u32, name: String, os: String, app_version: String, features: Vec<String> }`
    - `Req { id: u64, op: String, #[serde(default)] args: Value }`
    - `Res { id: u64, ok: bool, #[serde(default, skip_serializing_if="Option::is_none")] data: Option<Value>, #[serde(default, skip_serializing_if="Option::is_none")] error: Option<String> }`
    - `Sub { id: u64, topic: String, #[serde(default)] since: Option<u64>, #[serde(default)] args: Value }`
    - `Ev { sub: u64, seq: u64, #[serde(default)] snapshot: bool, data: Value }`
    - `Unsub { sub: u64 }`
    - `#[serde(other)] Unknown`
  - `pub fn negotiate(ours: (u32,u32), theirs: (u32,u32)) -> Result<u32, VersionError>`,
    where `VersionError::{DesktopTooOld, AppTooOld}`.
  - Phase 1 ops and topics, as `pub const` strings in `proto::ops` and
    `proto::topics`:
    - ops: `workspaces.list`, `project.open {path}`, `chat.new {project, provider, approval_mode?}`,
      `chat.send {chat_id, text}`, `chat.queue {chat_id, text}`, `chat.inject {chat_id, text}`,
      `chat.interrupt {chat_id}`, `chat.respond {chat_id, approval_id, allow}`,
      `chat.answer {chat_id, question_id, answers: [[usize]]}`, `chat.set_mode {chat_id, mode}`,
      `chat.page {chat_id, before: usize, limit: usize}`
    - topics: `workspaces`, `project/<root>`, `chat/<id>`, `notify`
  - Feature names for `Hello.features`: `chat`, `workspaces`, `notify`.
- `docs/link-protocol.md` documents:
  - transports, handshake and SAS, chunking and versioning
  - every op and topic above, with its args, `data` and event shapes:
    - `chat/<id>` snapshot `data` is
      `{header, items: [Item], first_index, working, queued: [String]}`
    - its events are
      `{events: [ChatEvent], queued}`
    - `notify` events are
      `{kind: done|approval|question|error, project, chat_id, title, message}`
- One fixture file per `Msg` variant plus one `ChatEvent` batch and one chat
  snapshot.

- [ ] **Step 1: Write the failing tests** in `proto.rs`:
  - `fixtures_roundtrip`: every `fixtures/v1/*.json` deserialises and
    re-serialises to an equal `serde_json::Value`.
  - `unknown_fields_and_types_are_ignored`:
    `{"t":"res","id":1,"ok":true,"zzz":1}` parses, and `{"t":"future"}`
    gives `Msg::Unknown`.
  - `negotiate_picks_highest_common`: `(1,0),(2,1) -> Ok(1)`,
    `(1,1),(3,2) -> Err(DesktopTooOld)`, `(3,2),(1,1) -> Err(AppTooOld)`.
  - `sai-chat`: `log::tests::header_without_origin_still_loads` (an old log
    line) and `transcript::tests::item_serde_roundtrip` over one of each
    `Item` variant.
- [ ] **Step 2: Run** `cargo test -p sai-link proto && cargo test -p sai-chat`. Expected: FAIL.
- [ ] **Step 3: Implement** the types, derives, fixtures and doc.
- [ ] **Step 4: Run** the same command. Expected: PASS (including all
  existing `sai-chat` tests).
- [ ] **Step 5: Commit** `link: protocol v1 types, fixtures and docs`.

### Task 5: Relay `LinkRoom` and binary pairing rooms

**Files:**
- Create: `relay/src/link.ts`, `relay/test/link.test.ts`
- Modify:
  - `relay/src/index.ts`: routes, and `Room` forwards binary frames as well
    as text.
  - `relay/wrangler.jsonc`: the `LINK` binding to `LinkRoom`, migration
    `{"tag":"v2","new_sqlite_classes":["LinkRoom"]}`, and ratelimit
    `LINK_LIMITER` (namespace_id `"9612"`, 30/60 s).
  - `relay/README.md`

**Routes:**
- `GET /v1/link/pair/host` (WS) behaves exactly like `/v1/helper`. It issues a
  9-digit `relay.code` and expires after **600 s**, not 900.
- `GET /v1/link/pair/<9 digits>` (WS) behaves like `/v1/tech/<code>`. Both
  pair routes use `LINK_LIMITER`. The room is single use: any second join,
  successful or not, gets 404.
- `GET /v1/link/host/<desktop id>` (WS, id matching `^[a-z2-7]{26}$`) goes to
  `LINK.idFromName(id)`. A new host connection replaces and closes the old
  one with code 4000 `"replaced"`.
- `GET /v1/link/client/<desktop id>` (WS) is limited by `LINK_LIMITER`. It
  returns 404 if there is no host and 429 once 8 clients are connected.
- **Mux framing on the host socket (binary):** `[u32 BE channel][payload]`.
  - Clients send and receive raw binary payloads.
  - When a client joins, the host receives the text frame
    `{"t":"relay.client_joined","ch":N}`; when it leaves,
    `{"t":"relay.client_left","ch":N}`.
  - A host-to-client frame for an unknown channel is dropped.
  - The host may send the text frame `{"t":"relay.kick","ch":N}`, which
    closes that client.
- Hibernation WebSockets throughout, with channel numbers in socket
  attachments. No logging of frames.

- [ ] **Step 1: Write the failing tests** in `link.test.ts`:
  - `client without host gets 404`
  - `host receives client_joined and muxed frames both ways`
  - `ninth client gets 429`
  - `second host replaces first (close 4000)`
  - `kick closes the client`
  - `client_left on client close`
  - `pair room is single use`
  - `pair room forwards binary`
  - `bad desktop id is 404`
- [ ] **Step 2: Run** `cd relay && npx vitest run --maxWorkers=2`. Expected:
  the new tests FAIL, and the existing `relay.test.ts` passes.
- [ ] **Step 3: Implement** `LinkRoom` and the routes.
- [ ] **Step 4: Run** the same command. Expected: all PASS. Then run
  `npx wrangler deploy --dry-run`, which should succeed.
- [ ] **Step 5: Commit** `relay: LinkRoom host/client mux and link pairing rooms`.
  Do **not** deploy. Deploying is a step for darkharasho after review.

### Task 6: Transports (LAN + relay) and dialing

**Files:**
- Create: `crates/link/src/lan.rs`, `crates/link/src/relay.rs`, `scripts/link-e2e.sh`
- Modify: `crates/link/Cargo.toml` (`tungstenite`, `rustls`, `webpki-roots`,
  `mdns-sd`), reusing `sai-remote`'s TLS setup by copying its
  `tls_config()` into `relay.rs`.

**Interfaces:**
- Consumes: the `Wire` trait (Task 2).
- Produces:
  - `lan::Listener::bind(port: u16 /*0 = any*/) -> io::Result<Listener>`,
    with `local_port()` and `accept(&self) -> io::Result<Box<dyn Wire>>`
    (blocking; a WebSocket binary-frame `Wire`).
  - `lan::advertise(id: &DesktopId, port: u16, name: &str) -> io::Result<Advert>`;
    dropping the `Advert` stops it.
  - `lan::browse(id: &DesktopId, timeout: Duration) -> Option<SocketAddr>`
  - `lan::dial(addr: SocketAddr, timeout) -> io::Result<Box<dyn Wire>>`
  - `relay::Host::connect(url: &str, id: &DesktopId) -> io::Result<relay::Host>`.
    `Host::next(&mut self) -> io::Result<HostEvent>`, where
    `HostEvent::{Joined(Box<dyn Wire>), Closed}`. Each joined client is its
    own `Wire`, demuxed by channel on a background reader thread. `Wire::close`
    sends `relay.kick`.
  - `relay::dial(url, id: &DesktopId, timeout) -> io::Result<Box<dyn Wire>>`
  - `relay::pair_host(url, on_code: impl FnOnce(&str)) -> io::Result<Box<dyn Wire>>`:
    calls `on_code` once the relay issues the code, and returns once a
    device joins.
  - `relay::pair_join(url, code) -> io::Result<Box<dyn Wire>>`
  - `pub fn dial_any(p: &Pairing, desktop_id: &DesktopId, timeout) -> io::Result<(Box<dyn Wire>, Path)>`,
    where `pub enum Path { Lan, Relay }`. It races `browse`+`lan::dial` (or
    `p.lan_addr`) against `relay::dial` on two threads, keeps the first `Ok`
    and closes the other.

- [ ] **Step 1: Write the failing tests:**
  - `lan::tests::loopback_listener_roundtrip`: bind 0, dial
    `127.0.0.1:port`, and send 3 frames each way.
  - `lan::tests::dial_refused_is_err_fast`: completes in under 2 s.
  - Relay tests marked `#[ignore]`, which need `SAI_LINK_RELAY`:
    - `relay::tests::host_and_client_roundtrip`
    - `relay::tests::two_clients_are_separate_channels`
    - `relay::tests::pair_host_and_join`
  - `scripts/link-e2e.sh`:
    - starts `npx wrangler dev --port 8799` in `relay/`
    - waits for `/` to answer
    - runs `SAI_LINK_RELAY=ws://127.0.0.1:8799 cargo test -p sai-link -- --ignored`
    - kills wrangler on exit (`trap`)
- [ ] **Step 2: Run** `cargo test -p sai-link lan`, then `scripts/link-e2e.sh`.
  Expected: FAIL.
- [ ] **Step 3: Implement.** When the URL scheme is `ws://`, the relay
  connection skips TLS.
- [ ] **Step 4: Run** both commands. Expected: PASS. mDNS is not
  unit-tested; it is checked manually in Task 10's smoke.
- [ ] **Step 5: Commit** `link: LAN and relay transports, dial_any`.

### Task 7: LinkServer, LinkClient, resume

**Files:**
- Create: `crates/link/src/server.rs`, `crates/link/src/client.rs`, `crates/link/examples/linkctl.rs`

**Interfaces:**
- Consumes: Tasks 1–6.
- Produces:
  - `pub trait Host: Send + Sync + 'static`:
    - `fn info(&self) -> HostInfo /* name, os, app_version, features */`
    - `fn request(&self, peer: &Peer, op: &str, args: Value) -> Result<Value, String>`
    - `fn subscribe(&self, peer: &Peer, topic: &str, args: Value, sink: EventSink) -> Result<SubGuard, String>`
    - `fn approve_pairing(&self, req: PairingRequest) -> bool`: blocks until
      the desktop owner answers or 120 s pass, then returns `false`.
      `PairingRequest { name, kind, sas }`.
    - `fn peers_changed(&self)`
  - `pub struct Peer { pub public: [u8;32], pub name: String, pub kind: PeerKind, pub conn: u64 }`
  - `EventSink::send(&self, data: Value)` and `EventSink::snapshot(&self, data: Value)`.
    Snapshot sets the `snapshot` flag and resets that topic's replay buffer.
    `SubGuard` is `Box<dyn Send>`, and dropping it unsubscribes.
  - The server keeps a resume buffer **per (peer public key, topic)**: the
    last 2048 events, plus a monotonically increasing `seq` that survives
    reconnects within the app run.
    - `Sub{since:S}` replays events after `S` when the buffer still holds
      them.
    - Otherwise it calls `subscribe` fresh, which sends a snapshot.
  - `LinkServer::start(dir: PathBuf, host: Arc<dyn Host>, relay_url: Option<String>) -> io::Result<LinkServer>`
    - Loads `Identity` and `PairingStore`.
    - Binds the LAN listener and advertises it.
    - Holds the relay host connection, reconnecting with backoff from 1 s up
      to 60 s.
    - Each connection gets a thread: IK responder, pairing-store check,
      `Hello` exchange with `negotiate`, then the request/subscription loop.
  - `LinkServer` methods:
    - `begin_pairing(&self, on_code: impl FnOnce(PairingOffer)) -> io::Result<()>`,
      where `PairingOffer { code: String, qr: String /* "sai-link:1?id=..&pk=<b64url>&s=<b64url secret>&r=<relay>" */ }`.
      QR and typed code race: the first to complete wins and the other is
      cancelled. On success it calls `approve_pairing`, stores the
      `Pairing`, and calls `peers_changed`.
    - `cancel_pairing()`
    - `revoke(public)`: removes the pairing and drops its live connections.
    - `peers() -> Vec<(Peer, Path)>`
    - `stop()`
  - The QR path (a separate flow from the typed code): the device opens
    `lan::dial`/`relay::dial` and sends the text frame
    `{"t":"pair","s":"<secret b64url>"}` before Noise. The server checks the
    secret in constant time, and then psk = `blake2s256(secret)`.
  - `LinkClient::connect(dir: PathBuf, p: Pairing) -> io::Result<LinkClient>`
    (IK initiator via `dial_any`). Methods:
    - `request(op, args, timeout) -> Result<Value, String>`
    - `subscribe(topic, args) -> async_channel::Receiver<ClientEvent>`,
      where `ClientEvent::{Snapshot(Value), Event(Value), Lost}`
    - `path() -> Path`
    - `close()`
    - On a transport error it reconnects automatically (backoff from 0.5 s
      up to 30 s) and re-subscribes with `since` = the last seen seq.
  - `pair_with_code(dir, relay_url, code, name, kind) -> io::Result<(Pairing, String /*sas*/ , Confirm)>`,
    where `Confirm::{matches(self) -> io::Result<Pairing>, cancel(self)}`.
    The device confirms after showing the SAS.
  - `examples/linkctl.rs` subcommands:
    - `pair <code>`
    - `list`
    - `projects`
    - `new-chat <project> <provider>`
    - `send <chat> <text>`
    - `watch <topic>`
    It keeps its identity in `$SAI_LINK_HOME` (default
    `~/.local/share/sai-link-cli`).

- [ ] **Step 1: Write the failing tests**, with a `MockHost` in tests that
  records calls and has a topic `count` pushing `{"n":i}`:
  - `server::tests::pair_with_code_then_ik_connect`: over the in-memory or
    LAN loopback, with `approve_pairing` returning true. The pairing is
    stored, and then `LinkClient::connect` → `request("echo")` works.
  - `server::tests::denied_pairing_stores_nothing`
  - `server::tests::unknown_key_refused`
  - `server::tests::revoke_drops_live_connection`: the client's next request
    is `Err`, and its reconnect is refused.
  - `server::tests::ik_reconnect_after_restart`: stop, start a new
    `LinkServer` on the same dir, and the client reconnects.
  - `client::tests::resume_replays_missed_events`:
    - subscribe and receive n=0..3
    - force-close the transport
    - push n=4..6 while it's down
    - after reconnect the client gets exactly 4,5,6, with no snapshot and no
      duplicates
  - `client::tests::resume_beyond_buffer_gets_snapshot`
  - `server::tests::old_client_gets_version_error`: a `Hello` with
    `version: 0, min_version: 0` gets a res error containing `"update"`.
- [ ] **Step 2: Run** `cargo test -p sai-link server client`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test -p sai-link`, then `scripts/link-e2e.sh`.
  Expected: PASS.
- [ ] **Step 5: Commit** `link: LinkServer and LinkClient with resume; linkctl example`.

### Task 8: Move chat sessions into `ProjectModel`

This is the riskiest task, a behaviour-preserving refactor. Do it in two
commits.

**Files:**
- Create: `crates/app/src/chat_core.rs`, `crates/app/src/project_model.rs`
- Modify: `crates/app/src/chat_view.rs`, `crates/app/src/chat_view/state.rs`,
  `crates/app/src/shell.rs` (ChatView construction), `crates/app/src/main.rs`
  (`Projects` global)

**Interfaces:**
- Produces:
  - `pub struct ChatCore` owns what belongs to the agent rather than the
    view, moved out of `ChatState`:
    - `chat_id, provider, provider_pinned, transcript, session, log,
      log_path, log_error, project, cwd, session_mode, turn_started,
      last_turn, queued, report_due, inject_noticed`
    - plus `origin: Option<String>`
    - and methods currently on `ChatState` that only touch these:
      `live, stop_session, on_events (log + transcript part), log_event`
  - `ChatState` keeps:
    - `chat_id`
    - `comments, attachments, canvas_updates, draft, composer, expanded,
      open_runs, picks`
    - `has_unsent`, `uninject`, `before_apply`
  - `pub struct ProjectModel { root: PathBuf, chats: HashMap<String, ChatCore>, extra_dirs: Vec<PathBuf> }`
    is a GPUI entity, `impl EventEmitter<ProjectEvent>`.
    - `ProjectEvent::Chat { chat_id: String, events: Vec<ChatEvent> }`
      is emitted after they're applied to the core.
    - `ProjectEvent::ChatsChanged`
    - `ProjectEvent::Status { chat_id }`
    - `ProjectEvent::Notify { kind, chat_id, title, message }` replaces the
      direct `post_notification` call. The desktop's notification code
      subscribes to it, and link's `notify` topic does too.
  - `ProjectModel` methods:
    - `new_chat(&mut self, provider, origin: Option<String>, cx) -> String`
    - `open_chat(&mut self, path: &Path, cx) -> Task<Result<String>>`: loads
      the log if not already held.
    - `core(&self, id) -> Option<&ChatCore>`
    - `send(&mut self, id, text, window_id: Option<WindowId>, cx) -> Result<(), String>`:
      `ensure_session` then send. This is where `ensure_session`,
      `ensure_log`, `inject`, `queue`, `interrupt`, `respond`, `answer`,
      `set_approvals` and `retry` move to. `bridge_args` takes
      `Option<WindowId>`; with no window, the MCP bridge URL uses the
      project's most recent window, or no bridge tools if there is none.
    - `release(&mut self, id)`: the view is done with the chat. It is
      dropped when `!live()` and no view holds it. Views hold a
      `ChatLease` (an RAII count) obtained from `lease(id)`.
    - `#[cfg(test)] fn start_with(&mut self, id, session: Box<dyn Session>, rx: Receiver<ChatEvent>, cx)`
  - `pub struct Projects(HashMap<PathBuf, Entity<ProjectModel>>)` is a GPUI
    Global. `Projects::get_or_create(root: &Path, cx) -> Entity<ProjectModel>`
    canonicalises the path. `Projects::list(cx) -> Vec<Entity<ProjectModel>>`.
  - `ChatView` holds `project: Entity<ProjectModel>` and subscribes to
    `ProjectEvent`. `parked` keeps only `ChatState`; parked sessions are now
    kept alive by the `ProjectModel`. `route_events` becomes the subscriber
    handling `ProjectEvent::Chat`.

- [ ] **Step 1: Inventory.** List every read and write of the fields that
  move. Run
  `rg -n 'self\.chat\.(session|transcript|log|queued|turn_started|last_turn|session_mode|cwd|project|report_due|inject_noticed|provider)' crates/app/src`
  and `rg -n 'parked' crates/app/src`. Save the list into the commit
  message of step 4 under "Moved".
- [ ] **Step 2: Write the failing tests** in `project_model.rs` with
  `gpui::TestAppContext` and a `ScriptedSession` (a `Session` impl recording
  `send`/`interrupt`/`respond` calls):
  - `events_apply_and_emit_without_a_view`: `start_with`, push
    `TextDelta`+`TurnDone`. The transcript has the text, and a subscriber got
    `ProjectEvent::Chat` with both events.
  - `released_chat_is_dropped_only_when_idle`: a released chat that is still
    working stays; after `TurnDone` it's gone.
  - `send_restarts_stopped_session`: after `stop_session`, `send` calls
    `ensure_session` again. Use a test hook
    `#[cfg(test)] start_override: Option<Box<dyn Fn() -> (Box<dyn Session>, Receiver<ChatEvent>)>>`.
  - `two_views_see_same_chat`: two leases and one event, and both
    subscribers are notified.
  - `notify_event_on_approval`: an `Approval` event emits
    `ProjectEvent::Notify{kind: approval}`.
- [ ] **Step 3: Run** `cargo test -p sai-app project_model`. Expected: FAIL.
- [ ] **Step 4: Commit A (pure extraction).** Introduce `ChatCore` inside
  `ChatState` as `pub(super) core: ChatCore` and rewrite field accesses. No
  behaviour change. `cargo test -p sai-app` passes. Commit
  `app: split ChatCore out of ChatState`.
- [ ] **Step 5: Commit B.** Move cores into `ProjectModel` and wire
  `ChatView` and the desktop notifications to `ProjectEvent`.
- [ ] **Step 6: Run** `cargo test -p sai-app` (all of it), then a headless
  smoke:
  - `scripts/headless.sh` with a real Claude chat: send "say hi" and see the
    reply.
  - Switch chats mid-turn. The parked chat keeps streaming, and its sidebar
    status dot updates.
  - Close the window mid-turn on a second window of the same project. The
    chat continues in the first.
  - Capture screenshots as evidence.
- [ ] **Step 7: Commit** `app: chat sessions live in ProjectModel, not the window`.

### Task 9: `link_host`: chat, workspace and notify over link

**Files:**
- Create: `crates/app/src/link_host.rs`
- Modify: `crates/app/src/main.rs` (start when `link.enabled`),
  `crates/settings` (add `link.enabled: bool` default `false`,
  `link.name: String` default = hostname),
  `crates/app/src/shell/sidebar.rs` (chat rows with `origin` show
  `from <origin>` as a faint suffix)

**Interfaces:**
- Consumes:
  - `sai_link::{Host, LinkServer, Peer, EventSink, proto}`
  - `Projects`, `ProjectModel`, `ProjectEvent` (Task 8)
- Produces:
  - `pub struct LinkHandle(Option<LinkServer>)` is a Global.
  - `link_host::start(cx: &mut App)` and `link_host::stop(cx)`
  - `link_host::begin_pairing(cx, on_offer, on_result)`
  - `link_host::revoke(cx, public)`
  - `link_host::peers(cx) -> Vec<(Peer, Path)>`
  - `LinkHostEvent::{PeersChanged, PairingPrompt(PairingRequest, oneshot reply)}`
    are delivered to the UI through a `gpui::Global` emitter entity
    `LinkUi`.
  - `Host::request` and `Host::subscribe` run on link threads. They send
    `LinkCall { op, args, peer, reply: oneshot }` over an `async_channel` to
    a UI-thread loop spawned in `start`. The loop dispatches against
    `Projects`.
  - Subscriptions:
    - `chat/<id>`: a `cx.subscribe` on the chat's `ProjectModel`, filtered to
      that chat, forwarding `{events, queued}`. The snapshot is
      `{header, items: last 200 items, first_index, working, queued}`.
    - `chat.page` returns earlier items.
    - `workspaces` and `project/<root>` are snapshots of
      `[{root, name, chats:[{id,title,status,modified,origin}]}]`,
      re-sent on `ChatsChanged`/`Status`.
    - `notify` forwards `ProjectEvent::Notify` from every model.
  - `chat.new` records `origin = peer.name`.
  - `project.open` on a root with no model calls `Projects::get_or_create`.
    No window opens.

- [ ] **Step 1: Write the failing tests** in `link_host.rs` with
  `TestAppContext`. Run a `LinkServer` on a temp dir and LAN loopback (no
  relay), pre-pair a client identity directly via `PairingStore::add`, and
  drive it with `LinkClient`:
  - `lists_projects_and_chats`
  - `chat_new_from_link_has_origin_and_no_window`
  - `chat_events_stream_to_subscriber`: via `ProjectModel::start_with`.
  - `chat_snapshot_pages_from_end`: 500 items; the snapshot has 200 and
    `first_index == 300`; `chat.page{before:300,limit:200}` returns 100–299.
  - `respond_reaches_session`: the ScriptedSession records
    `respond(id, true)`.
  - `notify_topic_gets_approval`
  - `unknown_op_is_error_not_crash`
- [ ] **Step 2: Run** `cargo test -p sai-app link_host`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test -p sai-app`. Expected: PASS.
- [ ] **Step 5: Commit** `app: serve chats, projects and notifications over link`.

### Task 10: Settings › Devices, pairing UI, status chip, end-to-end smoke

**Files:**
- Create: `crates/app/src/settings_pane/devices.rs`
- Modify: `crates/app/src/settings_pane.rs` (a page after Account, the same
  way Account is a page past `SECTIONS`), `crates/app/src/shell/status_bar.rs`,
  `crates/app/Cargo.toml` (`qrcode`)

**UI (sai-rs look: hairlines, uppercase mono labels, amber accent, no
animation):**
- Page heading `DEVICES`.
- A switch **Allow paired devices to connect** bound to `link.enabled`.
- A field **This computer's name** bound to `link.name`.
- A list of pairings, each row showing:
  - the name
  - the kind as a mono tag `PHONE`/`TABLET`/`DESKTOP`
  - added and last seen ("connected now · LAN" for live peers)
  - **Revoke**, which asks to confirm: "Revoke <name>? It will be
    disconnected and must be paired again."
- **Pair a device** opens a panel with:
  - the QR, drawn as a grid of square divs on `theme.fg`/`theme.bg` with a
    quiet zone and a 4 px module minimum
  - the code in large mono digits grouped `482 913 557`
  - a countdown from 10:00
  - **Cancel**
- When a device connects, the panel shows: "**<name>** wants to pair. Check
  that your device shows **K7Q2MX**." with **Allow** and **Deny**.
- Results:
  - Success: "Paired with <name>."
  - Wrong code or failure: "That code didn't work. Start again to get a new
    one."
- The first successful pairing sets `link.enabled = true`.
- Status bar chip: hidden with no live peers; otherwise `⇄ 2` in mono, with
  a tooltip listing names and paths. Clicking it opens Settings › Devices.

- [ ] **Step 1: Write the failing tests** (GPUI `TestAppContext`):
  - `devices::tests::pairing_flow_allow_stores_pairing`: drive
    `sai_link::pair_with_code` against the app's server over LAN loopback. The UI
    receives `PairingPrompt`, the test clicks Allow, and the pairing list has
    1 row with `link.enabled == true`.
  - `devices::tests::deny_shows_nothing_stored`
  - `devices::tests::revoke_removes_row_and_disconnects`
  - `status_bar::tests::chip_hidden_without_peers`
- [ ] **Step 2: Run** `cargo test -p sai-app devices status_bar`. Expected:
  FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test -p sai-app`. Expected: PASS.
- [ ] **Step 5: End-to-end smoke** on hidden Xvfb (`scripts/headless.sh`),
  with `scripts/link-e2e.sh`'s wrangler dev as the relay
  (`SAI_LINK_RELAY=ws://127.0.0.1:8799`) and LAN disabled with
  `SAI_LINK_NO_LAN=1` to force the relay path:
  - In sai-rs, open Settings › Devices › Pair a device, and screenshot it.
  - Run `cargo run -p sai-link --example linkctl -- pair <code>`; both show
    the same SAS. Click Allow.
  - `linkctl projects` lists the open project.
  - `linkctl new-chat <project> claude`, then `linkctl send <id> "say hi"`.
    `linkctl watch chat/<id>` streams the reply, and the desktop sidebar
    shows the chat with `from linkctl`.
  - Close every sai-rs window except a hidden one, and repeat the send.
  - Revoke in the UI; `linkctl list` then fails with "not paired".
  - Repeat the pairing over LAN (unset `SAI_LINK_NO_LAN`) to check mDNS.
  - Keep the screenshots as evidence.
- [ ] **Step 6: Commit** `app: Settings › Devices with pairing, revoke and status chip`.
- [ ] **Step 7: Trim** the build output:
  `nice -n 19 python3 -I ~/.claude/scripts/cargo-trim.py .`
