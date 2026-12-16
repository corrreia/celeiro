// Numbers, sizes and times as the dashboard writes them.

export function compact(n: number): string {
  if (n < 1000) return String(Math.round(n * 10) / 10);
  const units = ["k", "M", "B"];
  let u = -1;
  while (n >= 1000 && u < units.length - 1) {
    n /= 1000;
    u++;
  }
  return (n >= 100 ? n.toFixed(0) : n.toFixed(n >= 10 ? 1 : 2).replace(/\.?0+$/, "")) + units[u];
}

export function bytes(n: number): string {
  if (n < 1024) return `${n} B`;
  const units = ["kB", "MB", "GB", "TB"];
  let u = -1;
  while (n >= 1024 && u < units.length - 1) {
    n /= 1024;
    u++;
  }
  return `${n >= 100 ? n.toFixed(0) : n.toFixed(1)} ${units[u]}`;
}

export function duration(ms: number): string {
  const s = Math.max(0, ms / 1000);
  if (s < 60) return `${Math.floor(s)}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m`;
  if (s < 86400) return `${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m`;
  return `${Math.floor(s / 86400)}d ${Math.floor((s % 86400) / 3600)}h`;
}

export function ago(ms: number | null | undefined, now = Date.now()): string {
  if (!ms) return "—";
  const s = Math.max(0, (now - ms) / 1000);
  if (s < 45) return "just now";
  if (s < 3600) return `${Math.round(s / 60)}m ago`;
  if (s < 86400) return `${Math.round(s / 3600)}h ago`;
  if (s < 86400 * 30) return `${Math.round(s / 86400)}d ago`;
  return new Date(ms).toLocaleDateString();
}

export function latency(ms: number | null | undefined): string {
  if (ms == null) return "—";
  if (ms === Infinity) return "> 10 s";
  return ms >= 1000 ? `≤ ${ms / 1000} s` : `≤ ${ms} ms`;
}

export function percent(part: number, whole: number): string {
  if (!whole) return "0%";
  const p = (part / whole) * 100;
  return `${p < 0.1 && p > 0 ? "<0.1" : p.toFixed(p < 10 ? 2 : 1).replace(/\.?0+$/, "")}%`;
}

/** When a UUIDv7 (a version id) was made: its first 48 bits are Unix milliseconds. */
export function uuidTime(id: string): number | null {
  const hex = id.replace(/-/g, "").slice(0, 12);
  if (id[14] !== "7" || !/^[0-9a-f]{12}$/i.test(hex)) return null;
  return parseInt(hex, 16);
}

export const short = (id: string) => id.slice(0, 8);

/** "1 object", "3 objects", with large counts compacted. */
export const plural = (n: number, word: string) => `${compact(n)} ${word}${n === 1 ? "" : "s"}`;
