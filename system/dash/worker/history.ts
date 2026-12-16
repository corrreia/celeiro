// A week of request history, one row per minute per worker and per node, in
// the dashboard's own D1 database. Nodes publish cumulative counters in
// their heartbeats (crates/celeiro-router/src/stats.rs); each run of the
// cron takes the difference from the counters it saw last time.

import { LATENCY_BUCKETS_MS, quantile } from "../shared/types";
import type { NodeReport, Point, Range, Series, Top, Totals, WorkerStats } from "../shared/types";
import type { Sys } from "./sys";

const MINUTE = 60_000;
const KEEP_MS = 8 * 24 * 60 * MINUTE;
const LE = LATENCY_BUCKETS_MS.map((_, i) => `le${i}`).concat(`le${LATENCY_BUCKETS_MS.length}`);
const COUNTS = ["requests", "s2", "s3", "s4", "s5", ...LE];

const RANGES: Record<Range, { span: number; step: number; compare: boolean }> = {
  "1h": { span: 60 * MINUTE, step: MINUTE, compare: true },
  "24h": { span: 24 * 60 * MINUTE, step: 15 * MINUTE, compare: true },
  "7d": { span: 7 * 24 * 60 * MINUTE, step: 120 * MINUTE, compare: false },
};

const SCHEMA = [
  // What each node's counters were at the last run.
  `CREATE TABLE IF NOT EXISTS cursor (node TEXT PRIMARY KEY, started_ms INTEGER NOT NULL, updated_ms INTEGER NOT NULL, workers TEXT NOT NULL)`,
  // scope: 'worker' (name = worker, summed over nodes) or 'node' (name = node, summed over workers).
  `CREATE TABLE IF NOT EXISTS minute (ts INTEGER NOT NULL, scope TEXT NOT NULL, name TEXT NOT NULL, ${COUNTS.map((c) => `${c} INTEGER NOT NULL`).join(", ")}, PRIMARY KEY (ts, scope, name))`,
];

type Counts = number[]; // in COUNTS order

function counts(s: WorkerStats): Counts {
  return [s.requests, s.status[1], s.status[2], s.status[3], s.status[4], ...s.latency_buckets];
}

function minus(a: Counts, b: Counts | undefined): Counts {
  if (!b) return a;
  const d = a.map((x, i) => x - (b[i] ?? 0));
  // A counter that went down was reset: count from zero.
  return d.some((x) => x < 0) ? a : d;
}

function add(into: Map<string, Counts>, key: string, c: Counts) {
  const cur = into.get(key);
  into.set(key, cur ? cur.map((x, i) => x + c[i]) : c.slice());
}

export async function sample(db: D1Database, sys: Sys, now = Date.now()) {
  await db.batch(SCHEMA.map((s) => db.prepare(s)));
  const nodes: NodeReport[] = await sys.nodes.list();
  const { results: rows } = await db.prepare("SELECT node, started_ms, updated_ms, workers FROM cursor").all<{
    node: string;
    started_ms: number;
    updated_ms: number;
    workers: string;
  }>();
  const cursors = new Map(rows.map((r) => [r.node, r]));
  const byWorker = new Map<string, Counts>();
  const byNode = new Map<string, Counts>();
  const stmts: D1PreparedStatement[] = [];

  for (const n of nodes) {
    const seen = cursors.get(n.node);
    cursors.delete(n.node);
    const cur = Object.fromEntries(Object.entries(n.workers ?? {}).map(([w, s]) => [w, counts(s)]));
    if (seen?.updated_ms === n.updated_ms) continue;
    // A node seen for the first time only sets its cursor: its counters go
    // back to when it started, which may be days.
    if (seen) {
      const prev: Record<string, Counts> = seen.started_ms === n.started_ms ? JSON.parse(seen.workers) : {};
      for (const [w, c] of Object.entries(cur)) {
        const d = minus(c, prev[w]);
        if (!d[0]) continue;
        add(byWorker, w, d);
        add(byNode, n.node, d);
      }
    }
    stmts.push(
      db
        .prepare("INSERT OR REPLACE INTO cursor (node, started_ms, updated_ms, workers) VALUES (?, ?, ?, ?)")
        .bind(n.node, n.started_ms, n.updated_ms, JSON.stringify(cur)),
    );
  }
  // Nodes whose heartbeat is gone (forgotten).
  for (const node of cursors.keys()) stmts.push(db.prepare("DELETE FROM cursor WHERE node = ?").bind(node));

  const ts = Math.floor(now / MINUTE) * MINUTE;
  const upsert = `INSERT INTO minute (ts, scope, name, ${COUNTS.join(", ")}) VALUES (?, ?, ?, ${COUNTS.map(() => "?").join(", ")})
    ON CONFLICT (ts, scope, name) DO UPDATE SET ${COUNTS.map((c) => `${c} = ${c} + excluded.${c}`).join(", ")}`;
  for (const [scope, m] of [["worker", byWorker], ["node", byNode]] as const) {
    for (const [name, c] of m) stmts.push(db.prepare(upsert).bind(ts, scope, name, ...c));
  }
  stmts.push(db.prepare("DELETE FROM minute WHERE ts < ?").bind(now - KEEP_MS));
  await db.batch(stmts);
}

