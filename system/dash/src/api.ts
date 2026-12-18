// Talking to the dashboard Worker (worker/index.ts).

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type { ClusterSettings, Dataset, HyperdriveConfig, HyperdriveSpec, Inventory, Manifest, MtlsCertificate, QueryResult, Range, Series, State, Top, Updates, Version } from "../shared/types";

export class ApiError extends Error {
  constructor(
    public status: number,
    message: string,
  ) {
    super(message);
  }
}

async function call<T>(method: string, path: string, body?: unknown, as: "json" | "text" = "json"): Promise<T> {
  const res = await fetch(`/api${path}`, {
    method,
    headers: method === "GET" ? {} : { "content-type": "application/json", "x-celeiro-dash": "1" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (!res.ok) {
    let msg = `${res.status} ${res.statusText}`;
    try {
      msg = (await res.json()).error ?? msg;
    } catch {
      /* not JSON */
    }
    throw new ApiError(res.status, msg);
  }
  return (as === "text" ? res.text() : res.json()) as Promise<T>;
}

const w = (name: string) => `/workers/${encodeURIComponent(name)}`;

/** Nodes' heartbeats and the live manifests: polled, as heartbeats come every 10 s. */
export const useClusterState = () =>
  useQuery({ queryKey: ["state"], queryFn: () => call<State>("GET", "/state"), refetchInterval: 5000 });

export const useWorker = (name: string) => {
  const state = useClusterState();
  return { ...state, data: state.data?.workers.find((m) => m.name === name) as Manifest | undefined };
};

/** The fresh nodes that refused the worker's version, with what workerd said. */
export const useRefusals = (name: string) => {
  const state = useClusterState();
  const nodes = (state.data?.nodes ?? []).filter((n) => !n.stale);
  const refusals = nodes.flatMap((n) => (n.refused?.[name] ? [{ node: n.node, ...n.refused[name] }] : []));
  return { refusals, nodes: nodes.length };
};

export const useInventory = () =>
  useQuery({ queryKey: ["inventory"], queryFn: () => call<Inventory>("GET", "/inventory"), refetchInterval: 60_000 });

export const useSeries = (range: Range, scope: "worker" | "node" = "worker", name?: string) =>
  useQuery({
    queryKey: ["metrics", range, scope, name ?? null],
    queryFn: () => call<Series>("GET", `/metrics?range=${range}&scope=${scope}${name ? `&name=${encodeURIComponent(name)}` : ""}`),
    refetchInterval: 60_000,
  });

export const useTop = (range: Range, scope: "worker" | "node" = "worker") =>
  useQuery({
    queryKey: ["top", range, scope],
    queryFn: () => call<Top>("GET", `/top?range=${range}&scope=${scope}`),
    refetchInterval: 60_000,
  });

export const useVersions = (name: string) =>
  useQuery({ queryKey: ["versions", name], queryFn: () => call<Version[]>("GET", `${w(name)}/versions`) });

export const useCode = (name: string, version: string | null) =>
  useQuery({
    queryKey: ["code", name, version],
    queryFn: () => call<string>("GET", `${w(name)}/versions/${encodeURIComponent(version!)}/code`, undefined, "text"),
    enabled: !!version,
    staleTime: Infinity,
  });

function useAction<A>(fn: (a: A) => Promise<unknown>) {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: fn,
    onSettled: () => qc.invalidateQueries(),
  });
}

export const useRollback = (name: string) => useAction((version: string) => call("POST", `${w(name)}/rollback`, { version }));
export const useUndeploy = () => useAction((name: string) => call("DELETE", w(name)));
export const usePutSecret = (name: string) =>
  useAction(({ key, value }: { key: string; value: string }) => call("PUT", `${w(name)}/secrets/${encodeURIComponent(key)}`, { value }));
export const useDeleteSecret = (name: string) => useAction((key: string) => call("DELETE", `${w(name)}/secrets/${encodeURIComponent(key)}`));
export const usePutVar = (name: string) =>
  useAction(({ key, value }: { key: string; value: unknown }) => call("PUT", `${w(name)}/vars/${encodeURIComponent(key)}`, { value }));
export const useDeleteVar = (name: string) => useAction((key: string) => call("DELETE", `${w(name)}/vars/${encodeURIComponent(key)}`));
export const useSettings = () => useQuery({ queryKey: ["settings"], queryFn: () => call<ClusterSettings>("GET", "/settings") });
export const useUpdates = () => useQuery({ queryKey: ["updates"], queryFn: () => call<Updates>("GET", "/updates"), refetchInterval: 30_000 });
export const usePutSettings = () => useAction((s: ClusterSettings & { otlp_headers?: Record<string, string> }) => call<ClusterSettings>("PUT", "/settings", s));
export const useForgetNode = () => useAction((node: string) => call("DELETE", `/nodes/${encodeURIComponent(node)}`));

/** What this dashboard's SYS grant allows: writes need "admin". */
export const useWhoami = () => useQuery({ queryKey: ["whoami"], queryFn: () => call<{ access: "read" | "admin" }>("GET", "/whoami"), staleTime: Infinity });
export const useAdmin = () => useWhoami().data?.access === "admin";

const h = (id: string) => `/hyperdrive/${encodeURIComponent(id)}`;
export const useHyperdrives = () => useQuery({ queryKey: ["hyperdrive"], queryFn: () => call<HyperdriveConfig[]>("GET", "/hyperdrive") });
export const useHyperdrive = (id: string) =>
  useQuery({
    queryKey: ["hyperdrive", id],
    queryFn: () => call<HyperdriveConfig>("GET", h(id)),
    retry: (n, e) => !(e instanceof ApiError && e.status === 404) && n < 3,
  });
export const usePutHyperdrive = () => useAction(({ id, spec }: { id: string; spec: HyperdriveSpec }) => call<HyperdriveConfig>("PUT", h(id), spec));
export const useDeleteHyperdrive = () => useAction((id: string) => call("DELETE", h(id)));

export const useMtls = () => useQuery({ queryKey: ["mtls"], queryFn: () => call<MtlsCertificate[]>("GET", "/mtls") });
export const usePutMtls = () =>
  useAction(({ id, certificate, private_key }: { id: string; certificate: string; private_key: string }) => call<MtlsCertificate>("PUT", `/mtls/${encodeURIComponent(id)}`, { certificate, private_key }));
export const useDeleteMtls = () => useAction((id: string) => call("DELETE", `/mtls/${encodeURIComponent(id)}`));

export const useDatasets = () => useQuery({ queryKey: ["analytics", "datasets"], queryFn: () => call<Dataset[]>("GET", "/analytics/datasets"), refetchInterval: 60_000 });
/** SQL over a dataset: a mutation, so it runs when asked, not on every render. */
export const useAnalyticsQuery = () => useMutation({ mutationFn: (sql: string) => call<QueryResult>("POST", "/analytics/query", { sql }) });

/** Which workers bind each name, from the live manifests: name → [{ worker, binding }]. */
export function useBoundBy(pick: (m: Manifest) => { binding: string; name: string }[]) {
  const { data } = useClusterState();
  const by = new Map<string, { worker: string; binding: string }[]>();
  for (const m of data?.workers ?? []) for (const b of pick(m)) (by.get(b.name) ?? by.set(b.name, []).get(b.name)!).push({ worker: m.name, binding: b.binding });
  return by;
}
