// The API, under /client/v4: Cloudflare's paths and shapes where Cloudflare
// has the thing (Workers, their versions, deployments and secrets,
// Hyperdrive, mTLS certificates, Analytics Engine SQL, API tokens), and
// /accounts/<id>/celeiro/... for what only celeiro has (nodes, updates,
// settings, storage). openapi.yaml describes every route; a test checks the
// two agree.
//
// A cluster is one account for now: workers have no owner yet.

import type { Auth, Caller } from "./auth.ts";
import { TOKEN_PREFIX, accountId } from "./auth.ts";
import type { Env, HyperdriveConfig, Manifest, MtlsCertificate } from "./env.ts";
import { ApiError, CODE, iso, json, ok, uuidTime } from "./http.ts";

export interface Ctx {
  env: Env;
  req: Request;
  url: URL;
  auth: Auth;
  caller: Caller;
  /** The path's parameters. */
  p: Record<string, string>;
}

export interface Route {
  /** The operationId in openapi.yaml. */
  id: string;
  method: "GET" | "POST" | "PUT" | "DELETE";
  path: string;
  /**
   * Who may call it: anyone signed in (`user`), anyone signed in unless the
   * Worker it changes is the cluster's own (`write`), or admins.
   */
  access: "user" | "write" | "admin";
  run(c: Ctx): Promise<unknown>;
}

const ACCOUNT_NAME = "celeiro";
/** As crates/celeiro-storage names them. */
const SYSTEM_LABEL = "celeiro.system";
const BROWSER_WORKER = "kitesurf";
const A = "/accounts/{account_id}";
const W = `${A}/workers/scripts`;
const C = `${A}/celeiro`;

const bad = (message: string) => new ApiError(400, CODE.bad_request, message);
const missing = (what: string) => new ApiError(404, CODE.not_found, `${what} not found`);

/** A Worker as Cloudflare's script, with celeiro's manifest whole beside it. */
function script(m: Manifest) {
  return {
    id: m.name,
    etag: m.version,
    modified_on: uuidTime(m.version),
    compatibility_date: m.compatibility_date,
    compatibility_flags: m.compatibility_flags ?? [],
    has_assets: m.assets != null,
    has_modules: true,
    hosts: m.hosts,
    labels: m.labels ?? {},
    manifest: m,
  };
}

async function worker(c: Ctx): Promise<Manifest> {
  const m = await c.env.SYS.workers.get(c.p.script_name);
  if (!m) throw missing(`worker ${c.p.script_name}`);
  return m;
}

function user(c: Caller) {
  return { id: c.id, email: c.email, name: c.name, role: c.admin ? "admin" : "user" };
}

function hyperdrive(h: HyperdriveConfig) {
  return { id: h.id, name: h.id, origin: h.origin, created_on: iso(h.created_ms), modified_on: iso(h.modified_ms) };
}

/** Cloudflare gives the password inside `origin`; SYS takes it beside it, and keeps the stored one without. */
function hyperdriveSpec(body: { origin?: Record<string, unknown>; connection_string?: unknown }) {
  if (typeof body.connection_string === "string") return { connection_string: body.connection_string };
  if (!body.origin || typeof body.origin !== "object") throw bad("give origin, or connection_string");
  const { password, ...origin } = body.origin;
  if (password !== undefined && typeof password !== "string") throw bad("origin.password must be a string");
  return { origin, ...(password !== undefined && { password }) };
}

function certificate(m: MtlsCertificate) {
  return {
    id: m.id,
    name: m.id,
    certificates: m.certificate_chain,
    subject: m.subject,
    issuer: m.issuer,
    expires_on: m.expires == null ? null : iso(m.expires * 1000),
    uploaded_on: iso(m.created_ms),
    ca: false,
  };
}

interface ApiKey {
  id: string;
  name?: string | null;
  start?: string | null;
  createdAt: Date | string;
  expiresAt?: Date | string | null;
  lastRequest?: Date | string | null;
}