type Row = Record<string, number> & { t?: number; name?: string };

const SUMS = COUNTS.map((c) => `SUM(${c}) AS ${c}`).join(", ");

function totals(r: Row | undefined): Totals {
  if (!r || !r.requests) return { requests: 0, s5: 0, p95: null };
  return { requests: r.requests, s5: r.s5, p95: quantile(LE.map((c) => r[c]), 0.95) };
}

function where(scope: "worker" | "node", name: string | null) {
  return name ? { sql: "scope = ? AND name = ?", args: [scope, name] } : { sql: "scope = ?", args: [scope] };
}

/** Requests over a range: for one worker or node, or (no name) the whole cluster. */
export async function series(db: D1Database, range: Range, scope: "worker" | "node", name: string | null, now = Date.now()): Promise<Series> {
  const { span, step, compare } = RANGES[range];
  const end = Math.floor(now / step) * step; // start of the last (partial) step
  const start = end - span + step;
  const w = where(scope, name);
  const empty = { results: [] as Row[] };
  const [byStep, prev] = await Promise.all([
    db
      // D1 binds JS numbers as REAL, so round down with %, not integer division.
      .prepare(`SELECT CAST(ts - ts % ? AS INTEGER) AS t, ${SUMS} FROM minute WHERE ${w.sql} AND ts >= ? GROUP BY t ORDER BY t`)
      .bind(step, ...w.args, start)
      .all<Row>()
      .catch(() => empty),
    compare
      ? db
          .prepare(`SELECT ${SUMS} FROM minute WHERE ${w.sql} AND ts >= ? AND ts < ?`)
          .bind(...w.args, start - span, start)
          .first<Row>()
          .catch(() => null)
      : Promise.resolve(null),
  ]);
  const at = new Map(byStep.results.map((r) => [r.t, r]));
  const points: Point[] = [];
  const sum: Row = Object.fromEntries(COUNTS.map((c) => [c, 0])) as Row;
  for (let t = start; t <= end; t += step) {
    const r = at.get(t);
    const le = LE.map((c) => r?.[c] ?? 0);
    for (const c of COUNTS) sum[c] += r?.[c] ?? 0;
    points.push({
      t,
      requests: r?.requests ?? 0,
      s2: r?.s2 ?? 0,
      s3: r?.s3 ?? 0,
      s4: r?.s4 ?? 0,
      s5: r?.s5 ?? 0,
      p50: quantile(le, 0.5),
      p95: quantile(le, 0.95),
      p99: quantile(le, 0.99),
    });
  }
  return { range, step_ms: step, points, totals: totals(sum), previous: compare ? totals(prev ?? undefined) : null };
}

/** Totals over a range for each worker (or node) that served requests. */
export async function top(db: D1Database, range: Range, scope: "worker" | "node", now = Date.now()): Promise<Top> {
  const { span, step } = RANGES[range];
  const start = Math.floor(now / step) * step - span + step;
  const { results } = await db
    .prepare(`SELECT name, ${SUMS} FROM minute WHERE scope = ? AND ts >= ? GROUP BY name`)
    .bind(scope, start)
    .all<Row>()
    .catch(() => ({ results: [] as Row[] }));
  return Object.fromEntries(results.map((r) => [r.name as unknown as string, totals(r)]));
}

export function isRange(r: string | null): r is Range {
  return r === "1h" || r === "24h" || r === "7d";
}
