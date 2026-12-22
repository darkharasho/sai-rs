import { DurableObject } from "cloudflare:workers";

// sai-assist pairing relay. A helper opens a room and gets a 9-digit code; one
// tech joins with it; frames are forwarded verbatim between the two. Rooms are
// single-use. Frame contents are never logged or stored.

export interface Env {
  ROOM: DurableObjectNamespace<Room>;
  TECH_LIMITER: RateLimit;
}

const MAX_FRAME = 1024 * 1024;
const UNPAIRED_MS = 15 * 60 * 1000;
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

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    const url = new URL(request.url);
    if (url.pathname === "/") return new Response("sai-assist relay\n");

    if (url.pathname === "/v1/helper") {
      if (!isUpgrade(request)) return new Response("not found", { status: 404 });
      for (let i = 0; i < CODE_ATTEMPTS; i++) {
        const code = randomCode();
        const res = await env.ROOM.get(env.ROOM.idFromName(code)).fetch(
          new Request(`https://room/helper/${code}`, request),
        );
        if (res.status !== 409) return res;
      }
      return new Response("busy", { status: 503 });
    }

    const m = /^\/v1\/tech\/(\d{9})$/.exec(url.pathname);
    if (m) {
      if (!isUpgrade(request)) return new Response("not found", { status: 404 });
      const ip = request.headers.get("CF-Connecting-IP") ?? "unknown";
      const { success } = await env.TECH_LIMITER.limit({ key: ip });
      if (!success) return new Response("rate limited", { status: 429 });
      return env.ROOM.get(env.ROOM.idFromName(m[1])).fetch(
        new Request(`https://room/tech/${m[1]}`, request),
      );
    }
    return new Response("not found", { status: 404 });
  },
} satisfies ExportedHandler<Env>;

export class Room extends DurableObject<Env> {
  async fetch(request: Request): Promise<Response> {
    const role = new URL(request.url).pathname.split("/")[1];
    const phase = await this.ctx.storage.get<Phase>("phase");

    if (role === "helper") {
      if (phase !== undefined) return new Response("taken", { status: 409 });
      const code = new URL(request.url).pathname.split("/")[2];
      await this.ctx.storage.put("phase", "waiting" satisfies Phase);
      await this.ctx.storage.setAlarm(Date.now() + UNPAIRED_MS);
      const pair = new WebSocketPair();
      this.ctx.acceptWebSocket(pair[1], ["helper"]);
      send(pair[1], { t: "relay.code", code, expires_in: UNPAIRED_MS / 1000 });
      return new Response(null, { status: 101, webSocket: pair[0] });
    }

    if (role === "tech") {
      const helper = this.ctx.getWebSockets("helper")[0];
      if (phase !== "waiting" || !helper || helper.readyState !== WebSocket.OPEN) {
        return new Response("not found", { status: 404 });
      }
      await this.ctx.storage.put("phase", "paired" satisfies Phase);
      await this.ctx.storage.setAlarm(Date.now() + PAIRED_MS);
      const pair = new WebSocketPair();
      this.ctx.acceptWebSocket(pair[1], ["tech"]);
      send(helper, { t: "relay.peer_joined" });
      return new Response(null, { status: 101, webSocket: pair[0] });
    }
    return new Response("not found", { status: 404 });
  }

  async webSocketMessage(ws: WebSocket, message: string | ArrayBuffer): Promise<void> {
    if (typeof message !== "string") return closeQuiet(ws, 1003, "text only");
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
    const mine = this.ctx.getTags(ws)[0];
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
