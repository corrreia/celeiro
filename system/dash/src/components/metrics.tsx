// Metric cells and chart cards, laid out as the Cloudflare analytics are.

import type { ReactNode } from "react";
import { LayerCard } from "@cloudflare/kumo";
import type { Series } from "../../shared/types";
import { compact, latency, percent } from "../format";
import { Spark, colors, useDark } from "./charts";
import { Change, Loading, cn } from "./ui";

/** One metric: a label, its value with the change, and a trend underneath. */
export function Metric({ title, value, change, spark, sparkColor, loading, className }: { title: string; value: ReactNode; change?: ReactNode; spark?: number[]; sparkColor?: string; loading?: boolean; className?: string }) {
  const dark = useDark();
  return (
    <div className={cn("flex min-w-0 flex-col p-4", className)}>
      <div className="text-sm text-kumo-subtle">{title}</div>
      {loading ? (
        <Loading lines={1} />
      ) : (
        <div className="mt-1 flex items-baseline gap-2">
          <span className="text-2xl leading-tight font-semibold text-kumo-default tabular-nums">{value}</span>
          {change}
        </div>
      )}
      {spark && (
        <div className="mt-auto pt-3">
          {spark.some((v) => v) ? <Spark values={spark} color={sparkColor ?? colors(dark).volume} /> : <div className="flex h-8 items-end text-sm text-kumo-inactive">No data</div>}
        </div>
      )}
    </div>
  );
}

/** Requests, 5xx and p95 in one card split by lines, as the Worker overview's metrics. */
export function KeyMetrics({ series, loading }: { series?: Series; loading: boolean }) {
  const dark = useDark();
  const t = series?.totals;
  const p = series?.previous;
  const pts = series?.points ?? [];
  return (
    <div className="grid grid-cols-1 divide-kumo-line sm:grid-cols-3 sm:divide-x">
      <Metric title="Requests" loading={loading} value={t ? compact(t.requests) : "—"} change={t && <Change now={t.requests} before={p?.requests} />} spark={pts.map((x) => x.requests)} />
      <Metric
        title="5xx responses"
        loading={loading}
        value={t ? (t.s5 ? `${compact(t.s5)} · ${percent(t.s5, t.requests)}` : "0") : "—"}
        change={t && <Change now={t.s5} before={p?.s5} good="down" />}
        spark={pts.map((x) => x.s5)}
        sparkColor={colors(dark).red}
      />
      <Metric title="Latency p95" loading={loading} value={latency(t?.p95)} spark={pts.map((x) => (x.p95 === Infinity ? 10000 : (x.p95 ?? 0)))} sparkColor={colors(dark).yellow} />
    </div>
  );
}

/** A chart card: its title, the headline value and change when given, the legend, then the chart. */
export function ChartCard({ title, value, change, legend, children }: { title: string; value?: ReactNode; change?: ReactNode; legend?: ReactNode; children: ReactNode }) {
  return (
    <LayerCard>
      <LayerCard.Primary className="flex flex-col gap-2">
        <div className={value != null ? "text-sm text-kumo-subtle" : "text-base font-medium"}>{title}</div>
        {value != null && (
          <div className="flex items-baseline gap-2">
            <span className="text-2xl leading-tight font-semibold tabular-nums">{value}</span>
            {change}
          </div>
        )}
        {legend}
        {children}
      </LayerCard.Primary>
    </LayerCard>
  );
}
