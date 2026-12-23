# sai-assist relay

Cloudflare Worker + Durable Objects. It pairs a helper (the person getting
help) with one tech over WebSockets and forwards frames between them. It never
logs or stores frame contents, and has no observability enabled. It also
relays sealed push notifications to the sai-rs iPhone app (see Push routes).

## Protocol

- `GET /` returns `sai-assist relay`.
- `GET /v1/helper` (WebSocket upgrade) opens a room. The relay sends
  `{"t":"relay.code","code":"<9 digits>","expires_in":900}`.
- `GET /v1/tech/<code>` (WebSocket upgrade) joins that room, 10 joins/min per
  IP. HTTP 404 before upgrade if no helper is waiting or the room is already
  paired. The helper receives `{"t":"relay.peer_joined"}`.
- Every other frame (text or binary) is forwarded verbatim to the other side.
  Text frames from peers whose `t` starts with `relay.` are dropped. Max frame
  1 MiB (larger closes the socket with 1009).
- When either side closes, the other gets `{"t":"relay.peer_left"}` and is
  closed. Rooms are single-use.
- An unpaired room closes after 15 min, a paired one after 4 h.

## sai link routes

Used by the sai desktop app and its devices. All are WebSocket upgrades.

- `GET /v1/link/pair/host` behaves like `/v1/helper` (9-digit code, binary
  frames forwarded) but expires after 600 s. `GET /v1/link/pair/<9 digits>`
  behaves like `/v1/tech/<code>`. Both are limited by `LINK_LIMITER` (30/min
  per IP). Pair rooms are a separate namespace from assist rooms and are
  single use: a second join, successful or not, gets 404.
- `GET /v1/link/host/<desktop id>` (id matches `^[a-z2-7]{26}$`, 30/min per
  IP) must prove it owns the desktop key. On upgrade the relay sends
  `{"t":"relay.challenge","eph":"<b64url X25519 ephemeral public key>"}`; the
  host replies `{"t":"relay.prove","pk":"<b64url static public key>","mac":"<b64url
  HMAC-SHA256(key = X25519(static priv, eph pub), msg = "sai-link relay host
  v1" || eph pub)>"}`. The relay checks the id is the first 26 chars of
  lowercase base32 of BLAKE2s-256(pk) and verifies the MAC. Only then is the
  socket the host: it replaces the previous host (closed 4000 `"replaced"`,
  its clients closed 1001). A missing or bad proof within 10 s closes the
  socket 4003 `"unproven"` and leaves the live host alone. Unproven sockets'
  binary frames are dropped, and clients get 404 while there is no proven host.
- `GET /v1/link/client/<desktop id>` joins that desktop (30/min per IP). 404
  if no host, 429 once 8 clients are connected.
- Host socket frames are binary `[u32 BE channel][payload]`; clients send and
  receive raw binary payloads (text from a client closes it with 1003). The
  host gets text `{"t":"relay.client_joined","ch":N}` and
  `{"t":"relay.client_left","ch":N}`, and may send `{"t":"relay.kick","ch":N}`
  to close a client (code 4001).
  Close codes: 4000 replaced, 4001 kicked, 4003 unproven, 1001 host gone,
  1003 text from a client. Frames for unknown channels are dropped.
  Max client frame 1 MiB, host frame 1 MiB + 4. When the host goes away its
  clients are closed (1001).

## Push routes

Used by the sai-rs desktop (sender) and the iPhone app (registration). Plain
HTTPS, JSON bodies of at most 8 KB. Ids are 16 random bytes and bearer tokens
32 random bytes, both unpadded base64url. Errors are `{error, ...}`; malformed
input is `400 {error:"invalid", field}` (or `{error:"bad_json"}`).
`POST /v1/push`, `DELETE /v1/register` and `POST`/`DELETE /v1/secrets` are
also limited to 120/min per client IP (`429 {error:"rate_limited"}`), checked
before any registration is looked up.

