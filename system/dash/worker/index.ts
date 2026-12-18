// The dashboard's API: /api/* answered from SYS and the request history.
// Everything else is the app in dist/, served by workerd's assets service.

import { isRange, sample, series, top } from "./history";
import type { HyperdriveOrigin } from "../shared/types";
import type { Env } from "./sys";

const json = (v: unknown, status = 200) => Response.json(v, { status, headers: { "cache-control": "no-store" } });

class HttpError extends Error {
  constructor(
    public status: number,
    message: string,
  ) {
    super(message);
  }
}

async function body<T>(req: Request): Promise<T> {
  try {
    return (await req.json()) as T;
  } catch {
    throw new HttpError(400, "expected a JSON body");
  }
}

async function api(req: Request, env: Env, url: URL): Promise<Response> {
  const [, , ...parts] = url.pathname.split("/").map(decodeURIComponent); // "", "api", ...
  const { method } = req;
  // Writes need a custom header: browsers won't send one cross-site without
  // a CORS preflight, which this Worker never approves.
  if (method !== "GET" && req.headers.get("x-celeiro-dash") !== "1") throw new HttpError(403, "missing x-celeiro-dash header");
  const sys = env.SYS;
  const [head, name, sub, key, leaf] = parts;

  if (method === "GET" && head === "state" && !name) {
    const [nodes, workers] = await Promise.all([sys.nodes.list(), sys.workers.list()]);
    // Trace counters are large and no page uses them.
    for (const n of nodes) delete (n as { telemetry?: unknown }).telemetry;
    return json({ now: Date.now(), nodes, workers });
  }
  if (method === "GET" && head === "whoami") return json(await sys.whoami());
  if (method === "GET" && head === "inventory") return json(await sys.inventory());

  if (method === "GET" && (head === "metrics" || head === "top")) {
    const range = url.searchParams.get("range") ?? "24h";
    const scope = url.searchParams.get("scope") === "node" ? "node" : "worker";
    if (!isRange(range)) throw new HttpError(400, "range: 1h, 24h or 7d");
    if (head === "top") return json(await top(env.DB, range, scope));
    return json(await series(env.DB, range, scope, url.searchParams.get("name")));
  }

  if (head === "workers" && name) {
    if (method === "GET" && !sub) {
      const m = await sys.workers.get(name);
      return m ? json(m) : json({ error: "no such worker" }, 404);
    }
    if (method === "DELETE" && !sub) return json(await sys.workers.delete(name));
    if (method === "GET" && sub === "versions" && !key) return json(await sys.workers.versions(name));
    if (method === "GET" && sub === "versions" && key && leaf === "code") {
      const code = await sys.workers.code(name, key);
      return code === null
        ? json({ error: "no such version" }, 404)
        : new Response(code, { headers: { "content-type": "text/plain; charset=utf-8", "cache-control": "no-store" } });
    }
    if (method === "POST" && sub === "rollback") {
      const { version } = await body<{ version?: string }>(req);
      if (!version) throw new HttpError(400, "version is required");
      return json(await sys.workers.rollback(name, version));
    }
    if (sub === "secrets" && key && !leaf) {
      if (method === "PUT") {
        const { value } = await body<{ value?: string }>(req);
        if (typeof value !== "string") throw new HttpError(400, "value is required");
        return json(await sys.workers.secrets.put(name, key, value));
      }
      if (method === "DELETE") return json(await sys.workers.secrets.delete(name, key));
    }
    if (sub === "vars" && key && !leaf) {
      if (method === "PUT") {
        const { value } = await body<{ value?: unknown }>(req);
        if (value === undefined) throw new HttpError(400, "value is required");
        return json(await sys.workers.vars.put(name, key, value));
      }
      if (method === "DELETE") return json(await sys.workers.vars.delete(name, key));
    }
  }
  if (head === "updates" && !name && method === "GET") return json(await sys.updates.get());
  if (head === "settings" && !name) {
    if (method === "GET") return json(await sys.settings.get());
    if (method === "PUT") return json(await sys.settings.put(await body(req)));
  }
  if (head === "hyperdrive" && !sub) {
    if (method === "GET" && !name) return json(await sys.hyperdrive.list());
    if (method === "GET" && name) {
      const c = await sys.hyperdrive.get(name);
      return c ? json(c) : json({ error: "no such Hyperdrive config" }, 404);
    }
    if (method === "PUT" && name) {
      const spec = await body<{ connection_string?: unknown; origin?: unknown; password?: unknown }>(req);
      if (typeof spec.connection_string === "string") return json(await sys.hyperdrive.put(name, { connection_string: spec.connection_string }));
      if (!spec.origin || typeof spec.origin !== "object") throw new HttpError(400, "give connection_string, or origin (and password)");
      if (spec.password !== undefined && typeof spec.password !== "string") throw new HttpError(400, "password must be a string");
      return json(await sys.hyperdrive.put(name, { origin: spec.origin as HyperdriveOrigin, ...(spec.password !== undefined && { password: spec.password as string }) }));
    }
    if (method === "DELETE" && name) return json(await sys.hyperdrive.delete(name));
  }
  if (head === "mtls" && !sub) {
    if (method === "GET" && !name) return json(await sys.mtls.list());
    if (method === "PUT" && name) {
      const { certificate, private_key } = await body<{ certificate?: unknown; private_key?: unknown }>(req);
      if (typeof certificate !== "string" || typeof private_key !== "string") throw new HttpError(400, "certificate and private_key (PEM) are required");
      return json(await sys.mtls.put(name, { certificate, private_key }));
    }
    if (method === "DELETE" && name) return json(await sys.mtls.delete(name));
  }
  if (head === "analytics" && !sub) {
    if (method === "GET" && name === "datasets") return json(await sys.analytics.datasets());
    if (method === "POST" && name === "query") {
      const { sql } = await body<{ sql?: unknown }>(req);
      if (typeof sql !== "string" || !sql.trim()) throw new HttpError(400, "sql is required");
      try {
        return json(await sys.analytics.query(sql));
      } catch (e) {
        // A bad query: SQLite's error, from the dataset's Durable Object.
        const err = e as { status?: number; message?: string };
        throw new HttpError(err.status ?? 400, err.message ?? String(e));
      }
    }
  }
  if (method === "DELETE" && head === "nodes" && name && !sub) return json(await sys.nodes.forget(name));
  return json({ error: "not found" }, 404);
}

export default {
  async fetch(req, env) {
    const url = new URL(req.url);
    if (!url.pathname.startsWith("/api/")) return json({ error: "not found" }, 404);
    try {
      return await api(req, env, url);
    } catch (e) {
      const err = e as { status?: number; message?: string };
      return json({ error: err.message ?? String(e) }, err.status ?? 500);
    }
  },

  // Awaited, not waitUntil: workerd's cron counts an occurrence as run once
  // the handler returns, and retries it if the handler throws.
  async scheduled(_event, env) {
    await sample(env.DB, env.SYS);
  },
} satisfies ExportedHandler<Env>;