function token(k: ApiKey) {
  const date = (d: Date | string | null | undefined) => (d == null ? null : new Date(d).toISOString());
  return { id: k.id, name: k.name ?? "", status: "active", prefix: k.start ?? TOKEN_PREFIX, issued_on: date(k.createdAt), expires_on: date(k.expiresAt), last_used_on: date(k.lastRequest) };
}

/**
 * A deploy as Cloudflare uploads a script: multipart, a `metadata` part
 * (JSON) and the modules as parts named by their paths. `metadata.config` is
 * the project's wrangler.jsonc as an object, read by celeiro as `celeiro
 * deploy` reads it; `hosts`, `labels` and `create` are celeiro's too, and
 * so are parts named `assets`: the asset files, by filename. The body goes
 * to SYS as it comes, which reads it (crates/celeiro-node/src/sys/api.rs).
 */
async function upload(c: Ctx) {
  const type = c.req.headers.get("content-type") ?? "";
  if (!type.startsWith("multipart/form-data")) throw bad("expected multipart/form-data with a metadata part");
  const res = await c.env.SYS.fetch(`/workers/${encodeURIComponent(c.p.script_name)}`, { method: "PUT", headers: { "content-type": type }, body: c.req.body });
  const body = (await res.json().catch(() => ({}))) as Manifest & { error?: string };
  if (!res.ok) throw Object.assign(new Error(body.error ?? `SYS answered ${res.status}`), { status: res.status });
  return script(body);
}

