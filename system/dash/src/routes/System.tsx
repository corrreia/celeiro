// /system: what celeiro's own features run on. Its workers (the dashboard,
// the browser worker), what comes inside celeiro, and the data they keep.

import type { ReactNode } from "react";
import { GearSixIcon, WarningIcon } from "@phosphor-icons/react";
import { Badge, Banner, Empty, Table } from "@cloudflare/kumo";
import type { Manifest } from "../../shared/types";
import { useClusterState, useUpdates } from "../api";
import { AppLink, AsideSection, DataTable, Kv, ListPage, Loading, Status, docs, emptyIcon, underline } from "../components/ui";
import { ago, uuidTime } from "../format";
import { ROLES, useSystem } from "../system";
import { hostUrl } from "./Workers";

/** What celeiro runs itself, in each node's workerd, with the celeiro it ships in. */
const BUILT_IN: { name: string; does: string; service: string; href?: string }[] = [
  { name: "SYS API", does: "env.SYS for the workers granted it: workers, nodes, settings.", service: "celeiro-sys" },
  { name: "Analytics Engine", does: "Every dataset, as a Durable Object holding SQLite, and its SQL API.", service: "celeiro-analytics", href: "/analytics-engine" },
  { name: "Browser Run", does: "The browser binding: hands each session to the browser worker.", service: "celeiro-browser", href: "/browser-run" },
  { name: "KV, R2 and D1", does: "workerd's own Workers for them, on the cluster's bucket.", service: "celeiro-kv, celeiro-r2, celeiro-d1" },
  { name: "Queues and Cron", does: "Delivers queue batches and scheduled events, each from one node.", service: "celeiro-queues, celeiro-cron", href: "/queues" },
  { name: "Workflows", does: "workerd's Workflows engine, one per worker that defines Workflows.", service: "celeiro-workflows:<worker>", href: "/workflows" },
  { name: "Rate limiting", does: "The ratelimits binding.", service: "celeiro-ratelimit" },
  { name: "Telemetry", does: "Takes workerd's traces and logs, for the dashboard and OpenTelemetry.", service: "celeiro-telemetry", href: "/settings/observability" },
];

const KINDS: { key: keyof Manifest; label: string; href: string; name: (b: never) => string }[] = [
  { key: "d1_databases", label: "D1 database", href: "/d1", name: (b: { database: string }) => b.database },
  { key: "kv_namespaces", label: "KV namespace", href: "/kv", name: (b: { namespace: string }) => b.namespace },
  { key: "r2_buckets", label: "R2 bucket", href: "/r2", name: (b: { bucket: string }) => b.bucket },
  { key: "queues", label: "Queue", href: "/queues", name: (b: { queue: string }) => b.queue },
  { key: "analytics_engine_datasets", label: "Analytics Engine dataset", href: "/analytics-engine", name: (b: { dataset: string }) => b.dataset },
  { key: "classes", label: "Durable Object class", href: "/durable-objects", name: (b: { class: string }) => b.class },
];

function Section({ title, badge, children }: { title: string; badge?: ReactNode; children: ReactNode }) {
  return (
    <section className="grid gap-3">
      <div className="flex items-center gap-2">
        <h2 className="text-lg font-medium text-kumo-default">{title}</h2>
        {badge}
      </div>
      {children}
    </section>
  );
}