| Method and path | Body | Response |
| --- | --- | --- |
| `POST /v1/register` | `{apnsToken, env:"sandbox"\|"production", pushId?, ownerToken?}` | `200 {pushId, ownerToken}`. A matching `pushId` + `ownerToken` updates the token and env in place (send secrets keep working); otherwise a new registration. 10/min per client IP (`429`). |
| `DELETE /v1/register` | `{pushId, ownerToken}` | `200 {ok:true}`; deletes the registration and all its secrets. `401` bad owner token, `404` unknown. |
| `POST /v1/secrets` | `{pushId, ownerToken}` | `200 {secretId, sendSecret}`, one per paired desktop, at most 32 (`409`). Other fields are ignored and never stored. |
| `DELETE /v1/secrets` | `{pushId, ownerToken, secretId}` | `200 {ok:true}`; revokes it (idempotent). |
| `POST /v1/push` | `{pushId, sendSecret, sealed, kind?}` | `202 {ok:true}` accepted by APNs. `401` bad secret, `404` unknown `pushId`, `413` `sealed` over 3500 chars (or body over 8 KB), `429` over 30/min for this `pushId`, `503 {error:"apns_not_configured"\|"apns_key_invalid"}`, `410 {error:"unregistered", reason}` when APNs says the token is gone (the registration is deleted unless it was re-registered to a new token meanwhile), `502 {error:"apns_error", reason}` or `502 {error:"apns_unreachable"}`. |

`sealed` is standard base64 of `nonce(12) ‖ ciphertext ‖ tag(16)` (at least
40 chars), AES-256-GCM keyed between the phone and the desktop; the relay
cannot open it. `kind`, if sent, must be `approval | question | done | error`
and only picks the alert text. APNs gets (`apns-push-type: alert`,
`apns-topic: com.project96.sairs`, `apns-priority: 10`, `apns-expiration`
one hour ahead, sandbox or production
host by the registration's env):

```json
{"aps":{"alert":{"title":"sai-rs","body":"An agent needs your approval"},"sound":"default","thread-id":"<first 16 hex of SHA-256(pushId)>"},"s":"<sealed>"}
```

Alert bodies: approval "An agent needs your approval", question "An agent has
a question", done "An agent finished", error "An agent hit an error", none
"sai-rs needs you". No project, chat or machine names ever reach the relay or
APNs; the app decrypts `s` when opened (no Notification Service Extension).
APNs `410`, or `400` `BadDeviceToken` / `DeviceTokenNotForTopic`, deletes the
registration.

Storage: one SQLite-backed Durable Object per `pushId` (`PUSH`, class
`PushRegistration`) holding the APNs token, env, SHA-256 of the owner token,
SHA-256 of each send secret and timestamps. No D1 database. A registration
lives until the phone unregisters, APNs reports the token gone, or 180 days
pass without a register for it (a DO alarm deletes it and its secrets). The
phone re-registers with its `pushId` and `ownerToken` on every launch, which
refreshes the 180 days. Push payloads are never stored and nothing is logged.

Worker secrets: `APNS_KEY_ID`, `APNS_TEAM_ID`, `APNS_KEY_P8` (pipe the `.p8`
in: `op read 'op://<vault>/<item>/<file>' | npx wrangler secret put
APNS_KEY_P8`). The ES256 provider token is cached for 50 minutes and re-signed
on `ExpiredProviderToken`, never more often than every 20 minutes (APNs
rejects faster refreshes, so pushes in that window get `502`).

## Develop and deploy

```
npm install
npm test            # vitest, 2 workers
npx tsc --noEmit
npx wrangler deploy --dry-run
npx wrangler deploy
```

Deploys to `sai-assist-relay.<account>.workers.dev`. The rate limit binding
`TECH_LIMITER` uses namespace id 9611, `LINK_LIMITER` 9612, `PUSH_LIMITER`
9613 (30/min per pushId), `REGISTER_LIMITER` 9614 (10/min per IP) and
`PUSH_IP_LIMITER` 9615 (120/min per IP).
