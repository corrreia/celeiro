// One module for every stress-test app. What an app does depends on the
// bindings its profile gave it (see plan.py); each request names an action
// in its path, e.g. GET /kv.get or GET /d1.write. An action an app has no
// binding for answers 404, so a wrong plan shows up in the load's stats.
//
// Actions:
//   ok, cpu, boom             no binding; boom always throws (exception metrics)
//   kv.get, kv.put, kv.meta, kv.delete, kv.list, kv.big
//   r2.get, r2.range, r2.head, r2.put, r2.big, r2.multipart, r2.list, r2.delete, r2.cond
//   d1.read, d1.write, d1.batch, d1.raw, d1.exec, d1.slow
//   api.get, api.put          KV in front of D1 (cache-aside)
//   do.sql, do.kv, do.alarm, do.list, do.many, do.reset
//   do.wide                   one of 50,000 objects per app: objects by the thousand
//   q.send, q.batch, q.delay
//   wf.start, wf.event, wf.status, wf.stop
//   rl.check
//   peer                      fetch() another app through the router (?peers=N);
//                             workerd refuses private addresses, so only where
//                             the apps' hostnames resolve to public ones
//
// Queue consumers retry about 5% of messages; with max_retries they end in a
// dead letter queue, consumed by another app. Workflows sleep, retry a step
// that fails once, and wait for an event that sometimes comes.

import { DurableObject, WorkflowEntrypoint } from "cloudflare:workers";

const pick = (n) => Math.floor(Math.random() * n);
const chance = (p) => Math.random() < p;
const bytes = (n) => {
  const b = new Uint8Array(n);
  crypto.getRandomValues(b.subarray(0, Math.min(n, 65536)));
  return b;
};
const MiB = 1024 * 1024;

export class Counter extends DurableObject {
  constructor(ctx, env) {
    super(ctx, env);
    ctx.storage.sql.exec("CREATE TABLE IF NOT EXISTS counters (k TEXT PRIMARY KEY, n INTEGER, at INTEGER)");
  }
  sql(k) {
    // deleteAll() drops the table too.
    this.ctx.storage.sql.exec("CREATE TABLE IF NOT EXISTS counters (k TEXT PRIMARY KEY, n INTEGER, at INTEGER)");
    this.ctx.storage.sql.exec(
      "INSERT INTO counters VALUES (?, 1, ?) ON CONFLICT(k) DO UPDATE SET n = n + 1, at = excluded.at",
      k,
      Date.now(),
    );
    return this.ctx.storage.sql.exec("SELECT n FROM counters WHERE k = ?", k).one().n;
  }
  async kv(k) {
    const n = ((await this.ctx.storage.get(k)) ?? 0) + 1;
    await this.ctx.storage.put({ [k]: n, at: Date.now() });
    return n;
  }
  async list() {
    return (await this.ctx.storage.list({ limit: 50 })).size;
  }
  async arm(ms) {
    if (!(await this.ctx.storage.getAlarm())) await this.ctx.storage.setAlarm(Date.now() + ms);
    return "armed";
  }
  async alarm() {
    await this.ctx.storage.put("alarms", ((await this.ctx.storage.get("alarms")) ?? 0) + 1);
    if (chance(0.3)) await this.ctx.storage.setAlarm(Date.now() + 5000 + pick(20000));
  }
  async reset() {
    await this.ctx.storage.deleteAlarm();
    await this.ctx.storage.deleteAll();
    return "reset";
  }
}

export class Flow extends WorkflowEntrypoint {
  async run(event, step) {
    const n = event.payload.n;
    const a = await step.do("first", async () => n * 2);
    await step.sleep("nap", `${1 + (n % 15)} seconds`);
    // Fails on its first attempt in a third of instances: exercises retries.
    const b = await step.do("flaky", { retries: { limit: 3, delay: "1 second", backoff: "constant" } }, async () => {
      if (n % 3 === 0 && !(await this.env.KV?.get(`wf-ok:${event.instanceId}`))) {
        await this.env.KV?.put(`wf-ok:${event.instanceId}`, "1", { expirationTtl: 600 });
        if (this.env.KV) throw new Error("flaky step, first attempt");
      }
      return a + 1;
    });
    let approved = null;
    if (n % 2 === 0) {
      try {
        approved = await step.waitForEvent("approval", { type: "approve", timeout: "30 seconds" });
      } catch {
        approved = "timed out";
      }
    }
    await step.do("record", async () => {
      if (this.env.DB) {
        await this.env.DB.prepare("CREATE TABLE IF NOT EXISTS flows (id TEXT PRIMARY KEY, n INTEGER, at INTEGER)").run();
        await this.env.DB.prepare("INSERT OR REPLACE INTO flows VALUES (?, ?, ?)").bind(event.instanceId, n, Date.now()).run();
      }
    });
    return { a, b, approved: approved?.payload ?? approved };
  }
}

