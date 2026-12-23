import { env, exports } from "cloudflare:workers";
import { runDurableObjectAlarm, runInDurableObject } from "cloudflare:test";
import { beforeEach, describe, expect, it } from "vitest";
import { _resetJwtCache, handlePush, REGISTRATION_TTL_MS, type PushDeps, type PushEnv, type Limiter } from "../src/push";

// APNs is mocked through the injectable `fetch` in PushDeps; nothing here
// reaches Apple.

const APNS_TOKEN = "a1".repeat(32); // 64 hex chars, like a real device token
const APNS_TOKEN_2 = "b2".repeat(32);

type Reg = { pushId: string; ownerToken: string };
type Sec = { secretId: string; sendSecret: string };

interface Captured {
  url: string;
  headers: Record<string, string>;
  body: string;
}

async function makeP8(): Promise<{ pem: string; publicKey: CryptoKey }> {
  const pair = (await crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-256" }, true, [
    "sign",
    "verify",
  ])) as CryptoKeyPair;
  const der = new Uint8Array((await crypto.subtle.exportKey("pkcs8", pair.privateKey)) as ArrayBuffer);
  const b64 = btoa(String.fromCharCode(...der)).replace(/(.{64})/g, "$1\n");
  return { pem: `-----BEGIN PRIVATE KEY-----\n${b64}\n-----END PRIVATE KEY-----\n`, publicKey: pair.publicKey };
}

const allowAll = (): Limiter => ({ limit: async () => ({ success: true }) });

/** A limiter that allows `n` calls per key, like the 60 s window of the real binding. */
function countingLimiter(n: number): Limiter & { keys: string[] } {
  const seen = new Map<string, number>();
  const keys: string[] = [];
  return {
    keys,
    async limit({ key }) {
      keys.push(key);
      const c = (seen.get(key) ?? 0) + 1;
      seen.set(key, c);
      return { success: c <= n };
    },
  };
}

interface Harness {
  env: PushEnv;
  deps: PushDeps;
  calls: Captured[];
  reply: { status: number; body?: string };
  clock: number;
  publicKey?: CryptoKey;
  call(method: string, path: string, body?: unknown, headers?: Record<string, string>): Promise<Response>;
}

async function harness(
  opts: { apns?: boolean; pushLimiter?: Limiter; registerLimiter?: Limiter; ipLimiter?: Limiter } = {},
) {
  _resetJwtCache();
  const key = opts.apns === false ? undefined : await makeP8();
  const pushEnv: PushEnv = {
    PUSH: env.PUSH,
    ...(key ? { APNS_KEY_P8: key.pem, APNS_KEY_ID: "KEYID12345", APNS_TEAM_ID: "TEAMID6789" } : {}),
  };
  const calls: Captured[] = [];
  const h: Harness = {
    env: pushEnv,
    calls,
    reply: { status: 200 },
    clock: Date.now(),
    publicKey: key?.publicKey,
    deps: undefined as unknown as PushDeps,
    async call(method, path, body, headers = {}) {
      const init: RequestInit = { method, headers: { "content-type": "application/json", ...headers } };
      if (body !== undefined) init.body = typeof body === "string" ? body : JSON.stringify(body);
      const res = await handlePush(new Request(`https://relay.test${path}`, init), h.env, h.deps);
      if (!res) throw new Error(`not a push route: ${method} ${path}`);
      return res;
    },
  };
  h.deps = {
    now: () => h.clock,
    pushLimiter: opts.pushLimiter ?? allowAll(),
    registerLimiter: opts.registerLimiter ?? allowAll(),
    ipLimiter: opts.ipLimiter ?? allowAll(),
    fetch: async (input: RequestInfo | URL, init?: RequestInit) => {
      const req = new Request(input, init);
      const headers: Record<string, string> = {};
      req.headers.forEach((v, k) => (headers[k] = v));
      calls.push({ url: req.url, headers, body: await req.text() });
      return new Response(h.reply.body ?? "", { status: h.reply.status });
    },
  };
  return h;
}

function sealed(bytes = 120): string {
  const raw = new Uint8Array(bytes);
  crypto.getRandomValues(raw);
  return btoa(String.fromCharCode(...raw));
}

async function register(h: Harness, body: Record<string, unknown> = {}): Promise<Reg> {
  const res = await h.call("POST", "/v1/register", { apnsToken: APNS_TOKEN, env: "sandbox", ...body });
  expect(res.status).toBe(200);
  return (await res.json()) as Reg;
}

