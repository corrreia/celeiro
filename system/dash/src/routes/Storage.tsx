// Storage pages, from SYS's bucket inventory and the workers' bindings, laid
// out as Cloudflare's D1 and KV pages: toolbar, table, pagination, aside.

import { useMemo, useState } from "react";
import type { Icon } from "@phosphor-icons/react";
import { ArchiveIcon, CubeIcon, DatabaseIcon, FlowArrowIcon, KeyIcon, ListNumbersIcon } from "@phosphor-icons/react";
import { Empty, LayerCard, Pagination, Table } from "@cloudflare/kumo";
import type { Inventory, Manifest, Named } from "../../shared/types";
import { useClusterState, useInventory } from "../api";
import { colors, useDark } from "../components/charts";
import { AppLink, AsideSection, DataTable, Kv, ListPage, Loading, SearchToolbar, docs } from "../components/ui";
import { ago, bytes, compact } from "../format";
import { useSystem } from "../system";

type Kind = "classes" | "kv" | "d1" | "r2" | "queues" | "workflows";

const KINDS: Record<Kind, { title: string; description: string; icon: Icon; unit: string; usedBy: (m: Manifest) => string[]; dos: boolean; owned: boolean }> = {
  classes: {
    title: "Durable Objects",
    description: "Classes and their objects. Each object's SQLite storage lives on the node that leads it and is replicated to the bucket.",
    icon: CubeIcon,
    unit: "class",
    usedBy: () => [],
    dos: true,
    owned: true,
  },
  kv: {
    title: "Workers KV",
    description: "Namespaces: an index in one Durable Object, large values as blobs in the bucket.",
    icon: KeyIcon,
    unit: "namespace",
    usedBy: (m) => (m.kv_namespaces ?? []).map((b) => b.namespace),
    dos: false,
    owned: false,
  },
  d1: {
    title: "D1 SQL Database",
    description: "Serverless SQLite databases: each is one Durable Object.",
    icon: DatabaseIcon,
    unit: "database",
    usedBy: (m) => (m.d1_databases ?? []).map((b) => b.database),
    dos: false,
    owned: false,
  },
  r2: {
    title: "R2 Object Storage",
    description: "Buckets: each R2 object is one object in the cluster's bucket.",
    icon: ArchiveIcon,
    unit: "bucket",
    usedBy: (m) => (m.r2_buckets ?? []).map((b) => b.bucket),
    dos: false,
    owned: false,
  },
  queues: {
    title: "Queues",
    description: "Queues, spread over several Durable Objects (shards).",
    icon: ListNumbersIcon,
    unit: "queue",
    usedBy: (m) => [...(m.queues ?? []).map((b) => b.queue), ...(m.queue_consumers ?? []).map((c) => c.queue)],
    dos: true,
    owned: false,
  },
  workflows: {
    title: "Workflows",
    description: "Workflows: one Durable Object per running instance.",
    icon: FlowArrowIcon,
    unit: "workflow",
    usedBy: () => [],
    dos: true,
    owned: true,
  },
};

const PER_PAGE = 25;

function Scanned({ inv }: { inv: Inventory }) {
  return (
    <AsideSection title="Inventory">
      <p className="text-base text-kumo-subtle">
        From a listing of the bucket {ago(inv.scanned_ms)}, which took {(inv.took_ms / 1000).toFixed(1)} s. The cluster lists it again every few minutes.
      </p>
    </AsideSection>
  );
}

const plural = (unit: string) => (unit.endsWith("s") ? `${unit}es` : `${unit}s`);

