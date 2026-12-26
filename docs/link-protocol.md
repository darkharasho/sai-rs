# sai link protocol, version 1

This document is normative. The desktop (`crates/link`, Rust) and the phone
app (Dart) both implement it. Examples live in `crates/link/fixtures/v1/*.json`;
both implementations decode every fixture and must re-encode it to an equal
JSON value. Words in capitals (MUST, MAY) are meant literally.

Contents: roles, transports, connection start, pairing, reconnecting,
secure channel and chunking, application messages, versioning, ops, topics,
data shapes, errors.

## 1. Roles and identity

- The **desktop** (host) runs the sai-rs app and serves chats. The **device**
  (client) is the phone or another desktop that drives it.
- Every install has one long-term X25519 key pair (the *static key*).
- **Desktop id**: the first 26 characters of the lowercase, unpadded RFC 4648
  base32 of `BLAKE2s-256(desktop public key)`. It names the desktop on the LAN
  and at the relay.
- A device is trusted only after pairing. The desktop keeps each paired
  device's public key; the device keeps the desktop's.
- Link is off on the desktop until the first pairing completes.

## 2. Transports

Both carry the same frames. A *frame* is one WebSocket **binary** message.
Text frames are not used between the endpoints; a receiver MUST close on
one. The only exception is relay control: on a relay socket the relay may
send, and an endpoint may answer, a text frame holding a JSON object whose
`t` starts with `relay.` (for example a client-arrival notice to the host).
Endpoints MUST ignore relay control frames they don't know, and these frames
never pass through the secure channel or reach the application.

**LAN.** The desktop listens on a TCP port and serves a WebSocket there. It
advertises over mDNS as service `_sai-link._tcp.local.` with TXT record
`id=<desktop id>`. The device resolves the id to an address and port, or uses
the last known one.

**Relay.** `wss://sai-assist-relay.project96.workers.dev` (a desktop may use
another via the `SAI_LINK_RELAY` environment variable; a QR can carry a
relay URL too). The relay forwards frames and authenticates nothing itself:
the Noise handshake does. It never logs frame contents.

| Path | Who | Purpose |
|---|---|---|
| `/v1/link/host/<desktop id>` | desktop | held open while link is enabled |
| `/v1/link/client/<desktop id>` | device | connect to that desktop |
| `/v1/link/pair/host` | desktop | open a code-pairing room |
| `/v1/link/pair/<9 digits>` | device | join the room for the typed code |

Relay limits: a host takes at most 8 clients, and connects are limited to
30 per minute per IP. Any multiplexing the relay does is its own business:
from an endpoint's point of view each connection is a plain ordered frame
stream, identical to the LAN.

**Relay host proof.** The relay would otherwise let anyone who knows a
desktop id (it is public) bump the real host, so a host must prove it owns the
key. On upgrade of `/v1/link/host/<id>` the relay sends the text frame
`{"t":"relay.challenge","eph":"<base64url unpadded X25519 ephemeral public key>"}`.
The desktop replies `{"t":"relay.prove","pk":"<base64url unpadded 32-byte
static public key>","mac":"<base64url unpadded HMAC-SHA256>"}` where the HMAC
key is `X25519(static private, eph public)` and the message is the UTF-8 bytes
`sai-link relay host v1` followed by the eph public bytes. The relay checks
that `DesktopId(pk)` equals the path id and verifies the MAC. Until then the
socket is not the host (the live host is untouched, clients get 404). Only a
proven host replaces the previous one.

Relay close codes: 4000 `replaced` (host superseded), 4001 `kicked`, 4003
`unproven` (no valid proof within 10 s), 1001 host gone or replaced (sent to
clients), 1003 text frame from a client. Host connects and client connects
share the 30/min/IP limit. A desktop closed with 4000 or 4003 reconnects
only after its longest backoff (60 s): another host holding the desktop's key
took over, or the proof can't succeed, so retrying fast can't help.

**Keepalive.** Each endpoint sends a WebSocket ping on a socket that has
been idle for 30 seconds, and answers pings with pongs (both are WebSocket
control frames, not link frames). An endpoint that receives nothing at all
on a socket (no frame, ping or pong) for 75 seconds (2.5 × 30) MUST treat
the peer as gone and close it: the desktop then reconnects its relay host
socket, a device reconnects and resumes (section 9).

A device SHOULD try the LAN and the relay at the same time and keep whichever
connects first. If the LAN path drops it falls back to the relay and resumes
its subscriptions (section 9).

## 3. Connection start

The **first frame** of every connection starts with a 1-byte mode:

| Mode | Meaning | Rest of the first frame |
|---|---|---|
| `0x01` | IK connect (paired device) | the first IK handshake message |
| `0x02` | QR pairing | nothing: the frame is the mode byte alone |
| `0x03` | code pairing | the device's SPAKE2 message |

The device sends it. An unknown mode byte closes the connection, and so
does a mode-`0x02` frame with anything after the mode byte.

**No secret on the wire.** No secret material (the QR secret, the typed
code, a psk, or anything derived from them) ever appears on the wire
outside a Noise payload. A pairing secret is only ever proven by completing
a Noise handshake keyed with it. (SPAKE2 messages reveal nothing about the
code by design.)

**Refusal frame.** When the desktop won't serve an IK connection (section
5) it sends one plaintext frame of exactly two bytes, `0xFF` and a reason,
before closing:

| Reason | Meaning |
|---|---|
| `1` | not paired: the device's key is unknown or was revoked |
| `2` | busy: every live slot is taken, or the connection was dropped to make room |
| `3` | shutting down: link is stopping on the desktop |

It is sent instead of IK message 2, or instead of the desktop's `hello`
(whichever the device is waiting for), and never once the connection is
live. No other frame is two bytes long (Noise messages and ciphertexts are
longer), so a device checks every frame it receives before decrypting:
a two-byte frame starting with `0xFF` is a refusal. The frame is
unauthenticated, so it only informs the UI: a device MUST NOT forget the
pairing because of it. An unknown reason reads as a generic refusal. A
bare close without a refusal frame is a dropped connection, not a refusal.

After the mode frame, every handshake message is its own frame. Handshake
messages are at most 65535 bytes, not counting the mode byte (so the IK
message 1 frame is at most 65536 bytes). A step that gets no frame within 60 seconds
fails and closes the connection.

Until a connection has authenticated (IK message 1 carried a paired key, or
the pairing handshake's message 3 decrypted, proving the psk) it is
*pre-auth*: the whole of that, from the connection's start, must finish
within 10 seconds, and the desktop holds at most 8 pre-auth connections,
dropping the oldest to make room for a new one. Authenticated connections
have their own cap of 8. So unauthenticated peers can't lock paired devices
out.

## 4. Pairing

Pairing makes both sides trust each other's static keys. The desktop shows a
QR code and a 9-digit code, shown grouped (`482 913 557`) and valid for
10 minutes. The desktop owner and the device user must both confirm.

### 4.1 Pre-shared key (psk)

- **QR pairing.** The QR text is a URI:

  ```
  sai-link:1?id=<desktop id>&pk=<public key>&s=<secret>&r=<relay url>[&l=<host:port>]
  ```

  - `id`: the desktop id (section 1).
  - `pk`: the desktop's raw 32-byte X25519 public key, base64url without
    padding.
  - `s`: a 32-byte random one-time secret, base64url without padding.
  - `r`: the relay URL, percent-encoded.
  - `l` (optional): a LAN address hint, `host:port`.

  The device checks that `id` is the hash of `pk`, then `psk =
  BLAKE2s-256(secret)` over the 32 raw secret bytes. It opens with the
  mode frame `0x02` (the mode byte alone, section 3) and runs XXpsk3 with
  that psk; the secret itself is never sent. A device that scanned a
  different QR fails at message 3 (its psk is wrong). A QR is single-use.
- **Code pairing.** The typed code is too weak to be a key, so both sides
  first run SPAKE2:
  - Group Ed25519; the `spake2` crate's `Ed25519Group` (Dart port must match).
  - Password: the code's 9 ASCII digits, as bytes, without spaces.
  - Identity: the bytes `sai-link pair v1` for both sides (`id_a` = `id_b`).
  - Desktop is **side A** (`start_a`), the device is **side B** (`start_b`).
  - One message each way: the device's SPAKE2 message is the rest of the
    mode-`0x03` first frame; the desktop answers with its own as one frame.
  - `psk = BLAKE2s-256(spake key)`.

  A wrong code gives an unrelated psk, so the next step fails.

  The code normally comes from the relay's pairing room (section 2). A
  desktop without a relay, or whose relay won't open a room, makes the code
  itself. While a pairing is open the desktop also accepts a mode-`0x03`
  connection for the code on its LAN listener. Mode `0x03` is accepted only
  there and in the relay's pairing room, never on the relay host route
  (`/v1/link/client/<id>`): the desktop closes it. A wrong code typed
  against the relay names a room that doesn't exist (404) and spends
  nothing. A room is single use: the first join takes it, and only a join
  that finds the room in the wrong state (its desktop socket gone) ends it
  unused. Either way the QR and the LAN still work.
- **One winner.** The QR and the typed code of one pairing race. Attempts may
  run at the same time; the first device to *authenticate* (its XXpsk3
  message 3 decrypts, so it knows the psk) claims the pairing, and every
  other attempt, then or later, with the code or the QR is closed. Only
  real guesses at the typed code count against a budget of 3 per pairing:
  an attempt that completes the SPAKE2 exchange and whose message 3 then
  doesn't decrypt (a wrong psk). The third ends the pairing. An attempt
  that stalls, disconnects, or sends malformed SPAKE2 or Noise data before
  message 3 is just closed (at the latest by the pre-auth deadline, section
  3) and costs nothing. So is a QR attempt with a wrong psk (it fails at
  message 3): the 256-bit secret can't be guessed, so it never spends the
  budget.
- **Typed codes.** A device MAY strip anything but digits from what the user
  typed, and MUST refuse anything that isn't then exactly 9 digits without
  connecting.

### 4.2 Noise XXpsk3

Pattern `Noise_XXpsk3_25519_ChaChaPoly_BLAKE2s`, with the psk in slot 3. The
**device is the initiator** and the **desktop the responder**. Empty prologue.
Three frames:

1. device to desktop: `e` (its own frame; the mode `0x02`/`0x03` frame of
   section 3 came first)
2. desktop to device: `e, ee, s, es`
3. device to desktop: `s, se, psk`

All payloads are empty. Each side then has the other's static key.

### 4.3 Short authentication string (SAS)

`SAS` is derived from the Noise **handshake hash** `h` (the final hash after
message 3, 32 bytes): take the first 4 bytes of `h` as a big-endian `u32`,
shift right by 2 (keeping 30 bits), and write them as 6 groups of 5 bits,
most significant first, each mapped through the Crockford base32 alphabet
`0123456789ABCDEFGHJKMNPQRSTVWXYZ`.

### 4.4 Confirmation sequence

After the XXpsk3 handshake finishes, over the new secure channel:

1. The **device sends `hello`** first, with the optional field `kind`
   (`phone`, `tablet` or `desktop`) set. The desktop shows the device's
   `name`, `kind` and the SAS to its owner; the device shows the SAS too.
   If the versions are incompatible (section 8) the desktop refuses here,
   before asking its owner or storing anything: it sends its own `hello`
   (so the device can tell which side is too old) and closes. A device
   therefore MUST run `negotiate` on the desktop's `hello` before treating
   it as success (step 4).
2. The device user taps **Matches**: the device sends `{"t":"pair_confirm"}`.
   The desktop owner clicks **Allow** on the desktop.
3. Only when the desktop has **both** `pair_confirm` and the owner's Allow
   does it store the pairing (device name, kind, public key, dates). Then it
   sends its own `hello`.
4. The device treats **receiving the desktop's `hello`** (with a version it
   can use) as success: it stores the desktop's public key and id. That
   `hello` also proves the psk was right, since an initiator can't tell
   before then.

