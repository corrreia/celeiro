// The limits on signing in (src/sign-in.ts), on the Worker itself: Better
// Auth over a D1 database in node:sqlite.

import assert from "node:assert/strict";
import { DatabaseSync, type SQLInputValue } from "node:sqlite";
import { test } from "node:test";
import { type Auth, authFor, seenAt } from "../src/auth.ts";
import type { Env } from "../src/env.ts";
import worker from "../src/index.ts";
import { PER_CLIENT, PER_EMAIL, SIGN_IN_PATH, WINDOW_MS, signIn } from "../src/sign-in.ts";

/** As much of D1 as Better Auth and the API use, over SQLite. */
function d1(db: DatabaseSync) {
  const statement = (sql: string, args: unknown[] = []) => {
    const all = async () => {
      // D1 binds a boolean as an integer.
      const results = db.prepare(sql).all(...(args.map((a) => (typeof a === "boolean" ? Number(a) : a)) as SQLInputValue[]));
      const meta = db.prepare("SELECT changes() AS changes, last_insert_rowid() AS last_row_id").get();
      return { success: true, results, meta };
    };
    const first = async () => (await all()).results[0] ?? null;
    return { bind: (...a: unknown[]) => statement(sql, a), all, run: all, first };
  };
  return {
    prepare: (sql: string) => statement(sql),
    exec: async (sql: string) => (db.exec(sql), { count: 1, duration: 0 }),
    batch: async (statements: { all(): Promise<unknown> }[]) => {
      db.exec("BEGIN");
      try {
        const out = [];
        for (const s of statements) out.push(await s.all());
        db.exec("COMMIT");
        return out;
      } catch (e) {
        db.exec("ROLLBACK");
        throw e;
      }
    },
  };
}

const sqlite = new DatabaseSync(":memory:");
const env = { DB: d1(sqlite), BETTER_AUTH_SECRET: crypto.randomUUID() + crypto.randomUUID() } as unknown as Env;
const PASSWORD = "correct horse battery";
const ctx = await (await authFor(env, new URL("https://dash.example.com"))).$context;

async function user(email: string) {
  const u = await ctx.internalAdapter.createUser({ email, name: email, emailVerified: true }, { method: "admin" });
  await ctx.internalAdapter.linkAccount({ providerId: "credential", accountId: u.id, password: await ctx.password.hash(PASSWORD), userId: u.id });
  return email;
}

const JSON_TYPE = "application/json";
const FORM_TYPE = "application/x-www-form-urlencoded";
const json = (v: unknown) => JSON.stringify(v);
const form = (fields: string[][]) => new URLSearchParams(fields).toString();

/** A sign-in as the dashboard's Worker hands it over, behind a load balancer on https; from `ip`, as the router says. */
function post(body: BodyInit, type: string | null, ip?: string, scheme = "https"): Request {
  const headers = new Headers({ "x-forwarded-proto": scheme, origin: `${scheme}://dash.example.com` });
  if (type !== null) headers.set("content-type", type);
  if (ip !== undefined) headers.set("cf-connecting-ip", ip);
  return new Request(`http://dash.example.com${SIGN_IN_PATH}`, { method: "POST", headers, body });
}

const call = (req: Request) => worker.fetch(req as Parameters<typeof worker.fetch>[0], env);

/** Who the API says a sign-in's session cookie is, as the dashboard asks it. */
async function me(signedIn: Response, scheme = "https") {
  const cookie = (signedIn.headers.get("set-cookie") ?? "").split(";")[0];
  const res = await call(new Request("http://dash.example.com/client/v4/user", { headers: { "x-forwarded-proto": scheme, cookie } }));
  return res.ok ? ((await res.json()) as { result: { email: string } }).result.email : res.status;
}

