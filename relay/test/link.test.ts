import { exports } from "cloudflare:workers";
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

let n = 0;
// 26 chars of [a-z2-7]: a fixed prefix plus a counter in letters.
const newId = () => "a".repeat(21) + String.fromCharCode(97 + Math.floor(n / 26)) + String.fromCharCode(97 + (n++ % 26)) + "bcd";

describe("link", () => {
  it("client without host gets 404", async () => {
    expect((await get(`/v1/link/client/${newId()}`)).status).toBe(404);
  });

  it("bad desktop id is 404", async () => {
    expect((await get("/v1/link/host/short")).status).toBe(404);
    expect((await get("/v1/link/host/ABCDEFGHIJKLMNOPQRSTUVWXYZ")).status).toBe(404);
    expect((await get(`/v1/link/client/${newId()}0`)).status).toBe(404);
  });

  it("host receives client_joined and muxed frames both ways", async () => {
    const id = newId();
    const h = await open(`/v1/link/host/${id}`);
    const c = await open(`/v1/link/client/${id}`, "2.2.2.2");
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
    const id = newId();
    const h = await open(`/v1/link/host/${id}`);
    const cs: C[] = [];
    for (let i = 0; i < 8; i++) cs.push(await open(`/v1/link/client/${id}`, `3.3.3.${i}`));
    expect((await get(`/v1/link/client/${id}`, "3.3.4.1")).status).toBe(429);
    h.ws.close();
    cs.forEach((c) => c.ws.close());
  });

  it("second host replaces first (close 4000)", async () => {
    const id = newId();
    const h1 = await open(`/v1/link/host/${id}`);
    const h2 = await open(`/v1/link/host/${id}`);
    expect(await h1.closed).toBe(4000);
    const c = await open(`/v1/link/client/${id}`, "4.4.4.4");
    expect((await h2.text()).t).toBe("relay.client_joined");
    h2.ws.close();
    c.ws.close();
  });

  it("kick closes the client", async () => {
    const id = newId();
    const h = await open(`/v1/link/host/${id}`);
    const c = await open(`/v1/link/client/${id}`, "5.5.5.5");
    const { ch } = await h.text();
    h.ws.send(JSON.stringify({ t: "relay.kick", ch }));
    await c.closed;
    expect((await h.text()).t).toBe("relay.client_left");
    h.ws.close();
  });

  it("client_left on client close", async () => {
    const id = newId();
    const h = await open(`/v1/link/host/${id}`);
    const c = await open(`/v1/link/client/${id}`, "6.6.6.6");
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
});
