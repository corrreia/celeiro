// The cluster's settings (SYS `settings`, kept in the bucket at
// cluster/settings.json): every node reads them, so they don't live here.

import { useEffect, useState } from "react";
import { PlusIcon, TrashIcon } from "@phosphor-icons/react";
import { Badge, Button, Input, SensitiveInput, Switch, Table } from "@cloudflare/kumo";
import type { OtlpSettings } from "../../shared/types";
import { useClusterState, usePutSettings, useSettings } from "../api";
import { AsideSection, Confirm, DataTable, ListPage, Loading, SettingRow, SettingsSection, docs, useToast } from "../components/ui";
import { compact } from "../format";

const BLANK: OtlpSettings = { endpoint: "", traces: true, logs: true, metrics: true, metrics_interval_s: 30 };

export function ClusterSettings() {
  const settings = useSettings();
  const put = usePutSettings();
  const toast = useToast();
  const saved = settings.data?.otlp;
  const [o, setO] = useState<OtlpSettings>(BLANK);
  // Header values are write-only: null keeps the ones stored.
  const [headers, setHeaders] = useState<{ name: string; value: string }[] | null>(null);
  const [turningOff, setTurningOff] = useState(false);
  useEffect(() => {
    if (settings.data) {
      setO(settings.data.otlp ?? BLANK);
      setHeaders(null);
    }
  }, [settings.data]);

  const validUrl = /^https?:\/\/[^\s/?#]+[^\s?#]*$/.test(o.endpoint);
  const validInterval = o.metrics_interval_s >= 5 && o.metrics_interval_s <= 3600;
  const validHeaders = (headers ?? []).every((h) => /^[A-Za-z0-9!#$%&'*+.^_`|~-]+$/.test(h.name));
  const base = saved ?? BLANK;
  const keys = ["endpoint", "traces", "logs", "metrics", "metrics_interval_s"] as const;
  const dirty = keys.some((k) => base[k] !== o[k]) || headers !== null;
  const save = () =>
    put.mutate(
      {
        otlp: { ...o, endpoint: o.endpoint.trim() },
        // A put replaces every setting: keep the ones this page doesn't edit.
        browser: settings.data?.browser,
        ...(headers !== null && { otlp_headers: Object.fromEntries(headers.filter((h) => h.name).map((h) => [h.name.toLowerCase(), h.value])) }),
      },
      { onSuccess: () => toast("Saved; every node picks it up within 15 seconds"), onError: (e) => toast(e.message, true) },
    );

  return (
    <ListPage
      title="Cluster settings"
      docsHref={docs("metrics.md")}
      description="Kept in the bucket and read by every node, so they don't depend on this dashboard: the CLI (celeiro settings) and env.SYS change the same ones."
      aside={<ExportStatus />}
    >
      {!settings.data ? (
        <Loading lines={6} />
      ) : (
        <div className="grid gap-10">
          <SettingsSection
            id="otlp"
            title="OpenTelemetry"
            badge={saved ? <Badge variant="primary">On</Badge> : <Badge variant="secondary">Off</Badge>}
            action={
              saved && (
                <Button variant="secondary-destructive" onClick={() => setTurningOff(true)}>
                  Turn off
                </Button>
              )
            }
          >
            <p className="text-base text-kumo-subtle">
              Every node pushes to this collector over OTLP/HTTP (JSON): the traces and logs of its own workerd and its own metrics, so each arrives once; one node also pushes the
              cluster's metrics (what is deployed, the bucket, which nodes are up).
            </p>
            <SettingRow label="Endpoint" description="As OTEL_EXPORTER_OTLP_ENDPOINT: signals go to <endpoint>/v1/traces, /v1/logs and /v1/metrics.">
              <Input aria-label="Endpoint" className="w-96 font-mono" placeholder="https://otel.example.com:4318" value={o.endpoint} onChange={(e) => setO({ ...o, endpoint: e.target.value })} />
            </SettingRow>
            <SettingRow label="Traces" description="A span for every invocation and binding call, from workerd.">
              <Switch aria-label="Traces" checked={o.traces} onCheckedChange={(v) => setO({ ...o, traces: v })} />
            </SettingRow>
            <SettingRow label="Logs" description="The invocations' console calls and uncaught exceptions, with their trace ids.">
              <Switch aria-label="Logs" checked={o.logs} onCheckedChange={(v) => setO({ ...o, logs: v })} />
            </SettingRow>
            <SettingRow label="Metrics" description="celeiro's series: each node its own, one node the cluster's.">
              <Switch aria-label="Metrics" checked={o.metrics} onCheckedChange={(v) => setO({ ...o, metrics: v })} />
            </SettingRow>
            <SettingRow label="Metrics interval" description="Seconds between pushes, 5 to 3600.">
              <Input aria-label="Metrics interval" type="number" className="w-24" min={5} max={3600} value={o.metrics_interval_s} onChange={(e) => setO({ ...o, metrics_interval_s: Number(e.target.value) })} />
            </SettingRow>
          </SettingsSection>

          <SettingsSection
            id="headers"
            title="Headers"
            badge={<Badge variant="secondary">{headers ? headers.length : (saved?.headers?.length ?? 0)}</Badge>}
            action={
              <Button icon={PlusIcon} onClick={() => setHeaders([...(headers ?? []), { name: "", value: "" }])}>
                {headers === null && saved?.headers?.length ? "Replace headers" : "Add header"}
              </Button>
            }
          >
            <DataTable
              head={
                <>
                  <Table.Head className="w-64">Name</Table.Head>
                  <Table.Head>Value</Table.Head>
                  <Table.Head className="w-16" />
                </>
              }
            >
              {headers === null &&
                (saved?.headers ?? []).map((h) => (
                  <Table.Row key={h}>
                    <Table.Cell className="font-mono">{h}</Table.Cell>
                    <Table.Cell className="text-kumo-subtle italic">Value encrypted</Table.Cell>
                    <Table.Cell />
                  </Table.Row>
                ))}
              {headers?.map((h, i) => (
                <Table.Row key={i}>
                  <Table.Cell>
                    <Input aria-label="Header name" className="w-full font-mono" placeholder="authorization" value={h.name} onChange={(e) => setHeaders(headers.map((x, j) => (j === i ? { ...x, name: e.target.value } : x)))} />
                  </Table.Cell>
                  <Table.Cell>
                    <SensitiveInput aria-label="Header value" className="w-full" value={h.value} autoComplete="off" onChange={(e) => setHeaders(headers.map((x, j) => (j === i ? { ...x, value: e.target.value } : x)))} />
                  </Table.Cell>
                  <Table.Cell className="text-right">
                    <Button size="sm" variant="secondary-destructive" shape="square" icon={TrashIcon} aria-label="Remove header" onClick={() => setHeaders(headers.filter((_, j) => j !== i))} />
                  </Table.Cell>
                </Table.Row>
              ))}
              {((headers === null && !saved?.headers?.length) || headers?.length === 0) && (
                <Table.Row>
                  <Table.Cell colSpan={3} className="text-kumo-subtle">
                    {headers === null ? "No headers." : "No headers: saving removes the ones stored."}
                  </Table.Cell>
                </Table.Row>
              )}
            </DataTable>
            <p className="text-sm text-kumo-subtle">Credentials for the collector, such as authorization. Sealed under the cluster&apos;s KMS key like workers&apos; secrets; their values never come back. Saving new ones replaces them all.</p>
          </SettingsSection>

          <div className="flex justify-end gap-3">
            <Button
              variant="secondary"
              disabled={!dirty}
              onClick={() => {
                setO(saved ?? BLANK);
                setHeaders(null);
              }}
            >
              Discard
            </Button>
            <Button variant="primary" disabled={!dirty || !validUrl || !validInterval || !validHeaders} loading={put.isPending} onClick={save}>
              Save
            </Button>
          </div>
        </div>
      )}
      <Confirm
        open={turningOff}
        onClose={() => setTurningOff(false)}
        title="Turn off OpenTelemetry"
        action="Turn off"
        busy={put.isPending}
        onConfirm={() =>
          put.mutate(
            { otlp: undefined, browser: settings.data?.browser },
            { onSuccess: () => toast("Nodes stop exporting within 15 seconds"), onError: (e) => toast(e.message, true), onSettled: () => setTurningOff(false) },
          )
        }
      >
        Nodes stop sending traces, logs and metrics to {saved?.endpoint}, and its headers are deleted. The dashboard keeps its own figures.
      </Confirm>
    </ListPage>
  );
}

/** Each node's exports since it started, from its heartbeat. */
function ExportStatus() {
  const nodes = (useClusterState().data?.nodes ?? []).filter((n) => !n.stale);
  return (
    <AsideSection title="Exports by node">
      <div className="grid gap-2 text-base">
        {nodes.map((n) => (
          <div key={n.node} className="flex items-baseline justify-between gap-3 border-b border-dashed border-kumo-line py-2 last:border-b-0">
            <span className="font-mono">{n.node}</span>
            <span className="text-kumo-subtle tabular-nums">
              {!n.otlp ? "—" : `${compact(n.otlp.sent)} sent · ${compact(n.otlp.failed)} failed · ${compact(n.otlp.dropped)} dropped`}
            </span>
          </div>
        ))}
        {!nodes.length && <span className="text-kumo-subtle">No nodes.</span>}
      </div>
      <p className="text-base text-kumo-subtle">Failed: the collector refused an export or couldn&apos;t be reached. Dropped: too many exports were on their way. Nothing is retried.</p>
    </AsideSection>
  );
}