test("an eleventh form sign-in at an email from one client gets 429, and another client still gets in", async (t) => {
  t.mock.timers.enable({ apis: ["Date"], now: Date.UTC(2026, 11, 20) });
  const email = await user("form@example.com");
  for (let i = 0; i < PER_CLIENT; i++) {
    const res = await call(post(form([["email", email], ["password", "wrong password"]]), FORM_TYPE, "203.0.113.1"));
    assert.equal(res.status, 401, `attempt ${i + 1}`);
    // Past Better Auth's own limit: three sign-ins in ten seconds.
    t.mock.timers.tick(10_000);
  }
  const refused = await call(post(json({ email: "FORM@example.com", password: PASSWORD }), JSON_TYPE, "203.0.113.1"));
  assert.equal(refused.status, 429, "even with the right password");
  assert.equal(((await refused.json()) as { code: string }).code, "TOO_MANY_ATTEMPTS");
  assert.equal(refused.headers.get("retry-after"), String(WINDOW_MS / 1000 - PER_CLIENT * 10));
  const other = await call(post(json({ email, password: PASSWORD }), JSON_TYPE, "203.0.113.2"));
  assert.equal(other.status, 200);
  assert.match(other.headers.get("set-cookie") ?? "", /^__Secure-better-auth\.session_token=[^;]+;.*; Secure/);
  assert.equal(await me(other), email);
});

test("a form's repeated email counts for the one Better Auth signs in: the last", async (t) => {
  t.mock.timers.enable({ apis: ["Date"], now: Date.UTC(2026, 11, 20) });
  const email = await user("repeat@example.com");
  const ok = await call(post(form([["email", "nobody@example.com"], ["email", email], ["password", PASSWORD]]), FORM_TYPE, "203.0.113.3"));
  assert.equal(ok.status, 200);
  for (let i = 0; i < PER_CLIENT; i++) {
    const res = await call(post(form([["email", "nobody@example.com"], ["email", email], ["password", "wrong password"]]), FORM_TYPE, "203.0.113.4"));
    assert.equal(res.status, 401, `attempt ${i + 1}`);
    t.mock.timers.tick(10_000);
  }
  assert.equal((await call(post(json({ email, password: PASSWORD }), JSON_TYPE, "203.0.113.4"))).status, 429);
});

test("a sign-in in another body than JSON or a form gets 415, and counts for nothing", async () => {
  const email = await user("plain@example.com");
  const bodies: [BodyInit, string | null][] = [
    [`email=${email}&password=wrong`, "text/plain"],
    [`--x\r\nContent-Disposition: form-data; name="email"\r\n\r\n${email}\r\n--x--\r\n`, "multipart/form-data; boundary=x"],
    [new TextEncoder().encode(json({ email, password: "wrong" })), null],
  ];
  for (let i = 0; i <= PER_CLIENT; i++) {
    const [body, type] = bodies[i % bodies.length];
    assert.equal((await call(post(body, type, "203.0.113.5"))).status, 415, `${type}`);
  }
  // Neither limit, ours nor Better Auth's three in ten seconds, saw them.
  assert.equal((await call(post(json({ email, password: PASSWORD }), "application/json; charset=utf-8", "203.0.113.5"))).status, 200);
});

test("a request's host and scheme leave nothing behind: one Better Auth for https and one for http", async () => {
  const instances = new Set<Auth>();
  for (let i = 0; i < 500; i++) {
    for (const proto of ["https", "http", "gopher", null]) {
      const req = new Request(`http://w${i}.example.com/api/auth/get-session`, { headers: proto ? { "x-forwarded-proto": proto } : {} });
      instances.add(await authFor(env, seenAt(req)));
    }
  }
  assert.equal(instances.size, 2);

  // Each host still gets its own URLs, and cookies are Secure only behind https.
  for (const host of ["dash.example.com", "api.example.com"]) {
    const res = await call(
      new Request(`http://${host}/api/auth/device/code`, {
        method: "POST",
        headers: { "content-type": JSON_TYPE, "x-forwarded-proto": "https", "cf-connecting-ip": "203.0.113.6" },
        body: json({ client_id: "celeiro-cli" }),
      }),
    );
    assert.equal(((await res.json()) as { verification_uri: string }).verification_uri, `https://${host}/device`);
  }
  const email = await user("http@example.com");
  const res = await call(post(json({ email, password: PASSWORD }), JSON_TYPE, "203.0.113.7", "http"));
  assert.equal(res.status, 200);
  assert.match(res.headers.get("set-cookie") ?? "", /^better-auth\.session_token=/);
  assert.doesNotMatch(res.headers.get("set-cookie") ?? "", /; Secure/);
  assert.equal(await me(res, "http"), email);
});

