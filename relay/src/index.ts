import { DurableObject } from "cloudflare:workers";
import { LinkRoom } from "./link";
import { handlePush, PushRegistration } from "./push";

export { LinkRoom, PushRegistration };

// sai-assist pairing relay. A helper opens a room and gets a 9-digit code; one
// tech joins with it; frames are forwarded verbatim between the two. Rooms are
// single-use. Frame contents are never logged or stored.

export interface Env {
  ROOM: DurableObjectNamespace<Room>;
  LINK: DurableObjectNamespace<LinkRoom>;
  TECH_LIMITER: RateLimit;
  LINK_LIMITER: RateLimit;
  // Push relay (src/push.ts): one Durable Object per pushId, two limiters and
  // the APNs auth key secrets.
  PUSH: DurableObjectNamespace<PushRegistration>;
  PUSH_LIMITER: RateLimit;
  REGISTER_LIMITER: RateLimit;
  PUSH_IP_LIMITER: RateLimit;
  APNS_KEY_P8?: string;
  APNS_KEY_ID?: string;
  APNS_TEAM_ID?: string;
}

const MAX_FRAME = 1024 * 1024;
const UNPAIRED_MS = 15 * 60 * 1000;
const PAIR_UNPAIRED_MS = 10 * 60 * 1000;
const PAIRED_MS = 4 * 60 * 60 * 1000;
const CODE_ATTEMPTS = 8;

type Phase = "waiting" | "paired";

function randomCode(): string {
  const b = new Uint32Array(1);
  // Rejection sampling keeps the 9 digits uniform.
  const limit = Math.floor(0x100000000 / 1e9) * 1e9;
  for (;;) {
    crypto.getRandomValues(b);
    if (b[0] < limit) return (b[0] % 1e9).toString().padStart(9, "0");
  }
}

function send(ws: WebSocket, v: unknown): void {
  try {
    ws.send(JSON.stringify(v));
  } catch {
    // peer already gone
  }
}

function closeQuiet(ws: WebSocket, code: number, reason: string): void {
  try {
    ws.close(code, reason);
  } catch {
    // already closed
  }
}

const isUpgrade = (r: Request) => r.headers.get("Upgrade")?.toLowerCase() === "websocket";

// Link pairing rooms live in their own namespace so a link device can never
// reach an assist helper's room, nor the other way round.
function roomFor(env: Env, code: string, link: boolean) {
  return env.ROOM.get(env.ROOM.idFromName(link ? `link:${code}` : code));
}

async function limited(request: Request, limiter: RateLimit): Promise<boolean> {
  const ip = request.headers.get("CF-Connecting-IP") ?? "unknown";
  return (await limiter.limit({ key: ip })).success;
}

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    const url = new URL(request.url);
    if (url.pathname === "/") return new Response("sai-assist relay\n");

    const pushed = await handlePush(request, env, {
      fetch: (input, init) => fetch(input, init),
      now: () => Date.now(),
      pushLimiter: env.PUSH_LIMITER,
      registerLimiter: env.REGISTER_LIMITER,
      ipLimiter: env.PUSH_IP_LIMITER,
    });
    if (pushed) return pushed;

    if (url.pathname === "/v1/helper" || url.pathname === "/v1/link/pair/host") {
      if (!isUpgrade(request)) return new Response("not found", { status: 404 });
      const link = url.pathname !== "/v1/helper";
      if (link && !(await limited(request, env.LINK_LIMITER))) {
        return new Response("rate limited", { status: 429 });
      }
      for (let i = 0; i < CODE_ATTEMPTS; i++) {
        const code = randomCode();
        const res = await roomFor(env, code, link).fetch(
          new Request(`https://room/helper/${code}${link ? "?pair=1" : ""}`, request),
        );
        if (res.status !== 409) return res;
      }
      return new Response("busy", { status: 503 });
    }

    const m = /^\/v1\/tech\/(\d{9})$/.exec(url.pathname);
    if (m) {
      if (!isUpgrade(request)) return new Response("not found", { status: 404 });
      if (!(await limited(request, env.TECH_LIMITER))) {
        return new Response("rate limited", { status: 429 });
      }
      return roomFor(env, m[1], false).fetch(new Request(`https://room/tech/${m[1]}`, request));
    }

    const p = /^\/v1\/link\/pair\/(\d{9})$/.exec(url.pathname);
    if (p) {
      if (!isUpgrade(request)) return new Response("not found", { status: 404 });
      if (!(await limited(request, env.LINK_LIMITER))) {
        return new Response("rate limited", { status: 429 });
      }
      return roomFor(env, p[1], true).fetch(new Request(`https://room/tech/${p[1]}?pair=1`, request));
    }

    const l = /^\/v1\/link\/(host|client)\/([a-z2-7]{26})$/.exec(url.pathname);
    if (l) {
      if (!isUpgrade(request)) return new Response("not found", { status: 404 });
      if (!(await limited(request, env.LINK_LIMITER))) {
        return new Response("rate limited", { status: 429 });
      }
      return env.LINK.get(env.LINK.idFromName(l[2])).fetch(new Request(`https://link/${l[1]}/${l[2]}`, request));
    }
    return new Response("not found", { status: 404 });
  },
} satisfies ExportedHandler<Env>;