const SCHEMA = [
  "CREATE TABLE IF NOT EXISTS items (id INTEGER PRIMARY KEY, app TEXT, k INTEGER, v INTEGER, body TEXT, at INTEGER)",
  "CREATE INDEX IF NOT EXISTS items_app ON items (app, k)",
];
async function schema(env) {
  await env.DB.batch(SCHEMA.map((s) => env.DB.prepare(s)));
}
// Keeps each app's rows in a database bounded.
const TRIM = "DELETE FROM items WHERE app = ?1 AND id < (SELECT max(id) - 400 FROM items WHERE app = ?1)";

async function act(what, env, url, app) {
  const need = (b) => {
    if (!env[b]) throw Object.assign(new Error(`no ${b} binding`), { status: 404 });
    return env[b];
  };
  switch (what) {
    case "ok":
      return "ok";
    case "cpu": {
      let x = 0;
      for (let i = 0, n = 200000 + pick(2000000); i < n; i++) x += Math.sqrt(i);
      return `cpu ${x | 0}`;
    }
    case "boom":
      throw new Error("boom: an uncaught exception on purpose");

    // KV
    case "kv.get": {
      const v = await need("KV").get(`k${pick(200)}`, { cacheTtl: chance(0.5) ? 60 : 300 });
      return `kv ${v?.length ?? "miss"}`;
    }
    case "kv.put":
      await need("KV").put(`k${pick(200)}`, "v".repeat(10 + pick(2000)), chance(0.3) ? { expirationTtl: 60 + pick(600) } : {});
      return "kv put";
    case "kv.meta": {
      const k = `m${pick(50)}`;
      if (chance(0.3)) await need("KV").put(k, String(Date.now()), { metadata: { app, at: Date.now() } });
      const { value, metadata } = await need("KV").getWithMetadata(k);
      return `kv meta ${value ? metadata?.app : "miss"}`;
    }
    case "kv.delete":
      await need("KV").delete(`k${pick(200)}`);
      return "kv delete";
    case "kv.list":
      return `kv list ${(await need("KV").list({ prefix: chance(0.5) ? "k1" : "", limit: 50 })).keys.length}`;
    case "kv.big":
      // Large values are kept as blobs outside the namespace's object.
      await need("KV").put(`big${pick(5)}`, bytes(100000 + pick(900000)));
      return "kv big";

    // R2
    case "r2.get": {
      const o = await need("FILES").get(`o${pick(100)}`);
      return `r2 ${o ? (await o.arrayBuffer()).byteLength : "miss"}`;
    }
    case "r2.range": {
      const o = await need("FILES").get(`o${pick(100)}`, { range: { offset: pick(500), length: 1000 } });
      return `r2 range ${o ? (await o.arrayBuffer()).byteLength : "miss"}`;
    }
    case "r2.head": {
      const o = await need("FILES").head(`o${pick(100)}`);
      return `r2 head ${o?.size ?? "miss"}`;
    }
    case "r2.put":
      await need("FILES").put(`o${pick(100)}`, bytes(1000 + pick(64000)), {
        httpMetadata: { contentType: "application/octet-stream" },
        customMetadata: { app },
      });
      return "r2 put";
    case "r2.big":
      await need("FILES").put(`big${pick(3)}`, bytes(MiB + pick(3 * MiB)));
      return "r2 big";
    case "r2.multipart": {
      const up = await need("FILES").createMultipartUpload(`mp${pick(2)}`);
      try {
        const p1 = await up.uploadPart(1, bytes(5 * MiB));
        const p2 = await up.uploadPart(2, bytes(100000 + pick(MiB)));
        await up.complete([p1, p2]);
        return "r2 multipart";
      } catch (e) {
        await up.abort().catch(() => {});
        throw e;
      }
    }
    case "r2.list":
      return `r2 list ${(await need("FILES").list({ prefix: chance(0.5) ? "o1" : "", limit: 50 })).objects.length}`;
    case "r2.delete":
      await need("FILES").delete(chance(0.8) ? `o${pick(100)}` : [`o${pick(100)}`, `o${pick(100)}`]);
      return "r2 delete";
    case "r2.cond": {
      const k = `o${pick(100)}`;
      const h = await need("FILES").head(k);
      if (!h) return "r2 cond miss";
      const o = await env.FILES.get(k, { onlyIf: { etagDoesNotMatch: h.etag } });
      return `r2 cond ${o && "body" in o ? "changed" : "not modified"}`;
    }

    // D1
    case "d1.read": {
      const db = need("DB");
      const r = await db.prepare("SELECT count(*) AS n, avg(v) AS a FROM items WHERE app = ?").bind(app).first().catch(() => null);
      return `d1 ${r?.n ?? 0}`;
    }
    case "d1.write": {
      const db = need("DB");
      await schema(env);
      await db.prepare("INSERT INTO items (app, k, v, body, at) VALUES (?, ?, ?, ?, ?)").bind(app, pick(100), pick(1000), "b".repeat(pick(500)), Date.now()).run();
      if (chance(0.1)) await db.prepare(TRIM).bind(app).run();
      return "d1 write";
    }
    case "d1.batch": {
      const db = need("DB");
      await schema(env);
      const ins = db.prepare("INSERT INTO items (app, k, v, at) VALUES (?, ?, ?, ?)");
      const r = await db.batch([
        ...Array.from({ length: 5 + pick(20) }, () => ins.bind(app, pick(100), pick(1000), Date.now())),
        db.prepare("UPDATE items SET v = v + 1 WHERE app = ? AND k = ?").bind(app, pick(100)),
        db.prepare(TRIM).bind(app),
      ]);
      return `d1 batch ${r.length}`;
    }
    case "d1.raw": {
      const rows = await need("DB").prepare("SELECT k, sum(v) FROM items WHERE app = ? GROUP BY k ORDER BY 2 DESC LIMIT 10").bind(app).raw().catch(() => []);
      return `d1 raw ${rows.length}`;
    }
    case "d1.exec":
      await need("DB").exec("CREATE TABLE IF NOT EXISTS pings (at INTEGER);\nINSERT INTO pings VALUES (unixepoch());\nDELETE FROM pings WHERE at < unixepoch() - 600;");
      return "d1 exec";
    case "d1.slow": {
      // A deliberately heavier query: a self-join over the app's rows.
      const r = await need("DB").prepare("SELECT count(*) AS n FROM items a JOIN items b ON a.k = b.k WHERE a.app = ?1 AND b.app = ?1").bind(app).first().catch(() => null);
      return `d1 slow ${r?.n ?? 0}`;
    }

    // KV in front of D1
    case "api.get": {
      const id = pick(100);
      const hit = await need("KV").get(`item:${id}`, "json");
      if (hit) return `api hit ${id}`;
      await schema(env);
      const row = await need("DB").prepare("SELECT k, sum(v) AS v, count(*) AS n FROM items WHERE app = ? AND k = ?").bind(app, id).first();
      await env.KV.put(`item:${id}`, JSON.stringify(row), { expirationTtl: 60 });
      return `api miss ${id}`;
    }
    case "api.put": {
      const id = pick(100);
      await schema(env);
      await need("DB").prepare("INSERT INTO items (app, k, v, at) VALUES (?, ?, ?, ?)").bind(app, id, pick(1000), Date.now()).run();
      await need("KV").delete(`item:${id}`);
      return `api put ${id}`;
    }

    // Durable Objects
    case "do.sql":
    case "do.kv":
    case "do.alarm":
    case "do.list":
    case "do.reset": {
      const ns = need("COUNTER");
      const stub = ns.get(ns.idFromName(`c${pick(20)}`));
      if (what === "do.sql") return `do ${await stub.sql(`k${pick(5)}`)}`;
      if (what === "do.kv") return `do ${await stub.kv(`k${pick(5)}`)}`;
      if (what === "do.alarm") return await stub.arm(1000 + pick(15000));
      if (what === "do.list") return `do list ${await stub.list()}`;
      return await stub.reset();
    }
    case "do.wide": {
      // Most hit a new or idle object, which is loaded from the bucket.
      const ns = need("COUNTER");
      // ?n=w123 picks the object, to call every one that exists.
      const name = url.searchParams.get("n") ?? `w${pick(50000)}`;
      return `do wide ${await ns.get(ns.idFromName(name)).sql("w")}`;
    }
    case "do.many": {
      // Fan out to several objects at once.
      const ns = need("COUNTER");
      const r = await Promise.all(Array.from({ length: 5 }, () => ns.get(ns.idFromName(`c${pick(200)}`)).sql("fan")));
      return `do many ${r.length}`;
    }

    // Queues
    case "q.send":
      await need("JOBS").send({ n: pick(1000), app, at: Date.now() });
      return "queued";
    case "q.batch":
      await need("JOBS").sendBatch(Array.from({ length: 2 + pick(20) }, () => ({ body: { n: pick(1000), app, at: Date.now() } })));
      return "queued batch";
    case "q.delay":
      await need("JOBS").send({ n: pick(1000), app, at: Date.now() }, { delaySeconds: 1 + pick(30) });
      return "queued later";

    // Workflows
    case "wf.start": {
      const i = await need("FLOW").create({ params: { n: pick(1000) } });
      if (env.KV) await env.KV.put(`wf:last:${app}:${pick(10)}`, i.id, { expirationTtl: 600 });
      return `wf ${i.id}`;
    }
    case "wf.event":
    case "wf.status":
    case "wf.stop": {
      const id = env.KV && (await env.KV.get(`wf:last:${app}:${pick(10)}`));
      if (!id) return "wf none";
      const i = await need("FLOW").get(id);
      if (what === "wf.event") {
        await i.sendEvent({ type: "approve", payload: { by: app } }).catch(() => {});
        return "wf event";
      }
      if (what === "wf.stop") {
        await i.terminate().catch(() => {});
        return "wf stop";
      }
      return `wf ${(await i.status()).status}`;
    }

    // Rate limits
    case "rl.check": {
      const { success } = await need("LIMIT").limit({ key: `user${pick(10)}` });
      return success ? "allowed" : "limited";
    }

    // Another app, through the router.
    case "peer": {
      const peers = Number(url.searchParams.get("peers")) || 1;
      const domain = url.hostname.split(".").slice(1).join(".");
      const port = url.port ? `:${url.port}` : "";
      const peer = `${url.protocol}//${app.replace(/\d+$/, (d) => String(pick(peers)).padStart(d.length, "0"))}.${domain}${port}/ok`;
      const r = await fetch(peer);
      await r.text();
      return `peer ${r.status}`;
    }
  }
  throw Object.assign(new Error(`unknown action ${what}`), { status: 404 });
}