export const routes: Route[] = [
  { id: "user.get", method: "GET", path: "/user", access: "user", run: async (c) => user(c.caller) },
  { id: "user.tokens.verify", method: "GET", path: "/user/tokens/verify", access: "user", run: async (c) => ({ id: c.caller.id, status: "active" }) },
  {
    id: "user.tokens.list",
    method: "GET",
    path: "/user/tokens",
    access: "user",
    run: async (c) => {
      const ctx = await c.auth.$context;
      const keys = await ctx.adapter.findMany<ApiKey>({ model: "apikey", where: [{ field: "referenceId", value: c.caller.id }] });
      return keys.map(token);
    },
  },
  {
    id: "user.tokens.create",
    method: "POST",
    path: "/user/tokens",
    access: "user",
    run: async (c) => {
      const body = await json<{ name?: unknown; expires_on?: unknown }>(c.req);
      if (typeof body.name !== "string" || !body.name.trim()) throw bad("give the token a name");
      let expiresIn: number | undefined;
      if (body.expires_on !== undefined) {
        const at = typeof body.expires_on === "string" ? Date.parse(body.expires_on) : NaN;
        expiresIn = Math.floor((at - Date.now()) / 1000);
        // Better Auth's shortest life of a key.
        if (!(expiresIn >= 86400)) throw bad("expires_on must be a date a day or more from now");
      }
      const k = (await c.auth.api.createApiKey({ body: { name: body.name.trim(), userId: c.caller.id, ...(expiresIn && { expiresIn }) } })) as unknown as ApiKey & { key: string };
      // The value is shown once, as Cloudflare shows a token's.
      return { ...token(k), value: k.key };
    },
  },
  {
    id: "user.tokens.delete",
    method: "DELETE",
    path: "/user/tokens/{token_id}",
    access: "user",
    run: async (c) => {
      const ctx = await c.auth.$context;
      const key = await ctx.adapter.findOne<{ id: string; referenceId: string }>({ model: "apikey", where: [{ field: "id", value: c.p.token_id }] });
      if (!key || key.referenceId !== c.caller.id) throw missing("token");
      await ctx.adapter.delete({ model: "apikey", where: [{ field: "id", value: key.id }] });
      return { id: key.id };
    },
  },

  { id: "accounts.list", method: "GET", path: "/accounts", access: "user", run: async (c) => [{ id: await accountId(c.env), name: ACCOUNT_NAME }] },
  { id: "accounts.get", method: "GET", path: A, access: "user", run: async (c) => ({ id: c.p.account_id, name: ACCOUNT_NAME }) },

  { id: "workers.list", method: "GET", path: W, access: "user", run: async (c) => (await c.env.SYS.workers.list()).map(script) },
  { id: "workers.get", method: "GET", path: `${W}/{script_name}`, access: "user", run: async (c) => script(await worker(c)) },
  { id: "workers.upload", method: "PUT", path: `${W}/{script_name}`, access: "write", run: upload },
  {
    id: "workers.delete",
    method: "DELETE",
    path: `${W}/{script_name}`,
    access: "write",
    run: async (c) => {
      await worker(c);
      await c.env.SYS.workers.delete(c.p.script_name);
      return { id: c.p.script_name };
    },
  },
  {
    id: "workers.content",
    method: "GET",
    path: `${W}/{script_name}/content`,
    access: "user",
    run: async (c) => {
      const version = c.url.searchParams.get("version_id") ?? (await worker(c)).version;
      const code = await c.env.SYS.workers.code(c.p.script_name, version);
      if (code == null) throw missing(`version ${version} of worker ${c.p.script_name}`);
      return new Response(code, { headers: { "content-type": "application/javascript; charset=utf-8", "cache-control": "no-store" } });
    },
  },
  {
    id: "workers.versions.list",
    method: "GET",
    path: `${W}/{script_name}/versions`,
    access: "user",
    run: async (c) => ({
      items: (await c.env.SYS.workers.versions(c.p.script_name)).map((v) => ({ id: v.id, metadata: { created_on: iso(v.created_ms), source: "api" }, main_module: v.main_module, live: v.live })),
    }),
  },
  {
    id: "workers.deployments.list",
    method: "GET",
    path: `${W}/{script_name}/deployments`,
    access: "user",
    run: async (c) => {
      // celeiro serves one version of a worker, everywhere: one deployment.
      const m = await worker(c);
      return { deployments: [{ id: m.version, created_on: uuidTime(m.version), source: "api", strategy: "percentage", versions: [{ version_id: m.version, percentage: 100 }] }] };
    },
  },
  {
    id: "workers.deployments.create",
    method: "POST",
    path: `${W}/{script_name}/deployments`,
    access: "write",
    run: async (c) => {
      const body = await json<{ strategy?: unknown; versions?: { version_id?: unknown; percentage?: unknown }[] }>(c.req);
      const [v, ...more] = Array.isArray(body.versions) ? body.versions : [];
      if (!v || more.length || typeof v.version_id !== "string" || (v.percentage ?? 100) !== 100) {
        throw bad("celeiro serves one version of a worker: give versions: [{ version_id, percentage: 100 }]");
      }
      await c.env.SYS.workers.rollback(c.p.script_name, v.version_id);
      return { id: v.version_id, created_on: iso(Date.now()), source: "api", strategy: "percentage", versions: [{ version_id: v.version_id, percentage: 100 }] };
    },
  },
  {
    id: "workers.secrets.list",
    method: "GET",
    path: `${W}/{script_name}/secrets`,
    access: "user",
    run: async (c) => (await c.env.SYS.workers.secrets.list(c.p.script_name)).map((name) => ({ name, type: "secret_text" })),
  },
  {
    id: "workers.secrets.put",
    method: "PUT",
    path: `${W}/{script_name}/secrets`,
    access: "write",
    run: async (c) => {
      const body = await json<{ name?: unknown; text?: unknown; type?: unknown }>(c.req);
      if (typeof body.name !== "string" || typeof body.text !== "string") throw bad("give name and text");
      if (body.type !== undefined && body.type !== "secret_text") throw bad("type: only secret_text");
      await c.env.SYS.workers.secrets.put(c.p.script_name, body.name, body.text);
      return { name: body.name, type: "secret_text" };
    },
  },
  {
    id: "workers.secrets.delete",
    method: "DELETE",
    path: `${W}/{script_name}/secrets/{secret_name}`,
    access: "write",
    run: async (c) => {
      await c.env.SYS.workers.secrets.delete(c.p.script_name, c.p.secret_name);
      return null;
    },
  },

  { id: "hyperdrive.list", method: "GET", path: `${A}/hyperdrive/configs`, access: "user", run: async (c) => (await c.env.SYS.hyperdrive.list()).map(hyperdrive) },
  {
    id: "hyperdrive.create",
    method: "POST",
    path: `${A}/hyperdrive/configs`,
    access: "write",
    run: async (c) => {
      const body = await json<{ name?: unknown; origin?: Record<string, unknown>; connection_string?: unknown }>(c.req);
      if (typeof body.name !== "string") throw bad("give name");
      if (await c.env.SYS.hyperdrive.get(body.name)) throw new ApiError(409, CODE.conflict, `Hyperdrive config ${body.name} exists`);
      return hyperdrive(await c.env.SYS.hyperdrive.put(body.name, hyperdriveSpec(body)));
    },
  },
  {
    id: "hyperdrive.get",
    method: "GET",
    path: `${A}/hyperdrive/configs/{hyperdrive_id}`,
    access: "user",
    run: async (c) => {
      const h = await c.env.SYS.hyperdrive.get(c.p.hyperdrive_id);
      if (!h) throw missing(`Hyperdrive config ${c.p.hyperdrive_id}`);
      return hyperdrive(h);
    },
  },
  {
    id: "hyperdrive.update",
    method: "PUT",
    path: `${A}/hyperdrive/configs/{hyperdrive_id}`,
    access: "write",
    run: async (c) => {
      if (!(await c.env.SYS.hyperdrive.get(c.p.hyperdrive_id))) throw missing(`Hyperdrive config ${c.p.hyperdrive_id}`);
      return hyperdrive(await c.env.SYS.hyperdrive.put(c.p.hyperdrive_id, hyperdriveSpec(await json(c.req))));
    },
  },
  {
    id: "hyperdrive.delete",
    method: "DELETE",
    path: `${A}/hyperdrive/configs/{hyperdrive_id}`,
    access: "write",
    run: async (c) => {
      await c.env.SYS.hyperdrive.delete(c.p.hyperdrive_id);
      return null;
    },
  },

  { id: "mtls.list", method: "GET", path: `${A}/mtls_certificates`, access: "user", run: async (c) => (await c.env.SYS.mtls.list()).map(certificate) },
  {
    id: "mtls.create",
    method: "POST",
    path: `${A}/mtls_certificates`,
    access: "write",
    run: async (c) => {
      const body = await json<{ name?: unknown; certificates?: unknown; private_key?: unknown }>(c.req);
      if (typeof body.name !== "string" || typeof body.certificates !== "string" || typeof body.private_key !== "string") throw bad("give name, certificates and private_key");
      return certificate(await c.env.SYS.mtls.put(body.name, { certificate: body.certificates, private_key: body.private_key }));
    },
  },
  {
    id: "mtls.delete",
    method: "DELETE",
    path: `${A}/mtls_certificates/{mtls_certificate_id}`,
    access: "write",
    run: async (c) => {
      await c.env.SYS.mtls.delete(c.p.mtls_certificate_id);
      return null;
    },
  },

  {
    // As Cloudflare answers it: the query's result itself, with no envelope.
    id: "analytics.sql",
    method: "POST",
    path: `${A}/analytics_engine/sql`,
    access: "user",
    run: async (c) => {
      const r = await c.env.SYS.analytics.query(await c.req.text());
      return typeof r === "string" ? new Response(r, { headers: { "content-type": "text/plain; charset=utf-8" } }) : Response.json(r);
    },
  },

  {
    // Cloudflare changes a var with the script's whole settings; a var here is changed alone, as SYS does it.
    id: "workers.vars.put",
    method: "PUT",
    path: `${C}/workers/{script_name}/vars/{var_name}`,
    access: "write",
    run: async (c) => {
      const body = await json<{ value?: unknown }>(c.req);
      if (body.value === undefined) throw bad("give value");
      return script(await c.env.SYS.workers.vars.put(c.p.script_name, c.p.var_name, body.value));
    },
  },
  {
    id: "workers.vars.delete",
    method: "DELETE",
    path: `${C}/workers/{script_name}/vars/{var_name}`,
    access: "write",
    run: async (c) => script(await c.env.SYS.workers.vars.delete(c.p.script_name, c.p.var_name)),
  },
  { id: "analytics.datasets", method: "GET", path: `${C}/analytics/datasets`, access: "user", run: (c) => c.env.SYS.analytics.datasets() },
  {
    id: "nodes.list",
    method: "GET",
    path: `${C}/nodes`,
    access: "user",
    run: async (c) => {
      const nodes = (await c.env.SYS.nodes.list()) as { telemetry?: unknown }[];
      // The trace counters are most of a heartbeat's size.
      if (c.url.searchParams.get("telemetry") !== "true") for (const n of nodes) delete n.telemetry;
      return nodes;
    },
  },
  {
    id: "nodes.delete",
    method: "DELETE",
    path: `${C}/nodes/{node}`,
    access: "admin",
    run: async (c) => {
      await c.env.SYS.nodes.forget(c.p.node);
      return null;
    },
  },
  { id: "updates.get", method: "GET", path: `${C}/updates`, access: "user", run: (c) => c.env.SYS.updates.get() },
  { id: "settings.get", method: "GET", path: `${C}/settings`, access: "user", run: (c) => c.env.SYS.settings.get() },
  { id: "settings.update", method: "PUT", path: `${C}/settings`, access: "admin", run: async (c) => c.env.SYS.settings.put(await json(c.req)) },
  { id: "inventory.get", method: "GET", path: `${C}/inventory`, access: "user", run: (c) => c.env.SYS.inventory() },
];

