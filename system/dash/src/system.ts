// Which workers are the cluster's own. Inside celeiro they are workers like
// any other; the dashboard only shows them apart, so that Workers lists the
// ones people deploy.

import { useMemo } from "react";
import type { Manifest } from "../shared/types";
import { DEFAULT_BROWSER_WORKER } from "../shared/types";
import { useClusterState, useSettings } from "./api";

/** A worker's role, as `celeiro.system=<role>`: what celeiro installs is labelled so. */
export const SYSTEM_LABEL = "celeiro.system";

export const ROLES: Record<string, { label: string; does: string }> = {
  api: { label: "API", does: "Signs people in and acts on the cluster for them: what this dashboard and the CLI call." },
  dashboard: { label: "Dashboard", does: "This dashboard." },
  browser: { label: "Browsers", does: "Runs the headless browsers every browser binding reaches." },
  admin: { label: "Cluster admin", does: "Has admin access to SYS: deploys, deletes and changes settings." },
};

/** Its role, if the worker is the cluster's own: labelled, the browser worker, or one with admin access to SYS. */
export function systemRole(w: Manifest, browserWorker: string): string | undefined {
  return w.labels?.[SYSTEM_LABEL] || (w.name === browserWorker ? "browser" : w.sys === "admin" ? "admin" : undefined);
}

/** The cluster's own workers by name, and the browser worker the settings name. */
export function useSystem() {
  const state = useClusterState();
  const settings = useSettings();
  const browserWorker = settings.data?.browser?.worker ?? DEFAULT_BROWSER_WORKER;
  const roles = useMemo(() => {
    const roles = new Map<string, string>();
    for (const w of state.data?.workers ?? []) {
      const r = systemRole(w, browserWorker);
      if (r) roles.set(w.name, r);
    }
    return roles;
  }, [state.data, browserWorker]);
  return { roles, browserWorker, ready: !!state.data && !settings.isLoading };
}
