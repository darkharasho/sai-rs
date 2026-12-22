import { DurableObject } from "cloudflare:workers";

// sai link: one desktop host socket multiplexes up to MAX_CLIENTS device
// sockets. Host frames are binary `[u32 BE channel][payload]`; clients send and
// receive raw payloads. Frame contents are never logged or stored.

const MAX_FRAME = 1024 * 1024;
const MAX_CLIENTS = 8;

interface Attach {
  ch: number;
  // Set when the host is already gone or replaced: no client_left is sent.
  quiet?: boolean;
}

function closeQuiet(ws: WebSocket, code: number, reason: string): void {
  try {
    ws.close(code, reason);
  } catch {
    // already closed
  }
}

function sendText(ws: WebSocket, v: unknown): void {
  try {
    ws.send(JSON.stringify(v));
  } catch {
    // peer already gone
  }
}

export class LinkRoom extends DurableObject<unknown> {
  private host(): WebSocket | undefined {
    return this.ctx.getWebSockets("host").find((w) => w.readyState === WebSocket.OPEN);
  }

  private clients(): WebSocket[] {
    return this.ctx.getWebSockets("client").filter((w) => w.readyState === WebSocket.OPEN);
  }

  private clientFor(ch: number): WebSocket | undefined {
    return this.clients().find((w) => (w.deserializeAttachment() as Attach | null)?.ch === ch);
  }

  async fetch(request: Request): Promise<Response> {
    const role = new URL(request.url).pathname.split("/")[1];

    if (role === "host") {
      // A new host replaces the old one. Channels belong to one host, so the
      // clients of the old one are closed too.
      for (const old of this.ctx.getWebSockets("host")) {
        closeQuiet(old, 4000, "replaced");
      }
      for (const c of this.clients()) {
        c.serializeAttachment({ ...(c.deserializeAttachment() as Attach), quiet: true } satisfies Attach);
        closeQuiet(c, 1001, "host replaced");
      }
      const pair = new WebSocketPair();
      this.ctx.acceptWebSocket(pair[1], ["host"]);
      return new Response(null, { status: 101, webSocket: pair[0] });
    }

    if (role === "client") {
      const host = this.host();
      if (!host) return new Response("not found", { status: 404 });
      if (this.clients().length >= MAX_CLIENTS) return new Response("full", { status: 429 });
      const ch = ((await this.ctx.storage.get<number>("next")) ?? 1) >>> 0;
      await this.ctx.storage.put("next", (ch + 1) >>> 0);
      const pair = new WebSocketPair();
      this.ctx.acceptWebSocket(pair[1], ["client"]);
      pair[1].serializeAttachment({ ch } satisfies Attach);
      sendText(host, { t: "relay.client_joined", ch });
      return new Response(null, { status: 101, webSocket: pair[0] });
    }
    return new Response("not found", { status: 404 });
  }

  async webSocketMessage(ws: WebSocket, message: string | ArrayBuffer): Promise<void> {
    const isHost = this.ctx.getTags(ws).includes("host");
    if (isHost) return this.fromHost(ws, message);

    if (typeof message === "string") return closeQuiet(ws, 1003, "binary only");
    if (message.byteLength > MAX_FRAME) return closeQuiet(ws, 1009, "frame too large");
    const host = this.host();
    const att = ws.deserializeAttachment() as Attach | null;
    if (!host || !att) return;
    const out = new Uint8Array(4 + message.byteLength);
    new DataView(out.buffer).setUint32(0, att.ch);
    out.set(new Uint8Array(message), 4);
    try {
      host.send(out);
    } catch {
      // host already gone
    }
  }

  private fromHost(ws: WebSocket, message: string | ArrayBuffer): void {
    if (typeof message === "string") {
      if (message.length > MAX_FRAME) return closeQuiet(ws, 1009, "frame too large");
      try {
        const m = JSON.parse(message) as { t?: unknown; ch?: unknown } | null;
        if (m?.t === "relay.kick" && typeof m.ch === "number") {
          const c = this.clientFor(m.ch);
          if (c) closeQuiet(c, 4001, "kicked");
        }
      } catch {
        // not JSON: dropped
      }
      return;
    }
    if (message.byteLength > MAX_FRAME + 4) return closeQuiet(ws, 1009, "frame too large");
    if (message.byteLength < 4) return;
    const ch = new DataView(message).getUint32(0);
    const c = this.clientFor(ch);
    if (!c) return;
    try {
      c.send(message.slice(4));
    } catch {
      // client already gone
    }
  }

  async webSocketClose(ws: WebSocket, code: number): Promise<void> {
    closeQuiet(ws, code >= 1000 && code < 1005 ? code : 1000, "bye");
    this.gone(ws);
  }

  async webSocketError(ws: WebSocket): Promise<void> {
    this.gone(ws);
  }

  private gone(ws: WebSocket): void {
    if (this.ctx.getTags(ws).includes("host")) {
      // Only the current host going away ends its clients; a replaced one
      // already had them closed.
      if (this.host() && this.host() !== ws) return;
      for (const c of this.clients()) {
        c.serializeAttachment({ ...(c.deserializeAttachment() as Attach), quiet: true } satisfies Attach);
        closeQuiet(c, 1001, "host gone");
      }
      return;
    }
    const att = ws.deserializeAttachment() as Attach | null;
    if (!att || att.quiet) return;
    const host = this.host();
    if (host) sendText(host, { t: "relay.client_left", ch: att.ch });
  }
}
