import { exports } from "cloudflare:workers";
import { x25519 } from "@noble/curves/ed25519.js";
import { desktopId, proofMac } from "../src/link";
import { describe, expect, it } from "vitest";

interface C {
  ws: WebSocket;
  raw(): Promise<string | ArrayBuffer>;
  text(): Promise<any>;
  closed: Promise<number>;
  quiet(ms?: number): Promise<boolean>;
}

function wrap(ws: WebSocket): C {
  ws.binaryType = "arraybuffer";
  ws.accept();
  const msgs: (string | ArrayBuffer)[] = [];
  const waiters: ((s: string | ArrayBuffer) => void)[] = [];
  ws.addEventListener("message", (e) => {
    const w = waiters.shift();
    if (w) w(e.data as any);
    else msgs.push(e.data as any);
  });
  const closed = new Promise<number>((r) => ws.addEventListener("close", (e) => r(e.code)));
  const raw = () =>
    msgs.length
      ? Promise.resolve(msgs.shift()!)
      : new Promise<string | ArrayBuffer>((r, rej) => {
          waiters.push(r);
          setTimeout(() => rej(new Error("timeout waiting for message")), 3000);
        });
  return {
    ws,
    closed,
    raw,
    text: async () => JSON.parse((await raw()) as string),
    quiet: async (ms = 150) => {
      await new Promise((r) => setTimeout(r, ms));
      return msgs.length === 0;
    },
  };
}

const get = (path: string, ip = "1.1.1.1") =>
  exports.default.fetch(`https://relay.test${path}`, {
    headers: { Upgrade: "websocket", "CF-Connecting-IP": ip },
  });

async function open(path: string, ip?: string): Promise<C> {
  const res = await get(path, ip);
  expect(res.status).toBe(101);
  return wrap(res.webSocket!);
}

const frame = (ch: number, payload: number[]) => {
  const b = new Uint8Array(4 + payload.length);
  new DataView(b.buffer).setUint32(0, ch);
  b.set(payload, 4);
  return b;
};
const bytes = (v: string | ArrayBuffer) => Array.from(new Uint8Array(v as ArrayBuffer));

const b64u = (b: Uint8Array) =>
  btoa(String.fromCharCode(...b)).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
const unb64u = (s: string) =>
  Uint8Array.from(atob(s.replace(/-/g, "+").replace(/_/g, "/")), (c) => c.charCodeAt(0));

interface Key {
  priv: Uint8Array;
  pub: Uint8Array;
  id: string;
}
function newKey(): Key {
  const priv = x25519.utils.randomSecretKey();
  const pub = x25519.getPublicKey(priv);
  return { priv, pub, id: desktopId(pub) };
}

// Opens a host socket and answers its challenge with `key` (or a bad proof).
async function host(key: Key = newKey(), prove: "good" | "wrong-key" | "none" = "good") {
  const h = await open(`/v1/link/host/${key.id}`);
  const ch = await h.text();
  expect(ch.t).toBe("relay.challenge");
  const eph = unb64u(ch.eph);
  if (prove !== "none") {
    const signer = prove === "good" ? key : newKey();
    const mac = proofMac(x25519.getSharedSecret(signer.priv, eph), eph);
    h.ws.send(JSON.stringify({ t: "relay.prove", pk: b64u(signer.pub), mac: b64u(mac) }));
  }
  return { h, ...key, key };
}

// Waits until the proof was processed: a client can only join a proven host.
async function client(id: string, ip: string): Promise<C> {
  for (let i = 0; i < 20; i++) {
    const res = await get(`/v1/link/client/${id}`, ip);
    if (res.status === 101) return wrap(res.webSocket!);
    await new Promise((r) => setTimeout(r, 25));
  }
  throw new Error("host never proven");
}