export function StoragePage({ kind }: { kind: Kind }) {
  const k = KINDS[kind];
  const inv = useInventory();
  const state = useClusterState();
  const [q, setQ] = useState("");
  const [page, setPage] = useState(1);
  const { roles } = useSystem();

  // Which workers bind each name, and named resources no inventory row has yet (empty ones).
  // What only the cluster's own workers keep is theirs, and listed with them (System).
  const rows = useMemo(() => {
    const own = (r: Named & { users: string[] }) => (k.owned ? !!r.worker && roles.has(r.worker) : r.users.length > 0 && r.users.every((u) => roles.has(u)));
    const users = new Map<string, Set<string>>();
    for (const m of state.data?.workers ?? []) for (const n of k.usedBy(m)) (users.get(n) ?? users.set(n, new Set()).get(n)!).add(m.name);
    const list: (Named & { users: string[] })[] = (inv.data?.[kind] ?? []).map((r) => ({ ...r, users: [...(users.get(r.name) ?? [])] }));
    for (const [name, u] of users) if (!list.some((r) => r.name === name)) list.push({ name, objects: 0, bytes: 0, durable_objects: 0, users: [...u] });
    const needle = q.trim().toLowerCase();
    return list.filter((r) => !own(r)).filter((r) => !needle || r.name.toLowerCase().includes(needle) || r.worker?.includes(needle) || r.users.some((u) => u.includes(needle))).sort((a, b) => a.name.localeCompare(b.name));
  }, [inv.data, state.data, kind, k, q, roles]);

  const totals = rows.reduce((s, r) => ({ bytes: s.bytes + r.bytes, objects: s.objects + r.objects, dos: s.dos + r.durable_objects }), { bytes: 0, objects: 0, dos: 0 });
  const shown = rows.slice((page - 1) * PER_PAGE, page * PER_PAGE);
  const I = k.icon;
  const units = plural(k.unit);

  return (
    <ListPage
      title={k.title}
      docsHref={docs("bindings.md")}
      description={k.description}
      toolbar={
        <SearchToolbar
          value={q}
          onChange={(v) => {
            setQ(v);
            setPage(1);
          }}
          placeholder={`Search ${units}`}
          onRefresh={() => (inv.refetch(), state.refetch())}
          refreshing={inv.isFetching}
        />
      }
      aside={
        <>
          <AsideSection title="Usage">
            <div>
              <Kv k={units[0].toUpperCase() + units.slice(1)}>{inv.data ? rows.length : "—"}</Kv>
              <Kv k="Stored in the bucket">{inv.data ? bytes(totals.bytes) : "—"}</Kv>
              <Kv k="Bucket objects">{inv.data ? compact(totals.objects) : "—"}</Kv>
              {k.dos && <Kv k="Durable Objects">{inv.data ? compact(totals.dos) : "—"}</Kv>}
            </div>
          </AsideSection>
          {inv.data && <Scanned inv={inv.data} />}
        </>
      }
    >
      {inv.isLoading ? (
        <Loading lines={6} />
      ) : inv.isError ? (
        <Empty title="Couldn't read the inventory" description={inv.error.message} />
      ) : !rows.length ? (
        <Empty
          icon={<I size={40} className="text-kumo-inactive" />}
          title={q ? `No ${k.unit} matches` : `No ${units} yet`}
          description={q ? `Nothing matches “${q}”.` : `A ${k.unit} appears here once a worker binds it or stores something in it.`}
        />
      ) : (
        <>
          <DataTable
            head={
              <>
                <Table.Head>Name</Table.Head>
                <Table.Head>{k.owned ? "Worker" : "Bound by"}</Table.Head>
                {k.dos && <Table.Head className="text-right">Durable Objects</Table.Head>}
                <Table.Head className="text-right">Bucket objects</Table.Head>
                <Table.Head className="text-right">Size</Table.Head>
              </>
            }
          >
            {shown.map((r) => {
              const ws = k.owned ? (r.worker ? [r.worker] : []) : r.users;
              return (
                <Table.Row key={r.name}>
                  <Table.Cell className="font-medium">{r.name}</Table.Cell>
                  <Table.Cell>
                    {ws.length ? (
                      <span className="flex flex-wrap gap-x-3">
                        {ws.map((w) => (
                          <AppLink key={w} href={`/workers/${encodeURIComponent(w)}`} className="underline decoration-kumo-line underline-offset-2 hover:decoration-current">
                            {w}
                          </AppLink>
                        ))}
                      </span>
                    ) : (
                      <span className="text-kumo-subtle">{k.owned ? "—" : "No worker binds it"}</span>
                    )}
                  </Table.Cell>
                  {k.dos && <Table.Cell className="text-right tabular-nums">{r.durable_objects.toLocaleString()}</Table.Cell>}
                  <Table.Cell className="text-right tabular-nums">{r.objects.toLocaleString()}</Table.Cell>
                  <Table.Cell className="text-right tabular-nums">{bytes(r.bytes)}</Table.Cell>
                </Table.Row>
              );
            })}
          </DataTable>
          <Pagination className="mt-4" page={page} setPage={setPage} perPage={PER_PAGE} totalCount={rows.length} />
        </>
      )}
    </ListPage>
  );
}