/**
 * Whether the Worker is one the cluster runs on: labelled `celeiro.system`
 * (what celeiro installs), given SYS, or the browser Worker by name, even
 * before it exists. Whoever changes its code acts as the cluster.
 */
async function clustersOwn(env: Env, name: string): Promise<boolean> {
  const [m, settings] = await Promise.all([env.SYS.workers.get(name), env.SYS.settings.get() as Promise<{ browser?: { worker?: string } } | null>]);
  return m?.labels?.[SYSTEM_LABEL] !== undefined || m?.sys != null || name === (settings?.browser?.worker ?? BROWSER_WORKER);
}

/** The route of a request and its path's parameters. */
export function match(method: string, path: string): { route: Route; p: Record<string, string> } | "method" | null {
  const parts = path.split("/");
  let other = false;
  for (const route of routes) {
    const want = route.path.split("/");
    if (want.length !== parts.length) continue;
    const p: Record<string, string> = {};
    const hit = want.every((w, i) => {
      if (!w.startsWith("{")) return w === parts[i];
      try {
        p[w.slice(1, -1)] = decodeURIComponent(parts[i]);
      } catch {
        return false;
      }
      return parts[i] !== "";
    });
    if (!hit) continue;
    if (route.method === method) return { route, p };
    other = true;
  }
  return other ? "method" : null;
}