describe("link", () => {
  it("client without host gets 404", async () => {
    expect((await get(`/v1/link/client/${newKey().id}`)).status).toBe(404);
  });

  it("bad desktop id is 404", async () => {
    expect((await get("/v1/link/host/short")).status).toBe(404);
    expect((await get("/v1/link/host/ABCDEFGHIJKLMNOPQRSTUVWXYZ")).status).toBe(404);
    expect((await get(`/v1/link/client/${newKey().id}0`)).status).toBe(404);
  });

  it("host receives client_joined and muxed frames both ways", async () => {
    const { id, h } = await host();
    const c = await client(id, "2.2.2.2");
    const joined = await h.text();
    expect(joined.t).toBe("relay.client_joined");
    const ch = joined.ch as number;
    c.ws.send(new Uint8Array([1, 2, 3]));
    expect(bytes(await h.raw())).toEqual([...frame(ch, [1, 2, 3])]);
    h.ws.send(frame(ch, [9, 8]));
    expect(bytes(await c.raw())).toEqual([9, 8]);
    // unknown channel dropped
    h.ws.send(frame(ch + 100, [7]));
    expect(await c.quiet()).toBe(true);
    h.ws.close();
    c.ws.close();
  });

  it("ninth client gets 429", async () => {
    const { id, h } = await host();
    const cs: C[] = [];
    for (let i = 0; i < 8; i++) cs.push(await client(id, `3.3.3.${i}`));
    expect((await get(`/v1/link/client/${id}`, "3.3.4.1")).status).toBe(429);
    h.ws.close();
    cs.forEach((c) => c.ws.close());
  });

  it("second proven host replaces first (close 4000), old clients closed 1001", async () => {
    const { key, h: h1, id } = await host();
    const c1 = await client(id, "4.4.4.3");
    await h1.text(); // client_joined
    const { h: h2 } = await host(key);
    expect(await h1.closed).toBe(4000);
    expect(await c1.closed).toBe(1001);
    // the new host never hears about the old host's clients
    const c2 = await client(id, "4.4.4.4");
    expect((await h2.text()).t).toBe("relay.client_joined");
    expect(await h2.quiet()).toBe(true);
    h2.ws.close();
    c2.ws.close();
  });

  it("a wrong-key prove gets 4003 and does not displace the live host", async () => {
    const { key, h, id } = await host();
    const c = await client(id, "4.4.5.1");
    await h.text();
    const bad = await host(key, "wrong-key");
    expect(await bad.h.closed).toBe(4003);
    // the live host still serves
    c.ws.send(new Uint8Array([1]));
    expect(bytes(await h.raw())).toEqual([...frame(1, [1])]);
    h.ws.close();
    c.ws.close();
  });

  it("a prove for another desktop id gets 4003", async () => {
    const other = newKey();
    const h = await open(`/v1/link/host/${newKey().id}`);
    const ch = await h.text();
    const eph = unb64u(ch.eph);
    const mac = proofMac(x25519.getSharedSecret(other.priv, eph), eph);
    h.ws.send(JSON.stringify({ t: "relay.prove", pk: b64u(other.pub), mac: b64u(mac) }));
    expect(await h.closed).toBe(4003);
  });

  it("unproven host: binary dropped, no clients, 4003 after the deadline", async () => {
    const key = newKey();
    const { h } = await host(key, "none");
    h.ws.send(frame(1, [1]));
    expect((await get(`/v1/link/client/${key.id}`, "4.4.6.1")).status).toBe(404);
    expect(await h.closed).toBe(4003);
  }, 20000);

  it("client text frame closes it with 1003", async () => {
    const { h, id } = await host();
    const c = await client(id, "4.4.7.1");
    await h.text();
    c.ws.send("hello");
    expect(await c.closed).toBe(1003);
    h.ws.close();
  });

  it("desktop id vector (also pinned in crates/link/src/identity.rs)", () => {
    expect(desktopId(new Uint8Array(32).fill(7))).toBe("egqkm322atir3qvb43ysijvge4");
  });

  it("host proof vector (also pinned in crates/link/src/relay.rs)", () => {
    const eph = new Uint8Array(32).fill(9);
    const mac = proofMac(x25519.getSharedSecret(new Uint8Array(32).fill(7), eph), eph);
    const hex = Array.from(mac, (b) => b.toString(16).padStart(2, "0")).join("");
    expect(hex).toBe("95ec65d595e24ca08a9604895fa363e3feb44a91f8409e40c00d231fa55a67ad");
  });

  it("kick closes the client", async () => {
    const { id, h } = await host();
    const c = await client(id, "5.5.5.5");
    const { ch } = await h.text();
    h.ws.send(JSON.stringify({ t: "relay.kick", ch }));
    await c.closed;
    expect((await h.text()).t).toBe("relay.client_left");
    h.ws.close();
  });

  it("client_left on client close", async () => {
    const { id, h } = await host();
    const c = await client(id, "6.6.6.6");
    const { ch } = await h.text();
    c.ws.close(1000, "bye");
    expect(await h.text()).toEqual({ t: "relay.client_left", ch });
    h.ws.close();
  });

  it("pair room is single use", async () => {
    const h = await open("/v1/link/pair/host");
    const { code, expires_in } = await h.text();
    expect(code).toMatch(/^\d{9}$/);
    expect(expires_in).toBe(600);
    const d = await open(`/v1/link/pair/${code}`, "7.7.7.7");
    expect(await h.text()).toEqual({ t: "relay.peer_joined" });
    expect((await get(`/v1/link/pair/${code}`, "7.7.7.8")).status).toBe(404);
    // a failed join does not let an assist tech in either
    expect((await get(`/v1/tech/${code}`, "7.7.7.9")).status).toBe(404);
    h.ws.close();
    d.ws.close();
  });

  it("pair room forwards binary", async () => {
    const h = await open("/v1/link/pair/host");
    const { code } = await h.text();
    const d = await open(`/v1/link/pair/${code}`, "8.8.8.8");
    await h.text();
    d.ws.send(new Uint8Array([3, 2, 1]));
    expect(bytes(await h.raw())).toEqual([3, 2, 1]);
    h.ws.send(new Uint8Array([0, 255]));
    expect(bytes(await d.raw())).toEqual([0, 255]);
    h.ws.close();
    d.ws.close();
  });

  it("pair rooms are separate from assist rooms", async () => {
    const h = await open("/v1/helper");
    const { code } = await h.text();
    expect((await get(`/v1/link/pair/${code}`, "9.9.9.9")).status).toBe(404);
    h.ws.close();
  });

  it("assist rooms forward binary too", async () => {
    const h = await open("/v1/helper");
    const { code } = await h.text();
    const t = await open(`/v1/tech/${code}`, "9.9.8.8");
    await h.text();
    t.ws.send(new Uint8Array([4, 5]));
    expect(bytes(await h.raw())).toEqual([4, 5]);
    h.ws.close();
    t.ws.close();
  });
});
