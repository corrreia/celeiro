// Talking to the dashboard Worker (worker/index.ts).

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type { ClusterSettings, Inventory, Manifest, Range, Series, State, Top, Version } from "../shared/types";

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
export const usePutSettings = () => useAction((s: ClusterSettings & { otlp_headers?: Record<string, string> }) => call<ClusterSettings>("PUT", "/settings", s));
export const useForgetNode = () => useAction((node: string) => call("DELETE", `/nodes/${encodeURIComponent(node)}`));
