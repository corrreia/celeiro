// Where the CLI keeps what `celeiro login` learned: the API's URL, a token
// and the account. The environment wins over the file, for CI.

import { chmodSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";

export interface Config {
  api_url?: string;
  token?: string;
  account_id?: string;
}

export class CliError extends Error {}

export const configPath = () => process.env.CELEIRO_CONFIG ?? join(process.env.XDG_CONFIG_HOME ?? join(homedir(), ".config"), "celeiro", "config.json");

export function stored(): Config {
  try {
    return JSON.parse(readFileSync(configPath(), "utf8")) as Config;
  } catch {
    return {};
  }
}

/** The file, under what the environment sets. */
export function config(): Config {
  const c = stored();
  return {
    api_url: process.env.CELEIRO_API_URL ?? c.api_url,
    token: process.env.CELEIRO_API_TOKEN ?? c.token,
    account_id: process.env.CELEIRO_ACCOUNT_ID ?? c.account_id,
  };
}

export function save(c: Config): void {
  const path = configPath();
  mkdirSync(dirname(path), { recursive: true, mode: 0o700 });
  writeFileSync(path, `${JSON.stringify(c, null, 2)}\n`, { mode: 0o600 });
  // An existing file keeps its mode through a write.
  chmodSync(path, 0o600);
}

export function forget(): void {
  rmSync(configPath(), { force: true });
}

/** The API's base, without a trailing slash; https unless the URL says otherwise. */
export function apiUrl(given: string): string {
  const url = new URL(/^https?:\/\//.test(given) ? given : `https://${given}`);
  return url.origin;
}
