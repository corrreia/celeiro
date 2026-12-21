// End-to-end smoke test of KV on a celeiro cluster. The binding is workerd's
// own (`/workerd/kv.js`): this checks that celeiro wires it, and that the
// cluster's store serves it, not KV itself. Deploy with
//   celeirod deploy -c examples/kv-test --host kv-test.localhost
// GET /             runs the suite (200 only if every check passed)
// GET /expiry/set   writes a key with a 60s TTL
// GET /expiry/check after >60s: verifies the key is gone from get and list

const results = [];
function check(name, ok, detail) {
  results.push({ name, ok: !!ok, ...(ok ? {} : { detail }) });
}
async function throws(fn) {
  try {
    await fn();
    return null;
  } catch (e) {
    return String(e);
  }
}

async function run(env) {
  const KV = env.KV;
  const p = `run-${Date.now()}-${Math.random().toString(36).slice(2)}/`;

  // basic
  await KV.put(p + "greeting", "hello");
  check("get text", (await KV.get(p + "greeting")) === "hello");
  check("get missing is null", (await KV.get(p + "missing")) === null);
  await KV.put(p + "obj", JSON.stringify({ a: 1, b: [true] }));
  check("get json", (await KV.get(p + "obj", "json"))?.b?.[0] === true);
  check("get json via options", (await KV.get(p + "obj", { type: "json", cacheTtl: 60 }))?.a === 1);
  const ab = await KV.get(p + "greeting", "arrayBuffer");
  check("get arrayBuffer", ab instanceof ArrayBuffer && ab.byteLength === 5);
  const st = await KV.get(p + "greeting", "stream");
  check("get stream", (await new Response(st).text()) === "hello");
  await KV.put(p + "unicode", "ünïcødé ✓ 😀");
  check("unicode value", (await KV.get(p + "unicode")) === "ünïcødé ✓ 😀");
  await KV.put(p + "empty", "");
  check("empty value", (await KV.get(p + "empty")) === "");
  const big = "x".repeat(1024 * 1024);
  await KV.put(p + "big", big);
  check("1 MiB value", (await KV.get(p + "big"))?.length === big.length);
  await KV.put(p + "binary", new Uint8Array([0, 255, 1, 254]));
  check("binary value", new Uint8Array(await KV.get(p + "binary", "arrayBuffer")).join() === "0,255,1,254");
  await KV.put(p + "streamed", new Response("from a stream").body);
  check("stream put", (await KV.get(p + "streamed")) === "from a stream");

  // overwrite + delete
  await KV.put(p + "greeting", "bye");
  check("overwrite", (await KV.get(p + "greeting")) === "bye");
  await KV.delete(p + "greeting");
  check("delete", (await KV.get(p + "greeting")) === null);
  await KV.delete(p + "never-existed");
  check("delete missing is ok", true);

  // metadata
  await KV.put(p + "meta", "v", { metadata: { owner: "celeiro", n: 42, nested: { ok: true }, emoji: "✓" } });
  const wm = await KV.getWithMetadata(p + "meta");
  check("getWithMetadata value", wm.value === "v", wm);
  check("getWithMetadata metadata", wm.metadata?.n === 42 && wm.metadata?.nested?.ok === true && wm.metadata?.emoji === "✓", wm.metadata);
  const wmNone = await KV.getWithMetadata(p + "obj", "json");
  check("getWithMetadata without metadata", wmNone.value?.a === 1 && wmNone.metadata === null, wmNone);
  const wmMissing = await KV.getWithMetadata(p + "missing");
  check("getWithMetadata missing", wmMissing.value === null && wmMissing.metadata === null);
  check("metadata > 1KiB rejected", (await throws(() => KV.put(p + "m2", "v", { metadata: { x: "y".repeat(1100) } }))) !== null);

  // expiration
  const future = Math.floor(Date.now() / 1000) + 3600;
  await KV.put(p + "exp-abs", "v", { expiration: future });
  await KV.put(p + "exp-ttl", "v", { expirationTtl: 120 });
  check("ttl < 60 rejected", (await throws(() => KV.put(p + "x", "v", { expirationTtl: 30 }))) !== null);
  check("expiration in the past rejected", (await throws(() => KV.put(p + "x", "v", { expiration: 1000 }))) !== null);

  // key validation
  check("empty key rejected", (await throws(() => KV.put("", "v"))) !== null);
  check("'..' key rejected", (await throws(() => KV.get(".."))) !== null);
  check("513-byte key rejected", (await throws(() => KV.put("k".repeat(513), "v"))) !== null);
  const k512 = p + "k".repeat(512 - p.length);
  await KV.put(k512, "max");
  check("512-byte key works", (await KV.get(k512)) === "max");
  const urlKey = p + "https://example.com//a/../b?c=d#e f";
  await KV.put(urlKey, "url");
  check("URL-like key with // and ..", (await KV.get(urlKey)) === "url");

  // list
  const lp = p + "list/";
  const names = ["a", "b", "b/1", "b/2", "c", "z", "é"].map((n) => lp + n);
  for (const n of names) await KV.put(n, n, { metadata: { n } });
  const all = await KV.list({ prefix: lp });
  check("list prefix + order", all.keys.map((k) => k.name).join() === names.join() && all.list_complete === true, all.keys.map((k) => k.name));
  check("list metadata", all.keys[0]?.metadata?.n === lp + "a", all.keys[0]);
  const sub = await KV.list({ prefix: lp + "b" });
  check("list narrow prefix", sub.keys.length === 3, sub.keys.map((k) => k.name));
  const pg1 = await KV.list({ prefix: lp, limit: 3 });
  const pg2 = await KV.list({ prefix: lp, limit: 3, cursor: pg1.cursor });
  const pg3 = await KV.list({ prefix: lp, limit: 3, cursor: pg2.cursor });
  const paged = [...pg1.keys, ...pg2.keys, ...pg3.keys].map((k) => k.name);
  check("list pagination", !pg1.list_complete && pg1.cursor && paged.join() === names.join() && pg3.list_complete, { paged, pg1: pg1.list_complete, pg3: pg3.list_complete });
  const exp = await KV.list({ prefix: p + "exp-" });
  const abs = exp.keys.find((k) => k.name === p + "exp-abs");
  const ttl = exp.keys.find((k) => k.name === p + "exp-ttl");
  check("list expiration (absolute)", abs?.expiration === future, abs);
  check("list expiration (ttl)", ttl && Math.abs(ttl.expiration - (Date.now() / 1000 + 120)) < 10, ttl);
  check("list limit > 1000 rejected", (await throws(() => KV.list({ limit: 1001 }))) !== null);

  // bulk get
  const bulk = await KV.get([lp + "a", lp + "c", lp + "missing"]);
  check("bulk get", bulk instanceof Map && bulk.get(lp + "a") === lp + "a" && bulk.get(lp + "missing") === null && bulk.size === 3, bulk && [...bulk]);
  await KV.put(p + "j1", '{"x":1}');
  await KV.put(p + "j2", '{"x":2}', { metadata: { m: 2 } });
  const bulkJson = await KV.get([p + "j1", p + "j2"], "json");
  check("bulk get json", bulkJson.get(p + "j2")?.x === 2);
  const bulkMeta = await KV.getWithMetadata([p + "j1", p + "j2"], "json");
  check("bulk getWithMetadata", bulkMeta.get(p + "j2")?.metadata?.m === 2 && bulkMeta.get(p + "j1")?.metadata === null, bulkMeta && [...bulkMeta]);
  check("bulk json on non-json fails", (await throws(() => KV.get([lp + "a"], "json"))) !== null);

  // isolation
  await env.OTHER.put(p + "iso", "other");
  check("namespaces are isolated", (await KV.get(p + "iso")) === null && (await env.OTHER.get(p + "iso")) === "other");

  // cleanup
  let cursor;
  do {
    const page = await KV.list({ prefix: p, cursor });
    await Promise.all(page.keys.map((k) => KV.delete(k.name)));
    cursor = page.list_complete ? undefined : page.cursor;
  } while (cursor);
  await env.OTHER.delete(p + "iso");
  check("cleanup", (await KV.list({ prefix: p })).keys.length === 0);
}

export default {
  async fetch(request, env) {
    const path = new URL(request.url).pathname;
    if (path === "/expiry/set") {
      await env.KV.put("expiry-test", "short-lived", { expirationTtl: 60 });
      return Response.json({ set: await env.KV.get("expiry-test"), list: (await env.KV.list({ prefix: "expiry-test" })).keys });
    }
    if (path === "/expiry/check") {
      const value = await env.KV.get("expiry-test");
      const listed = (await env.KV.list({ prefix: "expiry-test" })).keys.length;
      return Response.json({ value, listed, ok: value === null && listed === 0 }, { status: value === null && listed === 0 ? 200 : 500 });
    }
    results.length = 0;
    try {
      await run(env);
    } catch (e) {
      check("no exceptions", false, String(e?.stack ?? e));
    }
    const failed = results.filter((r) => !r.ok);
    return Response.json({ passed: results.length - failed.length, failed: failed.length, failures: failed }, { status: failed.length ? 500 : 200 });
  },
};
