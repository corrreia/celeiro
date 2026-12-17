// Cloudflare's Analytics Engine SQL, translated to SQLite.
//
// Cloudflare answers Analytics Engine SQL in its ClickHouse-like dialect
// (developers.cloudflare.com/analytics/analytics-engine/sql-reference/). A
// dataset here is a SQLite table, so a query written for Cloudflare is parsed
// and rewritten into SQLite: the same statements, functions, operators,
// literals, column names and types, and the same output formats. Nothing
// here runs user text as SQL: the SQLite is generated from the parsed query.
//
// Aggregates SQLite lacks (argMax, quantileExactWeighted, topK, ...) are
// computed with window functions in a layer under the GROUP BY.

export const BLOBS = Array.from({ length: 20 }, (_, i) => `blob${i + 1}`);
export const DOUBLES = Array.from({ length: 20 }, (_, i) => `double${i + 1}`);

/** A dataset's columns, in Cloudflare's order, with ClickHouse types. */
export const SCHEMA = [
  ["dataset", "String"],
  ["timestamp", "DateTime"],
  ["_sample_interval", "UInt32"],
  ["index1", "String"],
  ...BLOBS.map((b) => [b, "String"]),
  ...DOUBLES.map((d) => [d, "Float64"]),
];

export class SqlError extends Error {}
const fail = (msg) => {
  throw new SqlError(msg);
};

// ---------------------------------------------------------------- lexer

const ESCAPES = { n: "\n", t: "\t", r: "\r", 0: "\0", b: "\b", f: "\f", "\\": "\\", "'": "'", '"': '"', "`": "`" };
const OPS = ["<=", ">=", "<>", "!=", "==", "||", "=", "<", ">", "+", "-", "*", "/", "%", "(", ")", ",", ".", ";"];

function lex(src) {
  const out = [];
  let i = 0;
  const quoted = (close) => {
    let s = "";
    i++;
    for (;;) {
      if (i >= src.length) fail(`unterminated ${close === "'" ? "string" : "identifier"}`);
      const c = src[i];
      if (c === "\\") {
        const e = src[i + 1];
        s += ESCAPES[e] ?? e;
        i += 2;
      } else if (c === close) {
        if (src[i + 1] === close) {
          s += close;
          i += 2;
        } else {
          i++;
          return s;
        }
      } else {
        s += c;
        i++;
      }
    }
  };
  while (i < src.length) {
    const c = src[i];
    const at = i;
    if (/\s/.test(c)) i++;
    else if (src.startsWith("--", i)) {
      const j = src.indexOf("\n", i);
      i = j < 0 ? src.length : j;
    } else if (src.startsWith("/*", i)) {
      const j = src.indexOf("*/", i + 2);
      if (j < 0) fail("unterminated comment");
      i = j + 2;
    } else if (c === "'") out.push({ k: "str", v: quoted("'"), at });
    else if (c === '"' || c === "`") out.push({ k: "qid", v: quoted(c), at });
    else {
      const rest = src.slice(i);
      const num = /^(?:\d+\.?\d*(?:e[+-]?\d+)?|\.\d+(?:e[+-]?\d+)?)/i.exec(rest);
      const id = /^[A-Za-z_][A-Za-z0-9_]*/.exec(rest);
      if (num) {
        out.push({ k: "num", v: num[0], at });
        i += num[0].length;
      } else if (id) {
        out.push({ k: "id", v: id[0], up: id[0].toUpperCase(), at });
        i += id[0].length;
      } else {
        const op = OPS.find((o) => src.startsWith(o, i));
        if (!op) fail(`unexpected character '${c}' at ${i}`);
        out.push({ k: "op", v: op, at });
        i += op.length;
      }
    }
  }
  out.push({ k: "eof", at: src.length });
  return out;
}

// ---------------------------------------------------------------- parser

const RESERVED = new Set(
  "FROM WHERE GROUP HAVING ORDER LIMIT OFFSET FORMAT AS AND OR NOT IN LIKE ILIKE BETWEEN IS ASC DESC BY UNION JOIN SETTINGS WITH ON NULLS SELECT WHEN THEN ELSE END INNER LEFT RIGHT FULL CROSS".split(" "),
);
const UNITS = { SECOND: 1, MINUTE: 1, HOUR: 1, DAY: 1, WEEK: 1, MONTH: 1, QUARTER: 1, YEAR: 1 };
const unitOf = (w) => {
  const u = w.toUpperCase().replace(/S$/, "");
  if (!UNITS[u]) fail(`unknown interval unit ${w}`);
  return u;
};

class Parser {
  constructor(src) {
    this.t = lex(src);
    this.p = 0;
  }
  peek(o = 0) {
    return this.t[this.p + o];
  }
  next() {
    return this.t[this.p++];
  }
  isKw(w, o = 0) {
    const t = this.peek(o);
    return t.k === "id" && t.up === w;
  }
  isOp(v, o = 0) {
    const t = this.peek(o);
    return t.k === "op" && t.v === v;
  }
  kw(w) {
    if (this.isKw(w)) return this.next();
  }
  op(v) {
    if (this.isOp(v)) return this.next();
  }
  expectKw(w) {
    if (!this.kw(w)) this.unexpected(w);
  }
  expectOp(v) {
    if (!this.op(v)) this.unexpected(`'${v}'`);
  }
  unexpected(want) {
    const t = this.peek();
    const got = t.k === "eof" ? "end of query" : `'${t.v}'`;
    fail(`expected ${want} but found ${got} at ${t.at}`);
  }
  ident() {
    const t = this.peek();
    if (t.k === "qid" || (t.k === "id" && !RESERVED.has(t.up))) return this.next().v;
    this.unexpected("a name");
  }
  int() {
    const t = this.next();
    if (t.k !== "num" || !/^\d+$/.test(t.v)) fail(`expected a whole number at ${t.at}`);
    return Number(t.v);
  }

  query() {
    let q;
    if (this.kw("SHOW")) {
      if (this.kw("TABLES")) q = { show: "tables" };
      else if (this.kw("TIMEZONES")) q = { show: "timezones" };
      else if (this.kw("TIMEZONE")) q = { show: "timezone" };
      else this.unexpected("TABLES, TIMEZONES or TIMEZONE");
    } else q = this.select();
    if (this.kw("FORMAT")) q.format = this.ident();
    this.op(";");
    if (this.peek().k !== "eof") this.unexpected("the end of the query");
    return q;
  }

  select() {
    if (this.isKw("WITH")) fail("WITH is not supported");
    this.expectKw("SELECT");
    const s = { distinct: !!this.kw("DISTINCT"), items: [] };
    do {
      if (this.op("*")) s.items.push({ star: true });
      else {
        const e = this.expr();
        let alias;
        if (this.kw("AS")) alias = this.ident();
        else if (this.peek().k === "qid" || (this.peek().k === "id" && !RESERVED.has(this.peek().up))) alias = this.ident();
        s.items.push({ e, alias });
      }
    } while (this.op(","));
    if (this.kw("FROM")) {
      if (this.op("(")) {
        s.from = { sub: this.select() };
        this.expectOp(")");
        if (this.kw("AS") || this.peek().k === "qid" || (this.peek().k === "id" && !RESERVED.has(this.peek().up))) this.ident();
      } else s.from = { table: this.ident() };
    }
    for (const w of ["JOIN", "INNER", "LEFT", "RIGHT", "FULL", "CROSS", "UNION"]) {
      if (this.isKw(w)) fail(`${w} is not supported: queries operate on a single table`);
    }
    if (this.kw("WHERE")) s.where = this.expr();
    if (this.kw("GROUP")) {
      this.expectKw("BY");
      s.group = this.list();
    }
    if (this.kw("HAVING")) s.having = this.expr();
    if (this.kw("ORDER")) {
      this.expectKw("BY");
      s.order = [];
      do {
        const e = this.expr();
        const desc = !!this.kw("DESC");
        if (!desc) this.kw("ASC");
        let nulls;
        if (this.kw("NULLS")) nulls = this.kw("FIRST") ? "FIRST" : (this.expectKw("LAST"), "LAST");
        s.order.push({ e, desc, nulls });
      } while (this.op(","));
    }
    for (let k = 0; k < 2; k++) {
      if (s.limit === undefined && this.kw("LIMIT")) {
        if (this.kw("ALL")) s.limit = null;
        else {
          const n = this.int();
          if (this.op(",")) {
            s.offset = n;
            s.limit = this.int();
          } else s.limit = n;
          if (this.isKw("BY")) fail("LIMIT BY is not supported");
        }
      } else if (s.offset === undefined && this.kw("OFFSET")) {
        s.offset = this.int();
        this.kw("ROWS") || this.kw("ROW");
      }
    }
    return s;
  }

