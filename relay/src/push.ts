import { DurableObject } from "cloudflare:workers";

// sai-rs push relay. Maps an opaque pushId to the phone's APNs device token
// and forwards sealed blobs (AES-256-GCM, keyed between the phone and the
// desktop) that it cannot read. The APNs alert text is generic per kind, so
// neither the relay nor Apple sees project, chat or machine names. Nothing is
// logged: no bodies, tokens, secrets, ids or IPs.
//
// Storage is one SQLite-backed Durable Object per pushId (`PUSH`), holding the
// registration and the hashes of its send secrets.

export const APNS_TOPIC = "com.project96.sairs";
export const ALERT_TITLE = "sai-rs";
export const ALERT_BODY: Record<string, string> = {
  approval: "An agent needs your approval",
  question: "An agent has a question",
  done: "An agent finished",
  error: "An agent hit an error",
};
export const FALLBACK_BODY = "sai-rs needs you";

export const MAX_BODY_BYTES = 8 * 1024;
export const MAX_SEALED_CHARS = 3500;
export const MAX_SECRETS = 32;
const JWT_TTL_MS = 50 * 60_000;
/**
 * APNs answers TooManyProviderTokenUpdates if a key is re-signed more often
 * than every 20 minutes, so a token is kept at least this long, even after an
 * ExpiredProviderToken (those pushes get 502 until the window passes).
 */
const JWT_MIN_RESIGN_MS = 20 * 60_000;
/** A registration not refreshed for this long is deleted (the phone re-registers on launch). */
export const REGISTRATION_TTL_MS = 180 * 24 * 60 * 60_000;
/** APNs keeps an undelivered notification for at most this long. */
const APNS_EXPIRATION_S = 60 * 60;

const ID_RE = /^[A-Za-z0-9_-]{22}$/; // 16 random bytes, base64url (pushId, secretId)
const TOKEN_RE = /^[A-Za-z0-9_-]{43}$/; // 32 random bytes, base64url (ownerToken, sendSecret)
const APNS_TOKEN_RE = /^[0-9a-fA-F]{64,200}$/;
const BASE64_RE = /^[A-Za-z0-9+/]+={0,2}$/;
const REASON_RE = /^[A-Za-z]{1,64}$/;

export type ApnsEnv = "sandbox" | "production";

/** Shape of the Workers rate-limit binding. */
export interface Limiter {
  limit(opts: { key: string }): Promise<{ success: boolean }>;
}

export interface PushEnv {
  PUSH: DurableObjectNamespace<PushRegistration>;
  APNS_KEY_P8?: string;
  APNS_KEY_ID?: string;
  APNS_TEAM_ID?: string;
}

export interface PushDeps {
  fetch: typeof fetch;
  now: () => number;
  pushLimiter?: Limiter;
  registerLimiter?: Limiter;
  /** Coarse per-IP limit on routes that wake a registration's Durable Object. */
  ipLimiter?: Limiter;
}

interface Registration {
  ownerHash: string;
  apnsToken: string;
  env: ApnsEnv;
  createdAt: number;
  updatedAt: number;
}

interface Secret {
  secretHash: string;
  createdAt: number;
}

const REG = "reg";
const SECRET = "s:";

/** One registration and its send secrets. Only hashes of bearer secrets are stored. */
export class PushRegistration extends DurableObject {
  async get(): Promise<Registration | null> {
    return (await this.ctx.storage.get<Registration>(REG)) ?? null;
  }

  async create(r: Registration): Promise<void> {
    await this.ctx.storage.put(REG, r);
    await this.ctx.storage.setAlarm(r.updatedAt + REGISTRATION_TTL_MS);
  }

  /** Moves the token in place and pushes the expiry out again. */
  async update(apnsToken: string, env: ApnsEnv, now: number): Promise<void> {
    const r = await this.get();
    if (!r) return;
    await this.ctx.storage.put(REG, { ...r, apnsToken, env, updatedAt: now });
    await this.ctx.storage.setAlarm(now + REGISTRATION_TTL_MS);
  }

