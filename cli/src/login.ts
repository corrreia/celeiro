// `celeiro login`: the device flow. The terminal shows a code, a person
// approves it in a browser signed in to the API, and the terminal makes
// itself an API token and keeps that; the session it was given ends there.

import { spawn } from "node:child_process";
import { hostname } from "node:os";
import { parseArgs } from "node:util";
import { api, request } from "./api.ts";
import { CliError, apiUrl, config, configPath, forget, save, stored } from "./config.ts";
import { note, print } from "./io.ts";

const CLIENT = "celeiro-cli";
const GRANT = "urn:ietf:params:oauth:grant-type:device_code";

interface DeviceCode {
  device_code: string;
  user_code: string;
  verification_uri: string;
  verification_uri_complete?: string;
  expires_in: number;
  interval?: number;
}

function open(url: string): void {
  const [cmd, ...args] = process.platform === "darwin" ? ["open", url] : process.platform === "win32" ? ["cmd", "/c", "start", "", url] : ["xdg-open", url];
  try {
    spawn(cmd, args, { stdio: "ignore", detached: true }).on("error", () => {}).unref();
  } catch {
    // The link is printed: the person opens it.
  }
}

async function device(base: string, browser: boolean): Promise<string> {
  const res = await request({}, "POST", `${base}/api/auth/device/code`, { json: { client_id: CLIENT } });
  if (!res.ok) throw new CliError(`${base} did not start a login (HTTP ${res.status}): is it a celeiro API?`);
  const code = (await res.json()) as DeviceCode;
  const link = new URL(code.verification_uri_complete ?? code.verification_uri, base).href;
  note(`Open ${link}\nand approve the code ${code.user_code}`);
  if (browser && process.stderr.isTTY) open(link);
  let wait = (code.interval ?? 5) * 1000;
  const until = Date.now() + code.expires_in * 1000;
  while (Date.now() < until) {
    await new Promise((r) => setTimeout(r, wait));
    const poll = await request({}, "POST", `${base}/api/auth/device/token`, { json: { grant_type: GRANT, device_code: code.device_code, client_id: CLIENT } });
    const body = (await poll.json().catch(() => ({}))) as { access_token?: string; error?: string; error_description?: string };
    if (poll.ok && body.access_token) return body.access_token;
    if (body.error === "slow_down") wait += 5000;
    else if (body.error === "access_denied") throw new CliError("the login was denied");
    else if (body.error === "expired_token") break;
    else if (body.error !== "authorization_pending") throw new CliError(`login failed: ${body.error_description ?? body.error ?? `HTTP ${poll.status}`}`);
  }
  throw new CliError("the code expired before it was approved: run `celeiro login` again");
}

export async function login(argv: string[]): Promise<number> {
  const { values, positionals } = parseArgs({
    args: argv,
    options: { token: { type: "string" }, "no-browser": { type: "boolean" }, help: { type: "boolean", short: "h" } },
    allowPositionals: true,
  });
  if (values.help) {
    print(`celeiro login [url]

  Sign this terminal in to a cluster's API: it prints a code to approve in a
  browser, then keeps an API token of its own in ${configPath()}.

  --token <token>  keep this API token instead (CELEIRO_API_TOKEN works without a login)
  --no-browser     only print the link`);
    return 0;
  }
  const given = positionals[0] ?? config().api_url;
  if (!given) throw new CliError("which cluster? `celeiro login <the API's URL>`");
  const base = apiUrl(given);
  let token = values.token;
  if (!token) {
    const session = { api_url: base, token: await device(base, !values["no-browser"]) };
    const made = (await api(session, "POST", "/user/tokens", { json: { name: `celeiro CLI on ${hostname()}` } })) as { value: string };
    token = made.value;
    await request(session, "POST", `${base}/api/auth/sign-out`, { json: {} }).catch(() => {});
  }
  const c = { api_url: base, token };
  const me = (await api(c, "GET", "/user")) as { email: string; role: string };
  const accounts = (await api(c, "GET", "/accounts")) as { id: string; name: string }[];
  if (!accounts.length) throw new CliError("signed in, but to no account");
  save({ ...c, account_id: accounts[0].id });
  note(`signed in to ${base} as ${me.email} (${me.role})`);
  return 0;
}

export async function logout(): Promise<number> {
  const c = stored();
  if (c.api_url && c.token) {
    // The token this terminal made for itself goes with it.
    try {
      const mine = (await api(c, "GET", "/user/tokens")) as { id: string; prefix: string }[];
      const own = mine.find((t) => t.prefix && c.token?.startsWith(t.prefix));
      if (own && mine.filter((t) => t.prefix === own.prefix).length === 1) await api(c, "DELETE", `/user/tokens/${own.id}`);
    } catch {
      // Signed out here all the same.
    }
  }
  forget();
  note("signed out");
  return 0;
}