  list() {
    const l = [];
    do l.push(this.expr());
    while (this.op(","));
    return l;
  }

  expr() {
    let l = this.and();
    while (this.kw("OR")) l = { t: "bin", op: "or", l, r: this.and() };
    return l;
  }
  and() {
    let l = this.not();
    while (this.kw("AND")) l = { t: "bin", op: "and", l, r: this.not() };
    return l;
  }
  not() {
    if (this.isKw("NOT") && !["IN", "LIKE", "ILIKE", "BETWEEN"].includes(this.peek(1).up)) {
      this.next();
      return { t: "un", op: "not", e: this.not() };
    }
    return this.cmp();
  }
  cmp() {
    let l = this.add();
    for (;;) {
      const t = this.peek();
      if (t.k === "op" && ["=", "==", "!=", "<>", "<", ">", "<=", ">="].includes(t.v)) {
        this.next();
        l = { t: "bin", op: { "==": "=", "<>": "!=" }[t.v] ?? t.v, l, r: this.add() };
        continue;
      }
      if (this.kw("IS")) {
        const not = !!this.kw("NOT");
        this.expectKw("NULL");
        l = { t: "isnull", e: l, not };
        continue;
      }
      const not = this.isKw("NOT") && ["IN", "LIKE", "ILIKE", "BETWEEN"].includes(this.peek(1).up) ? !!this.next() : false;
      if (this.kw("IN")) {
        this.expectOp("(");
        if (this.isKw("SELECT")) fail("IN (SELECT ...) is not supported");
        l = { t: "in", e: l, list: this.list(), not };
        this.expectOp(")");
      } else if (this.kw("LIKE")) l = { t: "like", e: l, pat: this.add(), ci: false, not };
      else if (this.kw("ILIKE")) l = { t: "like", e: l, pat: this.add(), ci: true, not };
      else if (this.kw("BETWEEN")) {
        const lo = this.add();
        this.expectKw("AND");
        l = { t: "between", e: l, lo, hi: this.add(), not };
      } else return l;
    }
  }
  add() {
    let l = this.mul();
    for (;;) {
      const t = this.peek();
      if (t.k === "op" && (t.v === "+" || t.v === "-" || t.v === "||")) {
        this.next();
        l = { t: "bin", op: t.v, l, r: this.mul() };
      } else return l;
    }
  }
  mul() {
    let l = this.unary();
    for (;;) {
      const t = this.peek();
      if (t.k === "op" && (t.v === "*" || t.v === "/" || t.v === "%")) {
        this.next();
        l = { t: "bin", op: t.v, l, r: this.unary() };
      } else return l;
    }
  }
  unary() {
    if (this.op("-")) {
      const e = this.unary();
      if (e.t === "num") return { ...e, raw: e.raw.startsWith("-") ? e.raw.slice(1) : `-${e.raw}`, v: -e.v };
      return { t: "un", op: "negate", e };
    }
    if (this.op("+")) return this.unary();
    return this.primary();
  }
  primary() {
    const t = this.next();
    if (t.k === "num") return { t: "num", raw: t.v, v: Number(t.v), int: /^\d+$/.test(t.v) };
    if (t.k === "str") return { t: "str", v: t.v };
    if (t.k === "qid") return { t: "col", name: t.v };
    if (t.k === "op" && t.v === "(") {
      const e = this.expr();
      this.expectOp(")");
      return e;
    }
    if (t.k !== "id") {
      this.p--;
      this.unexpected("an expression");
    }
    if (t.up === "TRUE" || t.up === "FALSE") return { t: "bool", v: t.up === "TRUE" };
    if (t.up === "NULL") return { t: "null" };
    if (t.up === "INTERVAL") {
      if (this.peek().k === "str") {
        // INTERVAL '1' DAY, or INTERVAL '1 DAY'.
        const m = /^\s*(-?\d+(?:\.\d+)?)\s+([A-Za-z]+)\s*$/.exec(this.peek().v);
        if (m) {
          this.next();
          return { t: "interval", n: { t: "num", ...numOf(m[1]) }, unit: unitOf(m[2]) };
        }
      }
      const n = this.peek().k === "str" ? { t: "num", ...numOf(this.next().v) } : this.unary();
      const u = this.peek();
      if (u.k === "id" && /^[A-Za-z]+$/.test(u.v)) {
        this.next();
        return { t: "interval", n, unit: unitOf(u.v) };
      }
      fail(`expected an interval unit at ${u.at}`);
    }
    if (t.up === "CASE") return this.caseExpr();
    if (!this.isOp("(")) return { t: "col", name: t.v };
    this.next();
    const name = t.v;
    const lower = name.toLowerCase();
    if (lower === "position") {
      const a = this.add();
      if (this.kw("IN")) {
        const hay = this.expr();
        this.expectOp(")");
        return { t: "call", name, args: [hay, a] };
      }
      const args = [a];
      while (this.op(",")) args.push(this.expr());
      this.expectOp(")");
      return { t: "call", name, args };
    }
    if (lower === "extract") {
      const unit = unitOf(this.next().v);
      this.expectKw("FROM");
      const e = this.expr();
      this.expectOp(")");
      return { t: "extract", unit, e };
    }
    const call = { t: "call", name, args: [] };
    if (this.op("*")) {
      this.expectOp(")");
      call.star = true;
      return call;
    }
    if (this.kw("DISTINCT")) call.distinct = true;
    if (!this.op(")")) {
      call.args = this.list();
      this.expectOp(")");
    }
    if (this.op("(")) {
      call.params = call.args;
      call.args = this.isOp(")") ? [] : this.list();
      this.expectOp(")");
    }
    return call;
  }
  caseExpr() {
    const c = { t: "case", whens: [] };
    if (!this.isKw("WHEN")) c.subject = this.expr();
    while (this.kw("WHEN")) {
      const w = this.expr();
      this.expectKw("THEN");
      c.whens.push([w, this.expr()]);
    }
    if (this.kw("ELSE")) c.else = this.expr();
    this.expectKw("END");
    return c;
  }
}

function numOf(s) {
  const m = /^\s*(-?\d+(?:\.\d+)?)\s*$/.exec(s);
  if (!m) fail(`'${s}' is not an interval length`);
  return { raw: m[1], v: Number(m[1]), int: /^-?\d+$/.test(m[1]) };
}

// ---------------------------------------------------------------- names

const OP_NAMES = {
  "+": "plus",
  "-": "minus",
  "*": "multiply",
  "/": "divide",
  "%": "modulo",
  "||": "concat",
  "=": "equals",
  "!=": "notEquals",
  "<": "less",
  ">": "greater",
  "<=": "lessOrEquals",
  ">=": "greaterOrEquals",
  and: "and",
  or: "or",
};
const quoteStr = (s) => `'${s.replaceAll("\\", "\\\\").replaceAll("'", "\\'")}'`;
const unitName = (u) => u[0] + u.slice(1).toLowerCase();

/** The column name ClickHouse gives an expression with no alias. */
function nameOf(n) {
  switch (n.t) {
    case "num":
      return n.raw;
    case "str":
      return quoteStr(n.v);
    case "bool":
      return n.v ? "true" : "false";
    case "null":
      return "NULL";
    case "col":
      return n.name;
    case "interval":
      return `toInterval${unitName(n.unit)}(${nameOf(n.n)})`;
    case "bin":
      return `${OP_NAMES[n.op]}(${nameOf(n.l)}, ${nameOf(n.r)})`;
    case "un":
      return `${n.op}(${nameOf(n.e)})`;
    case "isnull":
      return `${n.not ? "isNotNull" : "isNull"}(${nameOf(n.e)})`;
    case "in":
      return `${n.not ? "notIn" : "in"}(${nameOf(n.e)}, tuple(${n.list.map(nameOf).join(", ")}))`;
    case "like":
      return `${n.not ? "not" : ""}${n.ci ? (n.not ? "ILike" : "ilike") : n.not ? "Like" : "like"}(${nameOf(n.e)}, ${nameOf(n.pat)})`;
    case "between":
      return `${n.not ? "not" : ""}${n.not ? "Between" : "between"}(${nameOf(n.e)}, ${nameOf(n.lo)}, ${nameOf(n.hi)})`;
    case "extract":
      return `extract(${n.unit} FROM ${nameOf(n.e)})`;
    case "case":
      return `caseWithExpression(${[n.subject, ...n.whens.flat(), n.else].filter(Boolean).map(nameOf).join(", ")})`;
    case "call": {
      if (n.star) return `${n.name}()`;
      const params = n.params ? `(${n.params.map(nameOf).join(", ")})` : "";
      return `${n.name}${params}(${n.distinct ? "DISTINCT " : ""}${n.args.map(nameOf).join(", ")})`;
    }
  }
  return "?";
}

