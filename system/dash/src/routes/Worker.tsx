// One Worker, after Cloudflare's Worker page: a sticky bar of segmented
// tabs under the top bar, and the four tabs.

import { lazy, Suspense, useEffect, useMemo, useState } from "react";
import type { ReactNode } from "react";
import { Outlet, useLocation, useNavigate, useParams } from "@tanstack/react-router";
import { ArrowCounterClockwiseIcon, ArrowSquareOutIcon, WarningIcon, CaretDownIcon, CodeIcon, CopyIcon, DotsThreeIcon, GlobeIcon, KeyIcon, PencilSimpleIcon, PlugsIcon, PlusIcon, TrashIcon } from "@phosphor-icons/react";
import { Badge, Banner, Button, DeleteResource, Dialog, DropdownMenu, Empty, Flow, Input, InputArea, LayerCard, LinkButton, Meter, RefreshButton, Select, SensitiveInput, Table, TableOfContents, Tabs, useTableOfContentsActiveId } from "@cloudflare/kumo";
import type { Manifest, Range } from "../../shared/types";
import { useAdmin, useCode, useDeleteSecret, useDeleteVar, usePutSecret, usePutVar, useRefusals, useRollback, useSeries, useUndeploy, useVersions, useWorker } from "../api";
import { bindings, triggers } from "../bindings";
import { LatencyChart, Legend, RequestsChart, StatusChart, colors, latencySeries, statusSeries, useDark } from "../components/charts";
import { Body } from "../components/Layout";
import { ChartCard, KeyMetrics, Metric } from "../components/metrics";
import { AppLink, Change, Confirm, DataTable, Dot, emptyIcon, Kv, Loading, PanelGroup, RANGES, RangeMenu, Section, SettingRow, SettingsSection, Status, WorkerLinks, cn, underline, useToast } from "../components/ui";
import { ago, compact, latency, percent, short, uuidTime } from "../format";
import { useSystem } from "../system";
import { Labels, WorkerIcon, hostUrl } from "./Workers";

const Source = lazy(() => import("../components/Source"));

const useName = () => useParams({ strict: false }).name as string;
const base = (name: string) => `/workers/${encodeURIComponent(name)}`;

const TABS = [
  { value: "", label: "Overview" },
  { value: "metrics", label: "Metrics" },
  { value: "deployments", label: "Deployments" },
  { value: "settings", label: "Settings" },
];

export function WorkerLayout() {
  const name = useName();
  const { data: w, isLoading } = useWorker(name);
  const tab = useLocation({ select: (l) => l.pathname.split("/")[3] ?? "" });
  const admin = useAdmin();
  const own = useSystem().roles.has(name) || w?.sys != null;
  if (isLoading) {
    return (
      <Body>
        <Loading lines={8} />
      </Body>
    );
  }
  if (!w) {
    return (
      <Body>
        <Empty
          icon={<CodeIcon size={40} className="text-kumo-inactive" />}
          title={`No worker named ${name}`}
          description="It may have been undeployed."
          contents={
            <LinkButton href="/workers" variant="secondary">
              See all workers
            </LinkButton>
          }
        />
      </Body>
    );
  }
  return (
    <>
      <nav className="sticky top-(--header-height) z-10 flex h-(--header-height) shrink-0 items-center justify-between gap-3 border-b border-kumo-line bg-kumo-canvas px-4">
        <Tabs
          variant="segmented"
          value={tab}
          tabs={TABS.map((t) => ({ ...t, nativeButton: false, render: <AppLink href={t.value ? `${base(name)}/${t.value}` : base(name)} /> }))}
        />
        <div className="flex shrink-0 items-center gap-2">
          {w.hosts[0] && (
            <LinkButton href={hostUrl(w.hosts[0])} target="_blank" rel="noreferrer" variant="primary" icon={ArrowSquareOutIcon}>
              Visit
            </LinkButton>
          )}
        </div>
      </nav>
      {own && !admin && (
        <div className="px-4 pt-4">
          <Banner variant="alert">This worker is the cluster's own: only an admin changes it.</Banner>
        </div>
      )}
      <Outlet />
    </>
  );
}

/* ---------- Overview ---------- */

/** A box of the diagram: a button that folds its list, as Cloudflare's. */
function FlowBox({ title, count, children, defaultOpen = true }: { title: string; count: number; children: ReactNode; defaultOpen?: boolean }) {
  const [open, setOpen] = useState(defaultOpen && count > 0);
  return (
    <div className="w-[280px] rounded-xl border border-kumo-line bg-kumo-base p-1">
      <Button variant="ghost" className="w-full justify-between" onClick={() => setOpen((o) => !o)} aria-expanded={open}>
        <span className="flex items-center gap-2">
          {title}
          <Badge variant="secondary">{count}</Badge>
        </span>
        <CaretDownIcon className={cn("size-4 transition-transform", open && "rotate-180")} />
      </Button>
      {open && <div className="grid gap-1.5 px-3 pt-1 pb-2 text-sm">{children}</div>}
    </div>
  );
}

