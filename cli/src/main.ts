// The celeiro CLI: `login`, `logout`, `whoami` and `deploy`, written here,
// and a command for every other operation of the API, generated from its
// description (operations.ts).

import { readFileSync } from "node:fs";
import { api } from "./api.ts";
import { CliError, config } from "./config.ts";
import { deploy } from "./deploy.ts";
import { note, print } from "./io.ts";
import { login, logout } from "./login.ts";
import { operations } from "./operations.ts";
import { run } from "./run.ts";

const OWN: [string, string][] = [
  ["login", "Sign this terminal in to a cluster"],
  ["logout", "Sign it out"],
  ["whoami", "Show who is signed in, and where"],
  ["deploy", "Build a Worker and deploy it"],
];

/** Uploads go through `deploy`. */
const commands = operations.filter((op) => op.body !== "multipart");

function version(): string {
  for (const up of ["../package.json", "./package.json"]) {
    try {
      return (JSON.parse(readFileSync(new URL(up, import.meta.url), "utf8")) as { version: string }).version;
    } catch {
      // The other layout: built, or from source.
    }
  }
  return "unknown";
}

function help(prefix: string[]): string {
  const under = commands.filter((op) => prefix.every((w, i) => op.command[i] === w));
  const rows: [string, string][] = prefix.length ? [] : [...OWN];
  for (const op of under) rows.push([op.command.join(" "), op.summary]);
  const width = Math.max(...rows.map(([c]) => c.length));
  const head = prefix.length ? `celeiro ${prefix.join(" ")} ...` : "celeiro <command> [arguments] [--flags]";
  return [head, "", ...rows.map(([c, s]) => `  ${c.padEnd(width)}  ${s}`), "", "  celeiro <command> --help says what a command takes. Answers are JSON."].join("\n");
}

async function whoami(): Promise<number> {
  const c = config();
  const me = (await api(c, "GET", "/user")) as Record<string, unknown>;
  print({ ...me, api_url: c.api_url, account_id: c.account_id });
  return 0;
}

export async function main(argv: string[]): Promise<number> {
  try {
    const [first, ...rest] = argv;
    if (!first || first === "help" || first === "--help" || first === "-h") {
      print(help(first === "help" ? rest : []));
      return 0;
    }
    if (first === "--version" || first === "-V") {
      print(version());
      return 0;
    }
    if (first === "login") return await login(rest);
    if (first === "logout") return await logout();
    if (first === "whoami") return await whoami();
    if (first === "deploy") return await deploy(rest);
    // The longest command the arguments start with.
    const op = commands
      .filter((o) => o.command.every((w, i) => argv[i] === w))
      .sort((a, b) => b.command.length - a.command.length)[0];
    if (op) return await run(op, argv.slice(op.command.length));
    const words = argv.filter((a) => !a.startsWith("-"));
    const depth = words.findIndex((_, i) => !commands.some((o) => words.slice(0, i + 1).every((w, j) => o.command[j] === w)));
    if (depth !== 0 && (depth < 0 || depth === words.length)) {
      print(help(words));
      return 0;
    }
    throw new CliError(`no command \`${words.join(" ")}\`\n\n${help(depth > 0 ? words.slice(0, depth) : [])}`);
  } catch (e) {
    // A mistake of the person's: ours, or Node's argument parser's.
    if (e instanceof CliError || String((e as { code?: unknown }).code).startsWith("ERR_PARSE_ARGS_")) {
      note(`celeiro: ${(e as Error).message}`);
      return 1;
    }
    throw e;
  }
}
