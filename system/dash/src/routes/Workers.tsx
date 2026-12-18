// Workers, after Cloudflare's Workers & Pages list: a toolbar, a card per
// worker with its footer of stats, and the aside of usage and details.

import { useMemo, useState } from "react";
import { Link } from "@tanstack/react-router";
import { ArrowSquareOutIcon, ArrowUpRightIcon, ChartLineIcon, CodeIcon, DotsThreeIcon, GaugeIcon, GearSixIcon, RocketLaunchIcon } from "@phosphor-icons/react";
import { Badge, Button, DropdownMenu, Empty, Select, Toolbar } from "@cloudflare/kumo";
import type { Manifest } from "../../shared/types";
import { useSystem } from "../system";
import { useClusterState, useRefusals, useTop } from "../api";
import { AppLink, AsideSection, Kv, ListPage, Loading, SearchToolbar, cn, docs, underline } from "../components/ui";
import { ago, compact, latency, percent, uuidTime } from "../format";

type Sort = "modified" | "name" | "requests";
const SORTS: Record<Sort, string> = { modified: "Last modified", name: "Name", requests: "Requests" };

export function WorkerIcon({ large }: { large?: boolean }) {
  return <CodeIcon className={cn("shrink-0 text-kumo-brand", large ? "size-6" : "size-5")} weight="bold" />;
}

export function Labels({ w }: { w: Manifest }) {
  const { refusals } = useRefusals(w.name);
  const refused = refusals.some((r) => r.version === w.version);
  return (
    <>
      {refused && <Badge variant="error">Refused by workerd</Badge>}
      {w.sys && <Badge variant="beta">SYS {w.sys}</Badge>}
      {Object.entries(w.labels ?? {}).map(([k, v]) => (
        <Badge key={k} variant="outline">
          {k}={v}
        </Badge>
      ))}
    </>
  );
}

/** The router serves every worker on the port this page came through. */
export function hostUrl(h: string) {
  return `${location.protocol}//${h}${location.port ? `:${location.port}` : ""}/`;
}

function WorkerCard({ w, requests, p95 }: { w: Manifest; requests?: number; p95?: number | null }) {
  const host = w.hosts[0];
  return (
    <li className="min-w-0 overflow-hidden rounded-lg text-base ring ring-kumo-line">
      <div className="relative rounded-lg bg-kumo-base ring ring-kumo-line">
        <Link to="/workers/$name" params={{ name: w.name }} aria-label={w.name} className="absolute inset-0 rounded-lg hover:bg-kumo-overlay" />
        <div className="pointer-events-none relative flex min-h-[74px] items-center gap-3 px-4 py-3">
          <WorkerIcon />
          <div className="min-w-0">
            <div className="flex items-center gap-2 font-medium">
              <span className="truncate">{w.name}</span>
              <Labels w={w} />
            </div>
            {host ? (
              <a href={hostUrl(host)} target="_blank" rel="noreferrer" className="pointer-events-auto truncate text-kumo-subtle underline decoration-kumo-line underline-offset-2 hover:decoration-current">
                {host}
              </a>
            ) : (
              <div className="text-kumo-subtle">No hosts</div>
            )}
          </div>
          <span className="ml-auto shrink-0 text-kumo-subtle">{ago(uuidTime(w.version))}</span>
          <div className="pointer-events-auto">
            <DropdownMenu>
              <DropdownMenu.Trigger render={<Button variant="ghost" shape="square" size="sm" icon={DotsThreeIcon} aria-label={`Actions for ${w.name}`} />} />
              <DropdownMenu.Content>
                {host && (
                  <DropdownMenu.LinkItem href={hostUrl(host)} target="_blank" icon={ArrowSquareOutIcon}>
                    Visit
                  </DropdownMenu.LinkItem>
                )}
                <DropdownMenu.LinkItem href={`/workers/${encodeURIComponent(w.name)}/deployments`} icon={RocketLaunchIcon}>
                  Deployments
                </DropdownMenu.LinkItem>
                <DropdownMenu.LinkItem href={`/workers/${encodeURIComponent(w.name)}/settings`} icon={GearSixIcon}>
                  Settings
                </DropdownMenu.LinkItem>
              </DropdownMenu.Content>
            </DropdownMenu>
          </div>
        </div>
      </div>
      <div className="flex h-10 min-w-0 items-center gap-2 px-4 text-kumo-subtle">
        <Link to="/workers/$name/deployments" params={{ name: w.name }} className="inline-flex items-center gap-1 hover:text-kumo-default">
          View deployments <ArrowUpRightIcon className="size-3.5" />
        </Link>
        <span className="ml-auto inline-flex items-center gap-1.5" title="Requests in the last 24 hours">
          <ChartLineIcon className="size-4" />
          <span className={requests ? "text-kumo-default" : undefined}>{requests != null ? compact(requests) : "—"}</span> requests
        </span>
        <span className="inline-flex items-center gap-1.5" title="Latency p95 over the last 24 hours">
          <GaugeIcon className="size-4" />
          <span className="text-kumo-default">{latency(p95)}</span>
        </span>
      </div>
    </li>
  );
}