function Diagram({ w }: { w: Manifest }) {
  const b = bindings(w);
  const tr = triggers(w);
  return (
    <LayerCard>
      <LayerCard.Primary className="overflow-x-auto py-8">
        <Flow canvas={false} align="start" className="mx-auto w-fit">
          <Flow.Parallel>
            <Flow.Node
              render={
                <div>
                  <FlowBox title="Hosts" count={w.hosts.length}>
                    {w.hosts.map((h) => (
                      <a key={h} href={hostUrl(h)} target="_blank" rel="noreferrer" className="truncate underline decoration-kumo-line underline-offset-2 hover:decoration-current">
                        {h}
                      </a>
                    ))}
                  </FlowBox>
                </div>
              }
            />
            <Flow.Node
              render={
                <div>
                  <FlowBox title="Triggers" count={tr.length}>
                    {tr.map((t) => (
                      <div key={t.type + t.target} className="flex justify-between gap-2">
                        <span className="text-kumo-subtle">{t.type}</span>
                        <span className="font-mono">{t.target}</span>
                      </div>
                    ))}
                  </FlowBox>
                </div>
              }
            />
          </Flow.Parallel>
          <Flow.Node
            render={
              <div>
                <div className="w-[232px] rounded-xl border border-kumo-line bg-kumo-base p-1">
                  <div className="flex h-9 items-center gap-2 px-3 font-medium">
                    <WorkerIcon />
                    <span className="truncate">{w.name}</span>
                    <span className="ml-auto" title="Live">
                      <Dot tone="brand" />
                    </span>
                  </div>
                  <div className="grid gap-1 rounded-lg bg-kumo-elevated px-3 py-2 text-sm">
                    <div className="text-kumo-subtle">Runtime</div>
                    <div className="flex justify-between gap-2">
                      Compatibility date <span className="font-mono">{w.compatibility_date}</span>
                    </div>
                    <div className="flex justify-between gap-2">
                      Modules <span>{1 + (w.modules?.length ?? 0)}</span>
                    </div>
                    {w.assets && (
                      <div className="flex justify-between gap-2">
                        Static assets <span>{w.assets.files} files</span>
                      </div>
                    )}
                  </div>
                </div>
              </div>
            }
          />
          <Flow.Node
            render={
              <div>
                <FlowBox title="Bindings" count={b.length}>
                  {b.map((x) => (
                    <div key={x.binding} className="grid grid-cols-[1fr_auto_1fr] items-center gap-2">
                      <span className="truncate font-mono">{x.binding}</span>
                      <span className="text-kumo-subtle">→</span>
                      {x.to ? (
                        <AppLink href={x.to} className="truncate underline decoration-kumo-line underline-offset-2 hover:decoration-current">
                          {x.target}
                        </AppLink>
                      ) : (
                        <span className="truncate">{x.target}</span>
                      )}
                    </div>
                  ))}
                </FlowBox>
              </div>
            }
          />
        </Flow>
      </LayerCard.Primary>
    </LayerCard>
  );
}