async function mint(h: Harness, reg: Reg): Promise<Sec> {
  const res = await h.call("POST", "/v1/secrets", reg);
  expect(res.status).toBe(200);
  return (await res.json()) as Sec;
}

const push = (h: Harness, reg: Reg, sec: Sec, extra: Record<string, unknown> = {}) =>
  h.call("POST", "/v1/push", { pushId: reg.pushId, sendSecret: sec.sendSecret, sealed: sealed(), ...extra });

function unb64url(s: string): Uint8Array {
  return Uint8Array.from(atob(s.replace(/-/g, "+").replace(/_/g, "/")), (c) => c.charCodeAt(0));
}

const jwtOf = (c: Captured) => c.headers.authorization!.replace(/^bearer /, "");

async function alarmAt(pushId: string): Promise<number | null> {
  const stub = env.PUSH.get(env.PUSH.idFromName(pushId));
  return runInDurableObject(stub, (_obj, state) => state.storage.getAlarm());
}

async function stored(pushId: string): Promise<Record<string, unknown>> {
  const stub = env.PUSH.get(env.PUSH.idFromName(pushId));
  return runInDurableObject(stub, async (_obj, state) => Object.fromEntries(await state.storage.list()));
}

beforeEach(() => _resetJwtCache());

describe("push relay", () => {
  it("register_then_push", async () => {
    const h = await harness();
    const reg = await register(h);
    expect(reg.pushId).toMatch(/^[A-Za-z0-9_-]{22}$/);
    expect(reg.ownerToken).toMatch(/^[A-Za-z0-9_-]{43}$/);
    const sec = await mint(h, reg);
    expect(sec.secretId).toMatch(/^[A-Za-z0-9_-]{22}$/);
    expect(sec.sendSecret).toMatch(/^[A-Za-z0-9_-]{43}$/);

    const blob = sealed();
    const res = await push(h, reg, sec, { sealed: blob, kind: "approval" });
    expect(res.status).toBe(202);
    expect(h.calls).toHaveLength(1);
    const c = h.calls[0]!;
    expect(c.url).toBe(`https://api.sandbox.push.apple.com/3/device/${APNS_TOKEN}`);
    expect(c.headers["apns-topic"]).toBe("com.project96.sairs");
    expect(c.headers["apns-push-type"]).toBe("alert");
    expect(c.headers["apns-priority"]).toBe("10");
    expect(c.headers["apns-expiration"]).toBe(String(Math.floor(h.clock / 1000) + 3600));
    expect(c.headers.authorization).toMatch(/^bearer [\w-]+\.[\w-]+\.[\w-]+$/);
    const payload = JSON.parse(c.body);
    expect(payload.s).toBe(blob);
    expect(payload.aps.alert).toEqual({ title: "sai-rs", body: "An agent needs your approval" });
    expect(payload.aps["mutable-content"]).toBeUndefined();
    // Only the generic alert, the thread id and the sealed blob: no kind, ids or names.
    expect(Object.keys(payload).sort()).toEqual(["aps", "s"]);
    expect(Object.keys(payload.aps).sort()).toEqual(["alert", "sound", "thread-id"]);
    expect(c.body).not.toContain(reg.pushId);

    // Re-registering with the owner token moves the token in place; the desktop's secret keeps working.
    const again = await register(h, { ...reg, apnsToken: APNS_TOKEN_2, env: "production" });
    expect(again).toEqual(reg);
    expect((await push(h, reg, sec)).status).toBe(202);
    expect(h.calls[1]!.url).toBe(`https://api.push.apple.com/3/device/${APNS_TOKEN_2}`);

    // A wrong owner token gets a fresh registration instead.
    const other = await register(h, { pushId: reg.pushId, ownerToken: "x".repeat(43) });
    expect(other.pushId).not.toBe(reg.pushId);

    // Only hashes of bearer secrets are stored.
    const dump = JSON.stringify(await stored(reg.pushId));
    expect(dump).not.toContain(reg.ownerToken);
    expect(dump).not.toContain(sec.sendSecret);
    expect(dump).not.toContain(blob);
  });

  it("alert text is generic per kind", async () => {
    const h = await harness();
    const reg = await register(h);
    const sec = await mint(h, reg);
    const want: Record<string, string> = {
      approval: "An agent needs your approval",
      question: "An agent has a question",
      done: "An agent finished",
      error: "An agent hit an error",
    };
    for (const [kind, body] of Object.entries(want)) {
      expect((await push(h, reg, sec, { kind })).status).toBe(202);
      expect(JSON.parse(h.calls.at(-1)!.body).aps.alert.body).toBe(body);
    }
    expect((await push(h, reg, sec)).status).toBe(202);
    expect(JSON.parse(h.calls.at(-1)!.body).aps.alert.body).toBe("sai-rs needs you");
    expect((await push(h, reg, sec, { kind: "My project finished" })).status).toBe(400);
  });

  it("bad_secret_401", async () => {
    const h = await harness();
    const reg = await register(h);
    await mint(h, reg);
    const res = await push(h, reg, { secretId: "", sendSecret: "q".repeat(43) });
    expect(res.status).toBe(401);
    expect(await res.json()).toEqual({ error: "unauthorized" });
    expect(h.calls).toHaveLength(0);
    // Minting a secret needs the owner token.
    expect((await h.call("POST", "/v1/secrets", { pushId: reg.pushId, ownerToken: "z".repeat(43) })).status).toBe(401);
    // An unknown pushId is 404.
    const unknown = await h.call("POST", "/v1/push", {
      pushId: "A".repeat(22),
      sendSecret: "q".repeat(43),
      sealed: sealed(),
    });
    expect(unknown.status).toBe(404);
  });

  it("apns_410_deletes", async () => {
    const h = await harness();
    const reg = await register(h);
    const sec = await mint(h, reg);
    h.reply = { status: 410, body: JSON.stringify({ reason: "Unregistered" }) };
    const res = await push(h, reg, sec);
    expect(res.status).toBe(410);
    expect(await res.json()).toEqual({ error: "unregistered", reason: "Unregistered" });
    expect(await stored(reg.pushId)).toEqual({});
    h.reply = { status: 200 };
    expect((await push(h, reg, sec)).status).toBe(404);

    // BadDeviceToken also deletes; other APNs errors do not.
    const reg2 = await register(h);
    const sec2 = await mint(h, reg2);
    h.reply = { status: 500, body: JSON.stringify({ reason: "InternalServerError" }) };
    expect((await push(h, reg2, sec2)).status).toBe(502);
    h.reply = { status: 400, body: JSON.stringify({ reason: "BadDeviceToken" }) };
    expect((await push(h, reg2, sec2)).status).toBe(410);
    expect(await stored(reg2.pushId)).toEqual({});
  });

  it("rate_limits", async () => {
    const pushLimiter = countingLimiter(30);
    const registerLimiter = countingLimiter(10);
    const h = await harness({ pushLimiter, registerLimiter });
    const ip = { "cf-connecting-ip": "203.0.113.7" };
    let reg: Reg | undefined;
    for (let i = 0; i < 10; i++) {
      const res = await h.call("POST", "/v1/register", { apnsToken: APNS_TOKEN, env: "sandbox" }, ip);
      expect(res.status).toBe(200);
      reg = (await res.json()) as Reg;
    }
    const over = await h.call("POST", "/v1/register", { apnsToken: APNS_TOKEN, env: "sandbox" }, ip);
    expect(over.status).toBe(429);
    expect(registerLimiter.keys.every((k) => k === "203.0.113.7")).toBe(true);

    const sec = await mint(h, reg!);
    for (let i = 0; i < 30; i++) expect((await push(h, reg!, sec)).status).toBe(202);
    expect((await push(h, reg!, sec)).status).toBe(429);
    expect(h.calls).toHaveLength(30);
    expect(pushLimiter.keys.every((k) => k === reg!.pushId)).toBe(true);
  });

  it("sealed_over_limit_413", async () => {
    const h = await harness();
    const reg = await register(h);
    const sec = await mint(h, reg);
    const big = "A".repeat(3504);
    const res = await push(h, reg, sec, { sealed: big });
    expect(res.status).toBe(413);
    expect(await res.json()).toEqual({ error: "sealed_too_large" });
    // A whole body over 8 KB is refused before parsing.
    expect((await push(h, reg, sec, { pad: "x".repeat(9000) })).status).toBe(413);
    // Malformed blobs are 400.
    expect((await push(h, reg, sec, { sealed: "not base64!" })).status).toBe(400);
    expect((await push(h, reg, sec, { sealed: "AAAA" })).status).toBe(400);
    expect(h.calls).toHaveLength(0);
  });

  it("revoked_secret_stops", async () => {
    const h = await harness();
    const reg = await register(h);
    const keep = await mint(h, reg);
    const sec = await mint(h, reg);
    expect((await push(h, reg, sec)).status).toBe(202);
    expect((await h.call("DELETE", "/v1/secrets", { ...reg, secretId: sec.secretId })).status).toBe(200);
    expect((await push(h, reg, sec)).status).toBe(401);
    expect((await push(h, reg, keep)).status).toBe(202);

    // Unregistering removes the registration and every secret.
    expect((await h.call("DELETE", "/v1/register", { pushId: reg.pushId, ownerToken: "y".repeat(43) })).status).toBe(401);
    expect((await h.call("DELETE", "/v1/register", reg)).status).toBe(200);
    expect(await stored(reg.pushId)).toEqual({});
    expect((await push(h, reg, keep)).status).toBe(404);
  });

  it("caps secrets per registration", async () => {
    const h = await harness();
    const reg = await register(h);
    for (let i = 0; i < 32; i++) await mint(h, reg);
    expect((await h.call("POST", "/v1/secrets", reg)).status).toBe(409);
  });

  it("503 until the APNs secrets are set", async () => {
    const h = await harness({ apns: false });
    const reg = await register(h);
    const sec = await mint(h, reg);
    const res = await push(h, reg, sec);
    expect(res.status).toBe(503);
    expect(await res.json()).toEqual({ error: "apns_not_configured" });
  });

  it("rejects malformed register input", async () => {
    const h = await harness();
    for (const body of [
      { apnsToken: "not-hex", env: "sandbox" },
      { apnsToken: APNS_TOKEN, env: "staging" },
      { apnsToken: 123, env: "sandbox" },
    ]) {
      expect((await h.call("POST", "/v1/register", body)).status).toBe(400);
    }
    expect((await h.call("POST", "/v1/register", "{not json")).status).toBe(400);
  });

  it("is routed by the worker", async () => {
    const res = await exports.default.fetch("https://relay.test/v1/push", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ pushId: "B".repeat(22), sendSecret: "q".repeat(43), sealed: sealed() }),
    });
    expect(res.status).toBe(404);
    expect(await res.json()).toEqual({ error: "unknown_push_id" });
    expect((await exports.default.fetch("https://relay.test/v1/push")).status).toBe(404);
  });

  it("per-IP limit gates the routes that wake a registration", async () => {
    const ipLimiter = countingLimiter(3);
    const h = await harness({ ipLimiter });
    const reg = await register(h);
    const ip = { "cf-connecting-ip": "198.51.100.9" };
    const random = () => ({ pushId: crypto.randomUUID().replace(/-/g, "").slice(0, 22), sendSecret: "q".repeat(43), sealed: sealed() });
    for (let i = 0; i < 3; i++) expect((await h.call("POST", "/v1/push", random(), ip)).status).toBe(404);
    expect((await h.call("POST", "/v1/push", random(), ip)).status).toBe(429);
    // The same IP is also refused on the owner routes, before any object is touched.
    expect((await h.call("POST", "/v1/secrets", reg, ip)).status).toBe(429);
    expect((await h.call("DELETE", "/v1/secrets", { ...reg, secretId: "A".repeat(22) }, ip)).status).toBe(429);
    expect((await h.call("DELETE", "/v1/register", reg, ip)).status).toBe(429);
    expect(ipLimiter.keys.every((k) => k === "198.51.100.9")).toBe(true);
    // Another IP is unaffected, and register is not gated by it.
    expect((await h.call("POST", "/v1/secrets", reg, { "cf-connecting-ip": "198.51.100.10" })).status).toBe(200);
    expect(ipLimiter.keys).toHaveLength(8);
  });

  it("registrations expire 180 days after the last register", async () => {
    const h = await harness();
    const reg = await register(h);
    expect(await alarmAt(reg.pushId)).toBe(h.clock + REGISTRATION_TTL_MS);
    // Re-registering refreshes the expiry.
    h.clock += 1000;
    await register(h, { ...reg });
    expect(await alarmAt(reg.pushId)).toBe(h.clock + REGISTRATION_TTL_MS);
    // An alarm firing early (not yet due) keeps it and reschedules.
    const stub = env.PUSH.get(env.PUSH.idFromName(reg.pushId));
    expect(await runDurableObjectAlarm(stub)).toBe(true);
    expect(await stored(reg.pushId)).toHaveProperty("reg");
    expect(await alarmAt(reg.pushId)).toBe(h.clock + REGISTRATION_TTL_MS);

    // Once due, the alarm deletes the registration and its secrets. Backdate
    // a live one (with a secret) and fire its alarm.
    const old = await register(h);
    await mint(h, old);
    const oldStub = env.PUSH.get(env.PUSH.idFromName(old.pushId));
    await runInDurableObject(oldStub, async (_obj, state) => {
      const r = (await state.storage.get<Record<string, unknown>>("reg"))!;
      await state.storage.put("reg", { ...r, updatedAt: Date.now() - REGISTRATION_TTL_MS - 60_000 });
    });
    expect(await runDurableObjectAlarm(oldStub)).toBe(true);
    expect(await stored(old.pushId)).toEqual({});
    expect(await alarmAt(old.pushId)).toBeNull();
    expect((await h.call("POST", "/v1/secrets", old)).status).toBe(404);
  });

  it("provider JWT is ES256, verifies, and is reused across pushes", async () => {
    const h = await harness();
    const reg = await register(h);
    const sec = await mint(h, reg);
    expect((await push(h, reg, sec)).status).toBe(202);
    expect((await push(h, reg, sec)).status).toBe(202);
    const jwt = jwtOf(h.calls[0]!);
    expect(jwtOf(h.calls[1]!)).toBe(jwt);

    const [header, claims, sig] = jwt.split(".") as [string, string, string];
    const dec = (p: string) => JSON.parse(new TextDecoder().decode(unb64url(p)));
    expect(dec(header)).toEqual({ alg: "ES256", kid: "KEYID12345" });
    expect(dec(claims)).toEqual({ iss: "TEAMID6789", iat: Math.floor(h.clock / 1000) });
    const ok = await crypto.subtle.verify(
      { name: "ECDSA", hash: "SHA-256" },
      h.publicKey!,
      unb64url(sig),
      new TextEncoder().encode(`${header}.${claims}`),
    );
    expect(ok).toBe(true);

    // Still the same token 49 minutes later; a fresh one after 50.
    h.clock += 49 * 60_000;
    expect((await push(h, reg, sec)).status).toBe(202);
    expect(jwtOf(h.calls[2]!)).toBe(jwt);
    h.clock += 2 * 60_000;
    expect((await push(h, reg, sec)).status).toBe(202);
    expect(jwtOf(h.calls[3]!)).not.toBe(jwt);
  });

  it("ExpiredProviderToken re-signs, but not within 20 minutes", async () => {
    const h = await harness();
    const reg = await register(h);
    const sec = await mint(h, reg);
    expect((await push(h, reg, sec)).status).toBe(202);
    const first = jwtOf(h.calls[0]!);

    h.clock += 5 * 60_000;
    h.reply = { status: 403, body: JSON.stringify({ reason: "ExpiredProviderToken" }) };
    const res = await push(h, reg, sec);
    expect(res.status).toBe(502);
    expect(await res.json()).toEqual({ error: "apns_error", reason: "ExpiredProviderToken" });
    h.reply = { status: 200 };
    // Marked stale, but only 5-19 minutes old: still reused.
    h.clock += 14 * 60_000;
    expect((await push(h, reg, sec)).status).toBe(202);
    expect(jwtOf(h.calls[2]!)).toBe(first);
    // Past 20 minutes a stale token is re-signed (well before the 50-minute TTL).
    h.clock += 2 * 60_000;
    expect((await push(h, reg, sec)).status).toBe(202);
    expect(jwtOf(h.calls[3]!)).not.toBe(first);

    // InvalidProviderToken is not fixed by re-signing: the token is kept.
    const current = jwtOf(h.calls[3]!);
    h.clock += 25 * 60_000;
    h.reply = { status: 403, body: JSON.stringify({ reason: "InvalidProviderToken" }) };
    expect((await push(h, reg, sec)).status).toBe(502);
    h.reply = { status: 200 };
    h.clock += 1000;
    expect((await push(h, reg, sec)).status).toBe(202);
    expect(jwtOf(h.calls[5]!)).toBe(current);
  });
});
