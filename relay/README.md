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
- `GET /v1/link/host/<desktop id>` (id matches `^[a-z2-7]{26}$`) holds the
  desktop's socket. A new host replaces and closes the old one with code 4000
  `"replaced"`; the old host's clients are closed too.
- `GET /v1/link/client/<desktop id>` joins that desktop (30/min per IP). 404
  if no host, 429 once 8 clients are connected.
- Host socket frames are binary `[u32 BE channel][payload]`; clients send and
  receive raw binary payloads (text from a client closes it with 1003). The
  host gets text `{"t":"relay.client_joined","ch":N}` and
  `{"t":"relay.client_left","ch":N}`, and may send `{"t":"relay.kick","ch":N}`
  to close a client (code 4001). Frames for unknown channels are dropped.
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
