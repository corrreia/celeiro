// Requests to the API: Cloudflare's envelope in, its `result` out.

import { CliError, type Config } from "./config.ts";

export interface Call {
  query?: Record<string, string>;
  json?: unknown;
  text?: string;
  form?: FormData;
  /** The whole envelope, not only its result. */
  envelope?: boolean;
}

interface Envelope {
  success?: boolean;
  errors?: { code?: number; message?: string }[];
  result?: unknown;
}

export async function request(c: Config, method: string, url: string, call: Call = {}): Promise<Response> {
  const headers: Record<string, string> = {};
  if (c.token) headers.authorization = `Bearer ${c.token}`;
  let body: string | FormData | undefined;
  if (call.json !== undefined) {
    headers["content-type"] = "application/json";
    body = JSON.stringify(call.json);
  } else if (call.text !== undefined) {
    headers["content-type"] = "text/plain";
    body = call.text;
  } else if (call.form) {
    body = call.form;
  }
  const target = new URL(url);
  for (const [k, v] of Object.entries(call.query ?? {})) target.searchParams.set(k, v);
  try {
    return await fetch(target, { method, headers, body });
  } catch (e) {
    const cause = (e as { cause?: { message?: string } }).cause?.message ?? (e as Error).message;
    throw new CliError(`could not reach ${target.origin}: ${cause}`);
  }
}

export function needLogin(c: Config): asserts c is Config & { api_url: string; token: string } {
  if (!c.api_url || !c.token) throw new CliError("not signed in: run `celeiro login <the API's URL>`, or set CELEIRO_API_URL and CELEIRO_API_TOKEN");
}

/** Calls a path under /client/v4 and returns the result, or the answer's text when it has no envelope. */
export async function api(c: Config, method: string, path: string, call: Call = {}): Promise<unknown> {
  needLogin(c);
  const res = await request(c, method, `${c.api_url}/client/v4${path}`, call);
  const text = await res.text();
  let parsed: unknown;
  try {
    parsed = JSON.parse(text);
  } catch {
    if (!res.ok) throw new CliError(`${method} ${path}: HTTP ${res.status}${text ? `: ${text.slice(0, 200)}` : ""}`);
    return text;
  }
  const env = parsed as Envelope;
  if (!res.ok || env?.success === false) {
    const message = env?.errors?.map((e) => e.message).filter(Boolean).join("; ");
    throw new CliError(message || `${method} ${path}: HTTP ${res.status}`);
  }
  return call.envelope || env?.success === undefined ? parsed : env.result;
}
