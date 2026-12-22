import { env, exports } from "cloudflare:workers";
import { runDurableObjectAlarm } from "cloudflare:test";
import { describe, expect, it } from "vitest";

interface Client {
  ws: WebSocket;
  next(): Promise<any>;
  raw(): Promise<string>;
  closed: Promise<number>;
  quiet(ms?: number): Promise<boolean>;
}

function wrap(ws: WebSocket): Client {
  ws.accept();
  const msgs: string[] = [];
  const waiters: ((s: string) => void)[] = [];
  ws.addEventListener("message", (e) => {
    const w = waiters.shift();
    if (w) w(e.data as string);
    else msgs.push(e.data as string);
  });
  const closed = new Promise<number>((r) => ws.addEventListener("close", (e) => r(e.code)));
  const raw = () =>
    msgs.length
      ? Promise.resolve(msgs.shift()!)
      : new Promise<string>((r, rej) => {
          waiters.push(r);
          setTimeout(() => rej(new Error("timeout waiting for message")), 3000);
        });
  return {
    ws,
    closed,
    raw,
    next: async () => JSON.parse(await raw()),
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

async function helper(): Promise<{ h: Client; code: string }> {
  const res = await get("/v1/helper");
  expect(res.status).toBe(101);
  const h = wrap(res.webSocket!);
  const hello = await h.next();
  return { h, code: hello.code };
}

async function pair(ip?: string) {
  const { h, code } = await helper();
  const res = await get(`/v1/tech/${code}`, ip);
  expect(res.status).toBe(101);
  const t = wrap(res.webSocket!);
  expect(await h.next()).toEqual({ t: "relay.peer_joined" });
  return { h, t, code };
}

describe("relay", () => {
  it("serves a banner on GET /", async () => {
    const res = await exports.default.fetch("https://relay.test/");
    expect(res.status).toBe(200);
    expect((await res.text()).trim()).toBe("sai-assist relay");
  });

  it("gives the helper a 9-digit code", async () => {
    const { h, code } = await helper();
    expect(code).toMatch(/^\d{9}$/);
    h.ws.close();
  });

  it("404s a tech joining an unknown code", async () => {
    const res = await get("/v1/tech/000000000");
    expect(res.status).toBe(404);
  });

  it("tells the helper when the tech joins", async () => {
    const { h, t } = await pair();
    h.ws.close();
    t.ws.close();
  });

  it("forwards frames verbatim both ways", async () => {
    const { h, t } = await pair();
    const a = '{"t":"chat","x":[1,   2],  "y":"\u00e9"}';
    t.ws.send(a);
    expect(await h.raw()).toBe(a);
    h.ws.send("not json at all");
    expect(await t.raw()).toBe("not json at all");
    h.ws.close();
    t.ws.close();
  });

  it("drops relay.* frames from peers", async () => {
    const { h, t } = await pair();
    t.ws.send('{"t":"relay.peer_left"}');
    h.ws.send('{"t":"relay.code","code":"1"}');
    t.ws.send('{"t":"ok"}');
    expect(await h.raw()).toBe('{"t":"ok"}');
    expect(await t.quiet()).toBe(true);
    h.ws.close();
    t.ws.close();
  });

  it("404s a second tech on a paired room", async () => {
    const { h, t, code } = await pair();
    const res = await get(`/v1/tech/${code}`, "2.2.2.2");
    expect(res.status).toBe(404);
    h.ws.close();
    t.ws.close();
  });

  it("tells the tech when the helper leaves, then closes", async () => {
    const { h, t } = await pair();
    h.ws.close(1000, "done");
    expect(await t.next()).toEqual({ t: "relay.peer_left" });
    expect(await t.closed).toBe(1000);
  });

  it("tells the helper when the tech leaves, then closes", async () => {
    const { h, t } = await pair();
    t.ws.close(1000, "done");
    expect(await h.next()).toEqual({ t: "relay.peer_left" });
    expect(await h.closed).toBe(1000);
  });

  it("cannot be rejoined after the room ends", async () => {
    const { h, t, code } = await pair();
    h.ws.close(1000, "done");
    await t.closed;
    const res = await get(`/v1/tech/${code}`, "3.3.3.3");
    expect(res.status).toBe(404);
  });

  it("closes a waiting helper room when the alarm fires", async () => {
    const { h, code } = await helper();
    const stub = env.ROOM.get(env.ROOM.idFromName(code));
    expect(await runDurableObjectAlarm(stub)).toBe(true);
    expect(await h.closed).toBe(1000);
    expect((await get(`/v1/tech/${code}`, "4.4.4.4")).status).toBe(404);
  });

  it("closes a paired session when the alarm fires", async () => {
    const { h, t, code } = await pair();
    const stub = env.ROOM.get(env.ROOM.idFromName(code));
    expect(await runDurableObjectAlarm(stub)).toBe(true);
    expect(await h.closed).toBe(1000);
    expect(await t.closed).toBe(1000);
  });

  it("closes a socket that sends an oversized frame", async () => {
    const { h, t } = await pair();
    t.ws.send("x".repeat(1024 * 1024 + 1));
    expect(await t.closed).toBe(1009);
    expect(await h.next()).toEqual({ t: "relay.peer_left" });
  });

  it("rate limits tech joins per IP", async () => {
    const codes = await Promise.all(Array.from({ length: 12 }, () => helper()));
    const statuses: number[] = [];
    for (const { code } of codes) {
      const res = await get(`/v1/tech/${code}`, "9.9.9.9");
      statuses.push(res.status);
    }
    expect(statuses.filter((s) => s === 429).length).toBeGreaterThan(0);
  });
});