  /** Deletes the registration and all of its secrets. */
  async remove(): Promise<void> {
    await this.ctx.storage.deleteAlarm();
    await this.ctx.storage.deleteAll();
  }

  /** Expiry: deletes a registration not refreshed within REGISTRATION_TTL_MS. */
  async alarm(): Promise<void> {
    const r = await this.get();
    if (!r) return this.remove();
    const due = r.updatedAt + REGISTRATION_TTL_MS;
    if (Date.now() >= due) await this.remove();
    else await this.ctx.storage.setAlarm(due);
  }

  /** Deletes everything only if the registration still points at `apnsToken` (the phone may have re-registered). */
  async removeIfToken(apnsToken: string): Promise<boolean> {
    const r = await this.get();
    if (!r || r.apnsToken !== apnsToken) return false;
    await this.remove();
    return true;
  }

  async secretHashes(): Promise<string[]> {
    const m = await this.ctx.storage.list<Secret>({ prefix: SECRET });
    return [...m.values()].map((s) => s.secretHash);
  }

  /** Adds a secret unless the registration is gone or already has `max`. */
  async addSecret(secretId: string, s: Secret, max: number): Promise<"ok" | "full" | "gone"> {
    if (!(await this.get())) return "gone";
    const m = await this.ctx.storage.list({ prefix: SECRET });
    if (m.size >= max) return "full";
    await this.ctx.storage.put(SECRET + secretId, s);
    return "ok";
  }

  async deleteSecret(secretId: string): Promise<void> {
    await this.ctx.storage.delete(SECRET + secretId);
  }
}

// ---- helpers ----

const enc = new TextEncoder();

function b64url(bytes: Uint8Array): string {
  let bin = "";
  for (const b of bytes) bin += String.fromCharCode(b);
  return btoa(bin).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

function randomB64url(n: number): string {
  const b = new Uint8Array(n);
  crypto.getRandomValues(b);
  return b64url(b);
}

async function sha256Hex(s: string): Promise<string> {
  const d = new Uint8Array(await crypto.subtle.digest("SHA-256", enc.encode(s)));
  let out = "";
  for (const b of d) out += b.toString(16).padStart(2, "0");
  return out;
}

/** Constant-time compare for equal-length hex digests. */
function sameHash(a: string, b: string): boolean {
  const x = enc.encode(a);
  const y = enc.encode(b);
  let diff = x.length ^ y.length;
  for (let i = 0; i < Math.max(x.length, y.length); i++) diff |= (x[i] ?? 0) ^ (y[i] ?? 0);
  return diff === 0;
}

class HttpError extends Error {
  constructor(
    readonly status: number,
    readonly body: Record<string, unknown>,
  ) {
    super(String(body.error));
  }
}

const bad = (field: string) => new HttpError(400, { error: "invalid", field });

function json(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
}

async function readJson(req: Request): Promise<Record<string, unknown>> {
  if (Number(req.headers.get("content-length") ?? "0") > MAX_BODY_BYTES) {
    throw new HttpError(413, { error: "too_large" });
  }
  const chunks: Uint8Array[] = [];
  let total = 0;
  if (req.body) {
    const reader = req.body.getReader();
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      total += value.byteLength;
      if (total > MAX_BODY_BYTES) {
        await reader.cancel();
        throw new HttpError(413, { error: "too_large" });
      }
      chunks.push(value);
    }
  }
  const buf = new Uint8Array(total);
  let off = 0;
  for (const c of chunks) {
    buf.set(c, off);
    off += c.byteLength;
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(new TextDecoder().decode(buf));
  } catch {
    throw new HttpError(400, { error: "bad_json" });
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) throw new HttpError(400, { error: "bad_json" });
  return parsed as Record<string, unknown>;
}

function str(body: Record<string, unknown>, field: string, re: RegExp): string {
  const v = body[field];
  if (typeof v !== "string" || !re.test(v)) throw bad(field);
  return v;
}

