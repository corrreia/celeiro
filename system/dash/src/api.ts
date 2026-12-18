// Talking to the cluster: the API (system/api) under /client/v4 and
// /api/auth, which the dashboard's Worker hands over, and the request
// history that Worker keeps itself (/api/metrics, /api/top).
//
// The API speaks Cloudflare's shapes; the pages were written on SYS's, so
// the few that differ are turned back here.

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type { ClusterSettings, Dataset, HyperdriveConfig, HyperdriveOrigin, HyperdriveSpec, Inventory, Manifest, MtlsCertificate, NodeReport, QueryResult, Range, Series, State, Top, Updates, Version } from "../shared/types";

export class ApiError extends Error {
  constructor(
    public status: number,
    message: string,
  ) {
    super(message);
  }
}

/** Called when the API says nobody is signed in: the session ended. */
let signedOut = () => {};
export const onSignedOut = (f: () => void) => void (signedOut = f);

type Body = { json: unknown } | { text: string };

async function request(method: string, url: string, body?: Body): Promise<Response> {
  const res = await fetch(url, {
    method,
    credentials: "same-origin",
    headers: body ? { "content-type": "json" in body ? "application/json" : "text/plain" } : {},
    body: body ? ("json" in body ? JSON.stringify(body.json) : body.text) : undefined,
  });
  if (res.ok) return res;
  let msg = `${res.status} ${res.statusText}`;
  try {
    // The API's envelope, Better Auth's error, or this Worker's.
    const j = await res.json();
    msg = j.errors?.[0]?.message ?? j.message ?? j.error_description ?? j.error ?? msg;
  } catch {
    /* not JSON */
  }
  if (res.status === 401 && !url.startsWith("/api/auth/")) signedOut();
  throw new ApiError(res.status, msg);
}

/** The API's answer: the `result` of its envelope. */
async function v4<T>(method: string, path: string, body?: unknown): Promise<T> {
  const res = await request(method, `/client/v4${path}`, body === undefined ? undefined : { json: body });
  return ((await res.json()) as { result: T }).result;
}

/** The dashboard Worker's own answers. */
const own = async <T,>(path: string) => (await request("GET", `/api${path}`)).json() as Promise<T>;

/** Better Auth's. */
const auth = async <T,>(method: string, path: string, body?: unknown) =>
  (await request(method, `/api/auth${path}`, body === undefined ? undefined : { json: body })).json() as Promise<T>;

let account: Promise<string> | undefined;
/** The path of the cluster's one account. */
function acct(): Promise<string> {
  account ??= v4<{ id: string }[]>("GET", "/accounts").then((a) => `/accounts/${a[0].id}`);
  account.catch(() => (account = undefined));
  return account;
}
/** A call under the account. */
const a4 = async <T,>(method: string, path: string, body?: unknown) => v4<T>(method, (await acct()) + path, body);

/* ---------- who is signed in ---------- */

export interface Me {
  id: string;
  email: string;
  name: string;
  role: "admin" | "user";
}

/** Who is signed in; null when nobody is. */
export const useSession = () =>
  useQuery({
    queryKey: ["session"],
    queryFn: async () => {
      try {
        return await v4<Me>("GET", "/user");
      } catch (e) {
        if (e instanceof ApiError && e.status === 401) return null;
        throw e;
      }
    },
    staleTime: 60_000,
    retry: false,
  });

/** The cluster itself (settings, nodes, people, its own Workers) is an admin's; Workers are everyone's. */
export const useAdmin = () => useSession().data?.role === "admin";

export function useSignIn() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (c: { email: string; password: string }) => auth("POST", "/sign-in/email", c),
    onSuccess: () => {
      account = undefined;
      return qc.resetQueries();
    },
  });
}

export function useSignOut() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: () => auth("POST", "/sign-out", {}),
    onSettled: () => {
      account = undefined;
      // The session first: what watches it shows the sign-in screen, and nothing asks the API again.
      qc.setQueryData(["session"], null);
      qc.removeQueries({ predicate: (q) => q.queryKey[0] !== "session" });
    },
  });
}

/** Makes the first admin, with the setup link's token. */
export const useSetup = () =>
  useMutation({ mutationFn: async (b: { token: string; name: string; email: string; password: string }) => void (await request("POST", "/api/setup", { json: b })) });

/** A terminal's `celeiro login`, by the code it shows: known, approved or denied. */
export const useDeviceCode = (code: string) =>
  useQuery({ queryKey: ["device", code], queryFn: () => auth("GET", `/device?user_code=${encodeURIComponent(code)}`), enabled: !!code, retry: false, staleTime: Infinity });