export function WorkerOverview() {
  const name = useName();
  const { data: w } = useWorker(name);
  const series = useSeries("24h", "worker", name);
  const versions = useVersions(name);
  const { refusals, nodes } = useRefusals(name);
  if (!w) return null;
  const refused = refusals.filter((r) => r.version === w.version);
  const serving = refused.find((r) => r.serving)?.serving;
  return (
    <Body className="grid gap-4">
      {refused.length > 0 && (
        <Banner
          variant="error"
          icon={<WarningIcon />}
          title={`workerd refused version ${short(w.version)} on ${refused.length} of ${nodes} nodes`}
          description={
            <>
              <pre className="mt-1 whitespace-pre-wrap font-mono text-xs">{refused[0].error}</pre>
              {serving ? `Those nodes still serve version ${short(serving)}.` : "Those nodes do not serve this worker."} Deploy a fixed version.
            </>
          }
        />
      )}
      <div className="flex h-12 min-w-0 items-center gap-2 rounded-lg bg-kumo-base pr-4 pl-3 text-base ring ring-kumo-line">
        <GlobeIcon className="size-4 shrink-0 text-kumo-subtle" />
        {w.hosts[0] ? (
          <a href={hostUrl(w.hosts[0])} target="_blank" rel="noreferrer" className="shrink-0 underline underline-offset-2">
            {w.hosts[0]}
          </a>
        ) : (
          <span className="shrink-0">No hosts</span>
        )}
        <span className="min-w-0 flex-1 truncate text-kumo-subtle">
          Version <span className="font-mono">{short(w.version)}</span> {refused.length ? "is deployed" : "is live on every node"}.
        </span>
        <span className="shrink-0 text-kumo-subtle">deployed {ago(uuidTime(w.version))}</span>
      </div>
      <Diagram w={w} />
      <div className="grid grid-cols-1 gap-4 lg:grid-cols-[minmax(0,1fr)_320px]">
        <div className="grid min-w-0 content-start gap-4">
          <Section title="Metrics" badge={<Badge variant="secondary">{RANGES["24h"]}</Badge>} to={`${base(name)}/metrics`} flush>
            <KeyMetrics series={series.data} loading={series.isLoading} />
          </Section>
          <Section title="Deployments" to={`${base(name)}/deployments`} flush>
            <VersionTable limit={5} />
          </Section>
        </div>
        <div className="grid content-start gap-4">
          <Section title="Hosts" to={`${base(name)}/settings`}>
            {w.hosts.length ? (
              w.hosts.map((h) => (
                <div key={h} className="truncate py-0.5">
                  {h}
                </div>
              ))
            ) : (
              <span className="text-kumo-subtle">None. Other workers reach it through service bindings.</span>
            )}
          </Section>
          <Section title="Details">
            <Kv k="Versions stored">{versions.data?.length ?? "—"}</Kv>
            <Kv k="Main module">
              <span className="font-mono">{w.main_module}</span>
            </Kv>
            <Kv k="Secrets">{w.secrets?.names.length ?? 0}</Kv>
            <Kv k="Durable Object classes">{w.classes?.length ?? 0}</Kv>
            <Kv k="SYS access">{w.sys ?? "None"}</Kv>
          </Section>
        </div>
      </div>
    </Body>
  );
}

/* ---------- Metrics ---------- */

export function WorkerMetrics() {
  const name = useName();
  const dark = useDark();
  const [range, setRange] = useState<Range>("24h");
  const series = useSeries(range, "worker", name);
  const d = series.data;
  const t = d?.totals;
  const pts = d?.points ?? [];
  const sum = (k: "s2" | "s3" | "s4" | "s5") => compact(pts.reduce((s, p) => s + p[k], 0));
  const seconds = { "1h": 3600, "24h": 86400, "7d": 604800 }[range];
  const props = { points: pts, range, step: d?.step_ms ?? 0, loading: !d };
  return (
    <Body className="grid gap-6">
      <div className="flex items-center gap-2">
        <p className="text-base text-kumo-subtle">Counted by the router on every node and sampled once a minute. Durations are wall time.</p>
        <div className="ml-auto flex shrink-0 items-center gap-2">
          <RefreshButton aria-label="Refresh" loading={series.isFetching} onClick={() => series.refetch()} />
          <RangeMenu value={range} onChange={setRange} />
        </div>
      </div>
      <PanelGroup title="Key metrics" count={4}>
        <div className="grid grid-cols-2 gap-2 lg:grid-cols-4">
          <LayerCard className="p-0">
            <Metric title="Requests" loading={!d} value={t ? compact(t.requests) : "—"} change={t && <Change now={t.requests} before={d?.previous?.requests} />} spark={pts.map((x) => x.requests)} />
          </LayerCard>
          <LayerCard className="p-0">
            <Metric title="Requests per second" loading={!d} value={t ? (t.requests / seconds).toFixed(2) : "—"} />
          </LayerCard>
          <LayerCard className="p-0">
            <Metric title="5xx rate" loading={!d} value={t ? percent(t.s5, t.requests) : "—"} change={t && <Change now={t.s5} before={d?.previous?.s5} good="down" />} spark={pts.map((x) => x.s5)} sparkColor={colors(dark).red} />
          </LayerCard>
          <LayerCard className="p-0">
            <Metric title="Latency p95" loading={!d} value={latency(t?.p95)} spark={pts.map((x) => (x.p95 === Infinity ? 10000 : (x.p95 ?? 0)))} sparkColor={colors(dark).yellow} />
          </LayerCard>
        </div>
      </PanelGroup>
      <PanelGroup title="Traffic" count={2}>
        <div className="grid grid-cols-1 gap-2 lg:grid-cols-2">
          <ChartCard title="Requests" legend={<Legend items={[{ label: "Requests", color: colors(dark).volume, value: t ? compact(t.requests) : undefined }]} />}>
            <RequestsChart {...props} />
          </ChartCard>
          <ChartCard title="Responses by status code" legend={<Legend items={statusSeries(dark).map((s) => ({ label: s.label, color: s.color, value: d ? sum(s.key) : undefined }))} />}>
            <StatusChart {...props} />
          </ChartCard>
        </div>
      </PanelGroup>
      <PanelGroup title="Performance" count={1}>
        <ChartCard title="Request duration" legend={<Legend items={latencySeries(dark).map((s) => ({ label: s.label, color: s.color }))} />}>
          <LatencyChart {...props} />
          <p className="text-sm text-kumo-subtle">Each line is the bound of the latency bucket its quantile falls under.</p>
        </ChartCard>
      </PanelGroup>
    </Body>
  );
}