function optStr(body: Record<string, unknown>, field: string, re: RegExp): string | undefined {
  return body[field] === undefined || body[field] === null ? undefined : str(body, field, re);
}

/** Fails open: a limiter outage must not take pushes down. */
async function limited(limiter: Limiter | undefined, key: string): Promise<boolean> {
  if (!limiter) return false;
  try {
    return !(await limiter.limit({ key })).success;
  } catch {
    return false;
  }
}

/** Checked first on every route that wakes a registration's object, so random pushIds can't wake them unbounded. */
async function ipGate(req: Request, deps: PushDeps): Promise<void> {
  const ip = req.headers.get("cf-connecting-ip") ?? "unknown";
  if (await limited(deps.ipLimiter, ip)) throw new HttpError(429, { error: "rate_limited" });
}

const stub = (env: PushEnv, pushId: string) => env.PUSH.get(env.PUSH.idFromName(pushId));

async function authOwner(env: PushEnv, pushId: string, ownerToken: string) {
  const s = stub(env, pushId);
  const reg = await s.get();
  if (!reg) throw new HttpError(404, { error: "unknown_push_id" });
  if (!sameHash(await sha256Hex(ownerToken), reg.ownerHash)) throw new HttpError(401, { error: "unauthorized" });
  return s;
}

// ---- APNs ----

// Module-scope cache: an isolate signs at most one provider token per 50 minutes.
let jwtCache: { cfg: string; jwt: string; issuedAt: number; stale: boolean } | null = null;

/** Test-only: forget the cached provider token. */
export function _resetJwtCache(): void {
  jwtCache = null;
}

function pemToDer(pem: string): Uint8Array {
  const body = pem
    .replace(/-----BEGIN [A-Z ]+-----/, "")
    .replace(/-----END [A-Z ]+-----/, "")
    .replace(/\\[nr]/g, "") // a .p8 stored with literal "\n" escapes
    .replace(/\s+/g, "");
  return Uint8Array.from(atob(body), (c) => c.charCodeAt(0));
}

interface ApnsConfig {
  p8: string;
  keyId: string;
  teamId: string;
}

/** ES256 provider token, cached for 50 minutes and never re-signed within 20. */
async function apnsJwt(cfg: ApnsConfig, nowMs: number): Promise<string> {
  const tag = `${cfg.keyId}\n${cfg.teamId}\n${cfg.p8}`;
  if (jwtCache && jwtCache.cfg === tag && nowMs >= jwtCache.issuedAt) {
    const age = nowMs - jwtCache.issuedAt;
    if (age < JWT_MIN_RESIGN_MS || (!jwtCache.stale && age < JWT_TTL_MS)) return jwtCache.jwt;
  }
  const key = await crypto.subtle.importKey("pkcs8", pemToDer(cfg.p8), { name: "ECDSA", namedCurve: "P-256" }, false, [
    "sign",
  ]);
  const header = b64url(enc.encode(JSON.stringify({ alg: "ES256", kid: cfg.keyId })));
  const claims = b64url(enc.encode(JSON.stringify({ iss: cfg.teamId, iat: Math.floor(nowMs / 1000) })));
  const input = `${header}.${claims}`;
  // WebCrypto ECDSA returns raw r||s, which is the JWS ES256 signature form.
  const sig = new Uint8Array(await crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, key, enc.encode(input)));
  const jwt = `${input}.${b64url(sig)}`;
  jwtCache = { cfg: tag, jwt, issuedAt: nowMs, stale: false };
  return jwt;
}

/** The APNs payload: generic alert text for the kind, a thread id and the sealed blob. Nothing else. */
async function apnsBody(pushId: string, sealed: string, kind: string | undefined): Promise<string> {
  return JSON.stringify({
    aps: {
      alert: { title: ALERT_TITLE, body: kind && Object.hasOwn(ALERT_BODY, kind) ? ALERT_BODY[kind] : FALLBACK_BODY },
      sound: "default",
      "thread-id": (await sha256Hex(pushId)).slice(0, 16),
    },
    s: sealed,
  });
}