Failure: if the owner clicks Deny, the device user cancels (the device just
closes), the code or QR was wrong, or 120 seconds pass without both
confirmations, the desktop closes the connection and sends no `hello`. The
device then reports failure. Messages other than `hello` and `pair_confirm`
during pairing are a protocol error and close the connection. A device MUST
NOT send `pair_confirm` before the user taps Matches. After success the
connection carries ordinary requests (section 7) as for any connection, with
the `hello` exchange already done.

## 5. Reconnecting (IK)

Pattern `Noise_IK_25519_ChaChaPoly_BLAKE2s`. The **device is the initiator**
and knows the desktop's static key; the desktop learns the device's key from
message 1 and checks it against its paired devices.

1. device to desktop: mode byte `0x01` followed by `e, es, s, ss`
2. desktop to device: `e, ee, se`

An unknown device key is refused: instead of message 2 the desktop sends
the refusal frame with reason `1` (section 3) and closes. A desktop at its
session cap answers message 1, then sends the refusal frame with reason `2`
instead of its `hello`; one stopping link sends reason `3`. A device that is
refused with reason `1` three times in a row SHOULD stop retrying and tell
the user it is no longer paired (with a way to try again: the frame is
unauthenticated). Other reasons, and connections that just close, never
count toward that. Revoking a device on the desktop closes its live
connections at once and later connects are refused with reason `1`. A responder's handshake success does not prove the peer
is live (message 1 can be replayed); treat the connection as established only
after the first application frame.

Then, over the new channel:

1. The **device sends `hello`** first (`kind` omitted).
2. The desktop replies with its `hello`, then both sides compute the
   version (section 8). Requests and subscriptions may follow.

Nothing but `hello` is sent before both `hello`s are through.

## 6. Secure channel and chunking

After either handshake both sides switch to Noise transport mode. Every
later frame is one Noise transport message (at most 65535 bytes including the
16-byte tag) carrying:

```
plaintext = header (1 byte) || payload (0..=65518 bytes)
```

`header` is `0x01` when more pieces of this message follow and `0x00` for the
last piece. Any other header is a protocol error and closes the connection.
A message of up to 65518 bytes is one piece. Larger messages are split into
pieces of up to 65518 bytes, sent in order. The receiver concatenates
payloads until a `0x00` piece. A reassembled message larger than 64 MiB
(67108864 bytes) is an error; a sender MUST NOT send one. A failed send kills
the channel: the sender closes the connection rather than skip a piece.

The reassembled message is **one UTF-8 JSON object**: an application message.

## 7. Application messages

Every message is a JSON object with a string field `t` naming its type. Field
names are exact. Unknown fields MUST be ignored. A message with an unknown `t`
MUST be ignored (not an error). Fields marked optional may be absent or
`null`.

### `hello`

```json
{"t":"hello","version":1,"min_version":0,"name":"workstation","os":"linux","app_version":"0.9.0","features":["chat","workspaces","notify"]}
```

- `version`: the newest protocol version this side speaks.
- `min_version`: the oldest it still serves.
- `name`: display name of this install. `os`: `linux`, `macos`, `windows`,
  `ios`, `android`. `app_version`: the app's own version.
- `kind` (optional): `phone`, `tablet` or `desktop`. Sent by a device that is
  pairing; unknown values are shown as is. Desktops omit it.
- `features` (absent means none): strings; this version defines `chat`,
  `workspaces`, `notify`, `files`, `buffer`, `canvas`, `chat_unqueue`,
  `attachments`, `term`, `buffer_edit`, `git`, `search`,
  `buffer_revert`, `push`, `agents`, `agent_clone`, `agent_bundle` and `peer_update`. A side hides what the other doesn't list and ignores
  unknown names. `files`, `buffer`, `canvas`, `chat_unqueue`,
  `attachments`, `term`, `buffer_edit`, `git`, `search`,
  `buffer_revert`, `push`, `agents`, `agent_clone`, `agent_bundle` and `peer_update` were added later
  (phase 2a and after) without a version bump: a desktop without them
  answers their ops and topics with `unknown op` and `unknown topic`.
  `chat_unqueue` means the desktop serves `chat.unqueue` (it comes with
  `chat`); `attachments` that it serves `chat.upload` and
  `chat.attachment`; `term` that it serves the `term.*` ops and
  `term/<id>` topics; `buffer_edit` that it serves `buffer.edit` and
  `buffer.save` (it comes with `buffer`); `git` that it serves the
  `git.*` ops and `git/<root>` topics; `search` that it serves
  `search/<root>` topics; `buffer_revert` that it serves `buffer.revert`
  (it comes with `buffer_edit`); `push` that it serves the `push.*` ops
  and sends notifications through the relay; `agents` that it serves
  `peer.info` and the `agent.*` ops; `agent_clone` that `agent.start`
  clones a project it lacks (`clone_url`) and answers before the chat
  starts; `agent_bundle` that `agent.start` takes a `base` and the desktop
  serves `agent.bundle`; `peer_update` that it serves `peer.update`. Devices
  send no features.

Each side sends exactly one `hello`: the device first, then the desktop
(sections 4.4 and 5).

### `pair_confirm`

```json
{"t":"pair_confirm"}
```

Sent once by the device during pairing, after the user taps **Matches**
(section 4.4). Ignored at any other time.

### `req` and `res`

```json
{"t":"req","id":7,"op":"chat.send","args":{"chat_id":"c1","text":"run the tests"}}
{"t":"res","id":7,"ok":true,"data":{"queued":false}}
{"t":"res","id":8,"ok":false,"error":"unknown chat"}
```

- `id`: unsigned integer chosen by the requester, unique among its requests
  still unanswered. `op`: string. `args`: any JSON; absent means `null`.
- The reply carries the same `id`. On success `ok` is `true` and `data` is
  any JSON (absent when there is nothing to return). On failure `ok` is
  `false` and `error` is a human-readable string.
- Replies may arrive in any order. Requests for an unknown `op` are answered
  with `ok:false`, never ignored and never a crash.
- The device sends requests. The desktop does not send requests in version 1.

### `sub`, `ev`, `unsub`

```json
{"t":"sub","id":3,"topic":"chat/c1","since":41,"args":null}
{"t":"ev","sub":3,"seq":42,"snapshot":false,"data":{...}}
{"t":"unsub","sub":3}
```

- `sub` subscribes to `topic`. `id` is chosen by the subscriber and is
  the subscription id for `ev.sub` and `unsub.sub`. `since` (optional) is the
  last `seq` the subscriber has seen on this topic; `args` is topic-specific.
- If the topic can't be served, the desktop replies with a `res` carrying the
  same `id` and `ok:false`; there is no `res` on success.
- A device has at most one subscription per topic. A new `sub` to a topic it
  is already subscribed to replaces the old one: the old subscription's `id`
  gets a `res` with `ok:false` (error `replaced by a newer subscription to
  this topic`) and no more events. A device that sees a `res ok:false` for a
  subscription treats it as ended.
- `ev` carries `data` (any JSON, shape per topic). `seq` is an unsigned
  integer that grows by at least 1 per event on a topic for that device and
  survives reconnects while link is serving on the desktop (turning link off
  or quitting the app starts over). `snapshot` is `true` when
  `data` is the topic's full state, which replaces whatever the subscriber
  has; it is `false` (or absent) for an incremental event.
- `unsub` ends a subscription. Events for an ended or unknown `sub` are
  ignored.

## 8. Versioning

`version` is an integer; this document is version 1. A desktop serves its own
`version` and `version - 1` (its `min_version` is `version - 1`, or 0). Both
sides send `hello`, then compute the version in use:

```
negotiate(desktop=(v_d, min_d), device=(v_a, min_a)):
    if v_d < min_a: error "desktop too old"
    if v_a < min_d: error "app too old"
    else: min(v_d, v_a)
```

On failure the desktop still sends its `hello` (so the device can tell which
side is too old), answers every later request with `ok:false` and an error
that tells the user to update the named app (the text contains `update`),
then closes. A device that finds the mismatch itself SHOULD show the same
advice and close. Additive changes (new fields, ops, topics, event kinds, features)
do not change the version; receivers ignore what they don't know.

## 9. Resume

The desktop keeps, per (device key, topic), the last 2048 events with their
`seq`, and at most 8 MiB of them (as JSON): past either limit the oldest
go. Once a subscription ends (`unsub`, or a failed `sub`) its buffer is
dropped. A reconnecting device re-sends every `sub` with `since` set to the last
`seq` it received on that topic. If the desktop still holds every event after
`since`, it replays them in order with `snapshot:false`. Otherwise it sends a
fresh snapshot (`snapshot:true`). A device MUST apply a snapshot by replacing
its state (for `term/<id>`, its screen; scrollback it already has may
stay), and MUST NOT assume events arrive twice or never; ignore any `ev`
whose `seq` is not greater than the last one applied for that subscription,
except a snapshot.

## 10. Ops

All ops need the `hello` exchange to be complete. Ids are strings. Paths are
absolute desktop paths. `args` is a JSON object.

| Op | Args | `data` on success |
|---|---|---|
| `workspaces.list` | none | `[Workspace]` |
| `project.open` | `{path}` | `Workspace` of that project |
| `chat.new` | `{project, provider, approval_mode?}` | `{chat_id}` |
| `chat.send` | `{chat_id, text}` | `{queued: bool}` |
| `chat.queue` | `{chat_id, text}` | `{}` |
| `chat.unqueue` | `{chat_id, index, text}` | `{}` |
| `chat.inject` | `{chat_id, text}` | `{}` |
| `chat.interrupt` | `{chat_id}` | `{}` |
| `chat.respond` | `{chat_id, approval_id, allow}` | `{}` |
| `chat.answer` | `{chat_id, question_id, answers, reply?}` | `{}` |
| `chat.set_mode` | `{chat_id, mode}` | `{}` |
| `chat.page` | `{chat_id, before, limit}` | `{items, first_index}` |
| `fs.list` | `{root, path}` | `{entries: [Entry]}` |
| `buffer.spans` | `{root, path, from, to}` | `{version, lines}` |
| `buffer.edit` | `{root, path, base_version, edits, edit_id?}` | `{version}` |
| `buffer.save` | `{root, path, version, force?}` | `{saved: true, version}` or `{saved: false, conflict: "disk"}` |
| `buffer.revert` | `{root, path, version}` | `{version}` |
| `canvas.list` | `{root}` | `{canvases: [{name, modified}]}` |
| `canvas.toggle` | `{root, name, line, checked, text?}` | `{}` |
| `chat.upload` | `{name, kind, data}` | `{path, kind, name}` |
| `chat.attachment` | `{path}` | `{name, kind, data}` |
| `term.list` | `{root}` | `[{id, title, owner}]` |
| `term.create` | `{root, cwd?, cols, rows}` | `{id}` |
| `term.input` | `{id, data}` | `{}` |
| `term.resize` | `{id, cols, rows}` | `{}` |
| `term.close` | `{id}` | `{}` |
| `git.diff` | `{root, path, staged?}` | `{hunks, binary?, truncated?}` |
| `git.stage` | `{root, paths}` | `{}` |
| `git.unstage` | `{root, paths}` | `{}` |
| `git.commit` | `{root, message}` | `{output}` |
| `git.branches` | `{root}` | `{current, branches}` |
| `git.switch` | `{root, branch}` | `{}` |
| `git.pull` | `{root}` | `{output}` |
| `git.push` | `{root}` | `{output}` |

- `workspaces.list`: the projects the desktop has open or recent. See
  `Workspace` below. Needs feature `workspaces`.
- `project.open {path}`: makes the desktop load the project at `path` so it
  can serve chats there. It opens no window. The path must exist. Any folder
  may be opened: a paired device is fully trusted, so this is by design
  (and it is what puts a folder inside the path rule below).