/* ---------- Deployments ---------- */

function VersionTable({ limit }: { limit?: number }) {
  const name = useName();
  const versions = useVersions(name);
  const rollback = useRollback(name);
  const toast = useToast();
  const [source, setSource] = useState<string | null>(null);
  const [target, setTarget] = useState<string | null>(null);
  const list = limit ? versions.data?.slice(0, limit) : versions.data;
  if (versions.isLoading)
    return (
      <div className="p-4">
        <Loading />
      </div>
    );
  if (versions.isError) return <div className="p-4 text-kumo-danger">{versions.error.message}</div>;
  return (
    <>
      <Table>
        <Table.Body>
          {list?.map((v) => (
            <Table.Row key={v.id}>
              <Table.Cell title={v.id}>
                <span className="inline-flex items-center gap-1 font-mono">
                  {short(v.id)}
                  <Button variant="ghost" size="xs" shape="square" icon={CopyIcon} aria-label="Copy version ID" onClick={() => navigator.clipboard.writeText(v.id).then(() => toast("Version ID copied"))} />
                </span>
              </Table.Cell>
              <Table.Cell className="text-kumo-subtle italic">{v.main_module ?? "Deployed"}</Table.Cell>
              <Table.Cell>
                <Status tone={v.live ? "brand" : "neutral"}>{v.live ? "Live" : "Stored"}</Status>
              </Table.Cell>
              <Table.Cell>
                <Badge variant="outline">celeiro deploy</Badge>
              </Table.Cell>
              <Table.Cell className="text-right whitespace-nowrap text-kumo-subtle" title={v.created_ms ? new Date(v.created_ms).toLocaleString() : undefined}>
                {ago(v.created_ms)}
              </Table.Cell>
              <Table.Cell className="w-12 text-right">
                <DropdownMenu>
                  <DropdownMenu.Trigger render={<Button variant="ghost" shape="square" size="sm" icon={DotsThreeIcon} aria-label={`Actions for ${short(v.id)}`} />} />
                  <DropdownMenu.Content>
                    <DropdownMenu.Item icon={CodeIcon} onClick={() => setSource(v.id)}>
                      View source
                    </DropdownMenu.Item>
                    {!v.live && (
                      <DropdownMenu.Item icon={ArrowCounterClockwiseIcon} onClick={() => setTarget(v.id)}>
                        Roll back to this version
                      </DropdownMenu.Item>
                    )}
                  </DropdownMenu.Content>
                </DropdownMenu>
              </Table.Cell>
            </Table.Row>
          ))}
        </Table.Body>
      </Table>
      <SourceDialog name={name} version={source} onClose={() => setSource(null)} />
      <Confirm
        open={!!target}
        onClose={() => setTarget(null)}
        title="Roll back"
        action="Make live"
        destructive={false}
        busy={rollback.isPending}
        onConfirm={() =>
          rollback.mutate(target!, {
            onSuccess: () => toast(`Version ${short(target!)} is live; nodes pick it up within seconds`),
            onError: (e) => toast(e.message, true),
            onSettled: () => setTarget(null),
          })
        }
      >
        Makes version <span className="font-mono font-medium text-kumo-default">{target && short(target)}</span> of <span className="font-medium text-kumo-default">{name}</span> live on every node. Its bindings and hosts come back with it;
        secrets and labels stay as they are now.
      </Confirm>
    </>
  );
}

function SourceDialog({ name, version, onClose }: { name: string; version: string | null; onClose: () => void }) {
  const code = useCode(name, version);
  return (
    <Dialog.Root open={!!version} onOpenChange={(o) => !o && onClose()}>
      <Dialog size="xl" className="p-0">
        <div className="border-b border-kumo-line px-6 py-4">
          <Dialog.Title className="text-lg font-semibold">
            Source of <span className="font-mono">{version && short(version)}</span>
          </Dialog.Title>
        </div>
        <div className="max-h-[65vh] overflow-auto p-6">
          {code.isLoading && <Loading lines={8} />}
          {code.isError && <div className="text-kumo-danger">{code.error.message}</div>}
          {code.data != null && (
            <Suspense fallback={<Loading lines={8} />}>
              <Source code={code.data} />
            </Suspense>
          )}
        </div>
      </Dialog>
    </Dialog.Root>
  );
}