type ApnsOutcome =
  | { kind: "ok" }
  | { kind: "gone"; reason: string }
  | { kind: "error"; reason: string }
  | { kind: "unreachable" };

async function sendApns(
  f: typeof fetch,
  jwt: string,
  reg: Registration,
  body: string,
  nowMs: number,
): Promise<ApnsOutcome> {
  const host = reg.env === "production" ? "api.push.apple.com" : "api.sandbox.push.apple.com";
  let res: Response;
  try {
    res = await f(`https://${host}/3/device/${reg.apnsToken}`, {
      method: "POST",
      headers: {
        authorization: `bearer ${jwt}`,
        "apns-push-type": "alert",
        "apns-topic": APNS_TOPIC,
        "apns-priority": "10",
        "apns-expiration": String(Math.floor(nowMs / 1000) + APNS_EXPIRATION_S),
        "content-type": "application/json",
      },
      body,
    });
  } catch {
    return { kind: "unreachable" };
  }
  if (res.status === 200) {
    await res.body?.cancel();
    return { kind: "ok" };
  }
  let reason = "Unknown";
  try {
    const parsed = (await res.json()) as { reason?: unknown };
    if (typeof parsed.reason === "string" && REASON_RE.test(parsed.reason)) reason = parsed.reason;
  } catch {
    // non-JSON error body
  }
  if (res.status === 410) return { kind: "gone", reason };
  if (res.status === 400 && (reason === "BadDeviceToken" || reason === "DeviceTokenNotForTopic")) {
    return { kind: "gone", reason };
  }
  // Re-signing can't fix InvalidProviderToken (wrong key or team), only an expired token.
  if (res.status === 403 && reason === "ExpiredProviderToken" && jwtCache) jwtCache.stale = true;
  return { kind: "error", reason };
}

// ---- routes ----

async function register(req: Request, env: PushEnv, deps: PushDeps): Promise<Response> {
  const ip = req.headers.get("cf-connecting-ip") ?? "unknown";
  if (await limited(deps.registerLimiter, ip)) throw new HttpError(429, { error: "rate_limited" });
  const body = await readJson(req);
  const apnsToken = str(body, "apnsToken", APNS_TOKEN_RE).toLowerCase();
  const apnsEnv = body.env;
  if (apnsEnv !== "sandbox" && apnsEnv !== "production") throw bad("env");
  const pushId = optStr(body, "pushId", ID_RE);
  const ownerToken = optStr(body, "ownerToken", TOKEN_RE);
  const now = deps.now();

  if (pushId && ownerToken) {
    const s = stub(env, pushId);
    const reg = await s.get();
    if (reg && sameHash(await sha256Hex(ownerToken), reg.ownerHash)) {
      await s.update(apnsToken, apnsEnv, now);
      return json(200, { pushId, ownerToken });
    }
  }
  const fresh = { pushId: randomB64url(16), ownerToken: randomB64url(32) };
  await stub(env, fresh.pushId).create({
    ownerHash: await sha256Hex(fresh.ownerToken),
    apnsToken,
    env: apnsEnv,
    createdAt: now,
    updatedAt: now,
  });
  return json(200, fresh);
}

async function unregister(req: Request, env: PushEnv, deps: PushDeps): Promise<Response> {
  await ipGate(req, deps);
  const body = await readJson(req);
  const s = await authOwner(env, str(body, "pushId", ID_RE), str(body, "ownerToken", TOKEN_RE));
  await s.remove();
  return json(200, { ok: true });
}

async function createSecret(req: Request, env: PushEnv, deps: PushDeps): Promise<Response> {
  await ipGate(req, deps);
  const body = await readJson(req);
  // Any other field (an older phone's `label`) is ignored and never stored.
  const s = await authOwner(env, str(body, "pushId", ID_RE), str(body, "ownerToken", TOKEN_RE));
  const secretId = randomB64url(16);
  const sendSecret = randomB64url(32);
  const added = await s.addSecret(secretId, { secretHash: await sha256Hex(sendSecret), createdAt: deps.now() }, MAX_SECRETS);
  if (added === "gone") throw new HttpError(404, { error: "unknown_push_id" });
  if (added === "full") throw new HttpError(409, { error: "too_many_secrets" });
  return json(200, { secretId, sendSecret });
}

