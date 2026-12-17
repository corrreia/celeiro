// Analytics Engine (SYS `analytics`), after Cloudflare's: the datasets the
// cluster keeps, and SQL over one. celeiro answers in SQLite's dialect.

import { useEffect, useMemo, useState } from "react";
import { useParams } from "@tanstack/react-router";
import { ChartBarIcon, PlayIcon, WarningIcon, TableIcon } from "@phosphor-icons/react";
import { Badge, Banner, Button, Empty, InputArea, LayerCard, Table } from "@cloudflare/kumo";
import { useAnalyticsQuery, useBoundBy, useDatasets } from "../api";
import { AppLink, AsideSection, DataTable, EmptyRow, emptyIcon, Kv, ListPage, Loading, SearchToolbar, Snippet, WorkerLinks, docs, underline } from "../components/ui";
import { compact } from "../format";

const enc = encodeURIComponent;
const useWriters = () => useBoundBy((m) => (m.analytics_engine_datasets ?? []).map((b) => ({ binding: b.binding, name: b.dataset })));

const BINDING = `"analytics_engine_datasets": [
  { "binding": "AE", "dataset": "my_dataset" }
]`;
const WRITE = `env.AE.writeDataPoint({
  blobs: [request.url, country],
  doubles: [latencyMs],
  indexes: [customerId],
});`;

export function AnalyticsEngine() {
  const datasets = useDatasets();
  const writers = useWriters();
  const [q, setQ] = useState("");
  // Datasets with points, and the ones bound but not written to yet.
  const rows = useMemo(() => {
    const list = [...(datasets.data ?? [])];
    for (const name of writers.keys()) if (!list.some((d) => d.name === name)) list.push({ name, count: 0, first: null, last: null });
    const needle = q.trim().toLowerCase();
    return list.filter((d) => !needle || d.name.toLowerCase().includes(needle) || (writers.get(d.name) ?? []).some((w) => w.worker.includes(needle))).sort((a, b) => a.name.localeCompare(b.name));
  }, [datasets.data, writers, q]);
  const total = (datasets.data ?? []).reduce((s, d) => s + d.count, 0);

  return (
    <ListPage
      title="Analytics Engine"
      docsHref={docs("bindings.md")}
      description="Quickly get visibility into analytics important to your Workers."
      toolbar={<SearchToolbar value={q} onChange={setQ} placeholder="Search datasets" onRefresh={() => datasets.refetch()} refreshing={datasets.isFetching} />}
      aside={
        <>
          <AsideSection title="Usage">
            <div>
              <Kv k="Datasets">{datasets.data ? rows.length : "—"}</Kv>
              <Kv k="Total count">{datasets.data ? compact(total) : "—"}</Kv>
            </div>
          </AsideSection>
          <AsideSection title="Retention">
            <p className="text-base text-kumo-subtle">Data points are kept for three months, as on Cloudflare, in a Durable Object per dataset.</p>
          </AsideSection>
        </>
      }
    >
      {datasets.isLoading ? (
        <Loading lines={6} />
      ) : datasets.isError ? (
        <LayerCard>
          <LayerCard.Primary>
            <Empty title="Couldn't list the datasets" description={datasets.error.message} />
          </LayerCard.Primary>
        </LayerCard>
      ) : !rows.length ? (
        <LayerCard>
          <LayerCard.Primary>
            {q ? (
              <Empty icon={<ChartBarIcon size={40} className="text-kumo-inactive" />} title="No dataset matches" description={`Nothing matches “${q}”.`} />
            ) : (
              <Empty
                icon={<ChartBarIcon size={40} className="text-kumo-inactive" />}
                title="No datasets yet"
                description="A dataset appears once a worker binds it in wrangler.jsonc and writes data points to it."
                contents={
                  <div className="grid w-full max-w-xl gap-3">
                    <Snippet code={BINDING} />
                    <Snippet code={WRITE} />
                  </div>
                }
              />
            )}
          </LayerCard.Primary>
        </LayerCard>
      ) : (
        <DataTable
          head={
            <>
              <Table.Head>Name</Table.Head>
              <Table.Head>Written by</Table.Head>
              <Table.Head className="text-right">Count</Table.Head>
              <Table.Head className="text-right">First write</Table.Head>
              <Table.Head className="text-right">Last write</Table.Head>
            </>
          }
        >
          {rows.map((d) => (
            <Table.Row key={d.name}>
              <Table.Cell className="font-medium">
                <AppLink href={`/analytics-engine/${enc(d.name)}`} className={underline}>
                  {d.name}
                </AppLink>
              </Table.Cell>
              <Table.Cell>
                <WorkerLinks names={[...new Set((writers.get(d.name) ?? []).map((w) => w.worker))]} none="No worker binds it" />
              </Table.Cell>
              <Table.Cell className="text-right tabular-nums">{d.count.toLocaleString()}</Table.Cell>
              <Table.Cell className="text-right whitespace-nowrap text-kumo-subtle tabular-nums">{d.first ?? "—"}</Table.Cell>
              <Table.Cell className="text-right whitespace-nowrap text-kumo-subtle tabular-nums">{d.last ?? "—"}</Table.Cell>
            </Table.Row>
          ))}
        </DataTable>
      )}
    </ListPage>
  );
}

