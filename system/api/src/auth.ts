// Who is calling: Better Auth, with its tables in the Worker's D1 database.
// People sign in with an email and a password; the CLI signs in through the
// device flow and then holds an API token (an API key, sent as Cloudflare's
// tokens are: `Authorization: Bearer`). Nobody signs up: the first admin is
// made with the setup token, the rest by an admin.

import { apiKey } from "@better-auth/api-key";
import { betterAuth } from "better-auth";
import { getMigrations } from "better-auth/db/migration";
import { admin, bearer, deviceAuthorization } from "better-auth/plugins";
import type { Env } from "./env.ts";
import { ApiError, CODE } from "./http.ts";

/** The device flow's client: the CLI. */
export const CLI_CLIENT = "celeiro-cli";
/** What API tokens start with, which tells them from session tokens. */
export const TOKEN_PREFIX = "cel_";

/** Where the router puts the client's address (crates/celeiro-router). */
export const CLIENT_IP_HEADER = "cf-connecting-ip";

/**
 * The URL people reach this request at. TLS ends at the load balancer, so
 * the scheme is the one it says it saw. The host is the request's: the API's
 * own, or the dashboard's, which hands its /api/auth and /client/v4 here.
 */
export function seenAt(req: Request): URL {
  const url = new URL(req.url);
  const proto = req.headers.get("x-forwarded-proto")?.split(",")[0].trim();
  if (proto === "https" || proto === "http") url.protocol = proto;
  return url;
}

function options(env: Env, secure: boolean) {
  return {
    database: env.DB,
    secret: env.BETTER_AUTH_SECRET,
    // No baseURL: Better Auth takes it from each request's URL, the one
    // people reached (seenAt), so one instance serves every host.
    basePath: "/api/auth",
    trustedOrigins: (env.TRUSTED_ORIGINS ?? "").split(",").map((o) => o.trim()).filter(Boolean),
    emailAndPassword: { enabled: true, disableSignUp: true, minPasswordLength: 12 },
    // Better Auth limits only when NODE_ENV is "production", which workerd
    // does not set; and in memory, which is each node's own. In D1 the
    // nodes share it.
    rateLimit: { enabled: true, storage: "database" as const },
    advanced: { useSecureCookies: secure, ipAddress: { ipAddressHeaders: [CLIENT_IP_HEADER] } },
    plugins: [
      admin(),
      bearer(),
      apiKey({ defaultPrefix: TOKEN_PREFIX, rateLimit: { enabled: false } }),
      deviceAuthorization({ verificationUri: "/device", validateClient: (id: string) => id === CLI_CLIENT }),
    ],
  };
}

function build(env: Env, secure: boolean) {
  return betterAuth(options(env, secure));
}
export type Auth = ReturnType<typeof build>;

/** Better Auth for people on https, whose cookies are Secure, and for those on http. */
const instances: { https?: Auth; http?: Auth } = {};
let migrated: Promise<void> | undefined;

/** Better Auth for a request people reached at `seen`, its tables made or brought up to date first. */
export async function authFor(env: Env, seen: URL): Promise<Auth> {
  migrated ??= (async () => {
    await env.DB.exec("CREATE TABLE IF NOT EXISTS celeiro_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)");
    await env.DB.exec(
      "CREATE TABLE IF NOT EXISTS celeiro_sign_ins (email TEXT NOT NULL, client TEXT NOT NULL, count INTEGER NOT NULL, since INTEGER NOT NULL, PRIMARY KEY (email, client))",
    );
    const m = await getMigrations(options(env, false));
    if (m.toBeCreated.length || m.toBeAdded.length) await m.runMigrations();
  })();
  try {
    await migrated;
  } catch (e) {
    migrated = undefined;
    throw e;
  }
  return seen.protocol === "https:" ? (instances.https ??= build(env, true)) : (instances.http ??= build(env, false));
}

export interface Caller {
  id: string;
  email: string;
  name: string;
  admin: boolean;
  /** How the request proved it: a token or session in `Authorization`, or the session cookie. */
  via: "token" | "bearer" | "cookie";
}

