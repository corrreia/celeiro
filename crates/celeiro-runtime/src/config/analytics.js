// celeiro's Analytics Engine store. workerd's `analyticsEngine` binding
// POSTs each data point, as the JSON of its `AnalyticsEngineEvent`
// (`api/analytics-engine.capnp`), to the service the binding names:
// `celeiro-ae:<dataset>`, which reaches this Worker through its socket.
// Points are kept per dataset in a Durable Object's SQLite, so in the
// cluster's bucket, for RETENTION_DAYS, as Cloudflare keeps them for three
// months. `query()` answers Cloudflare's Analytics Engine SQL, translated
// to SQLite by `sql.js`, in Cloudflare's output formats.

import { DurableObject, WorkerEntrypoint } from "cloudflare:workers";
import { BLOBS, DOUBLES, render, translate } from "./sql.js";

const PREFIX = "celeiro-ae:";
const RETENTION_DAYS = 92;
const FLUSH_MS = 1000;
const MAX_BATCH = 500;
const COLUMNS = ["timestamp", "index1", ...BLOBS, ...DOUBLES, "_sample_interval"];

/** A capnp `Data` field as JSON: an array of bytes, or base64. */
function bytes(v) {
  if (v == null) return null;
  if (Array.isArray(v)) return new TextDecoder().decode(new Uint8Array(v));
  if (typeof v === "string") {
    try {
      return new TextDecoder().decode(Uint8Array.from(atob(v), (c) => c.charCodeAt(0)));
    } catch {
      return v;
    }
  }
  return null;
}

/** `YYYY-MM-DD HH:MM:SS`, as Cloudflare's SQL API returns timestamps. */
function stamp(ms) {
  return new Date(ms).toISOString().slice(0, 19).replace("T", " ");
}

function row(e) {
  const ns = Number(e.timestamp ?? 0);
  const ms = ns > 0 ? Math.floor(ns / 1e6) : Date.now();
  return [
    stamp(ms),
    bytes(e.index1) ?? "",
    ...BLOBS.map((b) => bytes(e[b]) ?? ""),
    ...DOUBLES.map((d) => (e[d] == null ? 0 : Number(e[d]))),
    1,
  ];
}

export function datasetOf(e) {
  const name = bytes(e.dataset) ?? "";
  return name.startsWith(PREFIX) ? name.slice(PREFIX.length) : name;
}

const pending = new Map();
let flushing = null;

export default {
  async fetch(request, env, ctx) {
    if (request.method !== "POST") return new Response("not found", { status: 404 });
    const e = await request.json();
    const dataset = datasetOf(e);
    if (!dataset) return new Response("no dataset", { status: 400 });
    let rows = pending.get(dataset);
    if (!rows) pending.set(dataset, (rows = []));
    rows.push(row(e));
    // Points are batched for a second per dataset: one commit, one upload.
    if (!flushing) {
      flushing = new Promise((r) => setTimeout(r, FLUSH_MS)).then(() => flush(env));
      ctx.waitUntil(flushing);
    }
    return new Response(null, { status: 204 });
  },
};

async function flush(env) {
  const batches = [...pending];
  pending.clear();
  flushing = null;
  await Promise.all(
    batches.map(async ([dataset, rows]) => {
      for (let i = 0; i < rows.length; i += MAX_BATCH) {
        await env.DATASET.get(env.DATASET.idFromName(dataset)).write(dataset, rows.slice(i, i + MAX_BATCH));
      }
    }),
  );
}

/** What SYS calls: the datasets and their sizes, and SQL over one. */
export class Query extends WorkerEntrypoint {
  async datasets() {
    const names = await this.env.DATASET.get(this.env.DATASET.idFromName(INDEX)).names();
    return Promise.all(
      names.map(async (name) => ({ name, ...(await this.env.DATASET.get(this.env.DATASET.idFromName(name)).stats()) })),
    );
  }