/** Answers a request under /client/v4. */
export async function api(env: Env, auth: Auth, req: Request, url: URL, caller: Caller | null, trusted: string[]): Promise<Response> {
  const m = match(req.method, url.pathname.slice("/client/v4".length));
  if (m === null) throw new ApiError(404, CODE.no_route, `no route for ${url.pathname}`);
  if (m === "method") throw new ApiError(405, CODE.no_route, `${req.method} is not allowed on ${url.pathname}`);
  if (!caller) throw new ApiError(401, CODE.auth, "authentication error: send an API token as Authorization: Bearer, or sign in");
  // A browser sends the cookie on its own: a write with it must come from
  // the API's own pages or the dashboard's.
  if (caller.via === "cookie" && req.method !== "GET" && !trusted.includes(req.headers.get("origin") ?? "")) {
    throw new ApiError(403, CODE.auth, "a request signed in by cookie must come from the API's or the dashboard's origin");
  }
  if (m.route.access === "admin" && !caller.admin) throw new ApiError(403, CODE.auth, "this needs an admin");
  if (m.p.account_id !== undefined && m.p.account_id !== (await accountId(env))) throw new ApiError(404, CODE.no_route, `no account ${m.p.account_id}`);
  if (m.route.access === "write" && !caller.admin && m.p.script_name !== undefined && (await clustersOwn(env, m.p.script_name))) {
    throw new ApiError(403, CODE.auth, `worker ${m.p.script_name} is the cluster's own: changing it needs an admin`);
  }
  const out = await m.route.run({ env, req, url, auth, caller, p: m.p });
  return out instanceof Response ? out : ok(out);
}
