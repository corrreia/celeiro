import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, beforeEach, test } from "node:test";
import { operations as generate } from "../generate.ts";
import { apiUrl } from "../src/config.ts";
import { bundle, findConfig } from "../src/deploy.ts";
import { sink } from "../src/io.ts";
import { parseJsonc } from "../src/jsonc.ts";
import { main } from "../src/main.ts";
import { operations } from "../src/operations.ts";

const ACCOUNT = "acc1";
interface Sent {
  method: string;
  url: string;
  headers: Record<string, string>;
  body: unknown;
}
let sent: Sent[] = [];
let answer: (s: Sent) => Response;
const realFetch = globalThis.fetch;
let out = "";
const real = { ...sink };

beforeEach(() => {
  sent = [];
  out = "";
  answer = () => Response.json({ success: true, errors: [], messages: [], result: { ok: true } });
  process.env.CELEIRO_CONFIG = join(mkdtempSync(join(tmpdir(), "celeiro-cli-")), "config.json");
  process.env.CELEIRO_API_URL = "https://api.test";
  process.env.CELEIRO_API_TOKEN = "cel_test";
  process.env.CELEIRO_ACCOUNT_ID = ACCOUNT;
  globalThis.fetch = (async (url: URL | string, init: RequestInit = {}) => {
    const body = init.body instanceof FormData ? init.body : typeof init.body === "string" && (init.headers as Record<string, string>)["content-type"] === "application/json" ? JSON.parse(init.body) : init.body;
    const s = { method: init.method ?? "GET", url: String(url), headers: init.headers as Record<string, string>, body };
    sent.push(s);
    return answer(s);
  }) as typeof fetch;
  sink.out = sink.err = (s) => (out += s);
});

afterEach(() => {
  globalThis.fetch = realFetch;
  Object.assign(sink, real);
});

test("the commands are the ones the API's description gives", () => {
  const spec = readFileSync(join(import.meta.dirname, "../../system/api/openapi.yaml"), "utf8");
  assert.deepEqual(operations, generate(spec), "src/operations.ts is stale: npm run generate");
});

test("a command sends its path, token and body", async () => {
  assert.equal(await main(["workers", "secrets", "put", "my worker", "--name", "API_KEY", "--text", "v"]), 0);
  assert.equal(sent[0].method, "PUT");
  assert.equal(sent[0].url, `https://api.test/client/v4/accounts/${ACCOUNT}/workers/scripts/my%20worker/secrets`);
  assert.equal(sent[0].headers.authorization, "Bearer cel_test");
  assert.deepEqual(sent[0].body, { name: "API_KEY", text: "v" });
  assert.equal(out, '{"ok":true}\n');
});

test("a query parameter, a JSON flag and a whole body", async () => {
  await main(["workers", "content", "w", "--version-id", "v1"]);
  assert.equal(sent[0].url, `https://api.test/client/v4/accounts/${ACCOUNT}/workers/scripts/w/content?version_id=v1`);
  await main(["workers", "deployments", "create", "w", "--versions", '[{"version_id":"v1","percentage":100}]']);
  assert.deepEqual(sent[1].body, { versions: [{ version_id: "v1", percentage: 100 }] });
  await main(["settings", "update", "--body", '{"otlp":null}', "--account", "other"]);
  assert.equal(sent[2].url, "https://api.test/client/v4/accounts/other/celeiro/settings");
  assert.deepEqual(sent[2].body, { otlp: null });
  await main(["analytics", "sql", "SELECT 1"]);
  assert.equal(sent[3].body, "SELECT 1");
  assert.equal(sent[3].headers["content-type"], "text/plain");
});

test("what is missing or wrong is said before anything is sent", async () => {
  assert.equal(await main(["workers", "get"]), 1);
  assert.match(out, /expected <script-name>/);
  assert.equal(await main(["user", "tokens", "create"]), 1);
  assert.match(out, /--name is required/);
  assert.equal(await main(["workers", "deployments", "create", "w", "--versions", "nope"]), 1);
  assert.match(out, /--versions: not JSON/);
  assert.equal(await main(["nope"]), 1);
  // Deleting asks first; with no terminal to ask, it needs --yes.
  assert.equal(await main(["workers", "delete", "w"]), 1);
  assert.match(out, /Pass --yes/);
  assert.equal(sent.length, 0);
  assert.equal(await main(["workers", "delete", "w", "--yes"]), 0);
  assert.equal(sent[0].method, "DELETE");
});

test("the API's error is the command's", async () => {
  answer = () => Response.json({ success: false, errors: [{ code: 10007, message: "worker w not found" }], messages: [], result: null }, { status: 404 });
  assert.equal(await main(["workers", "get", "w"]), 1);
  assert.equal(out, "celeiro: worker w not found\n");
});

test("an answer with no envelope is printed as it is", async () => {
  answer = () => new Response("export default {}\n", { headers: { "content-type": "application/javascript" } });
  await main(["workers", "content", "w"]);
  assert.equal(out, "export default {}\n");
});

test("signed out, a command says how to sign in", async () => {
  delete process.env.CELEIRO_API_TOKEN;
  assert.equal(await main(["workers", "list"]), 1);
  assert.match(out, /celeiro login/);
});

