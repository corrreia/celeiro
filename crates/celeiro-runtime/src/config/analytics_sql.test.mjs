// Tests the Analytics Engine SQL translator against SQLite:
//   node --test crates/celeiro-runtime/src/config/
// Node's SQLite stands in for workerd's: the same SQL runs in both.

import assert from "node:assert/strict";
import { DatabaseSync } from "node:sqlite";
import { test } from "node:test";
import { BLOBS, DOUBLES, SqlError, render, translate } from "./analytics_sql.js";

const db = new DatabaseSync(":memory:");
db.exec(`CREATE TABLE "hits" (timestamp TEXT NOT NULL, index1 TEXT NOT NULL, ${BLOBS.map((b) => `${b} TEXT`).join(", ")}, ${DOUBLES.map((d) => `${d} REAL`).join(", ")}, _sample_interval INTEGER NOT NULL DEFAULT 1)`);
const insert = db.prepare(`INSERT INTO "hits" (timestamp, index1, blob1, blob2, double1, double2) VALUES (?, ?, ?, ?, ?, ?)`);
for (const r of [
  ["2026-12-17 10:05:00", "pt", "/home", "GET", 1, 120],
  ["2026-12-17 10:20:00", "pt", "/home", "GET", 1, 80],
  ["2026-12-17 11:02:00", "es", "/about", "POST", 1, 300],
  ["2026-12-16 23:59:59", "pt", "/About", "GET", 1, 50],
  ["2026-01-31 12:00:00", "fr", "/home", "GET", 1, 10],
]) {
  insert.run(...r);
}
db.exec(`UPDATE "hits" SET ${BLOBS.slice(2).map((b) => `${b} = ''`).join(", ")}, ${DOUBLES.slice(2).map((d) => `${d} = 0`).join(", ")}`);

function run(sql) {
  const plan = translate(sql);
  const stmt = db.prepare(plan.sql);
  stmt.setReturnArrays(true);
  const rows = stmt.all();
  return render(plan.columns, rows, plan.format);
}
const data = (sql) => run(sql).data;

test("Cloudflare's names, types and output", () => {
  const r = run("SELECT count() FROM hits");
  assert.deepEqual(r.meta, [{ name: "count()", type: "UInt64" }]);
  assert.deepEqual(r.data, [{ "count()": "5" }]);
  assert.equal(r.rows, 1);
  assert.deepEqual(data("SELECT 'Hello Workers Analytics Engine' AS message"), [{ message: "Hello Workers Analytics Engine" }]);
  assert.deepEqual(run("SELECT double2 * 2 + 1 FROM hits LIMIT 1").meta, [{ name: "plus(multiply(double2, 2), 1)", type: "Float64" }]);
});

test("grouping, aliases, positions and timestamps", () => {
  assert.deepEqual(data("SELECT blob1 AS path, sum(double2) AS total, count() c FROM hits WHERE timestamp > '2026-12-01' GROUP BY path ORDER BY total DESC"), [
    { path: "/about", total: 300, c: "1" },
    { path: "/home", total: 200, c: "2" },
    { path: "/About", total: 50, c: "1" },
  ]);
  assert.deepEqual(data("SELECT blob1 AS p, count() FROM hits WHERE p != '/home' GROUP BY 1 ORDER BY 2 DESC, p"), [
    { p: "/About", "count()": "1" },
    { p: "/about", "count()": "1" },
  ]);
  assert.deepEqual(data("SELECT toStartOfInterval(timestamp, INTERVAL '1' HOUR) AS t, sum(_sample_interval) AS n FROM hits WHERE timestamp >= '2026-12-17' GROUP BY t ORDER BY t"), [
    { t: "2026-12-17 10:00:00", n: "2" },
    { t: "2026-12-17 11:00:00", n: "1" },
  ]);
  assert.equal(data("SELECT count() AS n FROM hits WHERE timestamp BETWEEN '2026-12-17' AND '2026-12-18' AND index1 IN ('pt', 'es') AND NOT (blob2 = 'POST')")[0].n, "2");
  assert.equal(data("SELECT count() AS n FROM (SELECT blob1, count() AS c FROM hits GROUP BY blob1) WHERE c > 1")[0].n, "1");
});

