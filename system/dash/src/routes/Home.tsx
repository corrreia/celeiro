// Cluster home, after the Cloudflare account home: search, three columns of
// what's here, then analytics.

import { useMemo, useState } from "react";
import type { ReactNode } from "react";
import { Link } from "@tanstack/react-router";
import { CaretRightIcon, ChartLineIcon, CodeIcon, CubeIcon, DatabaseIcon, HardDrivesIcon, KeyIcon, ArchiveIcon, HardDriveIcon, MagnifyingGlassIcon } from "@phosphor-icons/react";
import { Badge, Empty, InputGroup, LayerCard, RefreshButton, Table } from "@cloudflare/kumo";
import type { Range } from "../../shared/types";
import { useClusterState, useInventory, useSeries, useTop } from "../api";
import { useSystem } from "../system";
import { Legend, RequestsChart, StatusChart, statusSeries, useDark, colors } from "../components/charts";
import { Centered } from "../components/Layout";
import { ChartCard, Metric } from "../components/metrics";
import { Change, Loading, RangeMenu, Section, Status, useOpenSearch } from "../components/ui";
import { ago, bytes, compact, latency, percent, plural, uuidTime } from "../format";
import { healthTone } from "./Nodes";

function Column({ title, count, to, children }: { title: string; count?: number; to: string; children: ReactNode }) {
  return (
    <div className="min-w-0">
      <Link to={to} className="flex h-8 items-center gap-2 text-sm text-kumo-subtle hover:text-kumo-default">
        {title}
        {count != null && <Badge variant="secondary">{count}</Badge>}
        <CaretRightIcon className="size-3.5" />
      </Link>
      <ul>{children}</ul>
    </div>
  );
}

function Row({ to, icon, label, right }: { to: string; icon: ReactNode; label: string; right?: ReactNode }) {
  return (
    <li>
      <Link to={to} className="group flex h-[46px] items-center gap-2.5 border-b border-kumo-line text-base">
        <span className="text-kumo-subtle">{icon}</span>
        <span className="truncate font-medium group-hover:underline">{label}</span>
        <span className="ml-auto shrink-0 text-sm text-kumo-subtle">{right}</span>
        <CaretRightIcon className="size-3.5 shrink-0 text-kumo-subtle" />
      </Link>
    </li>
  );
}

