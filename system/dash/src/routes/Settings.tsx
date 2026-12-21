// The cluster's settings (SYS `settings` and `updates`, kept in the bucket at
// cluster/settings.json): every node reads them, so they don't live here.
// After Cloudflare's Worker settings: a bar of tabs under the top bar, and in
// each tab its sections with a table of contents down the right. A setting
// shows its value; the pencil changes it in a dialog, a switch at once.

import { useEffect, useState } from "react";
import type { ReactNode } from "react";
import { Outlet, useLocation } from "@tanstack/react-router";
import { ArrowUpIcon, PencilSimpleIcon, PlusIcon, TrashIcon, WarningIcon } from "@phosphor-icons/react";
import { Badge, Banner, Button, Input, LinkButton, Radio, SensitiveInput, Switch, Table, Tabs } from "@cloudflare/kumo";
import type { ClusterSettings, NodeReport, OtlpSettings, UpdateSettings, UpdateTarget } from "../../shared/types";
import { DEFAULT_BROWSER_WORKER } from "../../shared/types";
import { useAdmin, useClusterState, usePutSettings, useSettings, useUpdates } from "../api";
import { AppLink, Confirm, DataTable, FormDialog, Loading, SettingRow, SettingsLayout, SettingsSection, Status, docs, underline, useToast } from "../components/ui";
import { ago, compact } from "../format";
import { BrowserWorkerDialog } from "./BrowserRun";

const TABS = [
  { value: "", label: "General" },
  { value: "updates", label: "Updates" },
  { value: "observability", label: "Observability" },
  { value: "users", label: "Users", admin: true },
];

/** /settings: the tab bar, then the tab. */
export function ClusterSettings() {
  const tab = useLocation({ select: (l) => l.pathname.split("/")[2] ?? "" });
  const admin = useAdmin();
  return (
    <>
      <nav className="sticky top-(--header-height) z-10 flex h-(--header-height) shrink-0 items-center justify-between gap-3 border-b border-kumo-line bg-kumo-canvas px-4">
        <Tabs variant="segmented" value={tab} tabs={TABS.filter((t) => admin || !t.admin).map(({ value, label }) => ({ value, label, nativeButton: false, render: <AppLink href={value ? `/settings/${value}` : "/settings"} /> }))} />
        <LinkButton href={docs("running.md")} target="_blank" rel="noreferrer" variant="secondary">
          View docs
        </LinkButton>
      </nav>
      <Outlet />
    </>
  );
}

/** Saves a change to the settings: a put replaces them all, so the rest go with it. */
function useSave() {
  const settings = useSettings();
  const put = usePutSettings();
  const toast = useToast();
  const save = (change: Partial<ClusterSettings> & { otlp_headers?: Record<string, string> }, done: string, after?: () => void) =>
    put.mutate({ ...settings.data, ...change }, { onSuccess: () => (toast(done), after?.()), onError: (e) => toast(e.message, true) });
  return { settings: settings.data, save, busy: put.isPending };
}

function Edit({ label, onClick }: { label: string; onClick: () => void }) {
  return useAdmin() ? <Button size="sm" variant="secondary" shape="square" icon={PencilSimpleIcon} aria-label={label} onClick={onClick} /> : null;
}

const live = (nodes: NodeReport[] | undefined) => (nodes ?? []).filter((n) => !n.stale);
const distinct = (xs: (string | undefined)[]) => [...new Set(xs.filter((x): x is string => !!x))].sort();

/* ---------- General ---------- */