export function Workers() {
  const state = useClusterState();
  const top = useTop("24h");
  const [q, setQ] = useState("");
  const [sort, setSort] = useState<Sort>("modified");
  const { roles } = useSystem();

  const workers = useMemo(() => {
    const needle = q.trim().toLowerCase();
    const list = (state.data?.workers ?? []).filter(
      (w) => !roles.has(w.name) && (!needle || w.name.toLowerCase().includes(needle) || w.hosts.some((h) => h.includes(needle)) || Object.values(w.labels ?? {}).some((v) => v.toLowerCase().includes(needle))),
    );
    const by: Record<Sort, (a: Manifest, b: Manifest) => number> = {
      modified: (a, b) => (uuidTime(b.version) ?? 0) - (uuidTime(a.version) ?? 0),
      name: (a, b) => a.name.localeCompare(b.name),
      requests: (a, b) => (top.data?.[b.name]?.requests ?? 0) - (top.data?.[a.name]?.requests ?? 0),
    };
    return list.sort(by[sort]);
  }, [state.data, q, sort, top.data, roles]);

  const totals = Object.values(top.data ?? {}).reduce((s, t) => ({ requests: s.requests + t.requests, s5: s.s5 + t.s5 }), { requests: 0, s5: 0 });
  const nodes = state.data?.nodes.filter((n) => !n.stale) ?? [];

  return (
    <ListPage
      title="Workers"
      docsHref={docs("sys.md")}
      description="Every Worker deployed on the cluster, whoever owns it. Deploy with celeiro deploy."
      toolbar={
        <SearchToolbar value={q} onChange={setQ} placeholder="Search workers" onRefresh={() => (state.refetch(), top.refetch())} refreshing={state.isFetching}>
          <Select value={sort} onValueChange={(v) => setSort(v as Sort)} aria-label="Sort by" renderValue={(v: Sort) => SORTS[v]} render={<Toolbar.Button />}>
            {(Object.keys(SORTS) as Sort[]).map((s) => (
              <Select.Option key={s} value={s}>
                {SORTS[s]}
              </Select.Option>
            ))}
          </Select>
        </SearchToolbar>
      }
      aside={
        <>
          <AsideSection title="Usage">
            <div>
              <Kv k="Requests (24h)">{compact(totals.requests)}</Kv>
              <Kv k="5xx responses (24h)">{percent(totals.s5, totals.requests)}</Kv>
              <Kv k="Workers">{state.data ? state.data.workers.length - roles.size : "—"}</Kv>
            </div>
          </AsideSection>
          <AsideSection title="Cluster details">
            <div>
              <Kv k="Nodes ready">{nodes.filter((n) => n.health === "ready").length}</Kv>
              <Kv k="celeiro">{nodes[0]?.celeiro_version ?? "—"}</Kv>
              <Kv k="workerd">{nodes[0]?.workerd_version || "—"}</Kv>
              <Kv k="Generation">{nodes.length ? Math.max(...nodes.map((n) => n.generation)) : "—"}</Kv>
              <Kv k="Workers with SYS">{state.data?.workers.filter((w) => w.sys).length ?? "—"}</Kv>
            </div>
          </AsideSection>
        </>
      }
    >
      {state.isLoading && <Loading lines={6} />}
      {state.data && !workers.length && (
        <Empty
          icon={<CodeIcon size={40} className="text-kumo-inactive" />}
          title={q ? "No worker matches" : "No workers yet"}
          description={q ? `Nothing matches “${q}”.` : "Deploy one with celeiro deploy and it shows up here."}
        />
      )}
      <ul className="m-0 grid list-none gap-4">
        {workers.map((w) => (
          <WorkerCard key={w.name} w={w} requests={top.data?.[w.name]?.requests} p95={top.data?.[w.name]?.p95} />
        ))}
      </ul>
      {roles.size > 0 && (
        <p className="mt-4 text-sm text-kumo-subtle">
          The cluster&apos;s own workers ({[...roles.keys()].sort().map((n, i) => (
            <span key={n}>
              {i > 0 && ", "}
              <span className="font-mono">{n}</span>
            </span>
          ))}) are in{" "}
          <AppLink href="/system" className={underline}>
            System
          </AppLink>
          .
        </p>
      )}
    </ListPage>
  );
}