// ---------------------------------------------------------------- types

const INT_BITS = { UInt8: 8, UInt16: 16, UInt32: 32, UInt64: 64, Int8: 8, Int16: 16, Int32: 32, Int64: 64, Bool: 8 };
const isInt = (t) => t in INT_BITS;
const isNum = (t) => isInt(t) || t === "Float64";
const isTime = (t) => t === "DateTime" || t === "Date";
const unsigned = (t) => t.startsWith("UInt") || t === "Bool";

function intType(v) {
  if (v < 0) return v >= -128 ? "Int8" : v >= -32768 ? "Int16" : v >= -2147483648 ? "Int32" : "Int64";
  return v <= 255 ? "UInt8" : v <= 65535 ? "UInt16" : v <= 4294967295 ? "UInt32" : "UInt64";
}

/** ClickHouse's result type for plus, minus and multiply. */
function arithType(op, a, b) {
  if (!isInt(a) || !isInt(b)) return "Float64";
  const bits = Math.min(64, 2 * Math.max(INT_BITS[a], INT_BITS[b]));
  return op !== "-" && unsigned(a) && unsigned(b) ? `UInt${bits}` : `Int${bits}`;
}

function unify(a, b) {
  if (a === b || b === "Nothing") return a;
  if (a === "Nothing") return b;
  if (isNum(a) && isNum(b)) return isInt(a) && isInt(b) ? (INT_BITS[a] >= INT_BITS[b] ? a : b) : "Float64";
  if (isTime(a) && isTime(b)) return "DateTime";
  return a;
}

// ---------------------------------------------------------------- time

const sq = (s) => `'${String(s).replaceAll("'", "''")}'`;
const UTC = new Set(["UTC", "Etc/UTC", "GMT", "Etc/GMT", "UCT", "Zulu", "Etc/Zulu", "Universal", "Etc/Universal"]);
const zones = new Map();

/** A timezone's UTC offsets, 1990 to 2045, and when they change. */
function zone(tz) {
  if (UTC.has(tz)) return null;
  if (zones.has(tz)) return zones.get(tz);
  let fmt;
  try {
    fmt = new Intl.DateTimeFormat("en-US", { timeZone: tz, timeZoneName: "longOffset" });
  } catch {
    fail(`unknown timezone '${tz}'`);
  }
  const off = (ms) => {
    const name = fmt.formatToParts(ms).find((p) => p.type === "timeZoneName")?.value ?? "GMT";
    const m = /GMT([+-])(\d\d):?(\d\d)?/.exec(name);
    return m ? (m[1] === "-" ? -1 : 1) * (Number(m[2]) * 3600 + Number(m[3] ?? 0) * 60) : 0;
  };
  const start = Date.UTC(1990, 0, 1);
  const end = Date.UTC(2045, 0, 1);
  const z = { base: off(start), changes: [] };
  let prev = z.base;
  for (let t = start + 86400000; t <= end; t += 86400000) {
    const o = off(t);
    if (o === prev) continue;
    let lo = t - 86400000;
    let hi = t;
    while (hi - lo > 1000) {
      const mid = Math.floor((lo + hi) / 2);
      if (off(mid) === prev) lo = mid;
      else hi = mid;
    }
    z.changes.push([Math.floor(hi / 1000), o]);
    prev = o;
  }
  zones.set(tz, z);
  return z;
}

function offsetSql(z, epoch) {
  if (!z.changes.length) return `${z.base}`;
  let s = `CASE WHEN ${epoch} < ${z.changes[0][0]} THEN ${z.base}`;
  z.changes.forEach(([at, o], i) => {
    const next = z.changes[i + 1];
    s += next ? ` WHEN ${epoch} < ${next[0]} THEN ${o}` : ` ELSE ${o} END`;
  });
  return s;
}

/** A UTC DateTime as wall-clock time in `tz`, as ClickHouse shows it. */
function toLocal(sql, tz) {
  const z = tz && zone(tz);
  if (!z) return sql;
  return `datetime(${sql}, printf('%+d seconds', ${offsetSql(z, `unixepoch(${sql})`)}))`;
}

/** Wall-clock time in `tz` as UTC. */
function fromLocal(sql, tz) {
  const z = tz && zone(tz);
  if (!z) return sql;
  return `datetime(${sql}, printf('%+d seconds', -(${offsetSql(z, `unixepoch(${sql})`)})))`;
}

/** A date or time string as ClickHouse parses it, or null. */
function timeLiteral(s, type) {
  const m = /^\s*(\d{4})-(\d{2})-(\d{2})(?:[ T](\d{2}):(\d{2})(?::(\d{2}))?)?\s*$/.exec(s);
  if (!m) return null;
  return type === "Date" ? `${m[1]}-${m[2]}-${m[3]}` : `${m[1]}-${m[2]}-${m[3]} ${m[4] ?? "00"}:${m[5] ?? "00"}:${m[6] ?? "00"}`;
}

const MONTHS = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
const DAYS = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const pick = (list, idx) => `CASE ${idx} ${list.map((v, i) => `WHEN ${i} THEN ${sq(v)}`).join(" ")} END`;

/** ClickHouse's formatDateTime specifiers, as SQLite. */
function formatSql(d, fmt) {
  const f = (s) => `strftime('${s}', ${d})`;
  const n = (s) => `CAST(strftime('${s}', ${d}) AS INTEGER)`;
  const h12 = `((${n("%H")} + 11) % 12 + 1)`;
  const spec = {
    a: `substr('SunMonTueWedThuFriSat', ${n("%w")} * 3 + 1, 3)`,
    b: `substr('JanFebMarAprMayJunJulAugSepOctNovDec', (${n("%m")} - 1) * 3 + 1, 3)`,
    c: f("%m"),
    C: `substr(${f("%Y")}, 1, 2)`,
    d: f("%d"),
    D: f("%m/%d/") + ` || substr(${f("%Y")}, 3, 2)`,
    e: `printf('%2d', ${n("%d")})`,
    f: "'000000'",
    F: f("%Y-%m-%d"),
    g: `substr(${f("%G")}, 3, 2)`,
    G: f("%G"),
    h: `printf('%02d', ${h12})`,
    H: f("%H"),
    i: f("%M"),
    I: `printf('%02d', ${h12})`,
    j: f("%j"),
    k: `printf('%2d', ${n("%H")})`,
    l: `printf('%2d', ${h12})`,
    m: f("%m"),
    M: pick(MONTHS, `(${n("%m")} - 1)`),
    n: "char(10)",
    p: `CASE WHEN ${n("%H")} < 12 THEN 'AM' ELSE 'PM' END`,
    Q: `CAST((${n("%m")} - 1) / 3 + 1 AS TEXT)`,
    r: `printf('%02d', ${h12}) || ':' || ${f("%M")} || ' ' || CASE WHEN ${n("%H")} < 12 THEN 'AM' ELSE 'PM' END`,
    R: f("%H:%M"),
    s: f("%S"),
    S: f("%S"),
    t: "char(9)",
    T: f("%H:%M:%S"),
    u: `CAST((${n("%w")} + 6) % 7 + 1 AS TEXT)`,
    V: f("%V"),
    w: f("%w"),
    W: pick(DAYS, n("%w")),
    y: `substr(${f("%Y")}, 3, 2)`,
    Y: f("%Y"),
    z: "'+0000'",
    "%": "'%'",
  };
  const parts = [];
  let lit = "";
  for (let i = 0; i < fmt.length; i++) {
    if (fmt[i] !== "%" || i + 1 >= fmt.length) {
      lit += fmt[i];
      continue;
    }
    const s = spec[fmt[++i]];
    if (!s) fail(`formatDateTime: unknown specifier %${fmt[i]}`);
    if (lit) parts.push(sq(lit));
    lit = "";
    parts.push(`(${s})`);
  }
  if (lit) parts.push(sq(lit));
  return parts.length ? parts.join(" || ") : "''";
}