export function GeneralSettings() {
  const { settings } = useSave();
  const state = useClusterState();
  const [browser, setBrowser] = useState(false);
  if (!settings || !state.data) return <Body />;
  const nodes = live(state.data.nodes);
  const ready = nodes.filter((n) => n.health === "ready").length;
  const worker = settings.browser?.worker ?? DEFAULT_BROWSER_WORKER;
  const deployed = state.data.workers.some((w) => w.name === worker);
  return (
    <SettingsLayout
      sections={[
        { id: "cluster", label: "Cluster" },
        { id: "browser", label: "Browser Run" },
      ]}
    >
      <SettingsSection id="cluster" title="Cluster">
        <p className="text-base text-kumo-subtle">
          Settings are kept in the bucket (<span className="font-mono">cluster/settings.json</span>) and read by every node, so they don&apos;t depend on this dashboard: <span className="font-mono">celeirod settings</span> and{" "}
          <span className="font-mono">env.SYS</span> change the same ones.
        </p>
        <SettingRow label="Nodes" description="Live nodes, by their heartbeats in the bucket.">
          <AppLink href="/nodes" className={underline}>
            <Status tone={ready === nodes.length && ready > 0 ? "ok" : "bad"}>
              {ready} of {nodes.length} ready
            </Status>
          </AppLink>
        </SettingRow>
        <SettingRow label="celeiro" description="What the nodes run.">
          <span className="font-mono">{distinct(nodes.map((n) => n.celeiro_version)).join(", ") || "—"}</span>
        </SettingRow>
        <SettingRow label="workerd" description="What the nodes' live generations run.">
          <span className="font-mono">{distinct(nodes.map((n) => n.workerd_version)).join(", ") || "—"}</span>
        </SettingRow>
      </SettingsSection>

      <SettingsSection id="browser" title="Browser Run">
        <SettingRow label="Browser Worker" description="Runs the headless browsers every browser binding reaches (Kitesurf).">
          {deployed ? (
            <AppLink href={`/workers/${encodeURIComponent(worker)}`} className={underline}>
              <Status tone="ok">
                <span className="font-mono">{worker}</span>
              </Status>
            </AppLink>
          ) : (
            <Status tone="bad">
              <span className="font-mono">{worker}</span> is not deployed
            </Status>
          )}
          {!settings.browser && <Badge variant="secondary">Default</Badge>}
          <Edit label="Change the browser Worker" onClick={() => setBrowser(true)} />
        </SettingRow>
      </SettingsSection>
      <BrowserWorkerDialog open={browser} current={worker} onClose={() => setBrowser(false)} />
    </SettingsLayout>
  );
}

function Body() {
  return (
    <div className="px-4 py-8 md:px-8">
      <Loading lines={8} />
    </div>
  );
}

/* ---------- Updates ---------- */

