// End-to-end smoke test of R2 on a celeiro cluster. The binding is workerd's
// own (`/workerd/r2.js`): this checks that celeiro wires it, and that the
// cluster's store serves it (ranges, conditional writes, multipart), not R2
// itself. Deploy with
//   celeirod deploy -c examples/r2-test --host r2-test.localhost
// and GET / — it returns a JSON report and status 200 only if every check passed.

const results = [];
function check(name, ok, detail) {
  results.push({ name, ok: !!ok, ...(ok ? {} : { detail }) });
}

async function sha256(buf) {
  const d = await crypto.subtle.digest("SHA-256", buf);
  return [...new Uint8Array(d)].map((b) => b.toString(16).padStart(2, "0")).join("");
}

async function run(env) {
  const B = env.BUCKET;
  const p = `run-${Date.now()}-${Math.random().toString(36).slice(2)}/`;

  // put / get / head with metadata
  const put = await B.put(p + "hello.txt", "hello world", {
    httpMetadata: { contentType: "text/plain", cacheControl: "max-age=60" },
    customMetadata: { "Owner-Name": "celeiro", emoji: "✓" },
  });
  check("put returns object", put && put.key === p + "hello.txt" && put.size === 11, put);
  check("put etag is md5", put && /^[0-9a-f]{32}$/.test(put.etag), put?.etag);

  const got = await B.get(p + "hello.txt");
  check("get body", got && (await got.text()) === "hello world");
  check("get etag matches put", got?.etag === put?.etag, [got?.etag, put?.etag]);
  check("get httpEtag quoted", got?.httpEtag === `"${put?.etag}"`, got?.httpEtag);
  check("get contentType", got?.httpMetadata?.contentType === "text/plain", got?.httpMetadata);
  check("get cacheControl", got?.httpMetadata?.cacheControl === "max-age=60", got?.httpMetadata);
  check("get customMetadata", got?.customMetadata?.["Owner-Name"] === "celeiro" && got?.customMetadata?.emoji === "✓", got?.customMetadata);
  check("get uploaded is recent", got && Math.abs(Date.now() - got.uploaded.getTime()) < 120_000, got?.uploaded);
  const h = new Headers();
  got?.writeHttpMetadata(h);
  check("writeHttpMetadata", h.get("content-type") === "text/plain", [...h]);

  const head = await B.head(p + "hello.txt");
  check("head size", head?.size === 11 && !("body" in head), head);
  check("head customMetadata", head?.customMetadata?.emoji === "✓", head?.customMetadata);

  check("get missing is null", (await B.get(p + "nope")) === null);
  check("head missing is null", (await B.head(p + "nope")) === null);

  // ranges
  const r1 = await B.get(p + "hello.txt", { range: { offset: 2, length: 3 } });
  check("range offset+length", (await r1?.text()) === "llo" && r1?.range?.offset === 2 && r1?.range?.length === 3, r1?.range);
  const r2 = await B.get(p + "hello.txt", { range: { suffix: 5 } });
  check("range suffix", (await r2?.text()) === "world", r2?.range);
  const r3 = await B.get(p + "hello.txt", { range: { offset: 6 } });
  check("range offset only", (await r3?.text()) === "world");
  const r4 = await B.get(p + "hello.txt", { range: new Headers({ range: "bytes=0-4" }) });
  check("range via Headers", (await r4?.text()) === "hello");

  // conditional get
  const cg1 = await B.get(p + "hello.txt", { onlyIf: { etagMatches: "deadbeef" } });
  check("get onlyIf mismatch → object without body", cg1 !== null && !("body" in cg1) && cg1.etag === put?.etag, cg1);
  const cg2 = await B.get(p + "hello.txt", { onlyIf: { etagMatches: put?.etag } });
  check("get onlyIf match → body", (await cg2?.text?.()) === "hello world");
  const cg3 = await B.get(p + "hello.txt", { onlyIf: new Headers({ "if-none-match": `"${put?.etag}"` }) });
  check("get If-None-Match current → no body", cg3 !== null && !("body" in cg3));

  // conditional put (atomic create / compare-and-swap)
  const c1 = await B.put(p + "hello.txt", "clobber", { onlyIf: { etagDoesNotMatch: "*" } });
  check("put create-only on existing → null", c1 === null, c1);
  const c2 = await B.put(p + "lock", "owner-1", { onlyIf: { etagDoesNotMatch: "*" } });
  check("put create-only on new key", c2 !== null);
  const c3 = await B.put(p + "lock", "owner-2", { onlyIf: { etagMatches: c2?.etag } });
  check("put if-match current etag", c3 !== null);
  const c4 = await B.put(p + "lock", "owner-3", { onlyIf: { etagMatches: c2?.etag } });
  check("put if-match stale etag → null", c4 === null);
  check("lock value", (await (await B.get(p + "lock"))?.text()) === "owner-2");

  // binary, larger body, odd keys
  const bin = new Uint8Array(1024 * 1024 + 7);
  for (let i = 0; i < bin.length; i += 65536) crypto.getRandomValues(bin.subarray(i, i + 65536));
  await B.put(p + "bin", bin);
  const binBack = await (await B.get(p + "bin")).arrayBuffer();
  check("1 MiB binary roundtrip", (await sha256(binBack)) === (await sha256(bin)), binBack.byteLength);
  const odd = p + "dir/ünï cøde/x%2F?#.txt";
  await B.put(odd, "odd");
  check("unicode/odd key roundtrip", (await (await B.get(odd))?.text()) === "odd");
  // AWS and R2 accept "..", filesystem-backed stores (RustFS, MinIO) don't:
  // either way it must roundtrip or fail as an invalid name, never a 500.
  const dots = p + "a/../b";
  let dotsResult;
  try {
    await B.put(dots, "dots");
    dotsResult = (await (await B.get(dots))?.text()) === "dots" ? "roundtrip" : "mismatch";
  } catch (e) {
    dotsResult = String(e).includes("(10020)") ? "invalid-name" : String(e);
  }
  check("'..' key roundtrips or is rejected cleanly", dotsResult === "roundtrip" || dotsResult === "invalid-name", dotsResult);
  const streamed = new Response("streamed body").body;
  const { readable, writable } = new FixedLengthStream(13);
  streamed.pipeTo(writable);
  await B.put(p + "stream", readable);
  check("stream put", (await (await B.get(p + "stream"))?.text()) === "streamed body");

  // list
  for (const k of ["l/a", "l/b", "l/c/1", "l/c/2", "l/d"]) await B.put(p + k, k, { customMetadata: { k } });
  const all = await B.list({ prefix: p + "l/" });
  check("list prefix", all.objects.map((o) => o.key).join() === ["l/a", "l/b", "l/c/1", "l/c/2", "l/d"].map((k) => p + k).join(), all.objects.map((o) => o.key));
  const delim = await B.list({ prefix: p + "l/", delimiter: "/" });
  check("list delimiter", delim.delimitedPrefixes.join() === p + "l/c/" && delim.objects.length === 3, delim);
  const page1 = await B.list({ prefix: p + "l/", limit: 2 });
  const page2 = await B.list({ prefix: p + "l/", limit: 2, cursor: page1.cursor });
  check("list pagination", page1.truncated && page1.objects.length === 2 && page2.objects[0]?.key === p + "l/c/1", { page1, page2 });
  const after = await B.list({ prefix: p + "l/", startAfter: p + "l/c/2" });
  check("list startAfter", after.objects.map((o) => o.key).join() === p + "l/d", after.objects);
  const withMeta = await B.list({ prefix: p + "l/", include: ["customMetadata", "httpMetadata"] });
  check("list include customMetadata", withMeta.objects[0]?.customMetadata?.k === "l/a", withMeta.objects[0]);

  // delete
  await B.delete(p + "l/a");
  await B.delete([p + "l/b", p + "l/d"]);
  const remaining = await B.list({ prefix: p + "l/" });
  check("delete single + batch", remaining.objects.length === 2, remaining.objects.map((o) => o.key));

  // multipart
  const mp = await B.createMultipartUpload(p + "multi", { httpMetadata: { contentType: "application/x-test" }, customMetadata: { mp: "yes" } });
  const part1 = new Uint8Array(5 * 1024 * 1024).fill(97);
  const part2 = new TextEncoder().encode("tail");
  const up2 = await mp.uploadPart(2, part2);
  const up1 = await mp.uploadPart(1, part1);
  const done = await mp.complete([up1, up2]);
  check("multipart complete", done?.size === part1.length + 4, done);
  const mget = await B.get(p + "multi", { range: { suffix: 6 } });
  check("multipart content", (await mget?.text()) === "aatail");
  check("multipart metadata", mget?.httpMetadata?.contentType === "application/x-test" && mget?.customMetadata?.mp === "yes", [mget?.httpMetadata, mget?.customMetadata]);
  const resumed = B.resumeMultipartUpload(p + "aborted", (await B.createMultipartUpload(p + "aborted")).uploadId);
  await resumed.uploadPart(1, "x");
  await resumed.abort();
  check("multipart abort", (await B.head(p + "aborted")) === null);
  let badPartErr = null;
  try {
    const m2 = await B.createMultipartUpload(p + "bad");
    await m2.complete([{ partNumber: 1, etag: "nonexistent" }]);
  } catch (e) {
    badPartErr = String(e);
  }
  check("multipart invalid part → error", badPartErr !== null, badPartErr);

  // bucket isolation
  await env.OTHER.put(p + "hello.txt", "other bucket");
  check("buckets are isolated", (await (await B.get(p + "hello.txt")).text()) === "hello world" && (await (await env.OTHER.get(p + "hello.txt")).text()) === "other bucket");

  // cleanup
  const left = await B.list({ prefix: p });
  await B.delete(left.objects.map((o) => o.key));
  await env.OTHER.delete(p + "hello.txt");
  check("cleanup", (await B.list({ prefix: p })).objects.length === 0);
}

export default {
  async fetch(request, env) {
    results.length = 0;
    try {
      await run(env);
    } catch (e) {
      check("no exceptions", false, String(e?.stack ?? e));
    }
    const failed = results.filter((r) => !r.ok);
    return Response.json(
      { passed: results.length - failed.length, failed: failed.length, results: failed.length ? results : undefined, failures: failed },
      { status: failed.length ? 500 : 200 },
    );
  },
};