test("aggregates SQLite lacks", () => {
  assert.deepEqual(data("SELECT index1, argMax(blob1, double2) a, quantileExactWeighted(0.5)(double2, _sample_interval) med, topK(2)(blob1) top FROM hits GROUP BY index1 ORDER BY index1"), [
    { index1: "es", a: "/about", med: 300, top: ["/about"] },
    { index1: "fr", a: "/home", med: 10, top: ["/home"] },
    { index1: "pt", a: "/home", med: 80, top: ["/home", "/About"] },
  ]);
  assert.deepEqual(data("SELECT quantileWeighted(0.9, double2, _sample_interval) q, topKWeighted(1)(blob1, double2) tw, first_value(blob1) f, last_value(blob1) l FROM hits"), [
    { q: 300, tw: ["/about"], f: "/home", l: "/about" },
  ]);
  assert.deepEqual(data("SELECT if(double2 > 100, 'big', 'small') AS size, countIf(blob2 = 'GET') g, sumIf(double2, blob2 = 'GET') s FROM hits GROUP BY size HAVING g >= 1 ORDER BY size"), [
    { size: "big", g: "1", s: 120 },
    { size: "small", g: "3", s: 140 },
  ]);
});

test("LIKE is case-sensitive, ILIKE is not", () => {
  assert.equal(data("SELECT count() AS n FROM hits WHERE blob1 LIKE '/a%'")[0].n, "1");
  assert.equal(data("SELECT count() AS n FROM hits WHERE blob1 ILIKE '/a%'")[0].n, "2");
  assert.equal(data("SELECT count() AS n FROM hits WHERE blob1 LIKE '/h_me'")[0].n, "3");
});

test("dates, timezones and functions", () => {
  assert.deepEqual(
    data(
      "SELECT formatDateTime(toDateTime('2026-07-01 12:00:00'), '%F %T', 'America/New_York') summer, formatDateTime(toDateTime('2026-01-01 12:00:00'), '%Y-%m-%d %H:%i %a %b %p', 'America/New_York') winter, toHour(toDateTime('2026-07-01 12:00:00'), 'Asia/Kolkata') ist, toStartOfInterval(toDateTime('2026-12-17 10:00:00'), INTERVAL 3 MONTH) q, toDateTime('2026-01-31 10:00:00') + INTERVAL 1 MONTH m, toStartOfWeek(toDateTime('2026-12-17 10:00:00')) w, toDayOfWeek(toDateTime('2026-12-17 10:00:00')) dw, toYYYYMM(toDateTime('2026-12-17 10:00:00')) ym",
    ),
    [{ summer: "2026-07-01 08:00:00", winter: "2026-01-01 07:00 Thu Jan AM", ist: 17, q: "2026-10-01", m: "2026-02-28 10:00:00", w: "2026-12-14", dw: 4, ym: 202612 }],
  );
  assert.deepEqual(
    data(
      "SELECT hex(255) h, bin(14) b, bin('A') ba, bitCount(7) bc, bitRotateLeft(toUInt8(129), 1) rot, intDiv(7, 2) d, round(2.5) r, floor(2.567, 2) f, position(':' IN 'hello: world') p, extract(SECOND FROM toDateTime('2022-06-06 11:30:15')) s, format('{} x {}', 1, 'a') fm, substring('hello', 2, 3) ss, length('ção') l, toUInt32('42') u",
    ),
    [{ h: "FF", b: "00001110", ba: "01000001", bc: 3, rot: 3, d: 3, r: 2, f: 2.56, p: "6", s: 15, fm: "1 x a", ss: "ell", l: "3", u: 42 }],
  );
});

test("formats", () => {
  assert.equal(run("SELECT blob1, double2 FROM hits ORDER BY double2 DESC LIMIT 2 FORMAT TabSeparated"), "/about\t300\n/home\t120\n");
  assert.equal(run("SELECT index1 FROM hits ORDER BY timestamp LIMIT 1 FORMAT JSONEachRow"), '{"index1":"fr"}\n');
  assert.deepEqual(translate("SHOW TABLES"), { show: "tables", format: "JSON" });
});

test("refuses what Cloudflare refuses, and anything but one SELECT", () => {
  for (const sql of [
    "SELECT nope FROM hits",
    "SELECT count() FROM hits WHERE count() > 1",
    "SELECT blob1 FROM hits UNION ALL SELECT blob2 FROM hits",
    "SELECT 1 FROM hits; DROP TABLE hits",
    "DELETE FROM hits",
    "SELECT * FROM a JOIN b",
    "SELECT formatDateTime(timestamp, '%F', 'Nowhere/City') FROM hits",
    'SELECT 1 FROM "x"" ; DROP"',
  ]) {
    assert.throws(() => translate(sql), SqlError, sql);
  }
});