async function deleteSecret(req: Request, env: PushEnv, deps: PushDeps): Promise<Response> {
  await ipGate(req, deps);
  const body = await readJson(req);
  const pushId = str(body, "pushId", ID_RE);
  const ownerToken = str(body, "ownerToken", TOKEN_RE);
  const secretId = str(body, "secretId", ID_RE);
  const s = await authOwner(env, pushId, ownerToken);
  await s.deleteSecret(secretId); // idempotent
  return json(200, { ok: true });
}

async function pushRoute(req: Request, env: PushEnv, deps: PushDeps): Promise<Response> {
  await ipGate(req, deps);
  const body = await readJson(req);
  const pushId = str(body, "pushId", ID_RE);
  const sendSecret = str(body, "sendSecret", TOKEN_RE);
  const sealed = body.sealed;
  if (typeof sealed !== "string") throw bad("sealed");
  if (sealed.length > MAX_SEALED_CHARS) throw new HttpError(413, { error: "sealed_too_large" });
  // nonce(12) + tag(16) = 28 bytes at least, i.e. 40 base64 chars.
  if (sealed.length < 40 || sealed.length % 4 !== 0 || !BASE64_RE.test(sealed)) throw bad("sealed");
  const kind = body.kind;
  if (kind !== undefined && (typeof kind !== "string" || !Object.hasOwn(ALERT_BODY, kind))) throw bad("kind");

  if (await limited(deps.pushLimiter, pushId)) throw new HttpError(429, { error: "rate_limited" });

  const s = stub(env, pushId);
  const reg = await s.get();
  if (!reg) throw new HttpError(404, { error: "unknown_push_id" });
  const hash = await sha256Hex(sendSecret);
  let ok = false;
  // No early exit: every stored hash is compared.
  for (const h of await s.secretHashes()) if (sameHash(hash, h)) ok = true;
  if (!ok) throw new HttpError(401, { error: "unauthorized" });

  if (!env.APNS_KEY_P8 || !env.APNS_KEY_ID || !env.APNS_TEAM_ID) {
    throw new HttpError(503, { error: "apns_not_configured" });
  }
  let jwt: string;
  try {
    jwt = await apnsJwt({ p8: env.APNS_KEY_P8, keyId: env.APNS_KEY_ID, teamId: env.APNS_TEAM_ID }, deps.now());
  } catch {
    throw new HttpError(503, { error: "apns_key_invalid" });
  }

  const out = await sendApns(deps.fetch, jwt, reg, await apnsBody(pushId, sealed, kind as string | undefined), deps.now());
  switch (out.kind) {
    case "ok":
      return json(202, { ok: true });
    case "gone":
      await s.removeIfToken(reg.apnsToken);
      return json(410, { error: "unregistered", reason: out.reason });
    case "error":
      return json(502, { error: "apns_error", reason: out.reason });
    case "unreachable":
      return json(502, { error: "apns_unreachable" });
  }
}

type Handler = (req: Request, env: PushEnv, deps: PushDeps) => Promise<Response>;

const ROUTES: Record<string, Handler> = {
  "POST /v1/register": register,
  "DELETE /v1/register": unregister,
  "POST /v1/secrets": createSecret,
  "DELETE /v1/secrets": deleteSecret,
  "POST /v1/push": pushRoute,
};

/** Handles a push route, or returns null if the request is not one. */
export async function handlePush(req: Request, env: PushEnv, deps: PushDeps): Promise<Response | null> {
  const handler = ROUTES[`${req.method} ${new URL(req.url).pathname}`];
  if (!handler) return null;
  try {
    return await handler(req, env, deps);
  } catch (err) {
    return err instanceof HttpError ? json(err.status, err.body) : json(500, { error: "internal" });
  }
}