/** `d ± n unit`, with ClickHouse's month arithmetic (Jan 31 + 1 month = Feb 28). */
function addInterval(d, type, iv, sign) {
  let n = iv.sql;
  let unit = iv.unit;
  if (unit === "WEEK") (unit = "DAY"), (n = `(${n}) * 7`);
  if (unit === "QUARTER") (unit = "MONTH"), (n = `(${n}) * 3`);
  if (unit === "YEAR") (unit = "MONTH"), (n = `(${n}) * 12`);
  if (sign < 0) n = `-(${n})`;
  if (unit === "MONTH") {
    const first = `date(${d}, 'start of month', printf('%+d months', ${n}))`;
    const days = `CAST(strftime('%d', date(${first}, '+1 month', '-1 day')) AS INTEGER)`;
    const day = `min(CAST(strftime('%d', ${d}) AS INTEGER), ${days})`;
    const date = `date(${first}, printf('+%d days', ${day} - 1))`;
    return type === "Date" ? date : `(${date} || ' ' || time(${d}))`;
  }
  const mod = `printf('%+d ${unit.toLowerCase()}s', ${n})`;
  return type === "Date" && unit === "DAY" ? `date(${d}, ${mod})` : `datetime(${d}, ${mod})`;
}

const SECONDS = { SECOND: 1, MINUTE: 60, HOUR: 3600, DAY: 86400 };

function startOfInterval(d, iv) {
  const n = iv.sql;
  if (SECONDS[iv.unit]) {
    const step = `(${n}) * ${SECONDS[iv.unit]}`;
    return { sql: `datetime(unixepoch(${d}) / (${step}) * (${step}), 'unixepoch')`, type: "DateTime" };
  }
  if (iv.unit === "WEEK") {
    // Weeks start on Monday; 1970-01-05 was one.
    const step = `(${n}) * 604800`;
    return { sql: `date((unixepoch(${d}) - 345600) / (${step}) * (${step}) + 345600, 'unixepoch')`, type: "Date" };
  }
  const months = iv.unit === "YEAR" ? `(${n}) * 12` : iv.unit === "QUARTER" ? `(${n}) * 3` : n;
  const m = `((${`CAST(strftime('%Y', ${d}) AS INTEGER)`} - 1970) * 12 + CAST(strftime('%m', ${d}) AS INTEGER) - 1)`;
  const k = `(${m} / (${months}) * (${months}))`;
  return { sql: `printf('%04d-%02d-01', 1970 + ${k} / 12, ${k} % 12 + 1)`, type: "Date" };
}

// ---------------------------------------------------------------- compiler

const AGGREGATES = new Set(
  "count sum avg min max countif sumif avgif argmax argmin first_value last_value any anylast quantileexactweighted quantileweighted quantile quantileexact median topk topkweighted uniq uniqexact".split(
    " ",
  ),
);

/** A number as ClickHouse prints it in a string. */
function textOf(c) {
  if (c.type === "String" || isTime(c.type)) return c.sql;
  if (c.type === "Float64") return `(CASE WHEN ${c.sql} = CAST(${c.sql} AS INTEGER) THEN CAST(CAST(${c.sql} AS INTEGER) AS TEXT) ELSE CAST(${c.sql} AS TEXT) END)`;
  return `CAST(${c.sql} AS TEXT)`;
}

const asInt = (c) => (isInt(c.type) ? c.sql : c.type === "DateTime" || c.type === "Date" ? `unixepoch(${c.sql})` : `CAST(${c.sql} AS INTEGER)`);
const HEX_BITS = "0000000100100011010001010110011110001001101010111100110111101111";

/** ClickHouse's hex(): numbers big-endian in whole bytes, strings byte by byte. */
function hexSql(c) {
  if (c.type === "String") return `hex(${c.sql})`;
  const h = `printf('%X', ${asInt(c)})`;
  return `(CASE WHEN length(${h}) % 2 THEN '0' || ${h} ELSE ${h} END)`;
}

function binSql(c) {
  const h = hexSql(c);
  return `(WITH RECURSIVE _b(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM _b WHERE i < length(${h})) SELECT coalesce(group_concat(substr('${HEX_BITS}', (instr('0123456789ABCDEF', substr(${h}, i, 1)) - 1) * 4 + 1, 4), ''), '') FROM _b WHERE length(${h}) > 0)`;
}

function bitCountSql(x) {
  return `(${Array.from({ length: 64 }, (_, i) => `((${x} >> ${i}) & 1)`).join(" + ")})`;
}

function rotateSql(c, n, left) {
  const w = INT_BITS[c.type] ?? 64;
  const x = asInt(c);
  const k = left ? `((${n}) % ${w})` : `((${w} - (${n}) % ${w}) % ${w})`;
  const mask = w === 64 ? "-1" : `${2 ** w - 1}`;
  return `(CASE WHEN ${k} = 0 THEN ${x} ELSE (((${x} << ${k}) & ${mask}) | ((${x} >> (${w} - ${k})) & ((1 << ${k}) - 1))) END)`;
}

function bankers(x) {
  return `(CASE WHEN abs(${x} - trunc(${x})) = 0.5 THEN 2 * round(${x} / 2.0) ELSE round(${x}) END)`;
}

class Scope {
  constructor(cols, { aliases = new Map(), agg = false, keys = [], helpers = null, hasTime = false } = {}) {
    this.cols = cols;
    this.aliases = aliases;
    this.agg = agg;
    this.keys = keys;
    this.helpers = helpers;
    this.hasTime = hasTime;
    this.expanding = new Set();
    this.inAgg = false;
  }
  helper(level, sql) {
    const key = `${level}:${sql}`;
    let h = this.helpers.get(key);
    if (!h) this.helpers.set(key, (h = { name: `_h${this.helpers.size}`, level, sql }));
    return `"${h.name}"`;
  }
  partition(extra) {
    const keys = extra ? [...this.keys, extra] : this.keys;
    return keys.length ? `PARTITION BY ${keys.join(", ")}` : "";
  }
}

function compile(n, s) {
  switch (n.t) {
    case "num":
      return { sql: n.raw, type: n.int || /^-\d+$/.test(n.raw) ? intType(n.v) : "Float64", num: n.v };
    case "str":
      return { sql: sq(n.v), type: "String", lit: n.v };
    case "bool":
      return { sql: n.v ? "1" : "0", type: "Bool" };
    case "null":
      return { sql: "NULL", type: "Nothing" };
    case "interval": {
      const c = compile(n.n, s);
      if (!isNum(c.type)) fail("an interval needs a number");
      return { sql: c.sql, type: "Interval", unit: n.unit };
    }
    case "col":
      return column(n.name, s);
    case "bin":
      return binary(n, s);
    case "un": {
      const e = compile(n.e, s);
      if (n.op === "not") return { sql: `(NOT ${e.sql})`, type: "UInt8" };
      if (!isNum(e.type)) fail(`cannot negate ${e.type}`);
      return { sql: `(- ${e.sql})`, type: unsigned(e.type) ? `Int${Math.min(64, INT_BITS[e.type] * 2)}` : e.type };
    }
    case "isnull":
      return { sql: `(${compile(n.e, s).sql} IS ${n.not ? "NOT " : ""}NULL)`, type: "UInt8" };
    case "in": {
      const e = compile(n.e, s);
      const list = n.list.map((x) => coerce(e, compile(x, s)));
      return { sql: `(${e.sql} ${n.not ? "NOT " : ""}IN (${list.map((x) => x.sql).join(", ")}))`, type: "UInt8" };
    }
    case "between": {
      const e = compile(n.e, s);
      const lo = coerce(e, compile(n.lo, s));
      const hi = coerce(e, compile(n.hi, s));
      return { sql: `(${e.sql} ${n.not ? "NOT " : ""}BETWEEN ${lo.sql} AND ${hi.sql})`, type: "UInt8" };
    }
    case "like":
      return like(n, s);
    case "case": {
      const subject = n.subject && compile(n.subject, s);
      let type = "Nothing";
      const whens = n.whens.map(([w, v]) => {
        const c = compile(v, s);
        type = unify(type, c.type);
        return `WHEN ${subject ? coerce(subject, compile(w, s)).sql : compile(w, s).sql} THEN ${c.sql}`;
      });
      const el = n.else ? compile(n.else, s) : null;
      if (el) type = unify(type, el.type);
      return { sql: `(CASE ${subject ? subject.sql + " " : ""}${whens.join(" ")}${el ? ` ELSE ${el.sql}` : ""} END)`, type };
    }
    case "extract":
      return datePart(n.unit, compile(n.e, s));
    case "call":
      return call(n, s);
  }
  fail("unsupported expression");
}