const AREAS: Record<string, string> = {
  workers: "Worker code, modules and assets of every version",
  durable_objects: "Durable Object snapshots and logs (D1, KV, queues, workflows, your classes)",
  r2: "R2 objects",
  kv_blobs: "Large KV values",
  cluster: "workerd's leases, alarms and deployments",
  celeiro: "Heartbeats, host claims, keys",
  other: "Anything else under the prefix",
};

// Colour follows the area, never its rank. The two small areas share a grey.
const AREA_COLOR = (dark: boolean): Record<string, string> => {
  const c = colors(dark);
  const grey = dark ? "#5c5c5c" : "#a3a3a3";
  return { workers: c.volume, durable_objects: c.blue, r2: c.aqua, kv_blobs: c.violet, cluster: c.red, celeiro: grey, other: grey };
};

export function BucketUsage() {
  const inv = useInventory();
  const dark = useDark();
  const d = inv.data;
  const total = d ? Object.values(d.areas).reduce((s, a) => s + a.bytes, 0) : 0;
  const objects = d ? Object.values(d.areas).reduce((s, a) => s + a.objects, 0) : 0;
  const areas = d ? Object.entries(d.areas).sort((a, b) => b[1].bytes - a[1].bytes) : [];
  const color = AREA_COLOR(dark);
  const share = (n: number) => (total ? `${((n / total) * 100).toFixed(1)}%` : "—");
  return (
    <ListPage title="Bucket usage" docsHref={docs("cluster.md")} description="Everything the cluster keeps is in one bucket. This is what takes the space.">
      {!d ? (
        <Loading lines={6} />
      ) : (
        <div className="grid gap-4">
          <LayerCard>
            <LayerCard.Primary className="grid gap-3">
              <div className="flex flex-wrap items-baseline gap-x-6 gap-y-1">
                <span className="text-2xl font-semibold tabular-nums">{bytes(total)}</span>
                <span className="text-base text-kumo-subtle">
                  {objects.toLocaleString()} objects · {bytes(d.orphaned.bytes)} orphaned
                </span>
              </div>
              <div className="flex h-3 gap-0.5 overflow-hidden rounded-sm bg-kumo-tint">
                {areas
                  .filter(([, a]) => a.bytes)
                  .map(([k, a]) => (
                    <div key={k} title={`${k}: ${bytes(a.bytes)} (${share(a.bytes)})`} className="min-w-0.5" style={{ width: `${(a.bytes / total) * 100}%`, background: color[k] ?? color.other }} />
                  ))}
              </div>
            </LayerCard.Primary>
          </LayerCard>
          <DataTable
            head={
              <>
                <Table.Head>Area</Table.Head>
                <Table.Head>What it holds</Table.Head>
                <Table.Head className="text-right">Objects</Table.Head>
                <Table.Head className="text-right">Size</Table.Head>
                <Table.Head className="text-right">Share</Table.Head>
              </>
            }
          >
            {areas.map(([k, a]) => (
              <Table.Row key={k}>
                <Table.Cell>
                  <span className="inline-flex items-center gap-2 font-mono">
                    <span className="size-2.5 rounded-full" style={{ background: a.bytes ? (color[k] ?? color.other) : "var(--color-kumo-line)" }} />
                    {k}
                  </span>
                </Table.Cell>
                <Table.Cell className="text-kumo-subtle">{AREAS[k] ?? ""}</Table.Cell>
                <Table.Cell className="text-right tabular-nums">{a.objects.toLocaleString()}</Table.Cell>
                <Table.Cell className="text-right tabular-nums">{bytes(a.bytes)}</Table.Cell>
                <Table.Cell className="text-right text-kumo-subtle tabular-nums">{share(a.bytes)}</Table.Cell>
              </Table.Row>
            ))}
          </DataTable>
          <div className="grid gap-1 text-base text-kumo-subtle">
            <p>Orphaned storage belongs to Durable Object namespaces no deployed binding explains, such as deleted workers or renamed classes.</p>
            <p>
              From a listing of the bucket {ago(d.scanned_ms)}, which took {(d.took_ms / 1000).toFixed(1)} s. The cluster lists it again every few minutes.
            </p>
          </div>
        </div>
      )}
    </ListPage>
  );
}