  /**
   * One Analytics Engine SQL statement: an object for FORMAT JSON (the
   * default), text for JSONEachRow and TabSeparated.
   */
  async query(sql) {
    const started = Date.now();
    const plan = translate(sql);
    const index = this.env.DATASET.get(this.env.DATASET.idFromName(INDEX));
    if (plan.show === "tables") {
      const names = await index.names();
      return render([{ name: "dataset", type: "String" }], names.map((n) => [n]), plan.format);
    }
    if (plan.show === "timezones") {
      const zones = typeof Intl.supportedValuesOf === "function" ? Intl.supportedValuesOf("timeZone") : ["Etc/UTC"];
      return render([{ name: "name", type: "String" }], zones.map((z) => [z]), plan.format);
    }
    if (plan.show === "timezone") return render([{ name: "timezone", type: "String" }], [["Etc/UTC"]], plan.format);
    let stub = index;
    if (plan.dataset !== null) {
      if (!(await index.names()).includes(plan.dataset)) throw new Error(`unknown table ${plan.dataset}: no Worker has written to that dataset`);
      stub = this.env.DATASET.get(this.env.DATASET.idFromName(plan.dataset));
    }
    const { rows, rows_read } = await stub.run(plan.dataset, plan.sql);
    return render(plan.columns, rows, plan.format, { elapsed: (Date.now() - started) / 1000, rows_read });
  }
}

const INDEX = "~index";

export class Dataset extends DurableObject {
  constructor(ctx, env) {
    super(ctx, env);
    this.sql = ctx.storage.sql;
    this.sql.exec("CREATE TABLE IF NOT EXISTS _names (name TEXT PRIMARY KEY)");
  }

  table(dataset) {
    return `"${dataset.replaceAll('"', "")}"`;
  }

  ensure(dataset) {
    const t = this.table(dataset);
    this.sql.exec(
      `CREATE TABLE IF NOT EXISTS ${t} (timestamp TEXT NOT NULL, index1 TEXT NOT NULL, ${BLOBS.map((b) => `${b} TEXT`).join(", ")}, ${DOUBLES.map((d) => `${d} REAL`).join(", ")}, _sample_interval INTEGER NOT NULL DEFAULT 1)`,
    );
    this.sql.exec(`CREATE INDEX IF NOT EXISTS ${this.table(dataset + "_ts")} ON ${t} (timestamp)`);
  }

  async write(dataset, rows) {
    this.ensure(dataset);
    const t = this.table(dataset);
    const cols = COLUMNS.filter((c) => c !== "dataset");
    const marks = cols.map(() => "?").join(", ");
    for (const r of rows) this.sql.exec(`INSERT INTO ${t} (${cols.join(", ")}) VALUES (${marks})`, ...r);
    if (!(await this.ctx.storage.get("indexed"))) {
      await this.env.DATASET.get(this.env.DATASET.idFromName(INDEX)).add(dataset);
      await this.ctx.storage.put("indexed", true);
    }
    if (!(await this.ctx.storage.getAlarm())) await this.ctx.storage.setAlarm(Date.now() + 3600_000);
  }

  async alarm() {
    for (const { name } of this.sql.exec("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE '\\_%' ESCAPE '\\'").toArray()) {
      this.sql.exec(`DELETE FROM ${this.table(name)} WHERE timestamp < ?`, stamp(Date.now() - RETENTION_DAYS * 86400_000));
    }
    await this.ctx.storage.setAlarm(Date.now() + 86400_000);
  }

  add(name) {
    this.sql.exec("INSERT OR IGNORE INTO _names (name) VALUES (?)", name);
  }

  names() {
    return this.sql.exec("SELECT name FROM _names ORDER BY name").toArray().map((r) => r.name);
  }

  stats() {
    const tables = this.sql.exec("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE '\\_%' ESCAPE '\\'").toArray();
    if (!tables.length) return { count: 0, first: null, last: null };
    const t = this.table(tables[0].name);
    const r = this.sql.exec(`SELECT count(*) AS count, min(timestamp) AS first, max(timestamp) AS last FROM ${t}`).one();
    return { count: r.count, first: r.first, last: r.last };
  }

  /** Runs SQL that `translate()` generated, never text from a caller. */
  run(dataset, sql) {
    if (dataset !== null) this.ensure(dataset);
    const cursor = this.sql.exec(sql);
    const rows = [...cursor.raw()];
    return { rows, rows_read: cursor.rowsRead };
  }
}