- `chat.new {project, provider, approval_mode?}`: starts a chat. `project` is a
  project root path; `provider` is `claude`, `codex` or `antigravity`.
  `approval_mode` is `ask` (default), `auto-edits` or `bypass`; the
  default is `ask` whatever mode the desktop uses for its own chats. The
  chat's log header records `origin` = the device's name. Returns
  `{chat_id}`. Needs feature `chat`. Nothing is written until its first
  message: if that first `chat.send` fails (the agent can't start), the
  chat may be gone, and later ops on it answer `unknown chat`. A chat the
  device never sends to is dropped once the device disconnects.
- `chat.send`: sends a user message and starts a turn. If a turn is
  running the desktop MAY queue it; `queued` tells which. Background work
  alone (no turn running) does not make it queue. Canvas ticks waiting in
  the chat's project (see `canvas.toggle`) are added after the text, so
  the message the agent gets (and the `user` item) can be longer than the
  text sent; this also applies to `chat.queue`, and to `chat.inject` while
  a turn runs.
- `chat.queue`: adds the message to the chat's queue, sent when the turn
  ends. With no turn running it is sent at once, like `chat.send` (and it
  fails the same way if the agent can't start).
- `chat.unqueue`: takes queued message `index` (0 = oldest, as in the
  chat's `queued`) back out of the queue, unsent. `text` must be that
  message's text, so a queue that changed meanwhile doesn't lose the wrong
  one: if it isn't, nothing changes and the request fails with
  `not in the queue any more`. Subscribers get the new `queued`. Needs
  feature `chat_unqueue`; a desktop older than this op answers
  `unknown op: chat.unqueue`.
- `chat.inject`: adds the message to the running turn. With a provider
  that can't take messages mid-turn, the desktop queues it instead (sent
  when the turn ends) and still answers `{}`; the change shows in the
  chat's `queued`. With no turn running it fails.
- `chat.interrupt`: stops the current turn.
- `chat.respond`: answers a pending approval (`Item` kind `approval`) with
  `allow` true or false. `approval_id` is the item's `id`.
- `chat.answer`: answers a pending question (`Item` kind `question`).
  `answers` is an array of strings, one per question, in order; an empty
  string skips that question. `reply` (optional) is a typed reply used
  instead of options.
- `chat.set_mode`: `mode` is one of the `approval_mode` values.
- `chat.page`: earlier items for a chat. `before` is an item index and
  `limit` a count; it returns the up to `limit` items ending just before
  index `before` (indices `max(0, before - limit) .. before`), oldest first,
  and `first_index`, the index of the first item returned.

**Files, buffers and canvases.** In these ops `root` is a project root
path (absolute) and `path` a path inside it, relative to `root` (`""` or
absent for the root itself), with `/` between parts.

*Path rule:* the desktop joins `root` and `path`, resolves the result to its
canonical form (following `..` and symlinks) and serves it only if that lies
inside the root of a project the desktop has open (see `workspaces`;
`project.open` opens one). Anything else, including a symlink inside a
project that points outside every project, fails with the error text
`outside project`, whether or not it exists. A path inside a project that
doesn't exist fails with `no such file or folder: <path>`. The same rule
applies to the `buffer/` and `canvas/` topics, and is checked again each
time the desktop looks at a followed file (see `buffer/<root>/<path>`).

- `fs.list {root, path}`: the entries of a folder, as the desktop's file
  tree shows them: what `.gitignore` files (and the global and repo
  excludes) ignore is left out, and so are `.git`, `.hg`, `.svn` and
  `.DS_Store`. Sorted folders first, then by name, ignoring case. See
  `Entry` below. A symlink to a folder that resolves inside an open
  project has kind `dir` and sorts with the folders; listing it lists the
  folder it points to. Any other symlink (to a file, outside every
  project, or broken) has kind `symlink` and sorts with the files. A path
  that is not a folder fails
  with `not a folder: <path>`. Needs feature `files`.
- `buffer.spans {root, path, from, to}`: highlight spans for lines
  `from .. to` (0-based, `to` exclusive: `from` 0, `to` 3 is the first
  three lines) of the file's current text, which
  is the text `buffer/<root>/<path>` carries. `to - from` MUST be at most
  400 (more fails with an error), and `to` before `from` is an error. Lines
  past the end are left out, so `lines` may be shorter than `to - from`.
  Returns `{version, lines}`: `version` is the text version the spans are
  for (compare it with the buffer topic's; if it is not the one shown, ask
  again), and `lines[i]` is line `from + i`: an array of
  `[col_start, col_end, highlight]` spans, sorted and not overlapping.
  Columns are **char** (Unicode scalar) columns in the line, end exclusive;
  a line with nothing highlighted, or a file in a language the desktop
  doesn't know, has `[]`. `highlight` is one of `keyword`, `string`,
  `comment`, `function`, `type`, `constant`, `number`, `property`,
  `variable`, `operator`, `punctuation`, `attribute`, `tag`, `heading`,
  `emphasis`, `link`; unknown names MUST be shown as plain text. A
  `too_large` file fails with `too large: ...`. The desktop works spans out
  off its UI thread and keeps the parse of a file while it is subscribed to
  or was asked for spans in the last minute. Needs feature `buffer`.
- `buffer.edit {root, path, base_version, edits, edit_id?}`: edits the
  file. `edits` is `[{range: [start_byte, end_byte], text}]` exactly as in
  the buffer topic's events (applied in order, each against the text as
  the one before it left it), made against the text of version
  `base_version` (a version the device got from the topic or from an
  earlier `buffer.edit`). At most 1000 edits and 2 MiB of text per request.
  The desktop is the authority:
  - If the text changed since `base_version` (the desktop typing, an agent,
    another device), the edits are *rebased*: their ranges move past the
    edits made since. An edit made since that ends where a device edit
    starts counts as before it (two insertions at one place keep the one
    the desktop has first), one that starts where it ends as after it.
    The desktop's own typing counts as one edit per look at the editor
    (worked out by comparing texts, not keystroke by keystroke), covering
    everything typed since the last one: a device edit close to it can be
    refused where a finer record would let it through, and next to a run
    of equal characters the desktop's text may sit on either side of the
    device's.
  - If a device edit overlaps an edit made since, or `base_version` is too
    old for the desktop to rebase from (it remembers the last 256 versions
    of a followed file; a whole-text change from disk, or a fresh
    snapshot, can't be rebased past), nothing changes and the request
    fails with exactly `conflict`. The device drops its unacknowledged
    edits of that region and takes the text from the topic's next event
    or snapshot (re-subscribing without `since` gets a fresh one).
  - Ranges are checked after the rebase: outside the text, or not on a
    UTF-8 character boundary, fails with `bad range: ...`.
    `base_version` newer than the text fails with `unknown version: <n>`;
    a `too_large` file fails with `too large: ...`; a file the desktop
    shows read-only (not UTF-8, binary) fails with `read-only: ...`.

  Returns `{version}`: the version the text has with the edits applied.
  Every subscriber to `buffer/<root>/<path>`, the sender included, gets
  them as a normal event of that version, with the edits as applied
  (rebased) and `edit_id` if the device sent one (a string of at most 128
  bytes, the device's own tag: the event can arrive before or after the
  answer, so the device matches its own edits by `edit_id` or by
  version). An empty `edits` returns the current version and sends
  nothing.

  Where the edits go: if a desktop editor has the file open, into its
  buffer, live, unsaved, as one undo step of their own there (the
  desktop's undo takes a device's edit back only once everything typed
  after it is undone; the device keeps its own undo history). Otherwise
  into a buffer the desktop keeps for the file, unsaved (the file on disk
  doesn't change); a desktop editor opened on the file later shows that
  buffer, device edits and all. The desktop keeps it while the device is
  connected and for 10 minutes after it disconnects (the same time as
  section 9's resume), until the device saves it, or until a desktop
  editor takes it over. Unsaved device edits are never dropped: when no
  device holds the buffer any more (that time ran out, or link stopped),
  a buffer with unsaved edits stays on the desktop, which shows a
  notification ("Unsaved edits from <device> in <file>") that opens the
  file in an editor, and asks about it when quitting like an unsaved tab.
  It is still the file's text for every device (and a device that edits
  it again holds it again). A buffer with nothing unsaved is let go, and
  the text is the disk's again (subscribers get that as an event). While
  kept, the file is watched like an open editor's: changed on disk with
  no unsaved edits, the buffer reloads (an event); changed under unsaved
  edits, the next save reports the conflict. Needs feature `buffer_edit`.
- `buffer.save {root, path, version, force?}`: writes the file's text as
  the desktop has it now: `version` (or newer; a newer text includes the
  edits of `version`) to disk, with the desktop editor's guard: if the
  file changed on disk since the desktop last read or wrote it, nothing is
  written and it returns `{saved: false, conflict: "disk"}` (not an
  error). The device shows the conflict and can save again with
  `force: true`, which overwrites whatever is on disk now (the other
  change is lost), or re-subscribe for the text. On success it
  returns `{saved: true, version}`, `version` being the version saved:
  saving through an open desktop editor applies the editor's save
  settings (trimming trailing whitespace, adding a final newline), which
  reach subscribers as an event first. With no desktop editor open on
  the file and no kept buffer (nothing unsaved anywhere) it returns
  `{saved: true, version}` without writing. Other failures (no
  permission) are errors with the reason. Needs feature `buffer_edit`.
- `buffer.revert {root, path, version}`: throws away the file's unsaved
  edits and takes the text on disk (a device's Reload). `version` is the
  version the device shows; if the text has changed since (an edit
  arrived meanwhile), nothing changes and it fails with exactly
  `conflict`: the device looks again and decides. Otherwise, if a desktop
  editor has the file open, the disk's text replaces the editor's as one
  undo step there (its unsaved edits, the desktop's own included, come
  back with undo; the editor is clean afterwards); else the buffer the
  desktop keeps for devices' edits (see `buffer.edit`) reloads and is let
  go, since nothing is unsaved any more, and the text is the disk's. If
  that kept buffer holds unsaved edits another device made (edited since
  the last save or reload by a device other than the caller, connected or
  not), nothing changes and
  it fails with exactly `Another device has unsaved edits here`. With
  nothing unsaved anywhere the disk is read again. Subscribers get the
  new text as one edit replacing the whole text (it can't be rebased
  past). Returns `{version}`: the version of the new text (`version`
  itself if the text was the disk's already, and no event is sent). A
  `too_large` file fails with `too large: ...`; one that can't be read
  fails with the reason. Needs feature `buffer_revert`.
- `canvas.list {root}`: the canvases of the project at `root` (which MUST be
  a project root): the Markdown files in `<root>/.sai/canvas/`, regular
  files only (no symlinks), whose names are made of letters, digits, `-`
  and `_` (the names `canvas/...` and `canvas.toggle` accept). `name` is
  the file name without `.md`, `modified` seconds since the Unix epoch.
  Newest first, then by name. No canvases: an empty array. Needs feature
  `canvas`.
- `canvas.toggle {root, name, line, checked, text?}`: sets the task box on line
  `line` (0-based) of canvas `name` to ticked (`checked` true) or not, and
  writes the file. A task line is a list item (`-`, `*`, `+`, `1.` or
  `1)`, then whitespace) whose text starts with `[ ]`, `[x]`, `[X]` or `[!]`
  followed by whitespace or the end of the line; only the box's mark
  changes (`x` or a space). `[x]`, `[X]` and `[!]` count as ticked. A line
  that isn't a task, or doesn't exist, fails with
  `line <line> is not a task` and nothing is written. A box already in
  that state answers `{}` and changes nothing. The line is looked up in the
  file as it is when the request arrives. `text` (optional) guards against
  a canvas that changed since the device last saw it: it is the task's text
  as the device showed it (what follows the box, trimmed of surrounding
  whitespace). If line `line` isn't a task with that text any more (or
  isn't a task, or doesn't exist), the request fails with
  `the canvas changed` and nothing is written; the device SHOULD then show
  the latest `canvas/...` text and let the user tap again. Devices SHOULD
  send `text`; without it there is no guard. A desktop older than `text`
  ignores it. A change is handled like a
  tick on the desktop: the project keeps it, and the next message sent to
  any chat of that project (typed on the desktop, or `chat.send`,
  `chat.queue` or `chat.inject` from a device) carries it as a line
  `[Canvas update] <canvas title>: checked "<task>"` (or `unchecked`) after
  the text; ticking it back before then cancels it. No desktop window needs
  to be open. Subscribers of the canvas get an event.

**Attachments.** A message carries files and images as marker lines after
its text, exactly as the desktop's own composer writes them
(`compose` in `crates/chat/src/attachments.rs`): the text with trailing
whitespace removed, then (if the text isn't empty) a blank line, then one
line per attachment, `[Attached image: <path>]` or
`[Attached file: <path>]`, joined with `\n`. A message without attachments
is sent as typed. `<path>` is the absolute desktop path `chat.upload`
returned. The desktop reads these lines back out of `user` items (whole
lines with an absolute path, anywhere in the message: canvas updates come
after them) and sends images to providers that take them as image input.
`crates/chat/fixtures/attachments.json` holds compose and split cases
written by the desktop's code (its test fails while the file is stale;
`SAI_UPDATE_FIXTURES=1` rewrites it); a device's port checks itself
against them.

- `chat.upload {name, kind, data}`: saves a file for a message. `name` is
  the file's name on the device, `kind` is `image` or `file`, `data` the
  file's bytes in standard base64 (with padding). The desktop keeps it in
  its attachments folder under a safe form of `name` (the last part of any
  path, only ASCII letters, digits, `.`, `-` and `_`, a short unique suffix
  before the extension) and returns `{path, kind, name}`: the absolute
  path to put in the marker line, the kind to use there, and the file name
  it kept. An `image` is prepared as a pasted one is: one the providers
  take (PNG, JPEG, GIF, WebP) within 2000 px on its longest side and
  3 750 000 bytes is kept as sent; anything bigger is scaled down and any
  other image format converted (to PNG, or JPEG when PNG stays too big). An
  `image` the desktop can't read as an image (HEIC, which devices SHOULD
  convert to JPEG first) is kept as sent with `kind` `file`. Limits: an
  `image` up to 15 000 000 bytes, a `file` up to 25 000 000 bytes, before
  base64; more fails with an error text starting `too large`. Needs feature
  `attachments`. Devices SHOULD scale photos down themselves (2000 px,
  under 3 750 000 bytes) so uploads stay small; requests this big SHOULD
  use a long timeout (the desktop answers after the file is written).
- `chat.attachment {path}`: a file from the attachments folder, so a
  device can show the images of earlier messages. Returns `{name, kind,
  data}` (`kind` `image` for PNG, JPEG, GIF and WebP by extension, else
  `file`; `data` base64). `path` MUST be absolute and, resolved (symlinks
  followed), lie inside the attachments folder; anything else fails with
  `outside attachments`, whether or not it exists. A path inside it that
  doesn't exist fails with `no such attachment: <path>`; files over
  25 000 000 bytes with `too large: ...`. Needs feature `attachments`.

**Terminals.** A project's terminals are the desktop's terminal tabs for
it (`owner` `desktop`) and the terminals devices made (`owner` `device`).
Terminal ids are strings, unique across projects while the desktop app
runs. A device's terminal runs on the desktop with no tab showing it, in
the user's shell (on the host, for a sandboxed desktop). It stays until a
`term.close`, or until the device that made it has been disconnected for
10 minutes (as long as the desktop keeps a disconnected device's
subscriptions alive); its shell exiting by itself doesn't remove it. A
device sizes its own terminals. A desktop terminal keeps the desktop's
size (a device shows it at that size and scrolls or zooms); a device may
type into it but not resize or close it. All need feature `term`.

- `term.list {root}`: the terminals of the open project at `root` (the path
  rule above), oldest first. `title` is what its tab would show (the
  program's title, `Terminal` without one; ` (exited)` after the shell
  exited).
- `term.create {root, cwd?, cols, rows}`: starts a terminal of `cols`
  (2 to 400) by `rows` (2 to 200) cells in the project at `root`. `cwd`
  (optional) is a folder inside it, relative to `root` or absolute (the
  path rule applies); the default is `root`. Returns `{id}`; subscribe to
  `term/<id>` to see it.
- `term.input {id, data}`: types `data` into the terminal: its bytes in
  standard base64 (with padding), exactly as a terminal sends them (UTF-8
  text, `\r` for enter, escape sequences for keys), at most 1 MiB. The
  view goes back to the bottom, as typing on the desktop does.
- `term.resize {id, cols, rows}`: resizes a device's terminal (same limits
  as `term.create`). Subscribers get a fresh snapshot. A desktop terminal
  fails with an error text containing `desktop`.
- `term.close {id}`: ends a device's terminal and its shell. Subscribers
  get a last event `{"closed":true}`. A desktop terminal fails with an
  error text containing `desktop`.

Unknown terminals fail with `unknown terminal`.

**Git.** These act on the git repository that holds the open project at
`root` (the path rule above; `root` itself must be the project's root, so
another folder fails with `no such project: <root>` or `outside project`),
through the desktop's own `git` with the user's config, credentials and
hooks. Git never prompts: anything that would ask (a password, an SSH
passphrase or host key) fails instead. `path` and `paths` are relative to
`root`, with `/` between parts, and the path rule applies to the folder
each one is in (git acts on a symlink itself, so a link pointing outside
is fine; `..`, an absolute path or a path starting with `:` fails with
`outside project`); a path need not exist (a deleted file). Paths are
literal file names: `*`, `?`, `[` and `:(…)` have no pathspec meaning.
Ops that change the repository (all but `git.diff` and `git.branches`)
run one at a time per project: one sent while another runs there fails
at once with `git is busy` (the device may retry). Afterwards followers
of `git/<root>` get the new status (after the `res`). An op that runs
longer than 120 seconds (30 seconds for `git.diff` and `git.branches`)
is stopped, with everything it started (hooks, ssh; outside Flatpak),
and fails with `git didn't finish`. After a normal exit, helpers git
leaves running (its credential cache) stay. A failing git command fails
the op with git's own message cut to one line: its
`fatal: ` or `error: ` line without that prefix, else its first line (for
example `No configured push destination.`). All need feature `git`.

- `git.diff {root, path, staged?}`: the changes to one file: with
  `staged` `true`, the index against `HEAD`; else (the default) the
  working tree against the index, and an untracked file against nothing
  (all `added`). `hunks` is a list of `{header, lines}`: `header` is the
  `@@ -a,b +c,d @@ ...` line, and each line is `{kind, old, new, text}`,
  `kind` being `context`, `added` or `removed`, `old`/`new` its 1-based
  line number on each side (`null` on the side it isn't on), `text`
  without the leading marker or line ending. No changes is `hunks: []`. A
  binary file has `hunks: []` and `binary: true`. At most 5000 lines come
  back, each `text` at most 2000 chars; past either limit the rest is
  left out and `truncated` is `true`. `path` must be a file (`.` or a
  folder fails with `not a file: <path>`).
- `git.stage {root, paths}`: `git add` those paths (1 to 1000): new,
  changed and deleted files alike. A folder takes everything under it;
  `.` is the whole project.
- `git.unstage {root, paths}`: take those paths out of the index again,
  keeping the working tree (`git restore --staged`; before the first
  commit, `git rm --cached`).
- `git.commit {root, message}`: commit what is staged, with `message` (not
  blank, at most 65536 bytes) as is (git only trims leading and trailing blank lines and trailing
  spaces). `output` is
  the first line git printed (`[main 3f2a1c9] Fix the parser`), possibly
  empty. Nothing staged fails with git's message.
- `git.branches {root}`: the local branches, most recently committed
  first; `current` is the checked-out one, `null` on a detached `HEAD`.
- `git.switch {root, branch}`: check out local branch `branch` (`git
  switch --no-guess`: a name only a remote has fails; no tracking branch
  is made). Git refuses when local changes would be lost, and the op fails
  with its message. A name starting with `-` fails as a bad argument.
- `git.pull {root}`: `git pull --ff-only`. `git.push {root}`: `git push`;
  a branch with no upstream is pushed to `origin` and set to track it.
  `output` is the first line git printed on its standard output (push
  says `Pushed` when git printed nothing there); it may be empty.

**Push.** A phone gets notifications while it is away through the relay's
push routes (relay/README.md, "Push routes"). The phone registers with the
relay, asks it for one send secret per paired desktop, makes a fresh
AES-256 key for that desktop and hands both over with `push.enable`. The
desktop keeps them with the pairing, beside its identity key (owner-only
on Unix; on Windows the file inherits the user profile folder's ACL), and
forgets them when the pairing is revoked. All need feature `push`.

- `push.enable {push_id, send_secret, key}`: from now on, notify this
  device through the relay. `push_id` is its relay registration (22
  unpadded base64url characters), `send_secret` the secret the relay gave
  it for this desktop (43), `key` 32 random bytes in standard base64 (with
  padding). Sending it again replaces the earlier values. Returns `{}`.
- `push.disable {}`: stop, and forget the values. Returns `{}`.
- `push.state {foreground}`: `foreground` (bool) says whether the app is
  in front. It holds for the device until it says otherwise, across
  reconnects (not across desktop restarts); a device that never sent it
  counts as in front while connected. Returns `{}`.

On each `notify` event (`done`, `approval`, `question`, `error`) the
desktop pushes to every device with push values that is still paired and
has no live connection, or whose last `push.state` was `false`. It posts `{pushId, sendSecret, sealed, kind}`
to the relay's `POST /v1/push`, where `kind` is the event's kind and
`sealed` is standard base64 of `nonce(12) ‖ ciphertext ‖ tag(16)`:
AES-256-GCM with `key`, a random nonce and no associated data (CryptoKit's
`AES.GCM.SealedBox(combined:)`). The plaintext is one UTF-8 JSON object:

```json
{"v":1,"kind":"approval","machine":"egqkm322atir3qvb43ysijvge4","project":"/home/u/code/app","chat_id":"c1","title":"Run cargo test","message":"cargo test -p app"}
```

`machine` is the desktop's id (section 1), `project`, `chat_id`, `title`
and `message` as in the `notify` event; `title` and `message` are cut
short when the sealed blob would pass the relay's 3500 characters. The
relay and APNs see only the kind; the alert is generic, and the app opens
`sealed` (the notification's `s`) to show the chat a tap leads to.
Delivery is best effort: at most 10 pushes per device a minute, no
retries; a relay answer of `401` or `404` (its JSON `{error}`) drops that
device's values; `503` pauses all pushing for a while, and `429` or no
answer pauses pushing to that device.

**Agents.** A desktop paired with another desktop (the device side sent
`kind: desktop` when pairing) can hand it agent chats: the swarm feature
(docs/superpowers/specs/2026-12-24-swarm-design.md). Both keep the pairing
in the same store their server reads, so it works both ways: each side may
connect to the other as a device. All need feature `agents`.

- `peer.update {}` (feature `peer_update`): install the newest release and
  restart into it. Any paired desktop may ask; phones may not. Returns
  `{state: "current"}`, or `{state: "installing", version}` before the download
  starts, after which the desktop drops the link and comes back on `version`.
  An error says why not now (a chat is working, unsaved files…). If the install
  fails afterwards, `peer.info`'s `update_error` says why.
- `peer.info {}`: what this desktop is. Any paired device may ask. Returns
  `{name, os, arch, cpus, memory_mb, providers, busy, accepts_agents,
  projects, update_error}`: `memory_mb` is total memory (0 when unknown), `providers` the
  ids of installed provider CLIs, `busy` the number of chats with a turn
  running, `accepts_agents` whether the asking device may use the
  `agent.*` ops, and `projects` the open then recent projects (at most 60)
  as `{root, name, repo}`, where `name` is the folder name and `repo` the
  normalized `origin` URL (`host/owner/repo`, lowercase, no scheme, user,
  port or `.git`) or `null`.
- The `agent.*` ops answer `ok:false` unless the device is a paired
  `desktop` whose pairing allows agent chats (`may_start_agent_chats`,
  set by this desktop's owner; off by default).
- `agent.start {prompt, repo?, name?, clone_url?, provider?, model?,
  effort?, approval_mode?}`: start a chat in the project whose `repo`
  matches (when `repo` is given), else whose folder name matches `name`,
  and send it `prompt`. With `agent_clone`, a desktop that has no such
  project clones `clone_url` (which must be an `https://`, `ssh://` or
  `user@host:path` URL of `repo`; nothing else is cloned) into its clone
  folder (`link.clone_dir`, default `~/sai-projects`) as `<repo name>`
  (or `<repo name>-<owner>`, then numbered), reusing a clone of the same
  repository already there, and adds it to its recent projects. Its own git
  credentials are used and nothing prompts (`GIT_TERMINAL_PROMPT=0`, ssh in
  batch mode). The first message of a chat in a fresh clone asks its agent
  to set the project up (toolchains, dependencies, a first build) before
  the task. `effort` is `low`, `medium` or `high`; when `model` is absent
  it picks Claude's `haiku`, `sonnet` or `opus`. The approval mode is the
  one asked for, but never looser than this desktop's default (`ask` <
  `auto-edits` < `bypass`); without one, the default. In a git repository
  the chat runs in its own chat worktree (it fails rather than run in the
  owner's checkout). The chat's `origin` is `<device name> · agent`.
  With `agent_clone` it answers once the project is known, before any
  clone or worktree: `{chat_id, project, preparing: true, cloning,
  approval_mode}`, where `cloning` says a clone is being made. The chat
  exists once preparing is over; until then `agent.read` reports it.
  (Without `agent_clone`, the answer comes after the chat started and is
  `{chat_id, project, branch, approval_mode}`.)
- `agent.read {chat_id, from?}`: the chat's items from index `from`
  (default 0; at most 300), as `{busy, working, needs, items, next,
  total, preparing, error}`. `needs` is `approval` or `question` while the
  chat waits on its owner, else `null`; `next` is the index to read from
  next. `preparing` is what the desktop is doing before the chat starts
  (say `cloning github.com/o/r into /home/u/sai-projects/r`), else `null`;
  `error` why preparing failed, else `null` (then `items` is empty).
  After a restart `preparing` also covers a chat that was working and hasn't
  resumed yet. `interrupted` is `true` for one that was cut off by a restart
  and isn't carrying on: its last turn isn't finished. Absent from older
  desktops, and while `preparing` or `error` is set.
- `agent.diff {chat_id}`: everything the chat's worktree changed since it
  forked from the project's `HEAD`, commits, edits and untracked files
  together, as one `git apply`-able patch with binary hunks:
  `{patch, branch, truncated}`. Patches over 4 MiB are cut and
  `truncated` is `true`. A chat without a worktree is an error.

- With `agent_bundle`, `agent.start` also takes `base: {sha, bundle?,
  ref?}`: the commit the chat's worktree starts from. `bundle` (standard
  base64 of a `git bundle`, at most 48 MiB) carries the commits the asking
  side's origin doesn't have, under `ref` (which starts `refs/sai/`). The
  desktop fetches its origin if the bundle's prerequisites or the commit are
  missing, fails if the commit still isn't there, and records it as
  `refs/sai/base/<chat_id>`.
- `agent.bundle {chat_id}` (feature `agent_bundle`): commits what the chat
  left uncommitted in its worktree (as `sai: work from <desktop name>`,
  with a stand-in identity if git has none), then returns
  `{commits, branch, base, head, ref?, files?, bundle?}`: the commits from
  the recorded base (else the merge-base with the project's `HEAD`) to the
  worktree's `HEAD` as a bundle of `ref`, the files they touch, or
  `commits: 0` when there are none.

Follow-ups and stops use `chat.send` and `chat.interrupt`.

Unknown chat or project, and bad args, return `ok:false` with an error text.

## 11. Topics

A subscription's first event is always a snapshot.

### `workspaces`

Snapshot `data` is `[Workspace]`. The desktop re-sends a snapshot when the
list or any chat's status changes. No incremental events. `args` unused.

### `project/<root>`

`<root>` is the project root path (everything after `project/`). Snapshot
`data` is a single `Workspace` object for it, re-sent when its chats change.

### `chat/<id>`

Snapshot `data`:

```json
{"header":{...},"items":[Item],"first_index":0,"working":true,"busy":true,"turn_elapsed_ms":34000,"queued":["..."]}
```

- `header`: `{chat_id, provider, project, created, origin?}`; `created` is
  seconds since the Unix epoch; `origin` is present for a chat started from a
  device (its name).
- `items`: the most recent items (the desktop sends the last 200).
- `first_index`: the index of `items[0]` in the whole chat. Earlier items
  come from `chat.page`.
- `working`: a turn is running, or background work is (`busy` or
  `background` non-empty in the folding state below).
- `busy`: a turn is running (the folding state's `busy`). Added later:
  a device that gets no `busy` uses `working` for it.
- `turn_elapsed_ms`: optional, only while a turn is running: how long it
  has been running, in milliseconds, measured on the desktop when the
  snapshot was built. A device times the turn from it (now minus this), so
  a reconnect doesn't restart the clock. Added later: a device that gets
  none times the turn from when it saw it start.
- `queued`: messages waiting to be sent, oldest first.

Event `data` (`snapshot:false`):

```json
{"events":[ChatEvent],"queued":["..."]}
```

`events` is a batch applied in order to the device's copy of the chat;
`queued` is the full current queue after the batch. See `ChatEvent` and the
folding rules below.

### `notify`

Event `data` (`snapshot:false`; the first event is an empty snapshot,
`data` = `null`):

```json
{"kind":"approval","project":"/home/u/code/app","chat_id":"c1","title":"Run cargo test","message":"cargo test -p app"}
```

`kind` is `done`, `approval`, `question` or `error`. `project` is a project
root path, `chat_id` the chat, `title` the chat title and `message` a short
text. Unknown `kind`s MUST be ignored. Needs feature `notify`.

### `buffer/<root>/<path>`

A file. Everything after `buffer/` is the file's absolute path:
the project root, `/`, and the file's path inside the project (for example
`buffer//home/u/code/app/src/main.rs`). The path rule of section 10
applies; a folder or a missing file is refused. Needs feature `buffer`;
with `buffer_edit` the device can edit and save it (`buffer.edit`,
`buffer.save`), and with `buffer_revert` throw its unsaved edits away
(`buffer.revert`).

Snapshot `data`:

```json
{"path":"/home/u/code/app/src/main.rs","version":12,"lines":4,"language":"Rust","text":"fn main() {\n    run(\"hi\");\n}\n"}
```

- `path`: the file's canonical path on the desktop.
- `version`: the text's version, an integer. It changes with every change
  of the text and only goes up, across files and across restarts of link
  or the desktop app (versions start past the desktop's clock in
  milliseconds), so a device can match `buffer.spans` answers and
  `buffer.edit` base versions to the text it shows and never mistakes an
  old version for a new one.
- `lines`: the number of lines: line feeds + 1 (a file ending in a line
  feed has an empty last line; an empty file has 1).
- `language`: the desktop's name for the file's language (`Rust`, `Python`,
  `Markdown`, ...), or an upper-cased extension or `Plain text` when it has
  no highlighting for it. For display only.
- `text`: the whole text, UTF-8 (bytes that aren't UTF-8 become U+FFFD).
  Only for files up to 2 MiB (2097152 bytes). Bigger files have no `text`
  and `"too_large":true` instead (see
  `fixtures/v1/ev_buffer_too_large.json`); show "too large" and don't ask
  for spans.

Where the text comes from: if a desktop editor has the file open, its text
as shown there, unsaved edits included; otherwise the buffer the desktop
keeps for devices' unsaved edits (see `buffer.edit`), if any; otherwise
the file on disk.

Event `data` (`snapshot:false`):

```json
{"version":13,"edits":[{"range":[21,23],"text":"there"}]}
```

`edits` are applied in order to the text of the previous version;
`range` is `[start_byte, end_byte]`, UTF-8 **byte** offsets into the text
as it is when that edit applies (end exclusive), replaced by `text`. Then
the text has `version`. Events are sent when the text changes:

- edited in an open desktop editor (typing, undo, a reload, an agent's write
  the editor picked up): one edit covering what changed, sent as the edit
  happens;
- a device's `buffer.edit`: its edits as applied, and its `edit_id` if it
  sent one (`fixtures/v1/ev_buffer_device_edit.json`);
- changed on disk with no editor open (an agent's write, a checkout): one
  edit replacing the whole text, `{"range":[0, <old length in bytes>], "text": <new text>}`.
  The desktop looks at the file about once a second.
- an editor closed with unsaved edits: the text goes back to the disk's, as
  a whole replacement.
- a device's `buffer.revert`: the disk's text as a whole replacement
  (`fixtures/v1/ev_buffer_revert.json`).

When the file is over 2 MiB before or after a change, the desktop sends a
fresh snapshot instead of an event. A device MAY ignore a change it can't
apply (a range out of bounds) and re-subscribe without `since` to get a
fresh snapshot. While the file is too large, a change that keeps the line
count sends nothing. A file deleted while subscribed sends nothing until it
is back.

If the file's path no longer resolves to itself (a folder on the way was
replaced by a symlink, possibly leading outside the project), the desktop
stops following it and sends one last event `{"error":"outside project"}`
(no `version` or `edits`); nothing more comes. The device SHOULD
unsubscribe and show the error. A new subscription goes through the path
rule again.

### `canvas/<root>/<name>`

A canvas: everything after `canvas/` up to the last `/` is the project
root, and the rest the canvas `name` as `canvas.list` gives it (for example
`canvas//home/u/code/app/plan`). The canvas must exist. Needs feature
`canvas`.

Snapshot `data` is `{"text": "<the Markdown>"}`; event `data`
(`snapshot:false`) has the same shape, the whole new text, sent when the
file changes (from `canvas.toggle`, a tick on the desktop, or an agent's
write; the desktop looks about once a second). Like `buffer/...`, a
canvas whose path no longer resolves to itself ends with one event
`{"error":"outside project"}`. The canvas file must be a regular file, not
a symlink.

```json
{"text":"# Plan\n- [x] one\n- [ ] two\n"}
```

### `term/<id>`

A terminal's screen (`id` from `term.list` or `term.create`). Needs
feature `term`. Snapshot `data`:

```json
{"id":"t3","cols":8,"rows":2,"title":"Terminal","cursor":[1,0],"lines":[[{"text":"$ ls","cols":4,"fg":2,"bold":true},{"text":"    ","cols":4}],[{"text":"a.txt","cols":5,"fg":"#5fafff"},{"text":"   ","cols":3}]],"owner":"device"}
```

- `cols`, `rows`: its size in cells. `lines` holds `rows` lines, top to
  bottom, each a list of `Run`s covering the line's cells (section 12):
  their `cols` add up to the line's `cols`. The screen is the bottom of
  the terminal, whatever the desktop's view of it is scrolled to.
- `cursor`: `[row, column]`, 0-based, or `null` while the program hides it.
  The column is a cell column (a wide character before it counts 2), not
  a character index.
- No history comes with the snapshot: a device that attaches (or
  re-subscribes without `since`) starts with an empty scrollback, which
  fills from `scroll` events from then on. A device MUST replace its
  screen state (lines, size, cursor, title) from every snapshot, and MAY
  keep the scrollback it already built up (after a reconnect or a
  resize, lines may be missing between the two; it may mark the gap).
- `title`: as in `term.list`. `owner`: `desktop` or `device`.
- `exited` (optional): `true` once the shell exited (the screen stays).

Event `data` (`snapshot:false`):

```json
{"rows":{"0":[{"text":"a.txt","cols":5,"fg":"#5fafff"},{"text":"   ","cols":3}],"1":[{"text":"$ ","cols":2,"fg":2,"bold":true},{"text":"日本","cols":4,"wide":true},{"text":"é","cols":1},{"text":" ","cols":1,"inverse":true}]},"cursor":[1,7],"title":"sh","scroll":[[{"text":"$ ls","cols":4,"fg":2,"bold":true},{"text":"    ","cols":4}]]}
```

- `scroll` (optional): lines that scrolled off the top into the
  terminal's history since the last event, oldest first. Append them to
  the device's scrollback first. While the desktop's own history is full
  it finds them by matching the old screen, so it can miss some; one
  event carries at most 1000.
- `rows`: then replace these lines of the screen (keys are row numbers as
  strings); lines not listed are unchanged. Always present, maybe empty.
- `cursor`: always present, as in the snapshot.
- `title` (optional): the new title, when it changed.
- `exited` (optional): `true` when the shell exited (the terminal and its
  screen stay until it is closed).

When the terminal closes (`term.close`, its creator stayed away, or the
desktop tab was closed) the last event is `{"closed":true}` alone; nothing
more comes, and the device SHOULD unsubscribe.

The desktop sends at most one event per terminal every 33 ms, whatever the
output: a burst of output becomes one event per 33 ms with what changed.
When the size changes (`term.resize`, or a desktop terminal's pane) it
sends a fresh snapshot instead. Switching to or from a full-screen
program's screen (alternate screen) scrolls nothing into history.

### `git/<root>`

The status of the repository that holds the open project at `root` (the
path rule of section 10; `root` must be a project's root). Needs feature
`git`. Snapshot `data`:

```json
{"repo":true,"branch":"main","upstream":"origin/main","ahead":1,"behind":0,"files":[{"path":"a.txt","staged":null,"unstaged":"modified"},{"path":"src/b.rs","staged":null,"unstaged":"untracked"}]}
```

- `repo`: `false` when the project isn't in a git repository; nothing else
  comes then.
- `branch`: the checked-out branch, `null` on a detached `HEAD`.
  `upstream`: the branch it tracks (`origin/main`), or `null`. `ahead`,
  `behind`: commits it is ahead of and behind its upstream (0 without one).
- `files`: every changed, staged, untracked or conflicted file inside the
  project (files of the repository outside the project root are left out),
  in git's order, with `path` relative to `root`. `staged` is the change in
  the index and `unstaged` the one in the working tree, each one of
  `modified`, `added`, `deleted`, `renamed` (a rename or copy; `path` is
  the new name), `typechange`, `untracked` (`unstaged` only) or
  `conflicted` (`unstaged` only), or `null` for none. Unknown values MUST
  be shown as changed. At most 2000 files; with more, `truncated` is
  `true`.
- `error` (instead of the fields after `repo`): git couldn't read the
  status; its message, cut to one line.

There are no incremental events: the desktop looks at the repository every
3 seconds while anyone follows it, and right after each `git.*` op there,
and sends a fresh snapshot when the status changed. `args` unused.

### `search/<root>`

A search of the open project at `root` (the path rule of section 10;
`root` must be a project's root), the desktop's own project search. Needs
feature `search`. `args`:

```json
{"query":"needle","case":false,"regex":false,"whole_word":false}
```

- `query`: the text to find (at most 1000 bytes). An empty query finds
  nothing.
- `case` (optional, default `false`): match case exactly. Without it the
  search ignores case unless `query` has an uppercase letter (smart case).
- `regex` (optional): `query` is a regular expression (Rust `regex`
  syntax), else literal text. `whole_word` (optional): only matches that
  are whole words.

Missing or wrong-typed args fail the `sub`. The search covers the files
under `root`, leaving out what `.gitignore` files (and the global and
repo excludes) ignore and `.git` folders; hidden files are searched and
binary files skipped.

Snapshot `data` is `{"matches":[]}`. Then events (`snapshot:false`) come
as files are searched, each a batch of matches (in no particular order
across files):

```json
{"matches":[{"path":"a.txt","line":1,"col":7,"preview":"let needle = 1;","ranges":[[4,10]]}]}
```

All columns here count **Unicode scalar values** (code points), not
bytes and not UTF-16 code units: `🦀` is one. In Dart, index the line's
`runes` (`String.fromCharCodes(s.runes.toList().sublist(a, b))`), not
the `String` itself, whose `length` and indexes count UTF-16 units (`🦀`
is two there).

- `path`: the file, relative to `root`, with `/` between parts.
- `line`: the 1-based line number. One entry per matching line: a line
  with several matches comes once, with each match in `ranges`. At most
  1000 lines per file are reported.
- `col`: the 1-based column of the line's first match in the whole line
  (leading whitespace included); 1 when `ranges` is empty.
- `preview`: the line with its leading whitespace dropped (all but what
  a match in it covers), at most 200 chars. When the first match is far along the line (160 chars or more
  past the indent), it starts 40 chars before that match with `…`; a
  longer line ends with `…`. The desktop reads at most the first 400 chars
  of a line.
- `ranges`: the matches in `preview`, as `[start, end]` columns (0-based,
  end exclusive), at most 50 per line, cut to what `preview` shows (the
  first match is always shown). It is empty when the line's matches all
  lie past its first 400 chars.

The last event is `{"done":true,"total":N}`: `total` entries (matching
lines) were sent. At most 2000 are: past that the search stops and the
last event has `"capped":true`. A query the desktop can't use ends with
`{"done":true,"total":0,"error":"bad regex: unclosed group"}` (the
reason, one line). A device runs at most two searches at once: a third
stops its oldest running one, which ends with
`{"done":true,"total":N,"error":"stopped: another search started"}`.
Nothing comes after the last event. Unsubscribing stops a search that is
still running. Subscribing again (with no
`since`) searches again; to search for something else, unsubscribe and
subscribe with the new `args`.

## 12. Data shapes

### `Run`

A stretch of a terminal line with one look:

```json
{"text":"error","cols":5,"fg":1,"bg":"#303030","bold":true,"italic":true,"underline":true,"inverse":true}
```

`text` is what the cells show. `cols` (always present) is how many cells
the run covers. A run is uniform: either every character in it is narrow
(one cell each) or every one is wide (two cells each, CJK and the like);
`wide` (absent when false) is `true` for a run of wide characters. So
`cols` is its character count, or twice it, not counting zero-width
characters: combining marks, the zero-width joiner (U+200D) and
variation selectors follow the character they attach to in `text` and
take no cell of their own (a fixture's `é` is `e` then U+0301). A device
lays runs out by `cols` and `wide`, not by measuring `text`. `fg`
and `bg` are a colour: an integer 0-15 is that ANSI colour (8-15 the
bright ones) in the device's terminal theme; a string `#rrggbb` is that
colour (256-colour and true-colour output). Absent means the theme's
default foreground or background. `bold`, `italic`, `underline` are absent
when false. `inverse` (absent when false) means reverse video: draw with
`fg` and `bg` swapped, after filling in the defaults. Dim text is sent
as normal text.

### `Entry`

An entry of `fs.list`:

```json
{"name":"Cargo.toml","kind":"file","size":412,"modified":1766400100}
```

`name` is the file name. `kind` is `file`, `dir` (also a symlink to a
folder inside an open project) or `symlink`. `size` is
the size in bytes for a `file`, else 0. `modified` is seconds since the
Unix epoch (0 if unknown).

### `Workspace`

```json
{"root":"/home/u/code/app","name":"app","chats":[{"id":"c1","title":"fix the build","status":"working","modified":1766400000,"origin":"Pixel 9"}]}
```

`chats[].status` is a short string: `idle`, `working` (a turn is running),
`waiting` (an approval or question is open) or `background` (no turn, but
background work is running); unknown values are shown as is. `root` is the
desktop's canonical path of the project. `modified` is seconds since the Unix epoch.
`origin` is optional.

### `Item`

An item of the chat as shown. Encoded adjacently tagged: `kind` names the
variant and `value` holds its payload.

| `kind` | `value` |
|---|---|
| `user`, `assistant`, `thinking`, `notice`, `error` | string |
| `tool` | `{id, name, input, output, status}`; `input` is any JSON; `status` is `running`, `done` or `failed` |
| `approval` | `{id, title, detail, state}`; `state` is `pending`, `allowed`, `denied` or `expired` |
| `question` | `{id, questions, answers, reply}` |

For `question`: `questions` is `[{question, header, options, multiSelect}]`
with `options` = `[{label, description}]` (note the camelCase `multiSelect`);
`answers` is `null` while waiting, else one string per question (an empty
array `[]` when the question expired unanswered; an empty string skips one); `reply` is
`null` or the typed reply. Unknown `kind`s MUST be skipped.

### `ChatEvent`

An object tagged by `kind` with the variant's fields beside it:

| `kind` | Fields |
|---|---|
| `session` | `id`, `model?` |
| `user` | `text` |
| `injected`, `inject_delivered`, `inject_failed` | `text` |
| `text_delta`, `text`, `thinking_delta`, `thinking` | `text` |
| `tool_start` | `id`, `name`, `input` |
| `tool_output_delta` | `id`, `text` |
| `tool_end` | `id`, `output`, `is_error` |
| `approval` | `id`, `title`, `detail`, `tool` (always a string, may be empty) |
| `approval_answered` | `id`, `allow` |
| `question` | `id`, `questions` |
| `question_answered` | `id`, `answers`, `reply?` |
| `turn_started` | none |
| `background_tasks` | `tasks` |
| `turn_done` | `usage?`, `stop_reason?` |
| `notice` | `text` |
| `error` | `message` |
| `worktree` | `path`, `branch` |
| `exited` | `code?`, `stderr_tail` |
| `subagent` | `agent`, `activity` (follow mode only: the desktop does not send it over link; ignore it if received) |

Folding: a device keeps `items` plus these flags, and applies each event of
a batch in order. This is exactly what the desktop's `Transcript::apply`
does; implement it the same way.

State: `items`, `busy` (a turn is running), `background` (list of tasks),
`exited`, `injected` (list of strings), `inject_grace` (bool), `block_closed`
(bool), `pending` (count of unanswered approvals and questions). `working` =
`busy` or `background` is non-empty; this is what the snapshot's `working`
reports.

*Open block*: `open_block()` first checks `block_closed`. If it is set, it
clears it and returns nothing. Otherwise it returns the **last item** of
`items`, whatever its kind (or nothing if empty).

- `session`, `worktree`: metadata only; a device MAY ignore them.
- `user`: append `user(text)`; set `busy`; clear `exited`.
- `injected`: push `text` on `injected` (not yet an item).
- `inject_delivered`: if `text` is in `injected`, remove its first match,
  append `user(text)`, clear `inject_grace`, and set `busy` unless `exited`.
  Otherwise nothing.
- `inject_failed`: remove the first match from `injected` if present. Then,
  only if `injected` is now empty: clear `inject_grace`, and if it was set,
  set `busy` to false. (With messages still in `injected`, `inject_grace`
  stays as it is.)
- `text_delta`: if the open block is an `assistant` item, append `text` to
  it; otherwise append a new `assistant(text)`. (It never extends a
  non-adjacent earlier item.)
- `text`: if the open block is an `assistant` item, replace its text;
  otherwise append `assistant(text)`.
- `thinking_delta` and `thinking`: same as the two above, with `thinking`
  items.
- `tool_start`: if a `tool` item with this `id` exists (searching from the
  end), set its `input` and `name` to the new ones; otherwise append `tool`
  with empty `output` and status `running`.
- `tool_output_delta`: if a `tool` with this `id` exists, append `text` to
  its `output`; unknown id is ignored. Output is capped at 256 KiB: past the
  cap the start is dropped (down to about half the cap, on a line boundary)
  and the text `… (earlier output truncated)\n` is put in front.
- `tool_end`: status becomes `failed` if `is_error`, else `done`. If a
  `tool` with this `id` exists, replace its `output` with `output` unless
  `output` is empty (then keep it), and set the status. If no such tool
  exists, append a `tool` item named `tool` with `input` null, the given
  `output` and that status. `output` is kept whole up to 256 KiB; longer
  keeps its start and its end with `\n… (output truncated)\n` between.
- `approval`: append `approval` with state `pending`; `pending` += 1.
- `approval_answered`: find the latest `approval` item with this `id`
  (searching from the end); if it was `pending`, `pending` -= 1; set the
  state to `allowed` or `denied`. Unknown id: nothing.
- `question`: append `question` with `answers` null and `reply` null;
  `pending` += 1.
- `question_answered`: find the latest `question` item with this `id`; if its
  `answers` was null, `pending` -= 1; set `answers` and `reply` from the
  event.
- `turn_started`: set `busy` unless `exited`.
- `background_tasks`: replace `background` with `tasks`. A non-empty list
  makes `working` true even when `busy` is false.
- `subagent`: ignored by folding (see the table).
- `turn_done`:
  1. `busy` = false; `block_closed` = true.
  2. Every `tool` item still `running` becomes `done`.
  3. Expire pending: if `pending` > 0, every `approval` still `pending`
     becomes `expired` and every `question` whose `answers` is null gets
     `answers` = `[]` (empty array: skipped); `pending` = 0.
  4. If `injected` is not empty: if `inject_grace` was set, clear it and
     settle (append a `user(text)` for each injected message in order, empty
     `injected`); otherwise set `inject_grace` and set `busy` to true again.
- `notice`: append `notice(text)`. `error`: append `error(message)`.
- `exited`: `busy` = false, `inject_grace` = false, `exited` = true,
  `background` emptied, then expire pending as in `turn_done` step 3.
  The exit is *clean* if `code` is `0` and `stderr_tail` is blank after
  trimming, or if `code` is null and the user had asked to stop the turn
  (a device has no stop flag, so treat null as unclean). If not clean,
  append `error(message)`, where message is:
  - code present: `The agent stopped unexpectedly (exit code <code>)`
  - code null: `The agent was killed by a signal (it crashed or ran out of memory)`
  - and if `stderr_tail`, trimmed, is not empty: `:\n` and the trimmed tail.
  `injected` is left as it is.

Unknown `kind`s MUST be ignored.

A device that wants exact results can re-request the snapshot by
unsubscribing and subscribing again without `since`.

## 13. Fixtures

`crates/link/fixtures/v1/` holds one file per message type
(`hello`, `hello_kind`, `pair_confirm`, `req`, `req_chat_answer`,
`req_chat_new`, `res`, `res_error`, `sub`, `sub_no_since`, `unsub`,
`ev_notify`, `ev_notify_snapshot`, `ev_workspaces`) plus `chat_events` (an
`ev` carrying a `ChatEvent` batch), `chat_snapshot` (a chat snapshot with one
of each `Item` kind) and `chat_snapshot_expired` (expired approval, skipped
question). For files, buffers and canvases: `res_fs_list`,
`ev_buffer_snapshot`, `ev_buffer_edits` (an edit of that snapshot's text),
`ev_buffer_too_large`, `res_buffer_spans` (the spans for `from` 0, `to` 3, the first three lines, of
`ev_buffer_snapshot`'s text, exactly as the desktop computes them) and
`ev_canvas`. For attachments: `req_chat_upload`, `res_chat_upload`,
`req_chat_attachment`, `res_chat_attachment` and
`res_error_outside_attachments`. For terminals: `req_term_create`,
`res_term_list`, `req_term_input`, `ev_term_snapshot` and `ev_term_rows`
(an event on that snapshot), written as the desktop's code writes them
(`term_fixtures_are_desktop_output` in `crates/app`). For buffer edits:
`req_buffer_edit` (an edit of `ev_buffer_edits`' text, version 13),
`res_buffer_edit`, `ev_buffer_device_edit` (the event it makes),
`res_error_conflict`, `req_buffer_save`, `res_buffer_save` and
`res_buffer_save_conflict`; `req_buffer_revert` (reverting the text of
`ev_buffer_device_edit`, version 14), `res_buffer_revert` and
`ev_buffer_revert` (the event it makes: back to `ev_buffer_snapshot`'s
text). For git: `ev_git_snapshot` (a `git/<root>`
snapshot) and `res_git_diff` (written as the desktop's code writes them,
`git_fixtures_are_desktop_output` in `crates/app`), `req_git_diff`,
`req_git_stage`, `req_git_commit`, `res_git_commit`, `res_git_branches`,
`res_error_git` (a git failure), `res_error_git_timeout` and
`res_error_git_busy`. For search:
`sub_search` (a `sub` with `args`), `ev_search_matches` (with an astral
character before a match: column counting), `ev_search_done` and
`ev_search_error` (the matches and error checked against the desktop's
output in `crates/app`'s search tests). For push: `req_push_enable`,
`req_push_state` and `req_push_disable`.
`hello_desktop_2b` is a current desktop's hello, with every feature
(`hello_desktop_2a` the one before `term`, `buffer_edit`, `git`,
`search`, `buffer_revert` and `push`). Each file is one
application message. Decode it, re-encode it, and compare as JSON values.

`fold/*.json` are not messages either: each is
`{"events":[ChatEvent],"items":[Item],"working":bool,"working_after":[bool]}`:
the items and `working` the folding rules make of those events, starting
from an empty chat, and `working` after each event in turn. They are written by the desktop's own `Transcript::apply`
(`crates/link/tests/fold_fixtures.rs`, which fails while they are stale;
`SAI_UPDATE_FIXTURES=1` rewrites them). A device folds each `events` list
and compares its items with `items` as JSON values.

`push/sealed.json` is not a message either: a push `key`, `nonce`, the
plaintext (`plain`, and `plain_text` as the exact bytes sealed) and the
`sealed` blob the desktop makes of them (`push_fixture_is_desktop_output`
in `crates/app`). A device opens `sealed` with `key` and compares.

`frames/plaintext.json` is not a message: it holds the plaintext frames of
section 3 as hex (the QR mode frame and the three refusal frames).