function column(name, s) {
  if (s.aliases.has(name) && !s.expanding.has(name)) {
    s.expanding.add(name);
    try {
      return compile(s.aliases.get(name), s);
    } finally {
      s.expanding.delete(name);
    }
  }
  const type = s.cols.get(name);
  if (!type) fail(`unknown column ${name}`);
  return { sql: `"${name}"`, type };
}

/** Makes `b` comparable with `a`: date strings, dates against times, times against numbers. */
function coerce(a, b) {
  if (isTime(a.type) && b.lit !== undefined) {
    const t = timeLiteral(b.lit, a.type);
    if (!t) fail(`cannot read '${b.lit}' as a ${a.type}`);
    return { ...b, sql: sq(t), type: a.type };
  }
  if (a.type === "DateTime" && b.type === "Date") return { ...b, sql: `datetime(${b.sql})`, type: "DateTime" };
  if (isTime(a.type) && isNum(b.type)) return { ...b, sql: a.type === "Date" ? `date(${b.sql} * 86400, 'unixepoch')` : `datetime(${b.sql}, 'unixepoch')`, type: a.type };
  return b;
}

function compare(op, l, r) {
  if (isTime(r.type) && !isTime(l.type)) l = coerce(r, l);
  else r = coerce(l, r);
  if (l.type === "Date" && r.type === "DateTime") l = coerce(r, l);
  return { sql: `(${l.sql} ${op} ${r.sql})`, type: "UInt8" };
}

function binary(n, s) {
  const l = compile(n.l, s);
  const r = compile(n.r, s);
  switch (n.op) {
    case "and":
    case "or":
      return { sql: `(${l.sql} ${n.op.toUpperCase()} ${r.sql})`, type: "UInt8" };
    case "=":
    case "!=":
    case "<":
    case ">":
    case "<=":
    case ">=":
      return compare(n.op, l, r);
    case "||":
      return { sql: `(${textOf(l)} || ${textOf(r)})`, type: "String" };
  }
  if (r.type === "Interval" && isTime(l.type) && (n.op === "+" || n.op === "-")) return { sql: addInterval(l.sql, l.type, r, n.op === "+" ? 1 : -1), type: l.type === "Date" && ["DAY", "WEEK", "MONTH", "QUARTER", "YEAR"].includes(r.unit) ? "Date" : "DateTime" };
  if (l.type === "Interval" && isTime(r.type) && n.op === "+") return { sql: addInterval(r.sql, r.type, l, 1), type: r.type };
  if (isTime(l.type) && isInt(r.type) && (n.op === "+" || n.op === "-")) {
    const unit = l.type === "Date" ? "DAY" : "SECOND";
    return { sql: addInterval(l.sql, l.type, { sql: r.sql, unit }, n.op === "+" ? 1 : -1), type: l.type };
  }
  if (isTime(l.type) && isTime(r.type) && n.op === "-") {
    if (l.type === "Date" && r.type === "Date") return { sql: `CAST(julianday(${l.sql}) - julianday(${r.sql}) AS INTEGER)`, type: "Int32" };
    return { sql: `(unixepoch(${l.sql}) - unixepoch(${r.sql}))`, type: "Int64" };
  }
  if (!isNum(l.type) || !isNum(r.type)) fail(`cannot apply ${OP_NAMES[n.op]} to ${l.type} and ${r.type}`);
  if (n.op === "/") return { sql: `(CAST(${l.sql} AS REAL) / ${r.sql})`, type: "Float64" };
  if (n.op === "%") return isInt(l.type) && isInt(r.type) ? { sql: `(${l.sql} % ${r.sql})`, type: l.type } : { sql: `mod(${l.sql}, ${r.sql})`, type: "Float64" };
  return { sql: `(${l.sql} ${n.op} ${r.sql})`, type: arithType(n.op, l.type, r.type) };
}

/** LIKE is case-sensitive in ClickHouse: as SQLite's GLOB. ILIKE is SQLite's LIKE. */
function like(n, s) {
  const e = compile(n.e, s);
  const p = compile(n.pat, s);
  const not = n.not ? "NOT " : "";
  if (n.ci) return { sql: `(${e.sql} ${not}LIKE ${p.sql} ESCAPE '\\')`, type: "UInt8" };
  if (p.lit === undefined) return { sql: `(${e.sql} ${not}GLOB replace(replace(${p.sql}, '%', '*'), '_', '?'))`, type: "UInt8" };
  let g = "";
  for (let i = 0; i < p.lit.length; i++) {
    const c = p.lit[i];
    if (c === "\\" && i + 1 < p.lit.length) {
      const x = p.lit[++i];
      g += "*?[".includes(x) ? `[${x}]` : x;
    } else if (c === "%") g += "*";
    else if (c === "_") g += "?";
    else g += "*?[".includes(c) ? `[${c}]` : c;
  }
  return { sql: `(${e.sql} ${not}GLOB ${sq(g)})`, type: "UInt8" };
}

function datePart(unit, d, tz) {
  if (!isTime(d.type)) d = toTime(d);
  const local = toLocal(d.sql, tz);
  const f = { YEAR: ["%Y", "UInt16"], QUARTER: [null, "UInt8"], MONTH: ["%m", "UInt8"], WEEK: ["%V", "UInt8"], DAY: ["%d", "UInt8"], HOUR: ["%H", "UInt8"], MINUTE: ["%M", "UInt8"], SECOND: ["%S", "UInt8"] }[unit];
  if (unit === "QUARTER") return { sql: `((CAST(strftime('%m', ${local}) AS INTEGER) - 1) / 3 + 1)`, type: "UInt8" };
  return { sql: `CAST(strftime('${f[0]}', ${local}) AS INTEGER)`, type: f[1] };
}

/** toDateTime() of anything. */
function toTime(c) {
  if (isTime(c.type)) return c.type === "Date" ? { sql: `datetime(${c.sql})`, type: "DateTime" } : c;
  if (isNum(c.type)) return { sql: `datetime(${asInt(c)}, 'unixepoch')`, type: "DateTime" };
  if (c.lit !== undefined) {
    if (/^\s*\d+\s*$/.test(c.lit)) return { sql: `datetime(${c.lit.trim()}, 'unixepoch')`, type: "DateTime" };
    const t = timeLiteral(c.lit, "DateTime");
    if (!t) fail(`cannot read '${c.lit}' as a DateTime`);
    return { sql: sq(t), type: "DateTime" };
  }
  return { sql: `(CASE WHEN ${c.sql} GLOB '[0-9]*' AND ${c.sql} NOT GLOB '*[^0-9]*' THEN datetime(${c.sql}, 'unixepoch') ELSE datetime(${c.sql}) END)`, type: "DateTime" };
}

function tzArg(c, fn) {
  if (!c) return null;
  if (c.lit === undefined) fail(`${fn}: the timezone must be a string literal`);
  zone(c.lit);
  return c.lit;
}

function literalNumber(n, fn) {
  if (!n || n.t !== "num") fail(`${fn} needs a number literal parameter`);
  return n.v;
}

function argc(n, min, max = min) {
  if (n.args.length < min || n.args.length > max) fail(`${n.name} takes ${min === max ? min : `${min} to ${max}`} argument${max === 1 ? "" : "s"}`);
}

function aggregate(n, s, fn) {
  if (!s.agg) fail(`aggregate function ${n.name} is not allowed here`);
  if (s.inAgg) fail(`aggregate function ${n.name} is inside another aggregate`);
  s.inAgg = true;
  try {
    return aggregateBody(n, s, fn);
  } finally {
    s.inAgg = false;
  }
}

