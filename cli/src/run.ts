// Runs one of the generated commands: its path's parameters are the
// arguments, in order; the rest are flags, named as in the API.

import { readFileSync } from "node:fs";
import { parseArgs } from "node:util";
import { api } from "./api.ts";
import { CliError, config } from "./config.ts";
import { ask, print, secret, stdin } from "./io.ts";
import type { Operation, Param } from "./operations.ts";

const GLOBAL = {
  account: { type: "string" },
  body: { type: "string" },
  envelope: { type: "boolean" },
  yes: { type: "boolean", short: "y" },
  help: { type: "boolean", short: "h" },
} as const;

const positional = (op: Operation) => op.params.filter((p) => p.in === "path" && p.name !== "account_id");
const flags = (op: Operation) => op.params.filter((p) => p.in !== "path");

export function usage(op: Operation): string {
  const args = positional(op).map((p) => `<${p.flag}>`);
  if (op.body === "text") args.push("[text]");
  const lines = [`celeiro ${[...op.command, ...args].join(" ")}`, "", `  ${op.summary}`];
  if (op.description) lines.push("", ...wrap(op.description));
  const rows = flags(op).map((p): [string, string] => [
    `--${p.flag}${p.type === "boolean" ? "" : p.type === "json" ? " <json>" : p.values ? ` <${p.values.join("|")}>` : ` <${p.type}>`}`,
    [p.required ? "required" : "", p.sensitive ? "a secret: read from stdin when not given" : "", p.description].filter(Boolean).join("; "),
  ]);
  if (op.body === "json") rows.push(["--body <json|@file|->", "the whole body, in place of the flags above"]);
  if (op.body === "text") rows.push(["--body <@file|->", "the text, from a file or stdin"]);
  if (op.confirm) rows.push(["--yes, -y", "do not ask first"]);
  rows.push(["--account <id>", "another account than the one signed in to"], ["--envelope", "print the whole answer, not only its result"]);
  const width = Math.max(...rows.map(([f]) => f.length));
  lines.push("", ...rows.map(([f, d]) => `  ${f.padEnd(width)}  ${d}`));
  return lines.join("\n");
}

function wrap(text: string, width = 76): string[] {
  const out: string[] = [];
  let line = " ";
  for (const word of text.split(/\s+/)) {
    if (line.length + word.length + 1 > width && line.trim()) {
      out.push(line);
      line = " ";
    }
    line += ` ${word}`;
  }
  return line.trim() ? [...out, line] : out;
}

function whole(given: string): string {
  if (given === "-") return readFileSync(0, "utf8");
  return given.startsWith("@") ? readFileSync(given.slice(1), "utf8") : given;
}

function value(p: Param, raw: string | boolean): unknown {
  if (p.type === "boolean") return raw === true;
  const s = String(raw);
  if (p.type === "number") {
    const n = Number(s);
    if (s.trim() === "" || Number.isNaN(n)) throw new CliError(`--${p.flag}: ${s} is not a number`);
    return n;
  }
  if (p.type === "json") {
    try {
      return JSON.parse(whole(s));
    } catch (e) {
      throw new CliError(`--${p.flag}: not JSON: ${(e as Error).message}`);
    }
  }
  if (p.values && !p.values.includes(s)) throw new CliError(`--${p.flag}: one of ${p.values.join(", ")}`);
  return s;
}

export async function run(op: Operation, argv: string[]): Promise<number> {
  const options: Record<string, { type: "string" | "boolean"; short?: string }> = { ...GLOBAL };
  for (const p of flags(op)) options[p.flag] = { type: p.type === "boolean" ? "boolean" : "string" };
  let parsed;
  try {
    parsed = parseArgs({ args: argv, options, allowPositionals: true });
  } catch (e) {
    throw new CliError(`${(e as Error).message}\n\n${usage(op)}`);
  }
  const given = parsed.values as Record<string, string | boolean | undefined>;
  if (given.help) {
    print(usage(op));
    return 0;
  }
  const c = config();
  const want = positional(op);
  const extra = op.body === "text" ? 1 : 0;
  if (parsed.positionals.length < want.length || parsed.positionals.length > want.length + extra) {
    throw new CliError(`expected ${want.map((p) => `<${p.flag}>`).join(" ") || "no arguments"}\n\n${usage(op)}`);
  }
  const account = (given.account as string | undefined) ?? c.account_id;
  if (op.path.includes("{account_id}") && !account) throw new CliError("no account: run `celeiro login`, or pass --account");
  const path = op.path.replace(/\{(\w+)\}/g, (_, name: string) => {
    const i = want.findIndex((p) => p.name === name);
    return encodeURIComponent(name === "account_id" ? (account as string) : parsed.positionals[i]);
  });

  const query: Record<string, string> = {};
  let json: Record<string, unknown> | undefined;
  let text: string | undefined;
  if (op.body === "multipart") throw new CliError(`${op.command.join(" ")} uploads files: use \`celeiro deploy\``);
  if (op.body === "text") {
    text = given.body !== undefined ? whole(given.body as string) : (parsed.positionals[want.length] ?? (process.stdin.isTTY ? undefined : await stdin()));
    if (text === undefined) throw new CliError(`give the text as an argument, or on stdin\n\n${usage(op)}`);
  }
  if (op.body === "json") {
    if (given.body !== undefined) {
      try {
        json = JSON.parse(whole(given.body as string));
      } catch (e) {
        throw new CliError(`--body: not JSON: ${(e as Error).message}`);
      }
    } else {
      json = {};
    }
  }
  for (const p of flags(op)) {
    const raw = given[p.flag];
    if (p.in === "query") {
      if (raw !== undefined) query[p.name] = String(raw);
      continue;
    }
    if (!json || given.body !== undefined) continue;
    if (raw !== undefined) json[p.name] = value(p, raw);
    else if (p.sensitive && p.required) json[p.name] = await secret(p.name);
    else if (p.required) throw new CliError(`--${p.flag} is required\n\n${usage(op)}`);
  }

  if (op.confirm && !given.yes) {
    if (!process.stdin.isTTY) throw new CliError(`${op.confirm} Pass --yes to go ahead.`);
    if (!/^y(es)?$/i.test(await ask(`${op.confirm} Go ahead? [y/N] `))) {
      throw new CliError("stopped");
    }
  }
  print(await api(c, op.method, path, { query, json, text, envelope: given.envelope === true }));
  return 0;
}