export class Room extends DurableObject<Env> {
  async fetch(request: Request): Promise<Response> {
    const u = new URL(request.url);
    const role = u.pathname.split("/")[1];
    const pair = u.searchParams.get("pair") === "1";
    const phase = await this.ctx.storage.get<Phase>("phase");

    if (role === "helper") {
      if (phase !== undefined) return new Response("taken", { status: 409 });
      const code = new URL(request.url).pathname.split("/")[2];
      await this.ctx.storage.put("phase", "waiting" satisfies Phase);
      const ttl = pair ? PAIR_UNPAIRED_MS : UNPAIRED_MS;
      await this.ctx.storage.setAlarm(Date.now() + ttl);
      const ws = new WebSocketPair();
      // The second tag marks a link pairing room: only those carry binary.
      this.ctx.acceptWebSocket(ws[1], pair ? ["helper", "link"] : ["helper"]);
      send(ws[1], { t: "relay.code", code, expires_in: ttl / 1000 });
      return new Response(null, { status: 101, webSocket: ws[0] });
    }

    if (role === "tech") {
      const helper = this.ctx.getWebSockets("helper")[0];
      if (phase !== "waiting" || !helper || helper.readyState !== WebSocket.OPEN) {
        // A pair room is single use: a join in the wrong state spends it.
        if (pair && phase === "waiting") await this.end(undefined);
        return new Response("not found", { status: 404 });
      }
      await this.ctx.storage.put("phase", "paired" satisfies Phase);
      await this.ctx.storage.setAlarm(Date.now() + PAIRED_MS);
      const ws = new WebSocketPair();
      this.ctx.acceptWebSocket(ws[1], pair ? ["tech", "link"] : ["tech"]);
      send(helper, { t: "relay.peer_joined" });
      return new Response(null, { status: 101, webSocket: ws[0] });
    }
    return new Response("not found", { status: 404 });
  }

  async webSocketMessage(ws: WebSocket, message: string | ArrayBuffer): Promise<void> {
    const [mine, kind] = this.ctx.getTags(ws);
    if (typeof message !== "string") {
      // Binary frames are forwarded as is in link pairing rooms only; assist
      // rooms stay text only.
      if (kind !== "link") return closeQuiet(ws, 1003, "text only");
      if (message.byteLength > MAX_FRAME) return closeQuiet(ws, 1009, "frame too large");
    } else {
      if (message.length > MAX_FRAME || new TextEncoder().encode(message).byteLength > MAX_FRAME) {
        return closeQuiet(ws, 1009, "frame too large");
      }
      // Peers may not forge relay control frames.
      try {
        const t = (JSON.parse(message) as { t?: unknown } | null)?.t;
        if (typeof t === "string" && t.startsWith("relay.")) return;
      } catch {
        // not JSON: forwarded as is
      }
    }
    const other = this.ctx.getWebSockets(mine === "helper" ? "tech" : "helper")[0];
    if (!other) return;
    try {
      other.send(message);
    } catch {
      // peer already gone
    }
  }

  async webSocketClose(ws: WebSocket, code: number): Promise<void> {
    // Echo a valid close code back; reserved codes (1005/1006) can't be sent.
    closeQuiet(ws, code >= 1000 && code < 1005 ? code : 1000, "bye");
    await this.end(ws);
  }

  async webSocketError(ws: WebSocket): Promise<void> {
    await this.end(ws);
  }

  async alarm(): Promise<void> {
    await this.end(undefined);
  }

  // Ends the room: the other side hears peer_left and is closed, and all room
  // state is dropped, so the code can never be joined again.
  private async end(from: WebSocket | undefined): Promise<void> {
    for (const ws of this.ctx.getWebSockets()) {
      if (ws === from) continue;
      if (from !== undefined) send(ws, { t: "relay.peer_left" });
      closeQuiet(ws, 1000, from === undefined ? "expired" : "peer left");
    }
    await this.ctx.storage.deleteAlarm();
    await this.ctx.storage.deleteAll();
  }
}