export function WorkerDeployments() {
  const name = useName();
  const { data: w } = useWorker(name);
  const versions = useVersions(name);
  const series = useSeries("24h", "worker", name);
  const t = series.data?.totals;
  const live = versions.data?.find((v) => v.live);
  const col = (label: string, value: ReactNode) => (
    <div className="grid min-w-0 content-start gap-1">
      <div className="text-sm font-medium">{label}</div>
      <div className="flex min-w-0 items-center gap-2 text-base">{value}</div>
    </div>
  );
  return (
    <Body className="grid gap-4">
      <Section title="Active deployment">
        <div className="flex flex-wrap gap-x-10 gap-y-4">
          {col("Version ID", <span className="font-mono">{w ? short(w.version) : "—"}</span>)}
          {col("Deployed", ago(live?.created_ms ?? (w ? uuidTime(w.version) : null)))}
          {col(
            "Traffic %",
            <>
              100%
              <Meter className="w-32 [&_span]:sr-only" label="Traffic" showValue={false} value={100} />
            </>,
          )}
          {col("Requests (24h)", t ? compact(t.requests) : "—")}
          {col("5xx rate", t ? percent(t.s5, t.requests) : "—")}
          {col("Latency p95", latency(t?.p95))}
        </div>
      </Section>
      <div className="flex items-center justify-between">
        <h2 className="text-lg font-medium">Version history</h2>
        <RefreshButton aria-label="Refresh" loading={versions.isFetching} onClick={() => versions.refetch()} />
      </div>
      <LayerCard className="p-0">
        <VersionTable />
      </LayerCard>
    </Body>
  );
}

/* ---------- Settings ---------- */

type VarKind = "Text" | "JSON" | "Secret";
const VAR_KINDS: VarKind[] = ["Text", "JSON", "Secret"];
type Row = { kind: "Variable" | "Secret"; name: string; value: string; json: boolean };

/** Cloudflare's "Add variable": text and JSON vars deploy a new version, secrets are sealed apart. */
function VariableDialog({ open, editing, onClose }: { open: boolean; editing: Row | null; onClose: () => void }) {
  const name = useName();
  const putVar = usePutVar(name);
  const putSecret = usePutSecret(name);
  const toast = useToast();
  const [kind, setKind] = useState<VarKind>("Text");
  const [key, setKey] = useState("");
  const [value, setValue] = useState("");
  useEffect(() => {
    if (!open) return;
    setKind(editing ? (editing.kind === "Secret" ? "Secret" : editing.json ? "JSON" : "Text") : "Text");
    setKey(editing?.name ?? "");
    setValue(editing?.kind === "Variable" ? editing.value : "");
  }, [open, editing]);
  const json = useMemo(() => {
    if (kind !== "JSON") return { ok: true, value: undefined as unknown };
    try {
      return { ok: true, value: JSON.parse(value) as unknown };
    } catch {
      return { ok: false, value: undefined };
    }
  }, [kind, value]);
  const busy = putVar.isPending || putSecret.isPending;
  const valid = /^[A-Za-z_][A-Za-z0-9_]*$/.test(key) && (kind === "Text" || value.length > 0) && json.ok;
  const done = (msg: string) => ({
    onSuccess: () => {
      toast(msg);
      onClose();
    },
    onError: (err: Error) => toast(err.message, true),
  });
  const save = () => {
    if (kind === "Secret") putSecret.mutate({ key, value }, done(`Secret ${key} saved; nodes pick it up within seconds`));
    else putVar.mutate({ key, value: kind === "JSON" ? json.value : value }, done(`Variable ${key} saved in a new version`));
  };
  return (
    <Dialog.Root open={open} onOpenChange={(o) => !o && onClose()}>
      <Dialog className="p-0">
        <div className="border-b border-kumo-line px-6 py-4">
          <Dialog.Title className="text-lg font-semibold">{editing ? `Edit ${editing.name}` : "Add variable"}</Dialog.Title>
        </div>
        <form
          onSubmit={(e) => {
            e.preventDefault();
            if (valid) save();
          }}
        >
          <div className="grid gap-4 p-6">
            <div className="grid grid-cols-[140px_minmax(0,1fr)] gap-3">
              <Select label="Type" value={kind} onValueChange={(v) => setKind(v as VarKind)} disabled={!!editing} renderValue={(v: VarKind) => v}>
                {VAR_KINDS.map((k) => (
                  <Select.Option key={k} value={k}>
                    {k}
                  </Select.Option>
                ))}
              </Select>
              <Input label="Variable name" className="w-full font-mono" placeholder="API_TOKEN" value={key} disabled={!!editing} onChange={(e) => setKey(e.target.value)} autoFocus />
            </div>
            {kind === "Secret" && <SensitiveInput label="Value" className="w-full" value={value} onChange={(e) => setValue(e.target.value)} autoComplete="off" />}
            {kind === "Text" && <Input label="Value" className="w-full" value={value} onChange={(e) => setValue(e.target.value)} autoComplete="off" />}
            {kind === "JSON" && (
              <InputArea label="Value" className="w-full font-mono" rows={5} value={value} onValueChange={setValue} variant={json.ok ? "default" : "error"} description={json.ok ? undefined : "Not valid JSON"} />
            )}
            <p className="text-sm text-kumo-subtle">
              {kind === "Secret"
                ? "Sealed at rest under the cluster's KMS key. Nobody can read it back, this dashboard included. Secrets follow the worker across deploys and rollbacks."
                : "Vars are part of a version: saving deploys a new one, the live version with this change. The next celeiro deploy replaces them unless its wrangler.jsonc has \"keep_vars\": true."}
            </p>
          </div>
          <div className="flex justify-end gap-3 border-t border-kumo-line px-6 py-4">
            <Button type="button" variant="secondary" onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" variant="primary" disabled={!valid} loading={busy}>
              {kind === "Secret" ? "Save" : "Deploy"}
            </Button>
          </div>
        </form>
      </Dialog>
    </Dialog.Root>
  );
}