test("deploy builds the project and uploads it as Cloudflare's script upload", async () => {
  const dir = mkdtempSync(join(tmpdir(), "celeiro-deploy-"));
  writeFileSync(join(dir, "util.js"), "export const greet = (n) => `hello ${n}`;\n");
  writeFileSync(join(dir, "worker.js"), 'import { greet } from "./util.js";\nexport default { fetch: () => new Response(greet("x")) };\n');
  writeFileSync(
    join(dir, "wrangler.jsonc"),
    `{
  // a comment, and a trailing comma
  "name": "demo", "main": "worker.js", "compatibility_date": "2026-12-01",
  "vars": { "URL": "https://example.com/a//b" },
  "kv_namespaces": [{ "binding": "KV", "id": "demo" },],
}`,
  );
  answer = () => Response.json({ success: true, errors: [], messages: [], result: { id: "demo", etag: "v1", hosts: ["demo.example.com"] } });
  assert.equal(await main(["deploy", "-c", dir, "--host", "demo.example.com", "--label", "team=core", "--label", "old="]), 0);
  assert.equal(sent[0].method, "PUT");
  assert.equal(sent[0].url, `https://api.test/client/v4/accounts/${ACCOUNT}/workers/scripts/demo`);
  const form = sent[0].body as FormData;
  const metadata = JSON.parse(await (form.get("metadata") as Blob).text());
  assert.equal(metadata.main_module, "index.js");
  assert.deepEqual(metadata.hosts, ["demo.example.com"]);
  assert.deepEqual(metadata.labels, { team: "core", old: null });
  assert.deepEqual(metadata.config, { name: "demo", compatibility_date: "2026-12-01", vars: { URL: "https://example.com/a//b" }, kv_namespaces: [{ binding: "KV", id: "demo" }] });
  const code = await (form.get("index.js") as Blob).text();
  assert.match(code, /hello \$\{n\}/, "util.js is bundled in");
  assert.match(out, /deployed demo version v1 → demo\.example\.com/);
});

test("deploy sends the modules beside an unbundled main, and the assets", async () => {
  const dir = mkdtempSync(join(tmpdir(), "celeiro-deploy-"));
  const files: Record<string, string> = {
    "dist/worker.js": "export default {};\n",
    "dist/chunks/a.mjs": "export {};\n",
    "dist/notes.md": "# notes\n",
    "dist/README": "x",
    "dist/.vite/manifest.json": "{}",
    "dist/node_modules/x/index.js": "",
    "public/index.html": "<h1>hi</h1>",
    "public/img/a.bin": "\u0000\u0001",
    "public/_headers": "/*\n  X-A: b\n",
  };
  for (const [path, text] of Object.entries(files)) {
    mkdirSync(join(dir, path, ".."), { recursive: true });
    writeFileSync(join(dir, path), text);
  }
  writeFileSync(
    join(dir, "wrangler.jsonc"),
    '{ "name": "demo", "main": "dist/worker.js", "no_bundle": true, "rules": [{ "type": "Text", "globs": ["**/*.md"] }], "assets": { "directory": "public", "binding": "ASSETS" } }',
  );
  answer = () => Response.json({ success: true, errors: [], messages: [], result: { id: "demo", etag: "v1", hosts: [] } });
  assert.equal(await main(["deploy", "-c", dir]), 0, out);
  const form = sent[0].body as FormData;
  const metadata = JSON.parse(await (form.get("metadata") as Blob).text());
  assert.equal(metadata.main_module, "worker.js");
  assert.deepEqual(metadata.config.assets, { directory: "public", binding: "ASSETS" });
  assert.deepEqual([...form.keys()].filter((k) => k !== "metadata" && k !== "assets"), ["worker.js", "chunks/a.mjs", "notes.md"]);
  assert.deepEqual((form.getAll("assets") as File[]).map((f) => f.name), ["_headers", "img/a.bin", "index.html"]);

  // No `main`: a Worker of assets alone.
  writeFileSync(join(dir, "wrangler.jsonc"), '{ "name": "site", "assets": { "directory": "public" } }');
  assert.equal(await main(["deploy", "-c", dir]), 0, out);
  const site = sent[1].body as FormData;
  assert.equal(JSON.parse(await (site.get("metadata") as Blob).text()).main_module, undefined);
  assert.equal(site.getAll("assets").length, 3);

  writeFileSync(join(dir, "wrangler.jsonc"), '{ "name": "demo", "main": "dist/worker.js", "assets": { "directory": "nowhere" } }');
  assert.equal(await main(["deploy", "-c", dir]), 1);
  assert.match(out, /not a directory/);
  assert.equal(sent.length, 2);
});

test("the bundle keeps workerd's modules outside", async () => {
  const dir = mkdtempSync(join(tmpdir(), "celeiro-bundle-"));
  writeFileSync(join(dir, "w.js"), 'import { DurableObject } from "cloudflare:workers";\nimport { Buffer } from "node:buffer";\nimport fs from "fs";\nexport class A extends DurableObject {}\nexport default { fetch: () => new Response(Buffer.from(String(fs)).toString()) };\n');
  const code = await bundle(dir, join(dir, "w.js"), {});
  for (const m of ["cloudflare:workers", "node:buffer", '"fs"']) assert.ok(code.includes(m), m);
  assert.throws(() => findConfig(dir), /no wrangler.jsonc there/);
});

test("wrangler.jsonc: comments and trailing commas", () => {
  assert.deepEqual(parseJsonc('{ /* a */ "a": "//not a comment", // b\n "b": [1, 2, /* c */ ], }'), { a: "//not a comment", b: [1, 2] });
  assert.deepEqual(parseJsonc('{"a": "x\\"y,}"}'), { a: 'x"y,}' });
});

test("a wrong flag is a message, not a crash", async () => {
  assert.equal(await main(["login", "https://api.test", "--token"]), 1);
  assert.match(out, /celeiro: .*--token/);
  assert.equal(await main(["deploy", "--nope"]), 1);
  assert.match(out, /Unknown option '--nope'/);
});

test("the API's URL", () => {
  assert.equal(apiUrl("api.example.com"), "https://api.example.com");
  assert.equal(apiUrl("http://api.localhost:8080/"), "http://api.localhost:8080");
});
