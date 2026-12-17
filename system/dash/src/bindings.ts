// A manifest's bindings as rows: what `env.<binding>` is in a worker.

import type { Manifest } from "../shared/types";

export interface BindingRow {
  type: string;
  binding: string;
  /** What it points at, and where that lives in the dashboard if anywhere. */
  target: string;
  to?: string;
}

const enc = encodeURIComponent;

export function bindings(m: Manifest): BindingRow[] {
  const rows: BindingRow[] = [
    ...(m.durable_objects ?? []).map((b) => ({
      type: "Durable Object",
      binding: b.binding,
      target: b.worker && b.worker !== m.name ? `${b.class} (${b.worker})` : b.class,
      to: "/durable-objects",
    })),
    ...(m.kv_namespaces ?? []).map((b) => ({ type: "KV namespace", binding: b.binding, target: b.namespace, to: "/kv" })),
    ...(m.d1_databases ?? []).map((b) => ({ type: "D1 database", binding: b.binding, target: b.database, to: "/d1" })),
    ...(m.r2_buckets ?? []).map((b) => ({ type: "R2 bucket", binding: b.binding, target: b.bucket, to: "/r2" })),
    ...(m.queues ?? []).map((b) => ({ type: "Queue", binding: b.binding, target: b.queue, to: "/queues" })),
    ...(m.workflows ?? []).map((b) => ({ type: "Workflow", binding: b.binding, target: b.name, to: "/workflows" })),
    ...(m.services ?? []).map((b) => ({
      type: "Service",
      binding: b.binding,
      target: b.entrypoint ? `${b.service}#${b.entrypoint}` : b.service,
      to: `/workers/${enc(b.service)}`,
    })),
    ...(m.hyperdrive ?? []).map((b) => ({ type: "Hyperdrive", binding: b.binding, target: b.id, to: `/hyperdrive/${enc(b.id)}` })),
    ...(m.mtls_certificates ?? []).map((b) => ({ type: "mTLS certificate", binding: b.binding, target: b.certificate, to: "/mtls" })),
    ...(m.analytics_engine_datasets ?? []).map((b) => ({ type: "Analytics Engine", binding: b.binding, target: b.dataset, to: `/analytics-engine/${enc(b.dataset)}` })),
    ...(m.browser ? [{ type: "Browser Run", binding: m.browser, target: "Browser Run", to: "/browser-run" }] : []),
    ...(m.ratelimits ?? []).map((b) => ({ type: "Rate limit", binding: b.binding, target: `${b.limit} / ${b.period}s` })),
    ...(m.worker_loaders ?? []).map((b) => ({ type: "Worker Loader", binding: b.binding, target: "—" })),
    ...(m.version_metadata ? [{ type: "Version metadata", binding: m.version_metadata, target: "—" }] : []),
    ...(m.assets?.binding ? [{ type: "Assets", binding: m.assets.binding, target: `${m.assets.files} files` }] : []),
    ...(m.sys ? [{ type: "SYS", binding: "SYS", target: `${m.sys} access` }] : []),
  ];
  return rows;
}

/** Things that call the worker other than HTTP: crons and queue consumers. */
export function triggers(m: Manifest): { type: string; target: string }[] {
  return [
    ...(m.crons ?? []).map((c) => ({ type: "Cron", target: c })),
    ...(m.queue_consumers ?? []).map((q) => ({ type: "Queue consumer", target: q.queue })),
  ];
}