// The limits alone, with a Better Auth that lets the right password in: no
// passwords hashed, and the clock in the test's hands.

const T = Date.UTC(2027, 0, 1);
let reached = 0;
const auth = {
  handler: async (req: Request) => {
    reached++;
    return new Response(null, { status: ((await req.json()) as { password: string }).password === PASSWORD ? 200 : 401 });
  },
} as unknown as Auth;
const tryIn = async (email: string, ip: string | undefined, now: number, password = "wrong password") =>
  (await signIn(env, auth, post(json({ email, password }), JSON_TYPE, ip), now)).status;

test("one client can't lock another out, but an email takes fifty attempts from all of them", async () => {
  const email = "ceiling@example.com";
  const ip = (n: number) => `198.51.100.${n}`;
  reached = 0;
  for (let i = 0; i < PER_CLIENT; i++) assert.equal(await tryIn(email, ip(1), T), 401);
  assert.equal(await tryIn(email, ip(1), T), 429, "the client's limit");
  for (let c = 2; c <= PER_EMAIL / PER_CLIENT; c++) {
    for (let i = 0; i < PER_CLIENT; i++) assert.equal(await tryIn(email, ip(c), T), 401, `client ${c}, attempt ${i + 1}`);
  }
  assert.equal(await tryIn(email, ip(9), T, PASSWORD), 429, "the email's limit");
  assert.equal(await tryIn("other@example.com", ip(9), T), 401, "another email");
  assert.equal(reached, PER_EMAIL + 1, "nothing refused reached Better Auth");
});

test("a sign-in that succeeds forgives its own client's attempts, not the others'", async () => {
  const email = "forgive@example.com";
  for (let i = 0; i < PER_CLIENT - 1; i++) await tryIn(email, "198.51.100.10", T);
  for (let i = 0; i < 5; i++) await tryIn(email, "198.51.100.11", T);
  assert.equal(await tryIn(email, "198.51.100.10", T, PASSWORD), 200);
  for (let i = 0; i < PER_CLIENT; i++) assert.equal(await tryIn(email, "198.51.100.10", T), 401, `attempt ${i + 1} after`);
  for (let i = 0; i < 5; i++) assert.equal(await tryIn(email, "198.51.100.11", T), 401);
  assert.equal(await tryIn(email, "198.51.100.11", T), 429);
});

test("a client is an address, an IPv6 one by its /64, or one for every call that names none", async () => {
  const v6 = "ipv6@example.com";
  for (let i = 0; i < PER_CLIENT; i++) assert.equal(await tryIn(v6, `2001:db8:0:1::${i + 1}`, T), 401);
  assert.equal(await tryIn(v6, "2001:db8:0:1:ffff::1", T), 429);
  assert.equal(await tryIn(v6, "2001:db8:0:2::1", T), 401);

  const unnamed = "binding@example.com";
  const none = [undefined, "not an address", "192.0.2.1, 192.0.2.2"];
  for (let i = 0; i < PER_CLIENT; i++) assert.equal(await tryIn(unnamed, none[i % none.length], T), 401);
  for (const ip of none) assert.equal(await tryIn(unnamed, ip, T), 429, `${ip}`);
  assert.equal(await tryIn(unnamed, "192.0.2.1", T), 401);
});

test("attempts older than the window go at the next sign-in", async () => {
  const rows = () => sqlite.prepare("SELECT email, client, count FROM celeiro_sign_ins WHERE email LIKE '%@old.example.com' ORDER BY email").all().map((r) => ({ ...r }));
  for (let i = 0; i < PER_CLIENT; i++) await tryIn("a@old.example.com", "198.51.100.20", T);
  assert.equal(await tryIn("a@old.example.com", "198.51.100.20", T + WINDOW_MS - 1), 429);
  assert.deepEqual(rows(), [{ email: "a@old.example.com", client: "198.51.100.20", count: PER_CLIENT }]);
  assert.equal(await tryIn("b@old.example.com", "198.51.100.21", T + WINDOW_MS), 401);
  assert.deepEqual(rows(), [{ email: "b@old.example.com", client: "198.51.100.21", count: 1 }]);
  assert.equal(await tryIn("a@old.example.com", "198.51.100.20", T + WINDOW_MS), 401);
});