const SECTIONS = [
  { id: "domains", label: "Domains & Routes" },
  { id: "variables", label: "Variables and secrets" },
  { id: "bindings", label: "Bindings" },
  { id: "runtime", label: "Runtime" },
  { id: "triggers", label: "Trigger events" },
  { id: "observability", label: "Observability" },
  { id: "general", label: "General" },
  { id: "danger-zone", label: "Danger zone" },
];


export function WorkerSettings() {
  const name = useName();
  const { data: w } = useWorker(name);
  const del = useDeleteSecret(name);
  const delVar = useDeleteVar(name);
  const undeploy = useUndeploy();
  const toast = useToast();
  const navigate = useNavigate();
  const [adding, setAdding] = useState(false);
  const [editing, setEditing] = useState<Row | null>(null);
  const [removing, setRemoving] = useState<Row | null>(null);
  const [undeploying, setUndeploying] = useState(false);
  const root = useMemo(() => document.getElementById("scroll"), []);
  const { activeId, selectSection } = useTableOfContentsActiveId({ ids: SECTIONS.map((s) => s.id), offset: 2 * 58 + 16, root });
  const rows = useMemo(() => {
    if (!w) return [];
    return [
      ...Object.entries(w.vars ?? {}).map(([k, v]): Row => ({ kind: "Variable", name: k, value: typeof v === "string" ? v : JSON.stringify(v, null, 2), json: typeof v !== "string" })),
      ...(w.secrets?.names ?? []).map((k): Row => ({ kind: "Secret", name: k, value: "", json: false })),
    ].sort((a, b) => a.name.localeCompare(b.name));
  }, [w]);
  if (!w) return null;
  const b = bindings(w);
  const tr = triggers(w);
  const crons = tr.filter((x) => x.type === "Cron");
  const consumers = tr.filter((x) => x.type !== "Cron");

  return (
    <div className="@container grow">
    <div className="grid min-h-full grid-cols-1 @xl:grid-cols-[minmax(0,1fr)_auto] @xl:divide-x @xl:divide-kumo-line">
      <div className="grid min-w-0 content-start gap-10 px-4 py-8 md:px-8">
        <SettingsSection id="domains" title="Domains & Routes">
          <DataTable empty={!w.hosts.length && <Empty icon={emptyIcon(GlobeIcon)} title="No hosts" description="Requests reach a worker through the hosts it is deployed with." />}
            head={
              <>
                <Table.Head className="w-40">Type</Table.Head>
                <Table.Head>Value</Table.Head>
              </>
            }
          >
            {w.hosts.map((h) => (
              <Table.Row key={h}>
                <Table.Cell>Host</Table.Cell>
                <Table.Cell>
                  <a href={hostUrl(h)} target="_blank" rel="noreferrer" className={underline}>
                    {h}
                  </a>
                </Table.Cell>
              </Table.Row>
            ))}
          </DataTable>
        </SettingsSection>

        <SettingsSection
          id="variables"
          title="Runtime variables and secrets"
          action={
            <Button icon={PlusIcon} onClick={() => setAdding(true)}>
              Add variable
            </Button>
          }
        >
          <DataTable empty={!rows.length && <Empty icon={emptyIcon(KeyIcon)} title="No variables or secrets" description="Variables come from vars in wrangler.jsonc. Secrets are set with the CLI, which reads the value from stdin." />}
            head={
              <>
                <Table.Head className="w-40">Type</Table.Head>
                <Table.Head>Name</Table.Head>
                <Table.Head>Value</Table.Head>
                <Table.Head className="w-24" />
              </>
            }
          >
            {rows.map((r) => (
              <Table.Row key={r.kind + r.name}>
                <Table.Cell>{r.kind === "Variable" && r.json ? "JSON" : r.kind === "Variable" ? "Text" : "Secret"}</Table.Cell>
                <Table.Cell className="font-mono">{r.name}</Table.Cell>
                <Table.Cell className={cn("max-w-96 truncate", r.kind === "Secret" ? "text-kumo-subtle italic" : r.json && "font-mono")}>{r.kind === "Secret" ? "Value encrypted" : r.value}</Table.Cell>
                <Table.Cell>
                  <div className="flex justify-end gap-1">
                    <Button size="sm" variant="secondary" shape="square" icon={PencilSimpleIcon} aria-label={`Edit ${r.name}`} onClick={() => setEditing(r)} />
                    <Button size="sm" variant="secondary-destructive" shape="square" icon={TrashIcon} aria-label={`Delete ${r.name}`} onClick={() => setRemoving(r)} />
                  </div>
                </Table.Cell>
              </Table.Row>
            ))}
          </DataTable>
          <p className="text-sm text-kumo-subtle">Changing a text or JSON variable deploys a new version, as on Cloudflare; the next celeiro deploy replaces them unless wrangler.jsonc has &quot;keep_vars&quot;: true. Secrets follow the worker across deploys and rollbacks.</p>
        </SettingsSection>

        <SettingsSection id="bindings" title="Bindings" badge={<Badge variant="secondary">{b.length}</Badge>}>
          <DataTable empty={!b.length && <Empty icon={emptyIcon(PlugsIcon)} title="No bindings" description="Bind KV, D1, R2, Queues, Durable Objects, Hyperdrive and more in wrangler.jsonc, then deploy again." />}
            head={
              <>
                <Table.Head className="w-40">Type</Table.Head>
                <Table.Head>Name</Table.Head>
                <Table.Head>Value</Table.Head>
              </>
            }
          >
            {b.map((x) => (
              <Table.Row key={x.binding}>
                <Table.Cell>{x.type}</Table.Cell>
                <Table.Cell className="font-mono">{x.binding}</Table.Cell>
                <Table.Cell>
                  {x.to ? (
                    <AppLink href={x.to} className={underline}>
                      {x.target}
                    </AppLink>
                  ) : (
                    x.target
                  )}
                </Table.Cell>
              </Table.Row>
            ))}
          </DataTable>
        </SettingsSection>

        <SettingsSection id="runtime" title="Runtime">
          <SettingRow label="Compatibility date">
            <Badge variant="outline">{w.compatibility_date}</Badge>
          </SettingRow>
          <SettingRow label="Compatibility flags">
            {w.compatibility_flags?.length ? w.compatibility_flags.map((f) => <Badge key={f} variant="secondary">{f}</Badge>) : <span className="text-kumo-subtle">None</span>}
          </SettingRow>
          <SettingRow label="Main module">
            <span className="font-mono">{w.main_module}</span>
          </SettingRow>
          <SettingRow label="Other modules">{w.modules?.length ? <span className="font-mono">{w.modules.map((m) => m.name).join(", ")}</span> : <span className="text-kumo-subtle">None</span>}</SettingRow>
          <SettingRow label="Durable Object classes">{w.classes?.length ? w.classes.map((c) => <Badge key={c.class} variant="secondary">{c.class}</Badge>) : <span className="text-kumo-subtle">None</span>}</SettingRow>
          {!!w.containers?.length && (
            <SettingRow label="Containers" description="Durable Object classes run as containers, from these images.">
              <div className="grid justify-items-end gap-1">
                {w.containers.map((c) => (
                  <AppLink key={c.class} href="/containers" className={cn("inline-flex items-center gap-2", underline)}>
                    <span className="font-mono">{c.class}</span>
                    <span className="text-kumo-subtle">→</span>
                    <span className="max-w-80 truncate font-mono" title={c.image}>
                      {c.image}
                    </span>
                    {c.max_instances != null && <Badge variant="secondary">max {c.max_instances}</Badge>}
                  </AppLink>
                ))}
              </div>
            </SettingRow>
          )}
        </SettingsSection>

        <SettingsSection id="triggers" title="Trigger events">
          <SettingRow label="Cron triggers" description={crons.length ? undefined : "Add crons to triggers.crons in wrangler.jsonc."}>
            {crons.map((c) => (
              <Badge key={c.target} variant="secondary">
                <span className="font-mono">{c.target}</span>
              </Badge>
            ))}
            {!crons.length && <span className="text-kumo-subtle">None</span>}
          </SettingRow>
          <SettingRow label="Queue consumers">
            {consumers.map((c) => (
              <Badge key={c.target} variant="secondary">
                {c.target}
              </Badge>
            ))}
            {!consumers.length && <span className="text-kumo-subtle">None</span>}
          </SettingRow>
        </SettingsSection>

        <SettingsSection id="observability" title="Observability">
          <SettingRow label="Tail Workers" description="Their tail() handler gets this worker's events once each invocation ends. Set with tail_consumers in wrangler.jsonc.">
            <WorkerLinks names={w.tail_consumers ?? []} none="None" />
          </SettingRow>
          <SettingRow label="Streaming Tail Workers" description="Their tailStream() handler gets the events as they happen. Set with streaming_tail_consumers in wrangler.jsonc.">
            <WorkerLinks names={w.streaming_tail_consumers ?? []} none="None" />
          </SettingRow>
        </SettingsSection>

        <SettingsSection id="general" title="General">
          <SettingRow label="Name">
            <span className="font-mono">{w.name}</span>
          </SettingRow>
          <SettingRow label="SYS access" description="Granted by celeirod deploy --sys, with the bucket's credentials.">
            {w.sys ? <Badge variant="beta">{w.sys}</Badge> : <span className="text-kumo-subtle">None</span>}
          </SettingRow>
          <SettingRow label="Labels">
            {Object.keys(w.labels ?? {}).length ? <Labels w={{ ...w, sys: undefined }} /> : <span className="text-kumo-subtle">None</span>}
          </SettingRow>
        </SettingsSection>

        <SettingsSection id="danger-zone" title="Danger zone">
          <SettingRow label="Undeploy Worker" description="Stops serving it on every node and frees its hosts. Its versions and data stay in the bucket; its name can't be reused.">
            <Button variant="destructive" icon={TrashIcon} onClick={() => setUndeploying(true)}>
              Undeploy
            </Button>
          </SettingRow>
        </SettingsSection>
      </div>

      <div className="hidden @xl:block">
        <TableOfContents className="sticky top-[calc(var(--header-height)*2)] w-44 p-4 @4xl:w-58">
          <TableOfContents.List>
            {SECTIONS.map((s) => (
              <TableOfContents.Item key={s.id} href={`#${s.id}`} active={activeId === s.id} onClick={() => selectSection(s.id)} className={s.id === "danger-zone" ? "text-kumo-danger" : undefined}>
                {s.label}
              </TableOfContents.Item>
            ))}
          </TableOfContents.List>
        </TableOfContents>
      </div>

      <VariableDialog
        open={adding || !!editing}
        editing={editing}
        onClose={() => {
          setAdding(false);
          setEditing(null);
        }}
      />
      <Confirm
        open={!!removing}
        onClose={() => setRemoving(null)}
        title={`Delete ${removing?.name ?? ""}`}
        action="Delete"
        busy={del.isPending || delVar.isPending}
        onConfirm={() => {
          const r = removing!;
          const opts = {
            onSuccess: () => toast(`Deleted ${r.name}`),
            onError: (e: Error) => toast(e.message, true),
            onSettled: () => setRemoving(null),
          };
          if (r.kind === "Secret") del.mutate(r.name, opts);
          else delVar.mutate(r.name, opts);
        }}
      >
        {removing?.kind === "Secret" ? (
          <>
            The worker loses <span className="font-mono text-kumo-default">env.{removing?.name}</span> within seconds, and the value can&apos;t be recovered.
          </>
        ) : (
          <>
            Deploys a new version without <span className="font-mono text-kumo-default">env.{removing?.name}</span>. Earlier versions keep it, so a rollback brings it back.
          </>
        )}
      </Confirm>
      <DeleteResource
        open={undeploying}
        onOpenChange={setUndeploying}
        resourceType="Worker"
        resourceName={name}
        deleteButtonText="Undeploy"
        isDeleting={undeploy.isPending}
        errorMessage={undeploy.error?.message}
        onDelete={() =>
          undeploy.mutateAsync(name).then(
            () => {
              toast(`Undeployed ${name}`);
              setUndeploying(false);
              navigate({ to: "/workers" });
            },
            () => {},
          )
        }
      />
    </div>
    </div>
  );
}
