// The description and the Worker agree: every operation of openapi.yaml has
// a route with its method and path, and the other way round.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { parse } from "@cloudflare/forge";
import { uuidTime } from "../src/http.ts";
import { match, routes } from "../src/routes.ts";

const forge = parse(readFileSync(join(import.meta.dirname, "../openapi.yaml"), "utf8"));
const described = forge.groups.flatMap((g) =>
  g.methods.map((m) => ({ id: [...g.path.map((n) => n.camel()), m.name.camel()].join("."), method: m.httpMethod, path: m.path, description: m.description })),
);

test("every operation has its route, and every route its operation", () => {
  const line = (o: { id: string; method: string; path: string }) => `${o.id} ${o.method} ${o.path}`;
  assert.deepEqual(routes.map(line).sort(), described.map(line).sort());
});

test("operations that need an admin say so", () => {
  for (const r of routes) {
    const says = /Admins only\./.test(described.find((d) => d.id === r.id)?.description ?? "");
    assert.equal(says, r.access === "admin", `${r.id}: access is ${r.access}`);
  }
});

test("what a user may not change of the cluster's own Workers says so", () => {
  for (const r of routes) {
    const says = /The cluster's own Workers: admins only\./.test(described.find((d) => d.id === r.id)?.description ?? "");
    assert.equal(says, r.access === "write" && r.path.includes("{script_name}"), `${r.id}: access is ${r.access}`);
  }
});

test("a path finds its route and parameters", () => {
  const hit = match("DELETE", "/accounts/a1/workers/scripts/my%20worker/secrets/API_KEY");
  assert.ok(hit && hit !== "method");
  assert.equal(hit.route.id, "workers.secrets.delete");
  assert.deepEqual(hit.p, { account_id: "a1", script_name: "my worker", secret_name: "API_KEY" });
  assert.equal(match("PATCH", "/user"), "method");
  assert.equal(match("GET", "/accounts/a1/workers/scripts/"), null);
  assert.equal(match("GET", "/nope"), null);
});

test("a version id tells when it was made", () => {
  assert.equal(uuidTime("01a2893e-e45a-74d5-966c-1f4d933d9cd1"), "2026-12-18T13:02:10.010Z");
  assert.equal(uuidTime("not-a-uuid"), undefined);
});
