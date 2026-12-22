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
Text messages are not used; a receiver MUST close on one.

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

A device SHOULD try the LAN and the relay at the same time and keep whichever
connects first. If the LAN path drops it falls back to the relay and resumes
its subscriptions (section 9).

## 3. Connection start

The **first frame** of every connection starts with a 1-byte mode:

| Mode | Meaning | Rest of the first frame |
|---|---|---|
| `0x01` | IK connect (paired device) | the first IK handshake message |
| `0x02` | QR pairing | the pairing secret from the QR (raw bytes of its base64url `s` field) |
| `0x03` | code pairing | the device's SPAKE2 message |

The device sends it. An unknown mode byte closes the connection.

After the mode frame, every handshake message is its own frame. Handshake
messages are at most 65535 bytes. A step that gets no frame within 60 seconds
fails and closes the connection.

## 4. Pairing

Pairing makes both sides trust each other's static keys. The desktop shows a
QR code and a 9-digit code, shown grouped (`482 913 557`) and valid for
10 minutes. The desktop owner and the device user must both confirm.

### 4.1 Pre-shared key (psk)

- **QR pairing.** The QR carries the desktop id, its public key, a random
  one-time secret and the relay URL. `psk = BLAKE2s-256(secret)`. The
  device opens with mode `0x02` and the secret; the desktop compares it in
  constant time.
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

Both screens show the SAS. The device user taps **Matches** and the desktop
owner clicks **Allow**; either can cancel. Only after both confirm does the
desktop store the pairing (device name, public key, kind, dates), and the
device store the desktop's key and desktop id.

A pairing initiator cannot tell a wrong psk until it receives an application
frame from the responder, so the device MUST NOT treat the pairing as done
before the desktop's `hello` (section 7) arrives over the new channel.

## 5. Reconnecting (IK)

Pattern `Noise_IK_25519_ChaChaPoly_BLAKE2s`. The **device is the initiator**
and knows the desktop's static key; the desktop learns the device's key from
message 1 and checks it against its paired devices.

1. device to desktop: mode byte `0x01` followed by `e, es, s, ss`
2. desktop to device: `e, ee, se`

An unknown device key is refused: the desktop closes the connection. Revoking
a device on the desktop closes its live connections at once and later
connects are refused. A responder's handshake success does not prove the peer
is live (message 1 can be replayed); treat the connection as established only
after the first application frame.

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
- `features`: strings; this version defines `chat`, `workspaces`, `notify`.
  A side hides what the other doesn't list and ignores unknown names.

Each side sends one `hello` first. Nothing else is sent before the peer's
`hello` has been received, except a `hello` itself.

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
- `ev` carries `data` (any JSON, shape per topic). `seq` is an unsigned
  integer that grows by at least 1 per event on a topic for that device and
  survives reconnects while the desktop app runs. `snapshot` is `true` when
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

On failure the desktop answers further requests with `ok:false` and an error
that tells the user to update the named app (the text contains `update`),
then closes. Additive changes (new fields, ops, topics, event kinds, features)
do not change the version; receivers ignore what they don't know.

## 9. Resume

The desktop keeps, per (device key, topic), the last 2048 events with their
`seq`. A reconnecting device re-sends every `sub` with `since` set to the last
`seq` it received on that topic. If the desktop still holds every event after
`since`, it replays them in order with `snapshot:false`. Otherwise it sends a
fresh snapshot (`snapshot:true`). A device MUST apply a snapshot by replacing
its state, and MUST NOT assume events arrive twice or never; ignore any `ev`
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
| `chat.inject` | `{chat_id, text}` | `{}` |
| `chat.interrupt` | `{chat_id}` | `{}` |
| `chat.respond` | `{chat_id, approval_id, allow}` | `{}` |
| `chat.answer` | `{chat_id, question_id, answers, reply?}` | `{}` |
| `chat.set_mode` | `{chat_id, mode}` | `{}` |
| `chat.page` | `{chat_id, before, limit}` | `{items, first_index}` |

- `workspaces.list`: the projects the desktop has open or recent. See
  `Workspace` below. Needs feature `workspaces`.
- `project.open {path}`: makes the desktop load the project at `path` so it
  can serve chats there. It opens no window. The path must exist.
- `chat.new {project, provider, approval_mode?}`: starts a chat. `project` is a
  project root path; `provider` is `claude`, `codex` or `antigravity`.
  `approval_mode` is `ask` (default), `auto-edits` or `bypass`. The chat's
  log header records `origin` = the device's name. Returns `{chat_id}`.
  Needs feature `chat`.
- `chat.send`: sends a user message and starts a turn. If the chat is busy
  the desktop MAY queue it; `queued` tells which.
- `chat.queue`: adds the message to the chat's queue, sent when the turn ends.
- `chat.inject`: adds the message to the running turn.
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
{"header":{...},"items":[Item],"first_index":0,"working":true,"queued":["..."]}
```

- `header`: `{chat_id, provider, project, created, origin?}`; `created` is
  seconds since the Unix epoch; `origin` is present for a chat started from a
  device (its name).
- `items`: the most recent items (the desktop sends the last 200).
- `first_index`: the index of `items[0]` in the whole chat. Earlier items
  come from `chat.page`.
- `working`: a turn is running.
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

## 12. Data shapes

### `Workspace`

```json
{"root":"/home/u/code/app","name":"app","chats":[{"id":"c1","title":"fix the build","status":"working","modified":1766400000,"origin":"Pixel 9"}]}
```

`chats[].status` is a short string such as `idle`, `working`, `waiting`;
unknown values are shown as is. `modified` is seconds since the Unix epoch.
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
`answers` is `null` while waiting, else one string per question; `reply` is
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
| `approval` | `id`, `title`, `detail`, `tool?` |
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

Folding into `Item`s, in the order of the batch:

- `user` appends a `user` item.
- `text_delta` appends to the open `assistant` item (or starts one); `text`
  replaces it. Same for `thinking_delta` and `thinking` on `thinking` items.
  A turn's end closes the open block so the next text starts a new item.
- `tool_start` appends a `tool` item with status `running` (an `id` seen
  again updates `name` and `input` in place); `tool_output_delta` appends to
  its `output`; `tool_end` sets `output` and status `done` or, with
  `is_error`, `failed`.
- `approval` appends an `approval` item in `pending`;
  `approval_answered` sets `allowed` or `denied`.
- `question` appends a `question` item with `answers:null`;
  `question_answered` sets `answers` and `reply`.
- `injected` goes in a side list (shown as pending) until `inject_delivered`
  turns it into a `user` item or `inject_failed` drops it.
- `notice` and `error` append items of those kinds.
- `turn_started` sets `working`; `turn_done` and `exited` clear it, and
  `exited` also expires pending approvals and questions.
- Other kinds only matter for metadata (`session`, `worktree`, `usage`,
  `background_tasks`); a device MAY ignore them. Unknown `kind`s MUST be
  ignored.

A device that wants exact results can re-request the snapshot by
unsubscribing and subscribing again without `since`.

## 13. Fixtures

`crates/link/fixtures/v1/` holds one file per message type
(`hello`, `req`, `res`, `res_error`, `sub`, `unsub`, `ev_notify`) plus
`chat_events` (an `ev` carrying a `ChatEvent` batch) and `chat_snapshot` (an
`ev` carrying a chat snapshot with one of each `Item` kind). Each file is one
application message. Decode it, re-encode it, and compare as JSON values.