function aggregateBody(n, s, fn) {
  const args = () => n.args.map((a) => compile(a, s));
  const d = n.distinct ? "DISTINCT " : "";
  switch (fn) {
    case "count": {
      if (n.star || !n.args.length) return { sql: "count(*)", type: "UInt64" };
      return { sql: `count(${d}${args()[0].sql})`, type: "UInt64" };
    }
    case "uniq":
    case "uniqexact":
      return { sql: `count(DISTINCT ${args()[0].sql})`, type: "UInt64" };
    case "sum": {
      argc(n, 1);
      const [x] = args();
      return { sql: `coalesce(sum(${d}${x.sql}), 0)`, type: isInt(x.type) ? (unsigned(x.type) ? "UInt64" : "Int64") : "Float64" };
    }
    case "avg":
      argc(n, 1);
      return { sql: `avg(${d}${args()[0].sql})`, type: "Float64" };
    case "min":
    case "max": {
      argc(n, 1);
      const [x] = args();
      return { sql: `${fn}(${x.sql})`, type: x.type };
    }
    case "countif":
      argc(n, 1);
      return { sql: `count(CASE WHEN ${args()[0].sql} THEN 1 END)`, type: "UInt64" };
    case "sumif": {
      argc(n, 2);
      const [x, c] = args();
      return { sql: `coalesce(sum(CASE WHEN ${c.sql} THEN ${x.sql} END), 0)`, type: isInt(x.type) ? (unsigned(x.type) ? "UInt64" : "Int64") : "Float64" };
    }
    case "avgif": {
      argc(n, 2);
      const [x, c] = args();
      return { sql: `avg(CASE WHEN ${c.sql} THEN ${x.sql} END)`, type: "Float64" };
    }
    case "argmax":
    case "argmin": {
      argc(n, 2);
      const [a, v] = args();
      const h = s.helper(1, `first_value(${a.sql}) OVER (${s.partition()} ORDER BY ${v.sql} ${fn === "argmax" ? "DESC" : "ASC"})`);
      return { sql: `max(${h})`, type: a.type };
    }
    case "first_value":
    case "any":
    case "last_value":
    case "anylast": {
      argc(n, 1);
      const [x] = args();
      const order = s.hasTime ? `ORDER BY "timestamp" ${fn === "first_value" || fn === "any" ? "ASC" : "DESC"}` : "";
      const frame = !order && (fn === "last_value" || fn === "anylast") ? "last_value" : "first_value";
      const over = `${s.partition()} ${order}${frame === "last_value" ? " ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING" : ""}`;
      return { sql: `max(${s.helper(1, `${frame}(${x.sql}) OVER (${over})`)})`, type: x.type };
    }
    case "quantileexactweighted":
    case "quantileweighted":
    case "quantile":
    case "quantileexact":
    case "median": {
      let q;
      let x;
      let w;
      if (fn === "quantileweighted" && !n.params) {
        argc(n, 3);
        q = literalNumber(n.args[0], n.name);
        [x, w] = n.args.slice(1).map((a) => compile(a, s));
      } else {
        q = fn === "median" ? (n.params?.length ? literalNumber(n.params[0], n.name) : 0.5) : n.params?.length ? literalNumber(n.params[0], n.name) : 0.5;
        const weighted = fn === "quantileexactweighted" || fn === "quantileweighted";
        argc(n, weighted ? 2 : 1);
        [x, w] = args();
        if (!weighted) w = { sql: "1", type: "UInt8" };
      }
      if (q < 0 || q > 1) fail(`${n.name}: the level must be between 0 and 1`);
      const cw = s.helper(1, `sum(${w.sql}) OVER (${s.partition()} ORDER BY ${x.sql} ROWS UNBOUNDED PRECEDING)`);
      const tw = s.helper(1, `sum(${w.sql}) OVER (${s.partition()})`);
      return { sql: `min(CASE WHEN ${cw} >= max(1, ceil(${q} * ${tw})) THEN ${x.sql} END)`, type: x.type };
    }
    case "topk":
    case "topkweighted": {
      const k = n.params?.length ? literalNumber(n.params[0], n.name) : 10;
      const weighted = fn === "topkweighted";
      argc(n, weighted ? 2 : 1);
      const [x, w] = args();
      const weight = weighted ? w.sql : "1";
      const count = s.helper(1, `sum(${weight}) OVER (${s.partition(x.sql)})`);
      const first = s.helper(1, `row_number() OVER (${s.partition(x.sql)})`);
      const rank = s.helper(2, `dense_rank() OVER (${s.partition()} ORDER BY ${count} DESC, ${x.sql})`);
      return { sql: `json_group_array(${x.sql} ORDER BY ${rank}) FILTER (WHERE ${first} = 1 AND ${rank} <= ${k})`, type: `Array(${x.type})` };
    }
  }
  fail(`unknown function ${n.name}`);
}