export const useDeviceAnswer = (code: string) => useMutation({ mutationFn: (answer: "approve" | "deny") => auth("POST", `/device/${answer}`, { userCode: code }) });

export const useChangePassword = () =>
  useMutation({ mutationFn: (p: { currentPassword: string; newPassword: string }) => auth("POST", "/change-password", { ...p, revokeOtherSessions: true }) });

/** A person who can sign in (Better Auth's admin endpoints). */
export interface User {
  id: string;
  email: string;
  name: string;
  role?: string | null;
  createdAt: string;
}

export const useUsers = () => useQuery({ queryKey: ["users"], queryFn: async () => (await auth<{ users: User[] }>("GET", "/admin/list-users?limit=500&sortBy=createdAt")).users });
export const useCreateUser = () => useAction((u: { email: string; name: string; password: string; role: "admin" | "user" }) => auth("POST", "/admin/create-user", u));
export const useRemoveUser = () => useAction((userId: string) => auth("POST", "/admin/remove-user", { userId }));
export const useSetRole = () => useAction((u: { userId: string; role: "admin" | "user" }) => auth("POST", "/admin/set-role", u));
export const useSetPassword = () => useAction((u: { userId: string; newPassword: string }) => auth("POST", "/admin/set-user-password", u));

/* ---------- the cluster ---------- */

interface Script {
  manifest: Manifest;
}

const w = (name: string) => `/workers/scripts/${encodeURIComponent(name)}`;

/** Nodes' heartbeats and the live manifests: polled, as heartbeats come every 10 s. */
export const useClusterState = () =>
  useQuery({
    queryKey: ["state"],
    queryFn: async (): Promise<State> => {
      const [nodes, scripts] = await Promise.all([a4<NodeReport[]>("GET", "/celeiro/nodes"), a4<Script[]>("GET", "/workers/scripts")]);
      return { now: Date.now(), nodes, workers: scripts.map((s) => s.manifest) };
    },
    refetchInterval: 5000,
  });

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
  useQuery({ queryKey: ["inventory"], queryFn: () => a4<Inventory>("GET", "/celeiro/inventory"), refetchInterval: 60_000 });

export const useSeries = (range: Range, scope: "worker" | "node" = "worker", name?: string) =>
  useQuery({
    queryKey: ["metrics", range, scope, name ?? null],
    queryFn: () => own<Series>(`/metrics?range=${range}&scope=${scope}${name ? `&name=${encodeURIComponent(name)}` : ""}`),
    refetchInterval: 60_000,
  });

export const useTop = (range: Range, scope: "worker" | "node" = "worker") =>
  useQuery({
    queryKey: ["top", range, scope],
    queryFn: () => own<Top>(`/top?range=${range}&scope=${scope}`),
    refetchInterval: 60_000,
  });

export const useVersions = (name: string) =>
  useQuery({
    queryKey: ["versions", name],
    queryFn: async (): Promise<Version[]> => {
      const { items } = await a4<{ items: { id: string; metadata: { created_on?: string }; main_module: string | null; live: boolean }[] }>("GET", `${w(name)}/versions`);
      return items.map((v) => ({ id: v.id, created_ms: v.metadata.created_on ? Date.parse(v.metadata.created_on) : null, main_module: v.main_module, live: v.live }));
    },
  });

