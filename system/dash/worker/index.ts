// The dashboard's Worker. The app in dist/ is served by workerd's assets
// service; the cluster is the API's (system/api), reached through a service
// binding so that the app, its sign-in and the API share one origin:
//
//   /api/auth/*, /client/v4/*   handed to the API as they come
//   POST /api/setup             the API's /setup: the first admin. The pages
//                               (/setup, and /device for `celeiro login`)
//                               are the app's
//   /api/metrics, /api/top      the request history this Worker keeps (D1)
//
// The Worker changes nothing in the cluster itself: every write is the
// API's, done as the person signed in.

import { isRange, sample, series, top } from "./history";
import type { Env } from "./sys";

const json = (v: unknown, status = 200) => Response.json(v, { status, headers: { "cache-control": "no-store" } });

/** Whether the request is someone signed in: the API says. */
async function signedIn(req: Request, env: Env): Promise<boolean> {
  const headers = new Headers();
  for (const h of ["cookie", "authorization", "x-forwarded-proto"]) {
    const v = req.headers.get(h);
    if (v) headers.set(h, v);
  }
  const res = await env.API.fetch(new URL("/client/v4/user", req.url), { headers });
  await res.body?.cancel();
  return res.ok;
}

async function history(req: Request, env: Env, url: URL): Promise<Response> {
  const head = url.pathname.slice("/api/".length);
  if (req.method !== "GET" || (head !== "metrics" && head !== "top")) return json({ error: "not found" }, 404);
  if (!(await signedIn(req, env))) return json({ error: "sign in" }, 401);
  const range = url.searchParams.get("range") ?? "24h";
  const scope = url.searchParams.get("scope") === "node" ? "node" : "worker";
  if (!isRange(range)) return json({ error: "range: 1h, 24h or 7d" }, 400);
  if (head === "top") return json(await top(env.DB, range, scope));
  return json(await series(env.DB, range, scope, url.searchParams.get("name")));
}

export default {
  async fetch(req, env) {
    const url = new URL(req.url);
    try {
      const setup = url.pathname === "/api/setup";
      if (url.pathname.startsWith("/api/auth/") || url.pathname.startsWith("/client/v4/") || setup) {
        if (!env.API) return json({ error: "the dashboard has no API binding: install the API Worker (docs/api.md)" }, 503);
        return await env.API.fetch(setup ? new Request(new URL("/setup", url), req) : req);
      }
      if (url.pathname.startsWith("/api/")) return await history(req, env, url);
      return json({ error: "not found" }, 404);
    } catch (e) {
      console.error(e);
      return json({ error: (e as Error).message ?? String(e) }, 500);
    }
  },

  // Awaited, not waitUntil: workerd's cron counts an occurrence as run once
  // the handler returns, and retries it if the handler throws.
  async scheduled(_event, env) {
    await sample(env.DB, env.SYS);
  },
} satisfies ExportedHandler<Env>;
