// celeiro's API: who you are (/api/auth, Better Auth), the first admin
// (/setup), letting a terminal in (/device), and the cluster (/client/v4).

import { authFor, identify, seenAt, setup } from "./auth.ts";
import type { Env } from "./env.ts";
import { ApiError, CODE, fail, failure, json, ok } from "./http.ts";
import { devicePage, setupPage } from "./pages.ts";
import { api } from "./routes.ts";
import { SIGN_IN_PATH, signIn } from "./sign-in.ts";

export default {
  async fetch(req, env) {
    const url = seenAt(req);
    const path = url.pathname;
    const enveloped = path.startsWith("/client/v4/") || path === "/setup";
    try {
      if (path === "/") return Response.json({ name: "celeiro api", api: "/client/v4", auth: "/api/auth" });
      if (!env.BETTER_AUTH_SECRET) {
        throw new ApiError(503, CODE.internal, "the API has no BETTER_AUTH_SECRET: set it as a secret of this worker (nodes need CELEIRO_KMS to hold secrets)");
      }
      const auth = await authFor(env, url);
      if (path.startsWith("/api/auth/")) {
        // Better Auth takes the base URL from the request: the one people reached.
        const seen = new Request(url, req);
        return path === SIGN_IN_PATH && req.method === "POST" ? await signIn(env, auth, seen) : await auth.handler(seen);
      }
      if (path === "/setup" && req.method === "GET") return setupPage();
      if (path === "/setup" && req.method === "POST") return ok(await setup(env, auth, await json(req)), 201);
      if (path === "/device" && req.method === "GET") return devicePage();
      if (path.startsWith("/client/v4/")) {
        const trusted = [url.origin, ...(env.TRUSTED_ORIGINS ?? "").split(",").map((o) => o.trim()).filter(Boolean)];
        return await api(env, auth, req, url, await identify(auth, req), trusted);
      }
      throw new ApiError(404, CODE.no_route, `no route for ${path}`);
    } catch (e) {
      if (!(e instanceof ApiError)) console.error(e);
      return enveloped || e instanceof ApiError ? failure(e) : fail(500, CODE.internal, "internal error");
    }
  },
} satisfies ExportedHandler<Env>;