function call(n, s) {
  const fn = n.name.toLowerCase();
  if (AGGREGATES.has(fn)) return aggregate(n, s, fn);
  const args = n.args.map((a) => compile(a, s));
  const [a, b, c] = args;
  const lastTz = (i) => (args.length > i ? tzArg(args[i], n.name) : null);
  switch (fn) {
    // conditional
    case "if":
      argc(n, 3);
      return { sql: `(CASE WHEN ${a.sql} THEN ${b.sql} ELSE ${c.sql} END)`, type: unify(b.type, c.type) };
    case "multiif": {
      if (args.length < 3 || args.length % 2 === 0) fail("multiIf takes an odd number of arguments");
      let type = "Nothing";
      let sql = "(CASE";
      for (let i = 0; i + 1 < args.length; i += 2) {
        sql += ` WHEN ${args[i].sql} THEN ${args[i + 1].sql}`;
        type = unify(type, args[i + 1].type);
      }
      const el = args[args.length - 1];
      return { sql: `${sql} ELSE ${el.sql} END)`, type: unify(type, el.type) };
    }
    // mathematical
    case "intdiv":
      argc(n, 2);
      return { sql: `CAST(floor(CAST(${a.sql} AS REAL) / ${b.sql}) AS INTEGER)`, type: isInt(a.type) ? a.type : "Int64" };
    case "log":
    case "ln":
      argc(n, 1);
      return { sql: `ln(${a.sql})`, type: "Float64" };
    case "exp":
    case "sqrt":
      argc(n, 1);
      return { sql: `${fn}(${a.sql})`, type: "Float64" };
    case "abs":
      argc(n, 1);
      return { sql: `abs(${a.sql})`, type: a.type };
    case "pow":
    case "power":
      argc(n, 2);
      return { sql: `pow(${a.sql}, ${b.sql})`, type: "Float64" };
    case "round":
    case "floor":
    case "ceil":
    case "ceiling": {
      argc(n, 1, 2);
      if (!isNum(a.type)) fail(`${n.name} needs a number`);
      const digits = b ? literalNumber(n.args[1], n.name) : 0;
      if (isInt(a.type) && digits >= 0) return a;
      const p = 10 ** digits;
      const x = digits ? `(${a.sql} * ${p})` : a.sql;
      const r = fn === "round" ? bankers(x) : `${fn === "floor" ? "floor" : "ceil"}(${x})`;
      return { sql: digits ? `(${r} / ${p})` : r, type: isInt(a.type) ? a.type : "Float64" };
    }
    // bits
    case "bitand":
    case "bitor":
    case "bitxor": {
      argc(n, 2);
      const x = asInt(a);
      const y = asInt(b);
      const sql = fn === "bitand" ? `(${x} & ${y})` : fn === "bitor" ? `(${x} | ${y})` : `((${x} | ${y}) - (${x} & ${y}))`;
      return { sql, type: isInt(a.type) && isInt(b.type) ? unify(a.type, b.type) : "Int64" };
    }
    case "bitnot":
      argc(n, 1);
      return { sql: `(~ ${asInt(a)})`, type: isInt(a.type) ? a.type : "Int64" };
    case "bitshiftleft":
    case "bitshiftright":
      argc(n, 2);
      return { sql: `(${asInt(a)} ${fn === "bitshiftleft" ? "<<" : ">>"} ${asInt(b)})`, type: isInt(a.type) ? a.type : "Int64" };
    case "bittest":
      argc(n, 2);
      return { sql: `((${asInt(a)} >> ${asInt(b)}) & 1)`, type: "UInt8" };
    case "bitcount":
      argc(n, 1);
      return { sql: bitCountSql(asInt(a)), type: "UInt8" };
    case "bithammingdistance":
      argc(n, 2);
      return { sql: bitCountSql(`((${asInt(a)} | ${asInt(b)}) - (${asInt(a)} & ${asInt(b)}))`), type: "UInt8" };
    case "bitrotateleft":
    case "bitrotateright":
      argc(n, 2);
      return { sql: rotateSql(a, asInt(b), fn === "bitrotateleft"), type: isInt(a.type) ? a.type : "Int64" };
    // encoding
    case "hex":
      argc(n, 1);
      return { sql: hexSql(a), type: "String" };
    case "bin":
      argc(n, 1);
      return { sql: binSql(a), type: "String" };
    // strings
    case "length":
    case "lengthutf8":
    case "char_length":
    case "character_length":
      argc(n, 1);
      if (a.type.startsWith("Array")) return { sql: `json_array_length(${a.sql})`, type: "UInt64" };
      return { sql: `length(${textOf(a)})`, type: "UInt64" };
    case "empty":
    case "notempty":
      argc(n, 1);
      return { sql: `(${a.sql} ${fn === "empty" ? "=" : "!="} '')`, type: "UInt8" };
    case "lower":
    case "lowerutf8":
    case "tolower":
    case "lcase":
      argc(n, 1);
      return { sql: `lower(${a.sql})`, type: "String" };
    case "upper":
    case "upperutf8":
    case "toupper":
    case "ucase":
      argc(n, 1);
      return { sql: `upper(${a.sql})`, type: "String" };
    case "startswith":
      argc(n, 2);
      return { sql: `(substr(${a.sql}, 1, length(${b.sql})) = ${b.sql})`, type: "UInt8" };
    case "endswith":
      argc(n, 2);
      return { sql: `(length(${b.sql}) = 0 OR substr(${a.sql}, -length(${b.sql})) = ${b.sql})`, type: "UInt8" };
    case "position":
    case "positionutf8":
    case "locate":
      argc(n, 2);
      return { sql: `instr(${a.sql}, ${b.sql})`, type: "UInt64" };
    case "substring":
    case "substr":
    case "mid":
    case "substringutf8":
      argc(n, 2, 3);
      return { sql: `substr(${textOf(a)}, ${b.sql}${c ? `, ${c.sql}` : ""})`, type: "String" };
    case "concat":
      if (!args.length) fail("concat needs arguments");
      return { sql: `(${args.map(textOf).join(" || ")})`, type: "String" };
    case "format": {
      if (!a || a.lit === undefined) fail("format needs a string literal pattern");
      const rest = args.slice(1);
      if (rest.some((x) => x.type === "Nothing")) fail("format does not accept NULL");
      const parts = [];
      let auto = 0;
      let last = 0;
      for (const m of a.lit.matchAll(/\{(\d*)\}/g)) {
        if (m.index > last) parts.push(sq(a.lit.slice(last, m.index)));
        const i = m[1] === "" ? auto++ : Number(m[1]);
        if (!rest[i]) fail("format has more placeholders than arguments");
        parts.push(textOf(rest[i]));
        last = m.index + m[0].length;
      }
      if (last < a.lit.length) parts.push(sq(a.lit.slice(last)));
      return { sql: parts.length ? `(${parts.join(" || ")})` : "''", type: "String" };
    }
    case "tostring":
      argc(n, 1, 2);
      return { sql: a.type === "DateTime" && b ? toLocal(a.sql, tzArg(b, n.name)) : textOf(a), type: "String" };
    // type conversion
    case "touint8":
    case "touint16":
    case "touint32":
    case "touint64":
    case "toint8":
    case "toint16":
    case "toint32":
    case "toint64": {
      argc(n, 1);
      const type = { touint8: "UInt8", touint16: "UInt16", touint32: "UInt32", touint64: "UInt64", toint8: "Int8", toint16: "Int16", toint32: "Int32", toint64: "Int64" }[fn];
      const bits = INT_BITS[type];
      const x = `CAST(${isTime(a.type) ? `unixepoch(${a.sql})` : a.sql} AS INTEGER)`;
      if (bits === 64) return { sql: x, type };
      const m = 2 ** bits;
      const sql = unsigned(type) ? `(${x} & ${m - 1})` : `(((${x} + ${m / 2}) & ${m - 1}) - ${m / 2})`;
      return { sql, type };
    }
    case "tofloat64":
    case "tofloat32":
      argc(n, 1);
      return { sql: `CAST(${a.sql} AS REAL)`, type: "Float64" };
    // date and time
    case "now":
      argc(n, 0, 1);
      return { sql: toLocal("datetime('now')", lastTz(0)), type: "DateTime" };
    case "today":
      argc(n, 0);
      return { sql: "date('now')", type: "Date" };
    case "yesterday":
      argc(n, 0);
      return { sql: "date('now', '-1 day')", type: "Date" };
    case "todatetime": {
      argc(n, 1, 2);
      const tz = lastTz(1);
      // A string is wall-clock time in the timezone, shown as it is.
      if (a.type === "String") return toTime(a);
      return { sql: toLocal(toTime(a).sql, tz), type: "DateTime" };
    }
    case "todate":
      argc(n, 1, 2);
      return { sql: `date(${toLocal(toTime(a).sql, lastTz(1))})`, type: "Date" };
    case "toyear":
    case "tomonth":
    case "todayofmonth":
    case "tohour":
    case "tominute":
    case "tosecond":
    case "toquarter":
    case "toisoweek": {
      argc(n, 1, 2);
      const unit = { toyear: "YEAR", tomonth: "MONTH", todayofmonth: "DAY", tohour: "HOUR", tominute: "MINUTE", tosecond: "SECOND", toquarter: "QUARTER", toisoweek: "WEEK" }[fn];
      return datePart(unit, a, lastTz(1));
    }
    case "todayofweek":
      argc(n, 1, 3);
      return { sql: `((CAST(strftime('%w', ${toLocal(toTime(a).sql, n.args.length === 3 ? tzArg(c, n.name) : null)}) AS INTEGER) + 6) % 7 + 1)`, type: "UInt8" };
    case "todayofyear":
      argc(n, 1, 2);
      return { sql: `CAST(strftime('%j', ${toLocal(toTime(a).sql, lastTz(1))}) AS INTEGER)`, type: "UInt16" };
    case "tounixtimestamp": {
      argc(n, 1, 2);
      const tz = lastTz(1);
      if (a.type === "String") return { sql: `unixepoch(${fromLocal(toTime(a).sql, tz)})`, type: "UInt32" };
      return { sql: `unixepoch(${toTime(a).sql})`, type: "UInt32" };
    }
    case "toyyyymm":
    case "toyyyymmdd":
      argc(n, 1, 2);
      return { sql: `CAST(strftime('${fn === "toyyyymm" ? "%Y%m" : "%Y%m%d"}', ${toLocal(toTime(a).sql, lastTz(1))}) AS INTEGER)`, type: "UInt32" };
    case "tostartofyear":
    case "tostartofquarter":
    case "tostartofmonth":
    case "tostartofweek":
    case "tomonday":
    case "tostartofday":
    case "tostartofhour":
    case "tostartofminute":
    case "tostartoffiveminutes":
    case "tostartoffiveminute":
    case "tostartoftenminutes":
    case "tostartoffifteenminutes": {
      argc(n, 1, 3);
      const tzIndex = fn === "tostartofweek" ? 2 : 1;
      const d = toLocal(toTime(a).sql, args.length > tzIndex ? tzArg(args[tzIndex], n.name) : null);
      switch (fn) {
        case "tostartofyear":
          return { sql: `strftime('%Y-01-01', ${d})`, type: "Date" };
        case "tostartofquarter":
          return { sql: `printf('%s-%02d-01', strftime('%Y', ${d}), (CAST(strftime('%m', ${d}) AS INTEGER) - 1) / 3 * 3 + 1)`, type: "Date" };
        case "tostartofmonth":
          return { sql: `strftime('%Y-%m-01', ${d})`, type: "Date" };
        case "tostartofweek":
        case "tomonday":
          return { sql: `date(${d}, '-6 days', 'weekday 1')`, type: "Date" };
        case "tostartofday":
          return { sql: `strftime('%Y-%m-%d 00:00:00', ${d})`, type: "DateTime" };
        case "tostartofhour":
          return { sql: `strftime('%Y-%m-%d %H:00:00', ${d})`, type: "DateTime" };
        case "tostartofminute":
          return { sql: `strftime('%Y-%m-%d %H:%M:00', ${d})`, type: "DateTime" };
      }
      const minutes = fn.includes("fifteen") ? 15 : fn.includes("ten") ? 10 : 5;
      return startOfInterval(d, { sql: `${minutes}`, unit: "MINUTE" });
    }
    case "tostartofinterval": {
      argc(n, 2, 3);
      if (b.type !== "Interval") fail("toStartOfInterval needs an INTERVAL");
      return startOfInterval(toLocal(toTime(a).sql, lastTz(2)), b);
    }
    case "tointervalsecond":
    case "tointervalminute":
    case "tointervalhour":
    case "tointervalday":
    case "tointervalweek":
    case "tointervalmonth":
    case "tointervalquarter":
    case "tointervalyear":
      argc(n, 1);
      return { sql: a.sql, type: "Interval", unit: fn.slice(10).toUpperCase() };
    case "formatdatetime": {
      argc(n, 2, 3);
      if (b.lit === undefined) fail("formatDateTime needs a string literal format");
      return { sql: formatSql(toLocal(toTime(a).sql, lastTz(2)), b.lit), type: "String" };
    }
  }
  fail(`unknown function ${n.name}`);
}

