// `celeiro deploy`: builds a project as `wrangler deploy` does and uploads
// it. The wrangler.jsonc goes to the API as it is: the cluster reads it,
// with the reader it has always had (crates/celeiro-storage/src/wrangler/),
// so a binding means here what it means there.
//
// The bundle is the one the node-side CLI makes (crates/celeiro-cli/src/
// project.rs, after workerd's wrangler reader): the same esbuild settings.
// Under `no_bundle` the modules beside `main` go as they are, and the files
// of `assets.directory` go too; the cluster gives each its type and reads
// `_headers`, `_redirects` and `.assetsignore`.

import { execSync } from "node:child_process";
import { existsSync, readFileSync, readdirSync, statSync } from "node:fs";
import { basename, dirname, join, relative, resolve, sep } from "node:path";
import { parseArgs } from "node:util";
import { api } from "./api.ts";
import { CliError, config } from "./config.ts";
import { note, print } from "./io.ts";
import { parseJsonc } from "./jsonc.ts";

/** Node's builtin modules, which workerd provides under `nodejs_compat`. */
// prettier-ignore
const NODE_BUILTINS = [
  "assert", "async_hooks", "buffer", "child_process", "cluster", "console", "constants",
  "crypto", "dgram", "diagnostics_channel", "dns", "domain", "events", "fs", "http", "http2",
  "https", "inspector", "module", "net", "os", "path", "perf_hooks", "process", "punycode",
  "querystring", "readline", "repl", "stream", "string_decoder", "sys", "timers", "tls",
  "trace_events", "tty", "url", "util", "v8", "vm", "wasi", "worker_threads", "zlib",
];

/** A `require` for CommonJS dependencies' calls to builtins, as workerd's reader adds. */
const REQUIRE_BRIDGE = `var require = (id) => {
  const builtin = process.getBuiltinModule(String(id));
  if (builtin === undefined) {
    const error = new Error(\`Cannot find module '\${id}'\`);
    error.code = "MODULE_NOT_FOUND";
    throw error;
  }
  return builtin;
};`;

interface Wrangler {
  name?: string;
  main?: string;
  build?: { command?: string; cwd?: string };
  assets?: { directory?: string };
  no_bundle?: boolean;
  minify?: boolean;
  keep_names?: boolean;
  define?: Record<string, string>;
  alias?: Record<string, string>;
  jsx_factory?: string;
  jsx_fragment?: string;
  [field: string]: unknown;
}

/** The config to deploy and the directory its paths are relative to. */
export function findConfig(given: string | undefined): { config: Wrangler; dir: string } | undefined {
  const at = resolve(given ?? ".");
  const isDir = existsSync(at) && statSync(at).isDirectory();
  const file = isDir ? ["wrangler.jsonc", "wrangler.json"].map((f) => join(at, f)).find((f) => existsSync(f)) : at;
  if (!file || !existsSync(file)) {
    if (given) throw new CliError(`${given}: no wrangler.jsonc there`);
    return undefined;
  }
  if (basename(file).endsWith(".toml")) throw new CliError("wrangler.toml is not supported: use wrangler.jsonc");
  try {
    return { config: parseJsonc(readFileSync(file, "utf8")) as Wrangler, dir: dirname(file) };
  } catch (e) {
    throw new CliError(`${file}: ${(e as Error).message}`);
  }
}

export async function bundle(dir: string, main: string, w: Wrangler): Promise<string> {
  const esbuild = await import("esbuild");
  let result;
  try {
    result = await esbuild.build({
      absWorkingDir: dir,
      entryPoints: [main],
      bundle: true,
      write: false,
      format: "esm",
      platform: "browser",
      target: "es2024",
      conditions: ["workerd", "worker", "browser"],
      logLevel: "warning",
      external: ["node:*", "cloudflare:*", "workerd:*", ...NODE_BUILTINS.flatMap((m) => [m, `${m}/*`])],
      loader: { ".txt": "text", ".html": "text", ".sql": "text", ".bin": "binary" },
      banner: { js: REQUIRE_BRIDGE },
      outfile: "index.js",
      define: w.define,
      alias: w.alias,
      jsxFactory: w.jsx_factory,
      jsxFragment: w.jsx_fragment,
      minify: w.minify === true,
      // wrangler keeps names unless told not to.
      keepNames: w.keep_names !== false,
    });
  } catch (e) {
    throw new CliError(`esbuild failed: ${(e as Error).message}`);
  }
  return result.outputFiles[0].text;
}

interface File {
  name: string;
  bytes: Uint8Array<ArrayBuffer>;
}

/** The files under `dir`, sorted, by their paths from it. Symlinks are not followed. */
function files(dir: string, keep: (name: string) => boolean, base = dir): string[] {
  return readdirSync(dir, { withFileTypes: true })
    .filter((e) => keep(e.name))
    .sort((a, b) => (a.name < b.name ? -1 : 1))
    .flatMap((e) => (e.isDirectory() ? files(join(dir, e.name), keep, base) : e.isFile() ? [relative(base, join(dir, e.name)).split(sep).join("/")] : []));
}

/** wrangler's default module rules, by extension (workerd's `kind_of`), and the config's. */
function isModule(name: string, w: Wrangler): boolean {
  if (/\.(js|mjs|cjs|wasm|txt|html|sql|bin)$/.test(name)) return true;
  // Globs by extension, as the cluster reads them (`rule_kinds`).
  const globs = (Array.isArray(w.rules) ? (w.rules as { globs?: string[] }[]) : []).flatMap((r) => r.globs ?? []);
  return globs.some((g) => name.endsWith(g.replace(/^(\*\*\/)?\*/, "")));
}

