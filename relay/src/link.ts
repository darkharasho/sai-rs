import { DurableObject } from "cloudflare:workers";
import { x25519 } from "@noble/curves/ed25519.js";
import { blake2s } from "@noble/hashes/blake2.js";
import { hmac } from "@noble/hashes/hmac.js";
import { sha256 } from "@noble/hashes/sha2.js";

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

// A host socket starts unproven, holding the private half of its challenge key
// and a deadline; once it proves ownership of the desktop key it is the host.
interface HostAttach {
  proven: boolean;
  eph?: string;
  id?: string;
  deadline?: number;
}

const PROVE_MS = 10_000;
const PROOF_CTX = new TextEncoder().encode("sai-link relay host v1");

const b64u = (b: Uint8Array): string =>
  btoa(String.fromCharCode(...b)).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");

function unb64u(s: string): Uint8Array | undefined {
  if (!/^[A-Za-z0-9_-]*$/.test(s)) return undefined;
  try {
    return Uint8Array.from(atob(s.replace(/-/g, "+").replace(/_/g, "/")), (c) => c.charCodeAt(0));
  } catch {
    return undefined;
  }
}

/** First 26 chars of lowercase unpadded RFC4648 base32 of BLAKE2s-256(pk). */
export function desktopId(pk: Uint8Array): string {
  const alphabet = "abcdefghijklmnopqrstuvwxyz234567";
  let bits = 0;
  let acc = 0;
  let out = "";
  for (const byte of blake2s(pk, { dkLen: 32 })) {
    acc = (acc << 8) | byte;
    bits += 8;
    while (bits >= 5) {
      out += alphabet[(acc >>> (bits - 5)) & 31];
      bits -= 5;
    }
    acc &= (1 << bits) - 1;
  }
  if (bits > 0) out += alphabet[(acc << (5 - bits)) & 31];
  return out.slice(0, 26);
}

function proofMsg(eph: Uint8Array): Uint8Array {
  const m = new Uint8Array(PROOF_CTX.length + eph.length);
  m.set(PROOF_CTX);
  m.set(eph, PROOF_CTX.length);
  return m;
}

/** The MAC a host sends: HMAC-SHA256(X25519(static priv, eph pub), ctx || eph pub). */
export function proofMac(shared: Uint8Array, eph: Uint8Array): Uint8Array {
  return hmac(sha256, shared, proofMsg(eph));
}

function sameBytes(a: Uint8Array, b: Uint8Array): boolean {
  if (a.length !== b.length) return false;
  let d = 0;
  for (let i = 0; i < a.length; i++) d |= a[i] ^ b[i];
  return d === 0;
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
  private hostAttach(w: WebSocket): HostAttach | null {
    return w.deserializeAttachment() as HostAttach | null;
  }

  // The proven host, if any. Unproven sockets are never the host.
  private host(): WebSocket | undefined {
    return this.ctx
      .getWebSockets("host")
      .find((w) => w.readyState === WebSocket.OPEN && this.hostAttach(w)?.proven === true);
  }

  private clients(): WebSocket[] {
    return this.ctx.getWebSockets("client").filter((w) => w.readyState === WebSocket.OPEN);
  }

  private clientFor(ch: number): WebSocket | undefined {
    return this.clients().find((w) => (w.deserializeAttachment() as Attach | null)?.ch === ch);
  }

  private dropClients(code: number, reason: string): void {
    for (const c of this.clients()) {
      c.serializeAttachment({ ...(c.deserializeAttachment() as Attach), quiet: true } satisfies Attach);
      closeQuiet(c, code, reason);
    }
  }

  async fetch(request: Request): Promise<Response> {
    const [, role, id] = new URL(request.url).pathname.split("/");

    if (role === "host") {
      // Not the host until it proves it owns the desktop key; until then the
      // current host and its clients are untouched.
      const eph = x25519.utils.randomSecretKey();
      const pair = new WebSocketPair();
      this.ctx.acceptWebSocket(pair[1], ["host"]);
      pair[1].serializeAttachment({
        proven: false,
        eph: b64u(eph),
        id,
        deadline: Date.now() + PROVE_MS,
      } satisfies HostAttach);
      sendText(pair[1], { t: "relay.challenge", eph: b64u(x25519.getPublicKey(eph)) });
      const alarm = await this.ctx.storage.getAlarm();
      if (alarm === null) await this.ctx.storage.setAlarm(Date.now() + PROVE_MS);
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

  // Closes unproven host sockets past their deadline; re-arms while any wait.
  async alarm(): Promise<void> {
    const now = Date.now();
    let next: number | undefined;
    for (const w of this.ctx.getWebSockets("host")) {
      const a = this.hostAttach(w);
      if (!a || a.proven || w.readyState !== WebSocket.OPEN) continue;
      const d = a.deadline ?? 0;
      if (d <= now) closeQuiet(w, 4003, "unproven");
      else next = Math.min(next ?? d, d);
    }
    if (next !== undefined) await this.ctx.storage.setAlarm(next);
  }

  // Verifies a relay.prove frame; on success this socket becomes the host.
  private prove(ws: WebSocket, a: HostAttach, message: string): void {
    try {
      const m = JSON.parse(message) as { t?: unknown; pk?: unknown; mac?: unknown } | null;
      if (m?.t !== "relay.prove" || typeof m.pk !== "string" || typeof m.mac !== "string") return;
      const pk = unb64u(m.pk);
      const mac = unb64u(m.mac);
      const eph = a.eph ? unb64u(a.eph) : undefined;
      if (!pk || pk.length !== 32 || !mac || !eph) return closeQuiet(ws, 4003, "unproven");
      if (desktopId(pk) !== a.id) return closeQuiet(ws, 4003, "unproven");
      const shared = x25519.getSharedSecret(eph, pk);
      const ephPub = x25519.getPublicKey(eph);
      if (!sameBytes(proofMac(shared, ephPub), mac)) return closeQuiet(ws, 4003, "unproven");
    } catch {
      return closeQuiet(ws, 4003, "unproven");
    }
    // Proven: replace the old host, and with it the clients of its channels.
    for (const old of this.ctx.getWebSockets("host")) {
      if (old !== ws && this.hostAttach(old)?.proven) closeQuiet(old, 4000, "replaced");
    }
    this.dropClients(1001, "host replaced");
    ws.serializeAttachment({ proven: true } satisfies HostAttach);
  }

  async webSocketMessage(ws: WebSocket, message: string | ArrayBuffer): Promise<void> {
    if (this.ctx.getTags(ws).includes("host")) {
      const a = this.hostAttach(ws);
      if (!a?.proven) {
        // Unproven: only a prove frame counts; everything else is dropped.
        if (typeof message === "string" && message.length <= 4096) this.prove(ws, a ?? { proven: false }, message);
        return;
      }
      return this.fromHost(ws, message);
    }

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
      if (message.length > MAX_FRAME || new TextEncoder().encode(message).byteLength > MAX_FRAME) {
        return closeQuiet(ws, 1009, "frame too large");
      }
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
      // An unproven socket never owned any clients, and a replaced host's
      // clients were already closed.
      if (this.hostAttach(ws)?.proven !== true) return;
      if (this.host() && this.host() !== ws) return;
      this.dropClients(1001, "host gone");
      return;
    }
    const att = ws.deserializeAttachment() as Attach | null;
    if (!att || att.quiet) return;
    const host = this.host();
    if (host) sendText(host, { t: "relay.client_left", ch: att.ch });
  }
}
