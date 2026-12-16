// Charts over a request series (shared/types.ts Series), with Kumo's
// TimeseriesChart (Apache ECharts underneath).

import { useEffect, useState } from "react";
import * as echarts from "echarts/core";
import { BarChart, LineChart } from "echarts/charts";
import { AriaComponent, GridComponent, MarkAreaComponent, MarkLineComponent, TooltipComponent } from "echarts/components";
import { CanvasRenderer } from "echarts/renderers";
import { TimeseriesChart } from "@cloudflare/kumo";
import type { Point, Range } from "../../shared/types";
import { compact, latency } from "../format";

echarts.use([LineChart, BarChart, GridComponent, TooltipComponent, MarkLineComponent, MarkAreaComponent, AriaComponent, CanvasRenderer]);

/** Whether the page is dark, following the theme toggle (data-mode on <html>). */
export function useDark() {
  const read = () => document.documentElement.dataset.mode === "dark";
  const [dark, setDark] = useState(read);
  useEffect(() => {
    const o = new MutationObserver(() => setDark(read()));
    o.observe(document.documentElement, { attributes: true, attributeFilter: ["data-mode"] });
    return () => o.disconnect();
  }, []);
  return dark;
}

/**
 * Series colours, checked with the dataviz validator against each mode's
 * card surface: status classes blue, aqua, violet, red; quantiles blue,
 * yellow, violet. Requests are celeiro's yellow.
 */
const PALETTE = {
  light: { volume: "#c99400", blue: "#257de0", aqua: "#00b894", yellow: "#c99400", violet: "#6a4ce2", red: "#ec4647" },
  dark: { volume: "#f2b705", blue: "#338ced", aqua: "#00a888", yellow: "#d28e05", violet: "#9887ef", red: "#eb6263" },
};
export const colors = (dark: boolean) => PALETTE[dark ? "dark" : "light"];

function tick(range: Range) {
  return (t: number) =>
    range === "7d"
      ? new Date(t).toLocaleDateString(undefined, { weekday: "short", day: "numeric" })
      : new Date(t).toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" });
}

const stamp = (step: number) => (t: number) => {
  const time = (d: number) => new Date(d).toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" });
  return `${new Date(t).toLocaleDateString(undefined, { month: "short", day: "numeric" })}, ${time(t)} – ${time(t + step)}`;
};

/** The last step is still filling: mark it incomplete rather than show a drop. */
const incomplete = (points: Point[]) => (points.length ? { after: points[points.length - 1].t } : undefined);

type Props = { points: Point[]; range: Range; step: number; height?: number; loading?: boolean };

/** Cloudflare's chart legend: a round dot, the series, and its total when given. */
export function Legend({ items }: { items: { label: string; color: string; value?: string }[] }) {
  return (
    <div className="flex flex-wrap gap-x-4 gap-y-1 text-sm">
      {items.map((i) => (
        <span key={i.label} className="inline-flex items-center gap-1.5">
          <span className="size-2.5 rounded-full" style={{ background: i.color }} />
          <span className="text-kumo-subtle">{i.label}</span>
          {i.value && <span className="font-medium tabular-nums">{i.value}</span>}
        </span>
      ))}
    </div>
  );
}

export function RequestsChart({ points, range, step, height = 240, loading }: Props) {
  const dark = useDark();
  return (
    <TimeseriesChart
      echarts={echarts}
      isDarkMode={dark}
      loading={loading}
      height={height}
      gradient
      data={[{ name: "Requests", color: colors(dark).volume, data: points.map((p) => [p.t, p.requests]) }]}
      incomplete={incomplete(points)}
      yAxisMinInterval={1}
      xAxisTickFormat={tick(range)}
      yAxisTickFormat={compact}
      tooltipValueFormat={(v) => v.toLocaleString()}
      tooltipTimestampFormat={stamp(step)}
      ariaDescription="Requests served per interval"
    />
  );
}

export const statusSeries = (dark: boolean) => {
  const c = colors(dark);
  return [
    { key: "s2", label: "2xx", color: c.blue },
    { key: "s3", label: "3xx", color: c.aqua },
    { key: "s4", label: "4xx", color: c.violet },
    { key: "s5", label: "5xx", color: c.red },
  ] as const;
};

export function StatusChart({ points, range, step, height = 240, loading }: Props) {
  const dark = useDark();
  return (
    <TimeseriesChart
      echarts={echarts}
      type="bar"
      isDarkMode={dark}
      loading={loading}
      height={height}
      data={statusSeries(dark).map((s) => ({ name: s.label, color: s.color, data: points.map((p) => [p.t, p[s.key]]) }))}
      yAxisMinInterval={1}
      xAxisTickFormat={tick(range)}
      yAxisTickFormat={compact}
      tooltipValueFormat={(v) => v.toLocaleString()}
      tooltipTimestampFormat={stamp(step)}
      ariaDescription="Responses per interval by status class"
    />
  );
}

export const latencySeries = (dark: boolean) => {
  const c = colors(dark);
  return [
    { key: "p50", label: "p50", color: c.blue },
    { key: "p95", label: "p95", color: c.yellow },
    { key: "p99", label: "p99", color: c.violet },
  ] as const;
};

/**
 * Latency quantiles. The router counts requests into buckets, so each value
 * is the bound of the bucket the quantile falls in; over 10 s shows as 10 s.
 */
export function LatencyChart({ points, range, step, height = 260, loading }: Props) {
  const dark = useDark();
  // An interval with no requests has no quantile: null leaves a gap in the
  // line, and keeping every interval keeps the axis on the whole range.
  const value = (v: number | null) => (v === null ? (null as unknown as number) : v === Infinity ? 10000 : v);
  return (
    <TimeseriesChart
      echarts={echarts}
      isDarkMode={dark}
      loading={loading}
      height={height}
      data={latencySeries(dark).map((s) => ({ name: s.label, color: s.color, data: points.map((p) => [p.t, value(p[s.key])]) }))}
      xAxisTickFormat={tick(range)}
      yAxisTickFormat={(v) => (v >= 1000 ? `${v / 1000}s` : `${v}ms`)}
      tooltipValueFormat={(v) => latency(v)}
      tooltipTimestampFormat={stamp(step)}
      ariaDescription="Request duration quantiles per interval"
    />
  );
}

/** A small trend line for metric cards. */
export function Spark({ values, color }: { values: number[]; color: string }) {
  const max = Math.max(...values, 1);
  const w = 100;
  const h = 28;
  const pts = values.map((v, i) => `${(i / Math.max(values.length - 1, 1)) * w},${h - (v / max) * (h - 2) - 1}`).join(" ");
  return (
    <svg viewBox={`0 0 ${w} ${h}`} preserveAspectRatio="none" className="h-8 w-full" aria-hidden>
      <polygon points={`0,${h} ${pts} ${w},${h}`} fill={color} opacity={0.12} />
      <polyline points={pts} fill="none" stroke={color} strokeWidth={1.5} vectorEffect="non-scaling-stroke" />
    </svg>
  );
}