/**
 * `main` and the modules beside it, as they are: `"no_bundle": true`. But
 * dot-files and `node_modules`, as workerd's reader.
 */
function unbundled(script: string, w: Wrangler): File[] {
  if (!/\.m?js$/.test(script)) throw new CliError(`main: ${script}: must be a .js or .mjs ES module under "no_bundle"`);
  const dir = dirname(script);
  const main = basename(script);
  const others = files(dir, (n) => !n.startsWith(".") && n !== "node_modules").filter((m) => m !== main && isModule(m, w));
  return [main, ...others].map((name) => ({ name, bytes: readFileSync(join(dir, name)) }));
}

/** Every file of `assets.directory`. */
function assetFiles(w: Wrangler, dir: string): File[] {
  if (!w.assets) return [];
  if (typeof w.assets.directory !== "string") throw new CliError("assets.directory: required");
  const at = join(dir, w.assets.directory);
  if (!existsSync(at) || !statSync(at).isDirectory()) throw new CliError(`assets.directory: ${at}: not a directory`);
  return files(at, () => true).map((name) => ({ name, bytes: readFileSync(join(at, name)) }));
}

const HELP = `celeiro deploy [script] [-c <wrangler.jsonc or its directory>]

  Build a Worker and deploy it: a new version, live at once on every node.
  Bindings, vars, routes and the rest come from the project's wrangler.jsonc.

  -c, --config <path>   the config, or its directory; the current directory's otherwise
  --name <name>         the Worker's name, over the config's
  --host <hostname>     serve it at this hostname too (repeatable), beside the config's routes
  --label <key=value>   set a label; \`key=\` removes it (repeatable)
  --new                 fail if the Worker exists
  --compatibility-date <date>, --compatibility-flag <flag>   over the config's
  --dry-run             build, and print what would be sent`;

export async function deploy(argv: string[]): Promise<number> {
  const { values, positionals } = parseArgs({
    args: argv,
    options: {
      config: { type: "string", short: "c" },
      name: { type: "string" },
      host: { type: "string", multiple: true },
      label: { type: "string", multiple: true },
      new: { type: "boolean" },
      "compatibility-date": { type: "string" },
      "compatibility-flag": { type: "string", multiple: true },
      "dry-run": { type: "boolean" },
      account: { type: "string" },
      help: { type: "boolean", short: "h" },
    },
    allowPositionals: true,
  });
  if (values.help) {
    print(HELP);
    return 0;
  }
  const found = findConfig(values.config);
  const w = found?.config ?? {};
  const dir = found?.dir ?? process.cwd();
  const name = values.name ?? w.name;
  if (!name) throw new CliError("no worker name: set `name` in the config or pass --name");
  if (w.build?.command?.trim()) {
    note(`running build: ${w.build.command}`);
    try {
      execSync(w.build.command, { cwd: w.build.cwd ? join(dir, w.build.cwd) : dir, stdio: ["ignore", 2, 2] });
    } catch {
      throw new CliError("the build command failed");
    }
  }
  const script = positionals[0] ? resolve(positionals[0]) : w.main ? join(dir, w.main) : undefined;
  // No `main`: a Worker of assets alone, as wrangler deploys one.
  if (!script && !w.assets) throw new CliError("no script: pass one, or a config with `main` or `assets`");
  if (script?.endsWith(".py")) throw new CliError("Python Workers are not supported by celeiro: main is a .py file");
  const modules: File[] = !script ? [] : w.no_bundle ? unbundled(script, w) : [{ name: "index.js", bytes: new TextEncoder().encode(await bundle(dir, script, w)) }];
  const assets = assetFiles(w, dir);

  const labels: Record<string, string | null> = {};
  for (const l of values.label ?? []) {
    const [k, ...v] = l.split("=");
    if (!k || !l.includes("=")) throw new CliError(`--label ${l}: expected key=value`);
    labels[k] = v.join("=") || null;
  }
  // What the cluster reads the bundle with: the project's own build is done.
  const { build: _build, main: _main, ...rest } = w;
  const metadata = {
    ...(modules.length && { main_module: modules[0].name }),
    ...(values["compatibility-date"] && { compatibility_date: values["compatibility-date"] }),
    ...(values["compatibility-flag"] && { compatibility_flags: [...new Set([...((w.compatibility_flags as string[] | undefined) ?? []), ...values["compatibility-flag"]])] }),
    config: rest,
    hosts: values.host ?? [],
    labels,
    create: values.new === true,
  };
  if (values["dry-run"]) {
    const list = (f: File[]) => f.map((x) => ({ name: x.name, bytes: x.bytes.length }));
    print({ name, metadata, modules: list(modules), assets: list(assets) });
    return 0;
  }
  const c = config();
  const account = values.account ?? c.account_id;
  if (!account) throw new CliError("no account: run `celeiro login`, or pass --account");
  const form = new FormData();
  form.set("metadata", new Blob([JSON.stringify(metadata)], { type: "application/json" }));
  // The cluster gives a module its type by its name, so the parts carry none.
  for (const m of modules) form.append(m.name, new Blob([m.bytes]), m.name);
  for (const a of assets) form.append("assets", new Blob([a.bytes]), a.name);
  const s = (await api(c, "PUT", `/accounts/${encodeURIComponent(account)}/workers/scripts/${encodeURIComponent(name)}`, { form })) as { id: string; etag: string; hosts: string[] };
  note(`deployed ${s.id} version ${s.etag} → ${s.hosts.length ? s.hosts.join(", ") : "no hostname: reached only through service bindings"}`);
  print(process.stdout.isTTY ? undefined : s);
  return 0;
}
