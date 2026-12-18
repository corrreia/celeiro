// Nodes, as a Cloudflare list page: toolbar, table, aside.

import { useState } from "react";
import { HardDrivesIcon } from "@phosphor-icons/react";
import { Button, Empty, Switch, Table } from "@cloudflare/kumo";
import type { NodeReport, Range } from "../../shared/types";
import { useClusterState, useForgetNode, useTop } from "../api";
import { AsideSection, Confirm, DataTable, Kv, ListPage, Loading, RangeMenu, SearchToolbar, Status, cn, docs, useToast } from "../components/ui";
import { ago, bytes, compact, duration, latency } from "../format";

export function healthTone(n: NodeReport) {
  if (n.stale) return "neutral" as const;
  return ({ ready: "ok", empty: "ok", starting: "info", draining: "warn", unavailable: "bad" } as const)[n.health] ?? "neutral";
}

const R = "text-right tabular-nums";

export function Nodes() {
  const [range, setRange] = useState<Range>("1h");
  const [q, setQ] = useState("");
  const state = useClusterState();
  const top = useTop(range, "node");
  const forget = useForgetNode();
  const toast = useToast();
  const [confirm, setConfirm] = useState<string | null>(null);
  const [showGone, setShowGone] = useState(false);

  const all = [...(state.data?.nodes ?? [])].sort((a, b) => Number(a.stale) - Number(b.stale) || a.node.localeCompare(b.node));
  const live = all.filter((n) => !n.stale);
  const gone = all.filter((n) => n.stale);
  const needle = q.trim().toLowerCase();
  const nodes = (showGone ? all : live).filter((n) => !needle || n.node.includes(needle) || n.celeiro_version.includes(needle));
  const now = state.data?.now ?? Date.now();
  const memory = live.reduce((s, n) => s + n.process.celeiro_rss_bytes + n.process.workerd_rss_bytes, 0);

  return (
    <ListPage
      title="Nodes"
      docsHref={docs("cluster.md")}
      description="Every node runs the router and workerd and serves any Worker. Each writes a heartbeat to the bucket every 10 seconds."
      actions={<RangeMenu value={range} onChange={setRange} />}
      toolbar={<SearchToolbar value={q} onChange={setQ} placeholder="Search nodes" onRefresh={() => (state.refetch(), top.refetch())} refreshing={state.isFetching} />}
      aside={
        <>
          <AsideSection title="Cluster">
            <div>
              <Kv k="Nodes ready">{live.filter((n) => n.health === "ready").length}</Kv>
              <Kv k="Nodes gone">{gone.length}</Kv>
              <Kv k="Memory in use">{bytes(memory)}</Kv>
              <Kv k="workerd restarts">{live.reduce((s, n) => s + n.workerd_restarts, 0)}</Kv>
            </div>
          </AsideSection>
          <AsideSection title="Nodes that stopped">
            <p className="text-base text-kumo-subtle">A node whose heartbeat stops is replaced or removed. Forget it once it isn't coming back; a running node writes a new heartbeat within 10 seconds.</p>
            <Switch label={`Show ${gone.length} gone`} checked={showGone} onCheckedChange={setShowGone} />
          </AsideSection>
        </>
      }
    >
      {state.isLoading ? (
        <Loading lines={6} />
      ) : !nodes.length ? (
        <Empty icon={<HardDrivesIcon size={40} className="text-kumo-inactive" />} title={needle ? "No node matches" : "No heartbeats"} description={needle ? `Nothing matches “${q}”.` : "No node has written a heartbeat to the bucket."} />
      ) : (
        <DataTable
          head={
            <>
              <Table.Head>Node</Table.Head>
              <Table.Head>Health</Table.Head>
              <Table.Head>Version</Table.Head>
              <Table.Head>workerd</Table.Head>
              <Table.Head className="text-right">Uptime</Table.Head>
              <Table.Head className="text-right">Workers</Table.Head>
              <Table.Head className="text-right">Requests</Table.Head>
              <Table.Head className="text-right">p95</Table.Head>
              <Table.Head className="text-right">CPU</Table.Head>
              <Table.Head className="text-right">Memory</Table.Head>
              <Table.Head className="text-right">Heartbeat</Table.Head>
              <Table.Head className="w-12" />
            </>
          }
        >
          {nodes.map((n) => {
            const t = top.data?.[n.node];
            const up = (now - n.started_ms) / 1000;
            const cores = (n.process.celeiro_cpu_s + n.process.workerd_cpu_s) / up;
            return (
              <Table.Row key={n.node}>
                <Table.Cell className="font-mono">{n.node}</Table.Cell>
                <Table.Cell>
                  <Status tone={healthTone(n)}>{n.stale ? "gone" : n.health}</Status>
                </Table.Cell>
                <Table.Cell className="font-mono">{n.celeiro_version}</Table.Cell>
                <Table.Cell className="font-mono">{n.workerd_version || "—"}</Table.Cell>
                <Table.Cell className={R}>{n.stale ? "—" : duration(now - n.started_ms)}</Table.Cell>
                <Table.Cell className={R}>{n.workers_loaded}</Table.Cell>
                <Table.Cell className={R}>{t ? compact(t.requests) : "0"}</Table.Cell>
                <Table.Cell className={R}>{latency(t?.p95)}</Table.Cell>
                <Table.Cell className={R} title="Average cores used by celeiro and workerd since the node started">
                  {n.stale || up <= 0 ? "—" : cores.toFixed(2)}
                </Table.Cell>
                <Table.Cell className={R}>{n.stale ? "—" : bytes(n.process.celeiro_rss_bytes + n.process.workerd_rss_bytes)}</Table.Cell>
                <Table.Cell className={cn(R, n.stale ? "text-kumo-danger" : "text-kumo-subtle")}>{ago(now - n.age_ms, now)}</Table.Cell>
                <Table.Cell className="text-right">
                  {n.stale && (
                    <Button size="sm" variant="ghost" onClick={() => setConfirm(n.node)}>
                      Forget
                    </Button>
                  )}
                </Table.Cell>
              </Table.Row>
            );
          })}
        </DataTable>
      )}
      <Confirm
        open={!!confirm}
        onClose={() => setConfirm(null)}
        title={`Forget ${confirm ?? "node"}`}
        action="Forget"
        busy={forget.isPending}
        onConfirm={() =>
          forget.mutate(confirm!, {
            onSuccess: () => toast(`Forgot ${confirm}`),
            onError: (e) => toast(e.message, true),
            onSettled: () => setConfirm(null),
          })
        }
      >
        Deletes the node's heartbeat from the bucket. If it is still running, it writes a new one within 10 seconds.
      </Confirm>
    </ListPage>
  );
}