interface User {
  id: string;
  email: string;
  name: string;
  role?: string | null;
  banned?: boolean | null;
}

const caller = (u: User, via: Caller["via"]): Caller | null =>
  u.banned ? null : { id: u.id, email: u.email, name: u.name, admin: (u.role ?? "").split(",").includes("admin"), via };

export async function identify(auth: Auth, req: Request): Promise<Caller | null> {
  const bearer = req.headers.get("authorization")?.match(/^Bearer\s+(\S+)$/i)?.[1];
  if (bearer?.startsWith(TOKEN_PREFIX)) {
    const r = await auth.api.verifyApiKey({ body: { key: bearer } });
    if (!r.valid || !r.key) return null;
    const user = await (await auth.$context).internalAdapter.findUserById(r.key.referenceId);
    return user ? caller(user as User, "token") : null;
  }
  const s = await auth.api.getSession({ headers: req.headers });
  return s ? caller(s.user as User, bearer ? "bearer" : "cookie") : null;
}

const hex = (b: ArrayBuffer) => [...new Uint8Array(b)].map((x) => x.toString(16).padStart(2, "0")).join("");
export const sha256 = async (s: string) => hex(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(s)));

/**
 * Makes the first admin: `token` must be the setup token, and there must be
 * no user yet, so the token works once.
 */
export async function setup(env: Env, auth: Auth, body: { token?: unknown; email?: unknown; password?: unknown; name?: unknown }) {
  const { token, email, password, name } = body;
  if (typeof token !== "string" || typeof email !== "string" || typeof password !== "string") {
    throw new ApiError(400, CODE.bad_request, "give token, email and password");
  }
  const refuse = new ApiError(403, CODE.auth, "the setup token is wrong, or the cluster already has an admin");
  if (!env.SETUP_TOKEN_SHA256) throw refuse;
  const given = new TextEncoder().encode(await sha256(token));
  const want = new TextEncoder().encode(env.SETUP_TOKEN_SHA256.trim().toLowerCase());
  if (given.length !== want.length || !crypto.subtle.timingSafeEqual(given, want)) throw refuse;
  if (password.length < 12) throw new ApiError(400, CODE.bad_request, "the password needs 12 characters or more");
  if (!/^[^@\s]+@[^@\s]+$/.test(email)) throw new ApiError(400, CODE.bad_request, "invalid email");
  const ctx = await auth.$context;
  if ((await ctx.internalAdapter.countTotalUsers()) > 0) throw refuse;
  // One setup wins: the row's key is the lock.
  const lock = await env.DB.prepare("INSERT OR IGNORE INTO celeiro_meta (key, value) VALUES ('setup', ?)").bind(new Date().toISOString()).run();
  if (!lock.meta.changes) throw refuse;
  try {
    const hash = await ctx.password.hash(password);
    const user = await ctx.internalAdapter.createUser({
      email: email.toLowerCase(),
      name: typeof name === "string" && name.trim() ? name.trim() : email.split("@")[0],
      emailVerified: true,
      role: "admin",
    }, { method: "admin" });
    await ctx.internalAdapter.linkAccount({ providerId: "credential", accountId: user.id, password: hash, userId: user.id });
    return { id: user.id, email: user.email };
  } catch (e) {
    await env.DB.prepare("DELETE FROM celeiro_meta WHERE key = 'setup'").run();
    throw e;
  }
}

/** The cluster's one account: its id, made once and kept. */
export async function accountId(env: Env): Promise<string> {
  const fresh = hex(crypto.getRandomValues(new Uint8Array(16)).buffer as ArrayBuffer);
  await env.DB.prepare("INSERT OR IGNORE INTO celeiro_meta (key, value) VALUES ('account', ?)").bind(fresh).run();
  const row = await env.DB.prepare("SELECT value FROM celeiro_meta WHERE key = 'account'").first<{ value: string }>();
  return row?.value ?? fresh;
}