// ---------------------------------------------------------------- queries

function hasAggregate(n) {
  if (!n || typeof n !== "object") return false;
  if (n.t === "call" && AGGREGATES.has(n.name.toLowerCase())) return true;
  return Object.values(n).some((v) => (Array.isArray(v) ? v.some(hasAggregate) : typeof v === "object" && hasAggregate(v)));
}

/**
 * Compiles a SELECT. Returns its SQLite, its output columns, and the
 * dataset it reads (each dataset is a table in its own Durable Object).
 */
function compileSelect(q, top) {
  let from = null;
  let cols = new Map();
  let dataset = null;
  if (q.from?.table !== undefined) {
    dataset = q.from.table;
    if (!/^[A-Za-z0-9_-]+$/.test(dataset)) fail(`unknown table ${dataset}`);
    cols = new Map(SCHEMA);
    from = `(SELECT *, ${sq(dataset)} AS "dataset" FROM "${dataset}")`;
  } else if (q.from?.sub) {
    const sub = compileSelect(q.from.sub, false);
    dataset = sub.dataset;
    cols = new Map(sub.columns.map((c) => [c.name, c.type]));
    from = `(${sub.sql})`;
  }

  // Stars expand to the source's columns; aliases may be used anywhere.
  const items = q.items.flatMap((it) => (it.star ? [...cols.keys()].map((name) => ({ e: { t: "col", name }, alias: name })) : [it]));
  const aliases = new Map(items.filter((it) => it.alias && !(it.e.t === "col" && it.e.name === it.alias)).map((it) => [it.alias, it.e]));
  const positional = (e) => (e.t === "num" && e.int && e.v >= 1 && e.v <= items.length ? items[e.v - 1].e : e);
  const hasTime = cols.get("timestamp") === "DateTime";

  const rowScope = new Scope(cols, { aliases, hasTime });
  const group = (q.group ?? []).map((e) => compile(positional(e), rowScope));
  const helpers = new Map();
  const scope = new Scope(cols, { aliases, agg: true, keys: group.map((g) => g.sql), helpers, hasTime });
  const out = items.map((it) => ({ ...compile(it.e, scope), name: it.alias ?? nameOf(it.e) }));
  const where = q.where && compile(q.where, rowScope);
  const having = q.having && compile(q.having, scope);
  const order = (q.order ?? []).map((o) => `${compile(positional(o.e), scope).sql}${o.desc ? " DESC" : ""}${o.nulls ? ` NULLS ${o.nulls}` : ""}`);
  if (!group.length && !items.some((it) => hasAggregate(it.e)) && having) fail("HAVING needs GROUP BY or an aggregate");

  let source = from;
  let whereSql = where ? ` WHERE ${where.sql}` : "";
  if (helpers.size) {
    if (!from) fail("aggregates need a FROM");
    const level = (l) => [...helpers.values()].filter((h) => h.level === l).map((h) => `${h.sql} AS "${h.name}"`);
    source = `(SELECT *, ${level(1).join(", ")} FROM ${from}${whereSql})`;
    if (level(2).length) source = `(SELECT *, ${level(2).join(", ")} FROM ${source})`;
    whereSql = "";
  }
  if (!top) {
    const seen = new Set();
    for (const c of out) {
      if (seen.has(c.name)) fail(`the subquery has two columns named ${c.name}`);
      seen.add(c.name);
    }
  }
  const select = out.map((c, i) => `${c.sql} AS "${top ? `c${i}` : c.name.replaceAll('"', '""')}"`).join(", ");
  let sql = `SELECT ${q.distinct ? "DISTINCT " : ""}${select}${source ? ` FROM ${source}` : ""}${whereSql}`;
  if (group.length) sql += ` GROUP BY ${group.map((g) => g.sql).join(", ")}`;
  if (having) sql += ` HAVING ${having.sql}`;
  if (order.length) sql += ` ORDER BY ${order.join(", ")}`;
  if (q.limit != null) sql += ` LIMIT ${q.limit}`;
  if (q.offset != null) sql += `${q.limit == null ? " LIMIT -1" : ""} OFFSET ${q.offset}`;
  return { sql, columns: out.map((c) => ({ name: c.name, type: c.type })), dataset };
}

const FORMATS = { json: "JSON", jsoneachrow: "JSONEachRow", tabseparated: "TabSeparated", tsv: "TabSeparated" };

/**
 * Translates one Analytics Engine SQL statement. Returns `{show}` for SHOW,
 * else `{sql, columns, dataset}`; both carry the output `format`.
 */
export function translate(text) {
  if (typeof text !== "string" || !text.trim()) fail("the query is empty");
  const q = new Parser(text).query();
  const format = q.format ? FORMATS[q.format.toLowerCase()] : "JSON";
  if (!format) fail(`unknown format ${q.format}: use JSON, JSONEachRow or TabSeparated`);
  if (q.show) return { show: q.show, format };
  return { ...compileSelect(q, true), format };
}

// ---------------------------------------------------------------- output

/** A SQLite value as ClickHouse writes it in JSON: 64-bit integers quoted. */
function jsonValue(v, type) {
  if (v === null || v === undefined) return null;
  if (type === "UInt64" || type === "Int64") return String(typeof v === "number" ? Math.trunc(v) : v);
  if (type === "Bool") return !!v;
  if (type.startsWith("Array(")) {
    const a = JSON.parse(v);
    const inner = type.slice(6, -1);
    return a.map((x) => jsonValue(x, inner));
  }
  if (isNum(type)) return Number.isFinite(Number(v)) ? Number(v) : null;
  return typeof v === "string" ? v : String(v);
}

const tsvEscape = (s) => s.replace(/[\\\t\n\r\0\b\f]/g, (c) => ({ "\\": "\\\\", "\t": "\\t", "\n": "\\n", "\r": "\\r", "\0": "\\0", "\b": "\\b", "\f": "\\f" })[c]);

function tsvValue(v, type) {
  if (v === null || v === undefined) return "\\N";
  if (type.startsWith("Array(")) {
    const inner = type.slice(6, -1);
    return `[${JSON.parse(v)
      .map((x) => (isNum(inner) ? String(x) : quoteStr(String(x))))
      .join(",")}]`;
  }
  if (type === "Bool") return v ? "true" : "false";
  return tsvEscape(String(v));
}

/** Rows (arrays, in column order) in one of Cloudflare's output formats. */
export function render(columns, rows, format, stats = {}) {
  if (format === "TabSeparated") return rows.map((r) => r.map((v, i) => tsvValue(v, columns[i].type)).join("\t") + "\n").join("");
  const objects = rows.map((r) => Object.fromEntries(columns.map((c, i) => [c.name, jsonValue(r[i], c.type)])));
  if (format === "JSONEachRow") return objects.map((o) => JSON.stringify(o) + "\n").join("");
  return { meta: columns, data: objects, rows: objects.length, statistics: { elapsed: stats.elapsed ?? 0, rows_read: stats.rows_read ?? 0, bytes_read: stats.bytes_read ?? 0 } };
}