export function Home() {
  const [range, setRange] = useState<Range>("24h");
  const dark = useDark();
  const openSearch = useOpenSearch();
  const state = useClusterState();
  const inv = useInventory();
  const { roles } = useSystem();
  const series = useSeries(range);
  const top = useTop(range);

  const recent = useMemo(() => [...(state.data?.workers ?? [])].sort((a, b) => (uuidTime(b.version) ?? 0) - (uuidTime(a.version) ?? 0)).slice(0, 5), [state.data]);
  const nodes = useMemo(() => (state.data?.nodes ?? []).filter((n) => !n.stale).sort((a, b) => a.node.localeCompare(b.node)), [state.data]);
  const busiest = useMemo(() => Object.entries(top.data ?? {}).sort((a, b) => b[1].requests - a[1].requests).slice(0, 8), [top.data]);
  const used = inv.data ? Object.values(inv.data.areas).reduce((s, a) => s + a.bytes, 0) : null;
  const objects = inv.data ? inv.data.classes.filter((c) => !c.worker || !roles.has(c.worker)).reduce((s, c) => s + c.durable_objects, 0) : 0;
  const d = series.data;
  const t = d?.totals;
  const props = { points: d?.points ?? [], range, step: d?.step_ms ?? 0, loading: !d, height: 200 };
  const ready = nodes.filter((n) => n.health === "ready").length;

  return (
    <Centered>
      <div className="flex flex-col items-center gap-8">
        <h1 className="text-center text-[28px] font-semibold">What's running on the cluster?</h1>
        <InputGroup size="lg" className="w-full">
          <InputGroup.Addon>
            <MagnifyingGlassIcon />
          </InputGroup.Addon>
          <InputGroup.Input readOnly placeholder="Search workers and pages" onClick={openSearch} onFocus={(e) => e.currentTarget.blur()} className="cursor-pointer" />
          <InputGroup.Addon align="end">
            <kbd className="font-sans text-sm text-kumo-subtle">Ctrl K</kbd>
          </InputGroup.Addon>
        </InputGroup>

        <div className="grid w-full grid-cols-1 gap-6 md:grid-cols-3">
          <Column title="Workers" count={state.data?.workers.length} to="/workers">
            {state.isLoading && <Loading lines={5} />}
            {recent.map((w) => (
              <Row key={w.name} to={`/workers/${encodeURIComponent(w.name)}`} icon={<CodeIcon />} label={w.name} right={ago(uuidTime(w.version))} />
            ))}
            {state.data && !recent.length && <li className="py-3 text-sm text-kumo-subtle">No workers deployed yet.</li>}
          </Column>
          <Column title="Nodes" count={nodes.length} to="/nodes">
            {nodes.slice(0, 5).map((n) => (
              <Row key={n.node} to="/nodes" icon={<HardDrivesIcon />} label={n.node} right={<Status tone={healthTone(n)}>{n.health}</Status>} />
            ))}
            {state.data && !nodes.length && <li className="py-3 text-sm text-kumo-subtle">No node has sent a heartbeat recently.</li>}
          </Column>
          <Column title="Storage" to="/storage">
            {inv.isLoading && <Loading lines={5} />}
            {inv.data && (
              <>
                <Row to="/durable-objects" icon={<CubeIcon />} label="Durable Objects" right={plural(objects, "object")} />
                <Row to="/d1" icon={<DatabaseIcon />} label="D1 databases" right={inv.data.d1.length} />
                <Row to="/kv" icon={<KeyIcon />} label="KV namespaces" right={inv.data.kv.length} />
                <Row to="/r2" icon={<ArchiveIcon />} label="R2 buckets" right={inv.data.r2.length} />
                <Row to="/storage" icon={<HardDriveIcon />} label="Bucket total" right={used != null ? bytes(used) : "—"} />
              </>
            )}
          </Column>
        </div>

        <div className="w-full">
          <div className="mb-3 flex items-center gap-2">
            <h2 className="text-lg font-semibold">Analytics</h2>
            <div className="ml-auto flex items-center gap-2">
              <RangeMenu value={range} onChange={setRange} />
              <RefreshButton aria-label="Refresh" loading={series.isFetching} onClick={() => series.refetch()} />
            </div>
          </div>
          <div className="grid grid-cols-1 gap-2 lg:grid-cols-2">
            <ChartCard title="Total requests" value={t ? compact(t.requests) : "—"} change={t && <Change now={t.requests} before={d?.previous?.requests} />}>
              <RequestsChart {...props} />
            </ChartCard>
            <ChartCard title="Responses by status" value={t ? percent(t.requests - t.s5, t.requests) : "—"} legend={<Legend items={statusSeries(dark).map((s) => ({ label: s.label, color: s.color }))} />}>
              <StatusChart {...props} />
            </ChartCard>
          </div>
          <div className="mt-2 grid grid-cols-2 gap-2 lg:grid-cols-4">
            <LayerCard className="p-0">
              <Metric title="5xx responses" loading={!d} value={t ? compact(t.s5) : "—"} change={t && <Change now={t.s5} before={d?.previous?.s5} good="down" />} spark={d?.points.map((x) => x.s5)} sparkColor={colors(dark).red} />
            </LayerCard>
            <LayerCard className="p-0">
              <Metric title="Latency p95" loading={!d} value={latency(t?.p95)} spark={d?.points.map((x) => (x.p95 === Infinity ? 10000 : (x.p95 ?? 0)))} sparkColor={colors(dark).yellow} />
            </LayerCard>
            <LayerCard className="p-0">
              <Metric title="Workers deployed" loading={state.isLoading} value={state.data?.workers.length ?? "—"} />
            </LayerCard>
            <LayerCard className="p-0">
              <Metric title="Nodes ready" loading={state.isLoading} value={state.data ? `${ready} / ${nodes.length}` : "—"} />
            </LayerCard>
          </div>

          <div className="mt-6">
            <Section title="Busiest workers" badge={<Badge variant="secondary">{compact(busiest.length)}</Badge>} flush>
              {busiest.length ? (
                <Table>
                  <Table.Header>
                    <Table.Row>
                      <Table.Head>Worker</Table.Head>
                      <Table.Head className="text-right">Requests</Table.Head>
                      <Table.Head className="text-right">5xx</Table.Head>
                      <Table.Head className="text-right">Latency p95</Table.Head>
                    </Table.Row>
                  </Table.Header>
                  <Table.Body>
                  {busiest.map(([name, w]) => (
                    <Table.Row key={name}>
                      <Table.Cell>
                        <Link to="/workers/$name" params={{ name }} className="font-medium underline decoration-kumo-line underline-offset-2 hover:decoration-current">
                          {name}
                        </Link>
                      </Table.Cell>
                      <Table.Cell className="text-right tabular-nums">{w.requests.toLocaleString()}</Table.Cell>
                      <Table.Cell className={w.s5 ? "text-right text-kumo-danger" : "text-right text-kumo-subtle"}>{percent(w.s5, w.requests)}</Table.Cell>
                      <Table.Cell className="text-right">{latency(w.p95)}</Table.Cell>
                    </Table.Row>
                  ))}
                  </Table.Body>
                </Table>
              ) : (
                <Empty
                  icon={<ChartLineIcon size={40} className="text-kumo-inactive" />}
                  title="No requests in this range"
                  description="The dashboard samples the nodes' counters once a minute, so a newly deployed dashboard shows traffic from its first minutes on."
                />
              )}
            </Section>
          </div>
        </div>
      </div>
    </Centered>
  );
}
