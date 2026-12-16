// Shapes shared by the Worker (worker/) and the app (src/). SYS's own shapes
// are in crates/celeiro-sys and crates/celeiro-storage; these list only what
// the dashboard reads.

/** The router's latency buckets (crates/celeiro-router/src/stats.rs); the last count is +Inf. */
export const LATENCY_BUCKETS_MS = [5, 10, 25, 50, 100, 250, 500, 1000, 2500, 10000];

export interface WorkerStats {
  requests: number;
  /** By status class: 0 = 1xx … 4 = 5xx. */
  status: [number, number, number, number, number];
  upstream_errors: number;
  /** Requests at or under each bound of LATENCY_BUCKETS_MS, then all of them (+Inf). */
  latency_buckets: number[];
  latency_sum_ms: number;
}

export type Health = "starting" | "ready" | "empty" | "unavailable" | "draining";

export interface NodeReport {
  node: string;
  celeiro_version: string;
  started_ms: number;
  updated_ms: number;
  interval_s: number;
  generation: number;
  health: Health;
  workers_loaded: number;
  workerd_restarts: number;
  generation_failures: number;
  unrouted_requests: number;
  workers: Record<string, WorkerStats>;
  /** Deployed workers the node does not serve as deployed: workerd refused their version. */
  refused?: Record<string, Refused>;
  process: {
    celeiro_cpu_s: number;
    celeiro_rss_bytes: number;
    workerd_cpu_s: number;
    workerd_rss_bytes: number;
    workerd_processes: number;
  };
  /** OTLP exports to the cluster's collector; absent from older nodes. */
  otlp?: { enabled: boolean; sent: number; failed: number; dropped: number };
  stale: boolean;
  age_ms: number;
}

/** A worker version workerd refused on a node, and the version it serves instead, if any. */
export interface Refused {
  version: string;
  error: string;
  serving?: string;
}

/** The cluster's settings (SYS `settings`). Header values never come back. */
export interface OtlpSettings {
  endpoint: string;
  traces: boolean;
  logs: boolean;
  metrics: boolean;
  metrics_interval_s: number;
  headers?: string[];
}
export interface ClusterSettings {
  otlp?: OtlpSettings;
}

export interface Binding {
  binding: string;
  [k: string]: unknown;
}

export interface Manifest {
  name: string;
  version: string;
  hosts: string[];
  main_module: string;
  compatibility_date: string;
  compatibility_flags?: string[];
  r2_buckets?: { binding: string; bucket: string }[];
  kv_namespaces?: { binding: string; namespace: string }[];
  durable_objects?: { binding: string; class: string; worker?: string }[];
  d1_databases?: { binding: string; database: string }[];
  queues?: { binding: string; queue: string }[];
  queue_consumers?: { queue: string; [k: string]: unknown }[];
  crons?: string[];
  ratelimits?: { binding: string; limit: number; period: number; [k: string]: unknown }[];
  workflows?: { binding: string; name: string; class_name?: string }[];
  services?: { binding: string; service: string; entrypoint?: string; props?: unknown }[];
  worker_loaders?: { binding: string }[];
  version_metadata?: string;
  classes?: { class: string; key: string }[];
  modules?: { name: string; kind: string }[];
  assets?: { binding?: string; config: unknown; files: number };
  vars?: Record<string, unknown>;
  sys?: "read" | "admin";
  labels?: Record<string, string>;
  secrets?: { id: string; names: string[] };
}

export interface Version {
  id: string;
  created_ms: number | null;
  main_module: string | null;
  live: boolean;
}

export interface Usage {
  objects: number;
  bytes: number;
}

export interface Named extends Usage {
  name: string;
  durable_objects: number;
  worker?: string;
}

export interface Inventory {
  scanned_ms: number;
  took_ms: number;
  areas: Record<string, Usage>;
  d1: Named[];
  kv: Named[];
  queues: Named[];
  r2: Named[];
  classes: Named[];
  workflows: Named[];
  orphaned: Usage;
}

export interface State {
  now: number;
  nodes: NodeReport[];
  workers: Manifest[];
}

export type Range = "1h" | "24h" | "7d";

/** One point of a request series: counts over [t, t + step). */
export interface Point {
  t: number;
  requests: number;
  /** By status class 2xx..5xx. */
  s2: number;
  s3: number;
  s4: number;
  s5: number;
  p50: number | null;
  p95: number | null;
  p99: number | null;
}

export interface Totals {
  requests: number;
  s5: number;
  p95: number | null;
}

export interface Series {
  range: Range;
  step_ms: number;
  points: Point[];
  totals: Totals;
  /** The same range just before, for the change badge; null for 7d. */
  previous: Totals | null;
}

/** Totals over a range for every worker or node that served requests. */
export type Top = Record<string, Totals>;

/**
 * The quantile q (0..1) of a latency histogram in the router's form: each
 * count is of requests at or under that bucket's bound (le), the last is
 * every request. Answers the bound of the first bucket that holds q of them.
 */
export function quantile(le: number[], q: number): number | null {
  const total = le[le.length - 1] ?? 0;
  if (!total) return null;
  const i = le.findIndex((n) => n >= total * q);
  return i >= 0 && i < LATENCY_BUCKETS_MS.length ? LATENCY_BUCKETS_MS[i] : Infinity;
}
