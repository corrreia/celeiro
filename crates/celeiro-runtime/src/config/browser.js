// celeiro's Browser Run binding. `@cloudflare/puppeteer` (and
// `@cloudflare/playwright`) talk to `env.BROWSER` over Browser Run's HTTP
// API: `POST /v1/devtools/browser` acquires a session, a WebSocket upgrade
// of `/v1/devtools/browser/<sessionId>` (or `?browser=<name>`) connects to
// it over CDP, and `/v1/sessions`, `/v1/limits`, `/v1/history` describe
// them. The browsers are the cluster's browser Worker (Kitesurf, which
// speaks CDP at `/devtools/browser`): each connection is a new browser, so
// a session lasts as long as its connection.

import { WorkerEntrypoint } from "cloudflare:workers";

const sessions = new Map();
const json = (v, status = 200) => Response.json(v, { status });

export default class extends WorkerEntrypoint {
  async fetch(request) {
    const url = new URL(request.url);
    const path = url.pathname.replace(/\/+$/, "");
    if (!this.env.BROWSER_WORKER) {
      return new Response(`no browser Worker: deploy Kitesurf as worker "${this.env.WORKER_NAME}" (docs/bindings.md#browser-run)`, { status: 503 });
    }
    if (path === "/v1/devtools/browser" && request.method === "POST") {
      const sessionId = crypto.randomUUID();
      sessions.set(sessionId, { sessionId, startTime: Date.now(), connectionId: null });
      return json({ sessionId });
    }
    const m = /^\/v1\/devtools\/browser(?:\/([0-9a-f-]+))?$/.exec(path);
    if (m && request.headers.get("upgrade")?.toLowerCase() === "websocket") {
      const sessionId = m[1] ?? crypto.randomUUID();
      const s = sessions.get(sessionId) ?? { sessionId, startTime: Date.now() };
      if (s.connectionId) return new Response(`session ${sessionId} is in use`, { status: 409 });
      s.connectionId = crypto.randomUUID();
      s.connectionStartTime = Date.now();
      sessions.set(sessionId, s);
      const headers = new Headers({ Upgrade: "websocket" });
      const res = await this.env.BROWSER_WORKER.fetch("http://browser/devtools/browser", { headers });
      if (!res.webSocket) {
        sessions.delete(sessionId);
        return new Response(`the browser Worker refused the connection: ${res.status} ${await res.text()}`, { status: 502 });
      }
      res.webSocket.addEventListener("close", () => sessions.delete(sessionId));
      return res;
    }
    if (path === "/v1/sessions") return json({ sessions: [...sessions.values()] });
    if (path === "/v1/history") return json([]);
    if (path === "/v1/limits") {
      const active = [...sessions.values()].map((s) => ({ id: s.sessionId }));
      return json({ activeSessions: active, maxConcurrentSessions: 1000, allowedBrowserAcquisitions: 1000, timeUntilNextAllowedBrowserAcquisition: 0 });
    }
    return new Response("not found", { status: 404 });
  }
}