/* ---------- SQL over one dataset ---------- */

const cell = (v: unknown) => (v === null || v === undefined ? "NULL" : typeof v === "object" ? JSON.stringify(v) : String(v));

export function AnalyticsDataset() {
  const name = useParams({ strict: false }).name as string;
  const run = useAnalyticsQuery();
  const writers = useWriters().get(name) ?? [];
  const [sql, setSql] = useState("");
  const go = () => sql.trim() && run.mutate(sql);
  const { mutate } = run;
  // Opening a dataset runs the default query once.
  useEffect(() => {
    const first = `SELECT timestamp, index1, blob1, double1 FROM ${name} ORDER BY timestamp DESC LIMIT 100`;
    setSql(first);
    mutate(first);
  }, [name, mutate]);
  const r = run.data;

  return (
    <ListPage
      title={name}
      docsHref={docs("bindings.md")}
      description={
        <>
          Cloudflare's Analytics Engine SQL: one SELECT … FROM {name}, or SHOW TABLES. Columns: dataset, timestamp, _sample_interval, index1, blob1–blob20, double1–double20.
        </>
      }
    >
      <div className="grid gap-4">
        <div className="flex flex-wrap items-center gap-2 text-base text-kumo-subtle">
          Written by <WorkerLinks names={[...new Set(writers.map((w) => w.worker))]} none="no deployed worker" />
        </div>
        <LayerCard>
          <LayerCard.Primary className="grid gap-3">
            <InputArea
              aria-label="SQL query"
              className="w-full font-mono"
              rows={5}
              value={sql}
              onValueChange={setSql}
              spellCheck={false}
              onKeyDown={(e) => {
                if ((e.ctrlKey || e.metaKey) && e.key === "Enter") {
                  e.preventDefault();
                  go();
                }
              }}
            />
            <div className="flex items-center gap-3">
              <Badge variant="secondary">Analytics Engine SQL</Badge>
              <span className="text-sm text-kumo-subtle">Ctrl Enter runs it.</span>
              <Button className="ml-auto" variant="primary" icon={PlayIcon} loading={run.isPending} disabled={!sql.trim()} onClick={go}>
                Run query
              </Button>
            </div>
          </LayerCard.Primary>
        </LayerCard>
        {run.isError && <Banner variant="error" icon={<WarningIcon />} title="The query failed" description={<pre className="mt-1 font-mono text-xs whitespace-pre-wrap">{run.error.message}</pre>} />}
        {typeof r === "string" && <pre className="overflow-x-auto rounded-md bg-kumo-recessed p-3 font-mono text-sm">{r || "No rows."}</pre>}
        {r && typeof r !== "string" && (
          <>
            <p className="text-sm text-kumo-subtle">
              {r.rows.toLocaleString()} row{r.rows === 1 ? "" : "s"}
              {r.statistics && ` · ${r.statistics.rows_read.toLocaleString()} read`}
            </p>
            <div className="overflow-x-auto">
              <DataTable
                head={r.meta.map((m) => (
                  <Table.Head key={m.name} className="font-mono whitespace-nowrap" title={m.type}>
                    {m.name}
                  </Table.Head>
                ))}
              >
                {r.data.map((row, i) => (
                  <Table.Row key={i}>
                    {r.meta.map((m) => (
                      <Table.Cell key={m.name} className="max-w-80 truncate font-mono whitespace-nowrap" title={cell(row[m.name])}>
                        {cell(row[m.name])}
                      </Table.Cell>
                    ))}
                  </Table.Row>
                ))}
                {!r.data.length && <EmptyRow cols={Math.max(1, r.meta.length)} icon={emptyIcon(TableIcon)} title="No rows" description="The query matched nothing." />}
              </DataTable>
            </div>
          </>
        )}
      </div>
    </ListPage>
  );
}
