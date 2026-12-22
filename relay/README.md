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
- Every other text frame is forwarded verbatim to the other side. Frames from
  peers whose `t` starts with `relay.` are dropped. Max frame 1 MiB (larger
  closes the socket with 1009); binary frames close with 1003.
- When either side closes, the other gets `{"t":"relay.peer_left"}` and is
  closed. Rooms are single-use.
- An unpaired room closes after 15 min, a paired one after 4 h.

## Develop and deploy

```
npm install
npm test            # vitest, 2 workers
npx tsc --noEmit
npx wrangler deploy --dry-run
npx wrangler deploy
```

Deploys to `sai-assist-relay.<account>.workers.dev`. The rate limit binding
`TECH_LIMITER` uses namespace id 9611.