export const useCode = (name: string, version: string | null) =>
  useQuery({
    queryKey: ["code", name, version],
    queryFn: async () => (await request("GET", `/client/v4${await acct()}${w(name)}/content?version_id=${encodeURIComponent(version!)}`)).text(),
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

const one = (version: string) => ({ strategy: "percentage", versions: [{ version_id: version, percentage: 100 }] });
export const useRollback = (name: string) => useAction((version: string) => a4("POST", `${w(name)}/deployments`, one(version)));
export const useUndeploy = () => useAction((name: string) => a4("DELETE", w(name)));
export const usePutSecret = (name: string) => useAction(({ key, value }: { key: string; value: string }) => a4("PUT", `${w(name)}/secrets`, { name: key, text: value, type: "secret_text" }));
export const useDeleteSecret = (name: string) => useAction((key: string) => a4("DELETE", `${w(name)}/secrets/${encodeURIComponent(key)}`));
const v = (name: string, key: string) => `/celeiro/workers/${encodeURIComponent(name)}/vars/${encodeURIComponent(key)}`;
export const usePutVar = (name: string) => useAction(({ key, value }: { key: string; value: unknown }) => a4("PUT", v(name, key), { value }));
export const useDeleteVar = (name: string) => useAction((key: string) => a4("DELETE", v(name, key)));
export const useSettings = () => useQuery({ queryKey: ["settings"], queryFn: () => a4<ClusterSettings>("GET", "/celeiro/settings") });
export const useUpdates = () => useQuery({ queryKey: ["updates"], queryFn: () => a4<Updates>("GET", "/celeiro/updates"), refetchInterval: 30_000 });
export const usePutSettings = () => useAction((s: ClusterSettings & { otlp_headers?: Record<string, string> }) => a4<ClusterSettings>("PUT", "/celeiro/settings", s));
export const useForgetNode = () => useAction((node: string) => a4("DELETE", `/celeiro/nodes/${encodeURIComponent(node)}`));

/** Cloudflare's Hyperdrive config, as SYS's. */
interface CfHyperdrive {
  id: string;
  origin: HyperdriveOrigin;
  created_on: string;
  modified_on: string;
}
const hyperdrive = (c: CfHyperdrive): HyperdriveConfig => ({ id: c.id, origin: c.origin, created_ms: Date.parse(c.created_on), modified_ms: Date.parse(c.modified_on) });
/** Cloudflare takes the password inside the origin. */
const hyperdriveBody = (spec: HyperdriveSpec) => ("connection_string" in spec ? spec : { origin: { ...spec.origin, ...(spec.password !== undefined && { password: spec.password }) } });

const h = (id: string) => `/hyperdrive/configs/${encodeURIComponent(id)}`;
export const useHyperdrives = () => useQuery({ queryKey: ["hyperdrive"], queryFn: async () => (await a4<CfHyperdrive[]>("GET", "/hyperdrive/configs")).map(hyperdrive) });
export const useHyperdrive = (id: string) =>
  useQuery({
    queryKey: ["hyperdrive", id],
    queryFn: async () => hyperdrive(await a4<CfHyperdrive>("GET", h(id))),
    retry: (n, e) => !(e instanceof ApiError && e.status === 404) && n < 3,
  });
/** Changes the config, or makes it: the API has one call for each. */
export const usePutHyperdrive = () =>
  useAction(async ({ id, spec }: { id: string; spec: HyperdriveSpec }) => {
    try {
      return hyperdrive(await a4<CfHyperdrive>("PUT", h(id), hyperdriveBody(spec)));
    } catch (e) {
      if (!(e instanceof ApiError && e.status === 404)) throw e;
      return hyperdrive(await a4<CfHyperdrive>("POST", "/hyperdrive/configs", { name: id, ...hyperdriveBody(spec) }));
    }
  });
export const useDeleteHyperdrive = () => useAction((id: string) => a4("DELETE", h(id)));

/** Cloudflare's mTLS certificate, as SYS's. */
interface CfCertificate {
  id: string;
  certificates: string;
  subject: string;
  issuer: string;
  expires_on: string | null;
  uploaded_on: string;
}
const certificate = (c: CfCertificate): MtlsCertificate => ({
  id: c.id,
  certificate_chain: c.certificates,
  subject: c.subject,
  issuer: c.issuer,
  expires: c.expires_on ? Date.parse(c.expires_on) / 1000 : null,
  created_ms: Date.parse(c.uploaded_on),
});
export const useMtls = () => useQuery({ queryKey: ["mtls"], queryFn: async () => (await a4<CfCertificate[]>("GET", "/mtls_certificates")).map(certificate) });
export const usePutMtls = () =>
  useAction(async ({ id, certificate: pem, private_key }: { id: string; certificate: string; private_key: string }) => certificate(await a4<CfCertificate>("POST", "/mtls_certificates", { name: id, certificates: pem, private_key })));
export const useDeleteMtls = () => useAction((id: string) => a4("DELETE", `/mtls_certificates/${encodeURIComponent(id)}`));

export const useDatasets = () => useQuery({ queryKey: ["analytics", "datasets"], queryFn: () => a4<Dataset[]>("GET", "/celeiro/analytics/datasets"), refetchInterval: 60_000 });
/** SQL over a dataset: a mutation, so it runs when asked, not on every render. The API answers as Cloudflare's SQL API: the result itself. */
export const useAnalyticsQuery = () =>
  useMutation({ mutationFn: async (sql: string) => (await request("POST", `/client/v4${await acct()}/analytics_engine/sql`, { text: sql })).json() as Promise<QueryResult> });

/** Which workers bind each name, from the live manifests: name → [{ worker, binding }]. */
export function useBoundBy(pick: (m: Manifest) => { binding: string; name: string }[]) {
  const { data } = useClusterState();
  const by = new Map<string, { worker: string; binding: string }[]>();
  for (const m of data?.workers ?? []) for (const b of pick(m)) (by.get(b.name) ?? by.set(b.name, []).get(b.name)!).push({ worker: m.name, binding: b.binding });
  return by;
}