const WORKERD_VERSION = /^1\.\d{8}\.\d+$/;
const URL_RE = /^https?:\/\/[^\s/?#]+[^\s?#]*$/;
const DEFAULTS: UpdateSettings = { workerd: { mode: "auto" }, celeiro: { mode: "manual" } };

/** "0.10.0" > "0.9.3"; "1.20261216.1" > "1.20261209.1". */
function newer(a?: string, b?: string) {
  if (!a || !b) return false;
  const x = a.split(".").map(Number);
  const y = b.split(".").map(Number);
  for (let i = 0; i < 3; i++) if (x[i] !== y[i]) return x[i] > y[i];
  return false;
}

const WORKERD_MODES = {
  auto: { label: "Automatic", value: "Each release, as it comes out" },
  pinned: { label: "Pinned", value: "One version" },
  off: { label: "Off", value: "The workerd each node was installed with" },
};
const CELEIRO_MODES = {
  auto: { label: "Automatic", value: "Each release, as it comes out" },
  manual: { label: "Manual", value: "When you pick a release" },
  off: { label: "Off", value: "Never: something else installs celeiro" },
};

function Discouraged({ children }: { children: ReactNode }) {
  return <Banner variant="alert" icon={<WarningIcon />} title="Strongly discouraged" description={children} />;
}

/** "Chosen 3h ago. Latest release: 1.2…" */
function chosen(t: UpdateTarget | null | undefined, now: number, rollout = true) {
  if (!t) return "No node has checked yet.";
  const latest = t.latest && t.latest !== t.version ? ` Latest release: ${t.latest}.` : t.latest ? " The latest release." : "";
  return `${rollout ? `Chosen ${ago(t.since_ms, now)}; nodes take it one at a time.` : `Deployed ${ago(t.since_ms, now)}.`}${latest}`;
}

/** A refusal's first clause: the rest goes in its title. */
const headline = (error: string) => {
  const h = error.split(": ")[0];
  return h.charAt(0).toUpperCase() + h.slice(1);
};

export function UpdatesSettings() {
  const { settings } = useSave();
  const status = useUpdates();
  const state = useClusterState();
  const admin = useAdmin();
  const [dialog, setDialog] = useState<"workerd" | "celeiro" | "system" | "mirror" | "upgrade" | null>(null);
  if (!settings || !status.data || !state.data) return <Body />;
  const u = settings.updates ?? DEFAULTS;
  const w = status.data.workerd;
  const c = status.data.celeiro;
  const now = Date.now();
  const nodes = live(state.data.nodes);
  const manual = nodes.filter((n) => !n.self_update);
  const upgradable = c?.latest && newer(c.latest, c.version) ? c.latest : undefined;
  // A refused version older than what the cluster runs no longer matters.
  const sys = status.data.system;
  const managed = [
    { role: "dashboard", label: "Dashboard", source: "celeiro", follows: "Each celeiro, once every node runs it.", t: sys?.dashboard },
    { role: "browser", label: "Browsers", source: "Kitesurf", follows: "Each Kitesurf release, as it is tagged.", t: sys?.browser },
  ];
  const refused = [
    ...(w?.failed ?? []).filter((f) => !newer(w?.version, f.version)).map((f) => ({ ...f, what: "workerd" })),
    ...(c?.failed ?? []).filter((f) => !newer(c?.version, f.version)).map((f) => ({ ...f, what: "celeiro" })),
    ...managed.flatMap((m) => (m.t?.failed ?? []).filter((f) => !newer(m.t?.version, f.version)).map((f) => ({ ...f, what: m.source }))),
  ].sort((a, b) => b.at_ms - a.at_ms);

  return (
    <SettingsLayout
      sections={[
        { id: "workerd", label: "workerd" },
        { id: "celeiro", label: "celeiro" },
        { id: "system", label: "System workers" },
        { id: "source", label: "Source" },
        { id: "nodes", label: "Nodes" },
        ...(refused.length ? [{ id: "refused", label: "Refused versions" }] : []),
      ]}
    >
      <p className="text-base text-kumo-subtle">
        workerd and celeiro come from their GitHub releases. Nodes take a new version one at a time, with no downtime, and go back when it fails; a version that failed is never taken again.
      </p>

      <SettingsSection id="workerd" title="workerd" badge={<Badge variant={u.workerd.mode === "auto" ? "primary" : "secondary"}>{WORKERD_MODES[u.workerd.mode].label}</Badge>}>
        {u.workerd.mode !== "auto" && (
          <Discouraged>
            {u.workerd.mode === "pinned" ? "A pinned workerd misses every security fix released after it." : "Each node keeps the workerd it was installed with, and misses every security fix since."} workerd is updated
            constantly for a reason; celeiro should follow it.
          </Discouraged>
        )}
        <SettingRow label="Updates" description="workerd is released almost every day, V8's security fixes with it.">
          <span>{u.workerd.mode === "pinned" ? <span className="font-mono">{u.workerd.version}</span> : WORKERD_MODES[u.workerd.mode].value}</span>
          <Edit label="Change workerd updates" onClick={() => setDialog("workerd")} />
        </SettingRow>
        <SettingRow label="Version" description={chosen(w, now)}>
          <span className="font-mono">{w?.version ?? "—"}</span>
        </SettingRow>
      </SettingsSection>

      <SettingsSection id="celeiro" title="celeiro" badge={<Badge variant={u.celeiro.mode === "off" ? "secondary" : "primary"}>{CELEIRO_MODES[u.celeiro.mode].label}</Badge>}>
        {u.celeiro.mode === "off" && <Discouraged>Nodes stay on the celeiro they were installed with, and miss its fixes until something else installs a new one.</Discouraged>}
        {upgradable && (
          <Banner
            icon={<ArrowUpIcon />}
            title={`celeiro ${upgradable} is out`}
            description={u.celeiro.mode === "auto" ? "The cluster moves to it on its own." : `The cluster runs ${c?.version}. Updating moves every node, one at a time; there is no going back.`}
          />
        )}
        <SettingRow label="Updates" description="Only forwards: a release can change what is in the bucket.">
          <span>{CELEIRO_MODES[u.celeiro.mode].value}</span>
          <Edit label="Change celeiro updates" onClick={() => setDialog("celeiro")} />
        </SettingRow>
        <SettingRow label="Version" description={chosen(c, now)}>
          <span className="font-mono">{c?.version ?? "—"}</span>
          {upgradable && u.celeiro.mode === "manual" && admin && (
            <Button variant="primary" size="sm" onClick={() => setDialog("upgrade")}>
              Update to {upgradable}
            </Button>
          )}
        </SettingRow>
        {manual.length > 0 && (
          <p className="text-sm text-kumo-subtle">
            <span className="font-mono">{manual.map((n) => n.node).join(", ")}</span> {manual.length === 1 ? "does" : "do"} not update celeiro itself (Docker, or installed by hand, without CELEIRO_INSTALL_DIR): install
            new releases there.
          </p>
        )}
      </SettingsSection>

      <SettingsSection id="system" title="System workers" badge={<Badge variant={(u.system ?? "auto") === "auto" ? "primary" : "secondary"}>{(u.system ?? "auto") === "auto" ? "Automatic" : "Off"}</Badge>}>
        {u.system === "off" && <Discouraged>The dashboard falls behind celeiro&apos;s API, and Kitesurf behind its fixes.</Discouraged>}
        <SettingRow label="Updates" description="The cluster's own workers that celeiro installed. Their hosts, labels and vars stay as you set them; each keeps its last three versions.">
          <span>{(u.system ?? "auto") === "auto" ? "Each release, as it comes out" : "Never"}</span>
          <Edit label="Change system worker updates" onClick={() => setDialog("system")} />
        </SettingRow>
        {managed.map((m) => (
          <SettingRow key={m.role} label={m.label} description={m.t ? `${m.follows} ${chosen(m.t, now, false)}` : "Deployed by hand: celeiro does not update it."}>
            {m.t ? (
              <>
                <AppLink href={`/workers/${encodeURIComponent(m.t.worker ?? "")}`} className={`font-mono ${underline}`}>
                  {m.t.worker}
                </AppLink>
                <span className="text-kumo-subtle">
                  {m.source} <span className="font-mono">{m.t.version}</span>
                </span>
              </>
            ) : (
              <span className="text-kumo-subtle">Not managed</span>
            )}
          </SettingRow>
        ))}
      </SettingsSection>

      <SettingsSection id="source" title="Source">
        <SettingRow label="Releases from" description="A mirror of github.com (Artifactory, Nexus) for a cluster without internet access. Nodes otherwise reach github.com and release-assets.githubusercontent.com.">
          <span className="font-mono">{u.mirror ?? "github.com"}</span>
          {!u.mirror && <Badge variant="secondary">Default</Badge>}
          <Edit label="Change the mirror" onClick={() => setDialog("mirror")} />
        </SettingRow>
      </SettingsSection>

      <SettingsSection id="nodes" title="Nodes" badge={<Badge variant="secondary">{nodes.length}</Badge>}>
        <DataTable
          head={
            <>
              <Table.Head>Node</Table.Head>
              <Table.Head>celeiro</Table.Head>
              <Table.Head>workerd</Table.Head>
              <Table.Head>Updates celeiro</Table.Head>
            </>
          }
        >
          {nodes.map((n) => (
            <Table.Row key={n.node}>
              <Table.Cell className="font-mono">{n.node}</Table.Cell>
              <Table.Cell>
                <Version v={n.celeiro_version} target={c?.version} />
              </Table.Cell>
              <Table.Cell>
                <Version v={n.workerd_version} target={u.workerd.mode === "off" ? undefined : w?.version} />
              </Table.Cell>
              <Table.Cell>{n.self_update ? <Status tone="ok">Itself</Status> : <span className="text-kumo-subtle">By hand</span>}</Table.Cell>
            </Table.Row>
          ))}
        </DataTable>
      </SettingsSection>

      {refused.length > 0 && (
        <SettingsSection id="refused" title="Refused versions" badge={<Badge variant="secondary">{refused.length}</Badge>}>
          <DataTable
            head={
              <>
                <Table.Head>Version</Table.Head>
                <Table.Head>Refused by</Table.Head>
                <Table.Head>Why</Table.Head>
                <Table.Head className="text-right">When</Table.Head>
              </>
            }
          >
            {refused.map((f) => (
              <Table.Row key={f.what + f.version}>
                <Table.Cell className="whitespace-nowrap">
                  {f.what} <span className="font-mono">{f.version}</span>
                </Table.Cell>
                <Table.Cell className="font-mono">{f.node}</Table.Cell>
                <Table.Cell className="max-w-md truncate text-kumo-subtle" title={f.error}>
                  {headline(f.error)}
                </Table.Cell>
                <Table.Cell className="text-right whitespace-nowrap text-kumo-subtle">{ago(f.at_ms, now)}</Table.Cell>
              </Table.Row>
            ))}
          </DataTable>
          <p className="text-sm text-kumo-subtle">No node takes these again; the cluster waits for the next release.</p>
        </SettingsSection>
      )}

      <WorkerdDialog open={dialog === "workerd"} current={u} onClose={() => setDialog(null)} />
      <CeleiroDialog open={dialog === "celeiro"} current={u} latest={c?.latest} onClose={() => setDialog(null)} />
      <SystemDialog open={dialog === "system"} current={u} onClose={() => setDialog(null)} />
      <MirrorDialog open={dialog === "mirror"} current={u} onClose={() => setDialog(null)} />
      <UpgradeConfirm open={dialog === "upgrade"} current={u} from={c?.version} to={upgradable} nodes={nodes.length} onClose={() => setDialog(null)} />
    </SettingsLayout>
  );
}

/** A node's version, with a dot: on the target, or on its way. */
function Version({ v, target }: { v?: string; target?: string }) {
  if (!v) return <span className="text-kumo-subtle">—</span>;
  if (!target || v === target) return <span className="font-mono">{v}</span>;
  return (
    <span className="inline-flex items-center gap-2">
      <span className="font-mono">{v}</span>
      <span className="text-sm text-kumo-subtle">→ {target}</span>
    </span>
  );
}

function WorkerdDialog({ open, current, onClose }: { open: boolean; current: UpdateSettings; onClose: () => void }) {
  const { save, busy } = useSave();
  const [mode, setMode] = useState(current.workerd.mode);
  const [version, setVersion] = useState("");
  useEffect(() => {
    if (open) {
      setMode(current.workerd.mode);
      setVersion(current.workerd.version ?? "");
    }
  }, [open, current]);
  const v = version.trim();
  const submit = () => save({ updates: { ...current, workerd: { mode, ...(mode === "pinned" && { version: v }) } } }, "Saved; nodes act on it at their next check", onClose);
  return (
    <FormDialog open={open} onClose={onClose} title="workerd updates" action="Save" onSubmit={submit} valid={mode !== "pinned" || WORKERD_VERSION.test(v)} busy={busy}>
      <Radio.Group legend="Run" appearance="card" value={mode} onValueChange={(m) => setMode(m as typeof mode)}>
        <Radio.Item value="auto" label="Each release, automatically" description="Nodes check every 10 minutes and take a new release in turn. Recommended." />
        <Radio.Item value="pinned" label="One version" description="Nodes move to it, and stay." />
        <Radio.Item value="off" label="The installed one" description="Each node runs the workerd it was installed with." />
      </Radio.Group>
      {mode === "pinned" && <Input label="Version" className="w-full font-mono" placeholder="1.20261216.1" value={version} onChange={(e) => setVersion(e.target.value)} description="As workerd's releases name it." autoFocus />}
      {mode !== "auto" && <Discouraged>workerd is updated constantly, V8&apos;s security fixes with it, for a reason; celeiro should follow it.</Discouraged>}
    </FormDialog>
  );
}

function CeleiroDialog({ open, current, latest, onClose }: { open: boolean; current: UpdateSettings; latest?: string; onClose: () => void }) {
  const { save, busy } = useSave();
  const [mode, setMode] = useState(current.celeiro.mode);
  useEffect(() => {
    if (open) setMode(current.celeiro.mode);
  }, [open, current]);
  const submit = () => save({ updates: { ...current, celeiro: { ...current.celeiro, mode } } }, "Saved; nodes act on it at their next check", onClose);
  return (
    <FormDialog open={open} onClose={onClose} title="celeiro updates" action="Save" onSubmit={submit} busy={busy}>
      <Radio.Group legend="Move to a new release" appearance="card" value={mode} onValueChange={(m) => setMode(m as typeof mode)}>
        <Radio.Item value="manual" label="When I pick it" description={`The dashboard offers each release${latest ? ` (latest: ${latest})` : ""}; nothing moves until you pick one.`} />
        <Radio.Item value="auto" label="Automatically" description="Nodes take each release in turn, as it comes out." />
        <Radio.Item value="off" label="Never" description="Something else installs celeiro: an image, a package." />
      </Radio.Group>
      {mode === "off" && <Discouraged>Nodes miss celeiro&apos;s fixes until something else installs a new release.</Discouraged>}
    </FormDialog>
  );
}

function SystemDialog({ open, current, onClose }: { open: boolean; current: UpdateSettings; onClose: () => void }) {
  const { save, busy } = useSave();
  const [mode, setMode] = useState(current.system ?? "auto");
  useEffect(() => {
    if (open) setMode(current.system ?? "auto");
  }, [open, current]);
  const { system: _, ...rest } = current;
  const submit = () => save({ updates: { ...rest, ...(mode === "off" && { system: "off" as const }) } }, "Saved; the first node acts on it at its next check", onClose);
  return (
    <FormDialog open={open} onClose={onClose} title="System worker updates" action="Save" onSubmit={submit} busy={busy}>
      <Radio.Group legend="Update the dashboard and the browser worker" appearance="card" value={mode} onValueChange={(m) => setMode(m as typeof mode)}>
        <Radio.Item value="auto" label="Each release, automatically" description="The dashboard with each celeiro; Kitesurf with each of its releases, rolled back if workerd refuses it. Recommended." />
        <Radio.Item value="off" label="Never" description="They stay on the version they have." />
      </Radio.Group>
      {mode === "off" && <Discouraged>The dashboard falls behind celeiro&apos;s API, and Kitesurf behind its fixes.</Discouraged>}
    </FormDialog>
  );
}

function MirrorDialog({ open, current, onClose }: { open: boolean; current: UpdateSettings; onClose: () => void }) {
  const { save, busy } = useSave();
  const [url, setUrl] = useState("");
  useEffect(() => {
    if (open) setUrl(current.mirror ?? "");
  }, [open, current]);
  const m = url.trim().replace(/\/+$/, "");
  const { mirror: _, ...rest } = current;
  const submit = () => save({ updates: { ...rest, ...(m && { mirror: m }) } }, m ? `Releases now come from ${m}` : "Releases now come from github.com", onClose);
  return (
    <FormDialog open={open} onClose={onClose} title="Where releases come from" action="Save" onSubmit={submit} valid={!m || URL_RE.test(m)} busy={busy}>
      <Input
        label="Mirror of github.com"
        className="w-full font-mono"
        placeholder="https://github.com"
        value={url}
        onChange={(e) => setUrl(e.target.value)}
        description="Empty for github.com. It must serve <owner>/<repo>/releases/latest and …/releases/download/… as GitHub does, for cloudflare/workerd and corrreia/celeiro."
        autoFocus
      />
    </FormDialog>
  );
}

function UpgradeConfirm({ open, current, from, to, nodes, onClose }: { open: boolean; current: UpdateSettings; from?: string; to?: string; nodes: number; onClose: () => void }) {
  const { save, busy } = useSave();
  return (
    <Confirm
      open={open}
      onClose={onClose}
      title={`Update to celeiro ${to}`}
      action={`Update to ${to}`}
      destructive={false}
      busy={busy}
      onConfirm={() => to && save({ updates: { ...current, celeiro: { mode: "manual", version: to } } }, `The cluster moves to celeiro ${to}, one node at a time`, onClose)}
    >
      The {nodes} node{nodes === 1 ? "" : "s"} move from {from} to {to} one at a time: each drains, hands its Durable Objects over and restarts on it. If the first does not become ready, it goes back and the
      others stay. A release can change what is in the bucket, so there is no going back to {from}.
    </Confirm>
  );
}

/* ---------- Observability ---------- */

const BLANK: OtlpSettings = { endpoint: "", traces: true, logs: true, metrics: true, metrics_interval_s: 30 };

export function ObservabilitySettings() {
  const { settings, save, busy } = useSave();
  const state = useClusterState();
  const [dialog, setDialog] = useState<"otlp" | "headers" | "off" | null>(null);
  const admin = useAdmin();
  if (!settings || !state.data) return <Body />;
  const o = settings.otlp;
  const nodes = live(state.data.nodes);
  const toggle = (k: "traces" | "logs" | "metrics", v: boolean) => o && save({ otlp: { ...o, [k]: v } }, `${k[0].toUpperCase()}${k.slice(1)} ${v ? "on" : "off"}; nodes pick it up within 15 seconds`);

  return (
    <SettingsLayout
      sections={[
        { id: "otlp", label: "OpenTelemetry" },
        { id: "headers", label: "Headers" },
        { id: "exports", label: "Exports by node" },
      ]}
    >
      <SettingsSection
        id="otlp"
        title="OpenTelemetry"
        badge={o ? <Badge variant="primary">On</Badge> : <Badge variant="secondary">Off</Badge>}
        action={
          admin &&
          (o ? (
            <Button variant="secondary-destructive" onClick={() => setDialog("off")}>
              Turn off
            </Button>
          ) : (
            <Button variant="primary" onClick={() => setDialog("otlp")}>
              Set up
            </Button>
          ))
        }
      >
        <p className="text-base text-kumo-subtle">
          Every node pushes to a collector over OTLP/HTTP (JSON): the traces and logs of its own workerd and its own metrics, so each arrives once; one node also pushes the cluster&apos;s metrics.
        </p>
        <SettingRow label="Endpoint" description="As OTEL_EXPORTER_OTLP_ENDPOINT: signals go to <endpoint>/v1/traces, /v1/logs and /v1/metrics.">
          {o ? <span className="font-mono">{o.endpoint}</span> : <span className="text-kumo-subtle">Not set</span>}
          <Edit label="Change the collector" onClick={() => setDialog("otlp")} />
        </SettingRow>
        <SettingRow label="Traces" description="A span for every invocation and binding call, from workerd.">
          <Switch aria-label="Traces" checked={o?.traces ?? false} disabled={!o || !admin || busy} onCheckedChange={(v) => toggle("traces", v)} />
        </SettingRow>
        <SettingRow label="Logs" description="The invocations' console calls and uncaught exceptions, with their trace ids.">
          <Switch aria-label="Logs" checked={o?.logs ?? false} disabled={!o || !admin || busy} onCheckedChange={(v) => toggle("logs", v)} />
        </SettingRow>
        <SettingRow label="Metrics" description="celeiro's series: each node its own, one node the cluster's.">
          <Switch aria-label="Metrics" checked={o?.metrics ?? false} disabled={!o || !admin || busy} onCheckedChange={(v) => toggle("metrics", v)} />
        </SettingRow>
        <SettingRow label="Metrics interval" description="Seconds between pushes.">
          <span className="tabular-nums">{o ? `${o.metrics_interval_s} s` : "—"}</span>
          {o && <Edit label="Change the metrics interval" onClick={() => setDialog("otlp")} />}
        </SettingRow>
      </SettingsSection>

      <SettingsSection
        id="headers"
        title="Headers"
        badge={<Badge variant="secondary">{o?.headers?.length ?? 0}</Badge>}
        action={
          admin &&
          o && (
            <Button icon={o.headers?.length ? PencilSimpleIcon : PlusIcon} onClick={() => setDialog("headers")}>
              {o.headers?.length ? "Replace headers" : "Add headers"}
            </Button>
          )
        }
      >
        <DataTable
          head={
            <>
              <Table.Head className="w-64">Name</Table.Head>
              <Table.Head>Value</Table.Head>
            </>
          }
        >
          {(o?.headers ?? []).map((h) => (
            <Table.Row key={h}>
              <Table.Cell className="font-mono">{h}</Table.Cell>
              <Table.Cell className="text-kumo-subtle italic">Value encrypted</Table.Cell>
            </Table.Row>
          ))}
          {!o?.headers?.length && (
            <Table.Row>
              <Table.Cell colSpan={2} className="text-kumo-subtle">
                No headers.
              </Table.Cell>
            </Table.Row>
          )}
        </DataTable>
        <p className="text-sm text-kumo-subtle">Credentials for the collector, such as authorization. Sealed under the cluster&apos;s KMS key like workers&apos; secrets; their values never come back.</p>
      </SettingsSection>

      <SettingsSection id="exports" title="Exports by node">
        <DataTable
          head={
            <>
              <Table.Head>Node</Table.Head>
              <Table.Head className="text-right">Sent</Table.Head>
              <Table.Head className="text-right">Failed</Table.Head>
              <Table.Head className="text-right">Dropped</Table.Head>
            </>
          }
        >
          {nodes.map((n) => (
            <Table.Row key={n.node}>
              <Table.Cell className="font-mono">{n.node}</Table.Cell>
              <Table.Cell className="text-right tabular-nums">{n.otlp ? compact(n.otlp.sent) : "—"}</Table.Cell>
              <Table.Cell className={`text-right tabular-nums ${n.otlp?.failed ? "text-kumo-danger" : ""}`}>{n.otlp ? compact(n.otlp.failed) : "—"}</Table.Cell>
              <Table.Cell className="text-right tabular-nums">{n.otlp ? compact(n.otlp.dropped) : "—"}</Table.Cell>
            </Table.Row>
          ))}
        </DataTable>
        <p className="text-sm text-kumo-subtle">Since each node started. Failed: the collector refused an export or couldn&apos;t be reached. Dropped: too many exports were on their way. Nothing is retried.</p>
      </SettingsSection>

      <OtlpDialog open={dialog === "otlp"} current={o} onClose={() => setDialog(null)} />
      <HeadersDialog open={dialog === "headers"} current={o} onClose={() => setDialog(null)} />
      <Confirm
        open={dialog === "off"}
        onClose={() => setDialog(null)}
        title="Turn off OpenTelemetry"
        action="Turn off"
        busy={busy}
        onConfirm={() => save({ otlp: undefined }, "Nodes stop exporting within 15 seconds", () => setDialog(null))}
      >
        Nodes stop sending traces, logs and metrics to {o?.endpoint}, and its headers are deleted. The dashboard keeps its own figures.
      </Confirm>
    </SettingsLayout>
  );
}

function OtlpDialog({ open, current, onClose }: { open: boolean; current?: OtlpSettings; onClose: () => void }) {
  const { save, busy } = useSave();
  const [o, setO] = useState<OtlpSettings>(BLANK);
  useEffect(() => {
    if (open) setO(current ?? BLANK);
  }, [open, current]);
  const endpoint = o.endpoint.trim();
  const valid = URL_RE.test(endpoint) && o.metrics_interval_s >= 5 && o.metrics_interval_s <= 3600;
  return (
    <FormDialog
      open={open}
      onClose={onClose}
      title={current ? "Change the collector" : "Set up OpenTelemetry"}
      action="Save"
      valid={valid}
      busy={busy}
      onSubmit={() => save({ otlp: { ...o, endpoint } }, "Saved; every node picks it up within 15 seconds", onClose)}
    >
      <Input label="Endpoint" className="w-full font-mono" placeholder="https://otel.example.com:4318" value={o.endpoint} onChange={(e) => setO({ ...o, endpoint: e.target.value })} description="Signals go to <endpoint>/v1/traces, /v1/logs and /v1/metrics." autoFocus />
      <Input label="Metrics interval (seconds)" type="number" className="w-32" min={5} max={3600} value={o.metrics_interval_s} onChange={(e) => setO({ ...o, metrics_interval_s: Number(e.target.value) })} description="5 to 3600." />
    </FormDialog>
  );
}

function HeadersDialog({ open, current, onClose }: { open: boolean; current?: OtlpSettings; onClose: () => void }) {
  const { save, busy } = useSave();
  const [rows, setRows] = useState<{ name: string; value: string }[]>([]);
  useEffect(() => {
    if (open) setRows([{ name: "", value: "" }]);
  }, [open]);
  const valid = rows.every((h) => !h.name || /^[A-Za-z0-9!#$%&'*+.^_`|~-]+$/.test(h.name));
  const filled = rows.filter((h) => h.name.trim());
  return (
    <FormDialog
      open={open}
      onClose={onClose}
      title="Collector headers"
      action={filled.length ? "Save" : "Remove all"}
      size="lg"
      valid={valid && !!current}
      busy={busy}
      onSubmit={() =>
        current &&
        save(
          { otlp: current, otlp_headers: Object.fromEntries(filled.map((h) => [h.name.trim().toLowerCase(), h.value])) },
          filled.length ? "Headers saved; every node picks them up within 15 seconds" : "Headers removed",
          onClose,
        )
      }
    >
      <p className="text-sm text-kumo-subtle">These replace the {current?.headers?.length ?? 0} stored now. Values are sealed and never shown again.</p>
      {rows.map((h, i) => (
        <div key={i} className="flex items-end gap-2">
          <Input label={i === 0 ? "Name" : undefined} aria-label="Header name" className="w-56 font-mono" placeholder="authorization" value={h.name} onChange={(e) => setRows(rows.map((x, j) => (j === i ? { ...x, name: e.target.value } : x)))} />
          <div className="grow">
            <SensitiveInput label={i === 0 ? "Value" : undefined} aria-label="Header value" className="w-full" value={h.value} autoComplete="off" onChange={(e) => setRows(rows.map((x, j) => (j === i ? { ...x, value: e.target.value } : x)))} />
          </div>
          <Button variant="secondary-destructive" shape="square" icon={TrashIcon} aria-label="Remove header" onClick={() => setRows(rows.filter((_, j) => j !== i))} />
        </div>
      ))}
      <div>
        <Button icon={PlusIcon} onClick={() => setRows([...rows, { name: "", value: "" }])}>
          Add header
        </Button>
      </div>
    </FormDialog>
  );
}
