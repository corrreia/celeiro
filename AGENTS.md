# AGENTS.md

celeiro runs many Workers, owned by many people, on one workerd cluster: a
self-hosted "Workers for Platforms". workerd's cluster mode runs one
application per cluster; celeiro renders one workerd config from many
deployed Workers and swaps it with no downtime. Rust, in `crates/`.

## The rule: workerd first

Everything workerd does (the runtime, bindings, storage, clustering of
Durable Objects, reading `wrangler.jsonc`, bundling) celeiro does through
workerd, the way workerd does it. celeiro adds only what workerd lacks: many
Workers per cluster, host routing, the SYS API, metrics, the dashboard.

- Before choosing a name, storage key, path or the meaning of a config
  field, find workerd's and use it exactly. Data must sit where plain
  workerd would look for it. Read the source at the pinned tag
  (`v` + `WORKERD_VERSION` in `scripts/fetch-workerd.sh`):
  `git clone --depth 1 --branch v<WORKERD_VERSION> https://github.com/cloudflare/workerd`.
  The wrangler reader is `src/workerd/server/cli/wrangler.rs`.
- Never re-implement a Cloudflare binding; wire workerd's bundled Workers.
- Every dependency on workerd internals is listed in
  [docs/scope.md](docs/scope.md#couplings-to-workerd-internals). Add yours
  there.
- workerd's website docs lag the pinned source; trust the source.

The full rule, goals and non-goals: [docs/scope.md](docs/scope.md).

## Layout

| Path | What |
|---|---|
| `crates/celeiro-cli` | the `celeirod` binary, the node and the bucket's own tool; `deploy` builds, bundles and uploads a project |
| `crates/celeiro-runtime` | renders workerd's config (`config/`), runs and swaps generations |
| `crates/celeiro-storage` | bucket access, Worker manifests (`workers/`), `wrangler.jsonc` and Build Output (`cf build`) reader (`wrangler/`), names shared with workerd (`workerd.rs`) |
| `crates/celeiro-node` | what each node serves around workerd: Host → Worker ingress (`router`), the SYS API, heartbeats, traces and bucket inventory (`sys/`), `/livez` and `/readyz` (`ops`), node counters (`stats`), OTLP export (`otlp`) |
| `system/dash` | the dashboard: a React app on the API, and a Worker that hands its calls over |
| `system/api` | the API Worker: logins (Better Auth) and Cloudflare's API paths over SYS; `openapi.yaml` describes it |
| `cli` | `celeiro`, the CLI that speaks that API, in TypeScript; its commands are generated from `openapi.yaml` |
| `deploy/terraform` | a cluster on Proxmox, AWS, Google Cloud or Azure: a module each, and an example that calls it |
| `examples/` | small Workers to deploy |

## Working on it

```sh
./scripts/fetch-workerd.sh               # pinned workerd into ./bin
cargo test && cargo clippy --all-targets # both must be clean
node --test 'crates/celeiro-runtime/src/config/*.test.mjs'  # Analytics Engine SQL → SQLite
scripts/check-terraform.sh               # after touching deploy/terraform
(cd system/api && npx tsc --noEmit && npm test)  # after touching system/api or its openapi.yaml
(cd cli && npm run generate && npx tsc --noEmit && npm test)  # and after touching cli
(cd system/dash && npm run check)        # after touching system/dash
```

After bumping the pinned workerd (`PINNED_WORKERD`, `scripts/fetch-workerd.sh`,
the Dockerfile), run `./scripts/check-workerd.sh`; a test checks the three agree.
Running a cluster locally: the README's Quick start and
[docs/running.md](docs/running.md).

The repository is public: no credentials, private addresses or hostnames in
commits.

## Docs

| File | What |
|---|---|
| [docs/scope.md](docs/scope.md) | the rule, goals, workerd couplings, status, next |
| [docs/architecture.md](docs/architecture.md) | who does what, crates |
| [docs/cluster.md](docs/cluster.md) | nodes, Durable Objects, generations, leases |
| [docs/bindings.md](docs/bindings.md) | what a `wrangler.jsonc` can use, and how deploy builds it |
| [docs/sys.md](docs/sys.md) | the SYS API |
| [docs/api.md](docs/api.md) | the API people and the CLI use: logins, roles, the first admin |
| [docs/metrics.md](docs/metrics.md) | every metric series, and the OTLP collector |
| [docs/naming.md](docs/naming.md) | the shared namespace: Worker names, hosts, labels |
| [docs/running.md](docs/running.md) | running nodes |
| [docs/backup.md](docs/backup.md) | backing up the bucket, restoring it, losing the master key |
| [docs/results.md](docs/results.md) | scale, load and failover results, and what broke |
