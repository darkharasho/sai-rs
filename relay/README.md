# sai-assist relay

Cloudflare Worker + Durable Object that pairs a helper (the person getting
help) with one tech over WebSockets and forwards frames between them. It never
logs or stores frame contents, and has no observability enabled.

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

## Develop and deploy

```
npm install
npm test            # vitest, 2 workers
npx tsc --noEmit
npx wrangler deploy --dry-run
npx wrangler deploy
```

Deploys to `sai-assist-relay.<account>.workers.dev`. The rate limit binding
`TECH_LIMITER` uses namespace id 9611 and `LINK_LIMITER` 9612.