export default {
  async fetch(req, env) {
    const url = new URL(req.url);
    const what = url.pathname.slice(1);
    const app = url.hostname.split(".")[0];
    try {
      return new Response((await act(what, env, url, app)) + "\n");
    } catch (e) {
      if (what === "boom") throw e;
      return new Response(`${what} failed: ${e.message}\n`, { status: e.status ?? 500 });
    }
  },

  async queue(batch, env) {
    const dead = batch.queue.includes("-dlq");
    let done = 0;
    for (const m of batch.messages) {
      // Poison about 5% of messages: retried, then dead-lettered.
      if (!dead && m.body.n % 20 === 0) {
        m.retry({ delaySeconds: 1 });
        continue;
      }
      done++;
      m.ack();
    }
    if (env.DB && done) {
      await env.DB.batch([
        env.DB.prepare("CREATE TABLE IF NOT EXISTS consumed (queue TEXT PRIMARY KEY, n INTEGER, at INTEGER)"),
        env.DB.prepare("INSERT INTO consumed VALUES (?, ?, ?) ON CONFLICT(queue) DO UPDATE SET n = n + excluded.n, at = excluded.at").bind(batch.queue, done, Date.now()),
      ]);
    } else if (env.KV && done) {
      await env.KV.put(`consumed:${batch.queue}`, String(Date.now()));
    }
  },

  async scheduled(controller, env) {
    const at = new Date(controller.scheduledTime).toISOString();
    if (env.DB) {
      await env.DB.prepare("CREATE TABLE IF NOT EXISTS items (id INTEGER PRIMARY KEY, app TEXT, k INTEGER, v INTEGER, body TEXT, at INTEGER)").run();
      const r = await env.DB.prepare("SELECT app, count(*) AS n FROM items GROUP BY app ORDER BY n DESC LIMIT 20").all();
      if (env.FILES) await env.FILES.put(`reports/${at.slice(0, 13)}.json`, JSON.stringify(r.results));
    }
    if (env.KV) await env.KV.put("cron:last", at);
  },
};