export function System() {
  const state = useClusterState();
  const { roles, browserWorker, ready } = useSystem();
  const updates = useUpdates();
  if (!state.data || !ready)
    return (
      <ListPage title="System">
        <Loading lines={8} />
      </ListPage>
    );
  const now = Date.now();
  const managed = new Map(
    Object.entries(updates.data?.system ?? {})
      .filter(([, t]) => t?.worker)
      .map(([role, t]) => [t!.worker!, { source: role === "dashboard" ? "celeiro" : "Kitesurf", version: t!.version }]),
  );
  const workers = state.data.workers.filter((w) => roles.has(w.name));
  const browser = workers.find((w) => w.name === browserWorker);
  const nodes = state.data.nodes.filter((n) => !n.stale);
  const versions = [...new Set(nodes.map((n) => n.celeiro_version))].sort();
  const data = workers.flatMap((w) =>
    KINDS.flatMap((k) => ((w[k.key] as never[] | undefined) ?? []).map((b) => ({ kind: k.label, href: k.href, name: k.name(b), worker: w.name }))),
  );

  return (
    <ListPage
      title="System"
      docsHref={docs("scope.md")}
      description="What celeiro's own features run on. Its workers are workers like any other; they are kept here, apart from yours, and only workers with admin access to SYS reach them."
      aside={
        <AsideSection title="Details">
          <div>
            <Kv k="celeiro">{versions.join(", ") || "—"}</Kv>
            <Kv k="System workers">{workers.length}</Kv>
            <Kv k="Browser worker">
              <span className="font-mono">{browserWorker}</span>
            </Kv>
          </div>
        </AsideSection>
      }
    >
      <div className="grid gap-10">
        <Section title="Workers" badge={<Badge variant="secondary">{workers.length}</Badge>}>
          <DataTable
            head={
              <>
                <Table.Head>Worker</Table.Head>
                <Table.Head>Role</Table.Head>
                <Table.Head>Hosts</Table.Head>
                <Table.Head>Version</Table.Head>
                <Table.Head className="text-right">Deployed</Table.Head>
              </>
            }
            empty={!workers.length && <Empty icon={emptyIcon(GearSixIcon)} title="No system workers" description="The dashboard and the browser worker show up here once deployed." />}
          >
            {workers.map((w) => {
              const role = ROLES[roles.get(w.name)!] ?? { label: roles.get(w.name)!, does: "" };
              return (
                <Table.Row key={w.name}>
                  <Table.Cell>
                    <AppLink href={`/workers/${encodeURIComponent(w.name)}`} className={`font-mono ${underline}`}>
                      {w.name}
                    </AppLink>
                  </Table.Cell>
                  <Table.Cell>
                    <div className="grid">
                      <span>{role.label}</span>
                      <span className="text-sm text-kumo-subtle">{role.does}</span>
                    </div>
                  </Table.Cell>
                  <Table.Cell>
                    {w.hosts.length ? (
                      <span className="flex flex-wrap gap-x-3">
                        {w.hosts.map((h) => (
                          <a key={h} href={hostUrl(h)} target="_blank" rel="noreferrer" className={`font-mono ${underline}`}>
                            {h}
                          </a>
                        ))}
                      </span>
                    ) : (
                      <span className="text-kumo-subtle">None</span>
                    )}
                  </Table.Cell>
                  <Table.Cell className="whitespace-nowrap">
                    {managed.get(w.name) ? (
                      <div className="grid">
                        <span>
                          {managed.get(w.name)!.source} <span className="font-mono">{managed.get(w.name)!.version}</span>
                        </span>
                        <span className="text-sm text-kumo-subtle">Kept up to date</span>
                      </div>
                    ) : (
                      <span className="text-kumo-subtle">Deployed by hand</span>
                    )}
                  </Table.Cell>
                  <Table.Cell className="text-right whitespace-nowrap text-kumo-subtle">{ago(uuidTime(w.version), now)}</Table.Cell>
                </Table.Row>
              );
            })}
            {!browser && workers.length > 0 && (
              <Table.Row>
                <Table.Cell className="font-mono text-kumo-subtle">{browserWorker}</Table.Cell>
                <Table.Cell>
                  <div className="grid">
                    <span>{ROLES.browser.label}</span>
                    <span className="text-sm text-kumo-subtle">{ROLES.browser.does}</span>
                  </div>
                </Table.Cell>
                <Table.Cell colSpan={3} className="text-right">
                  <Status tone="bad">Not deployed: browser bindings answer 503</Status>
                </Table.Cell>
              </Table.Row>
            )}
          </DataTable>
          {browser && (
            <Banner
              variant="alert"
              icon={<WarningIcon />}
              title="Open trusted sites only"
              description={
                <>
                  Kitesurf is experimental. It runs page JavaScript in workerd, beside every other worker, and workerd is not a hardened sandbox: keep it on the latest release.{" "}
                  <a href="https://github.com/cloudflare/kitesurf#readme" target="_blank" rel="noreferrer" className="underline">
                    Kitesurf&apos;s notes
                  </a>
                </>
              }
            />
          )}
        </Section>

        <Section title="Built into celeiro" badge={<Badge variant="secondary">{versions.length === 1 ? `celeiro ${versions[0]}` : "celeiro"}</Badge>}>
          <DataTable
            head={
              <>
                <Table.Head>Feature</Table.Head>
                <Table.Head>What it does</Table.Head>
                <Table.Head>Runs as</Table.Head>
              </>
            }
          >
            {BUILT_IN.map((b) => (
              <Table.Row key={b.name}>
                <Table.Cell className="whitespace-nowrap">
                  {b.href ? (
                    <AppLink href={b.href} className={underline}>
                      {b.name}
                    </AppLink>
                  ) : (
                    b.name
                  )}
                </Table.Cell>
                <Table.Cell className="text-kumo-subtle">{b.does}</Table.Cell>
                <Table.Cell className="font-mono text-sm">{b.service}</Table.Cell>
              </Table.Row>
            ))}
          </DataTable>
          <p className="text-sm text-kumo-subtle">These come inside the celeiro binary and change with it: updating celeiro updates them, on every node.</p>
        </Section>

        <Section title="Data" badge={<Badge variant="secondary">{data.length}</Badge>}>
          <DataTable
            head={
              <>
                <Table.Head>Kind</Table.Head>
                <Table.Head>Name</Table.Head>
                <Table.Head>Used by</Table.Head>
              </>
            }
            empty={!data.length && <Empty icon={emptyIcon(GearSixIcon)} title="No data" description="The system workers keep nothing of their own." />}
          >
            {data.map((d) => (
              <Table.Row key={d.kind + d.name + d.worker}>
                <Table.Cell>
                  <AppLink href={d.href} className={underline}>
                    {d.kind}
                  </AppLink>
                </Table.Cell>
                <Table.Cell className="font-mono">{d.name}</Table.Cell>
                <Table.Cell className="font-mono">{d.worker}</Table.Cell>
              </Table.Row>
            ))}
          </DataTable>
          <p className="text-sm text-kumo-subtle">No worker without admin access to SYS may bind these: deploys refuse it.</p>
        </Section>
      </div>
    </ListPage>
  );
}
