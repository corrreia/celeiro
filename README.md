<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/logo-dark.svg">
    <img src="docs/assets/logo.svg" alt="celeiro" width="112">
  </picture>
</p>

# celeiro

Self-hosted Cloudflare Workers on
[workerd](https://github.com/cloudflare/workerd), with all state in an
S3-compatible bucket, Google Cloud Storage or Azure Blob Storage.

> **Experimental.** celeiro is built on workerd's cluster mode, which workerd
> marks experimental, and pins one workerd release.

Tested on one desktop with four nodes: 109,396 Durable Objects, and no
acknowledged write lost through restarts, deploys and `kill -9`
([results](docs/results.md)).

## Deploys

<p align="center"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/img/deploys-dark.svg"><img src="docs/img/deploys.svg" alt="Three Worker projects are deployed into the bucket; every node renders the same workerd config from them" width="820"></picture></p>

A workerd cluster needs the same config on every instance and reads it at
startup. celeiro stores each Worker's manifest in the bucket and renders one
config from all of them on every node.
More: [Scope](docs/scope.md), [Architecture](docs/architecture.md).

## Nodes

<p align="center"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/img/nodes-dark.svg"><img src="docs/img/nodes.svg" alt="Clients reach any of four identical nodes through a load balancer; node A forwards to node B, which leads the object, over TCP 7400/7401" width="820"></picture></p>

All nodes run the same config. Each Durable Object runs on one node, and
requests for it are forwarded there over 7400/7401. Node addresses, leases and
object leaders are stored in the bucket.
More: [How the cluster works](docs/cluster.md#nodes).

## Storage

<p align="center"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/img/storage-dark.svg"><img src="docs/img/storage.svg" alt="KV, D1, queues, workflows, cron and your own classes are Durable Objects that commit to the bucket; R2 files go straight to the bucket" width="800"></picture></p>

KV, D1, Queues, Workflows and cron are workerd's bundled Workers, built on
Durable Objects. A D1 database or KV namespace is one object, so it runs on
one node at a time.
More: [Durable Objects](docs/cluster.md#almost-everything-with-state-is-a-durable-object),
[Bindings, vars and secrets](docs/bindings.md).

## Generations

<p align="center"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/img/generations-dark.svg"><img src="docs/img/generations.svg" alt="On a deploy a node starts generation 13 on port 7401 beside generation 12 on 7400, switches the router, and generation 12 hands its objects over and exits" width="760"></picture></p>

On a deploy, each node starts a new workerd process next to the running one.
Both are cluster instances during the handoff, so they use different ports:
generations alternate between 7400 and 7401. Durable Object calls can fail
with `retryable` during the handoff.
More: [Generations and the cluster](docs/architecture.md#generations-and-the-cluster).

## Local disk

<p align="center"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/img/local-disk-dark.svg"><img src="docs/img/local-disk.svg" alt="Code writes to SQLite on the local disk; workerd uploads each commit to the bucket before acknowledging it" width="760"></picture></p>

A commit is acknowledged after it is uploaded to the bucket. Each workerd
process has its own data directory, deleted when it exits. Use fast local
storage.
More: [The local disk is a working copy](docs/cluster.md#the-local-disk-is-a-working-copy).

## Leases

<p align="center"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/img/leases-dark.svg"><img src="docs/img/leases.svg" alt="Each node renews its lease in the bucket; if that is too slow the node leaves the cluster and peers take over its objects after 20 s" width="760"></picture></p>

Leases use the same bucket as the data. If renewals time out, the node leaves
the cluster and peers take over its objects after 20 s. The store needs low
latency.
More: [The store must be fast](docs/cluster.md#the-store-must-be-fast).

## Quick start

```sh
./scripts/fetch-workerd.sh            # pinned workerd into ./bin
cp .env.example .env                  # point at your bucket (it must exist)
set -a; . ./.env; set +a

cargo run -- bucket-check             # verify the bucket (incl. conditional writes)
CELEIRO_WORKERD_BIN=./bin/workerd cargo run -- serve

cargo run -- deploy -c examples/hello --host hello.localhost
curl -H 'Host: hello.localhost' localhost:8080
```

Or with Docker: `docker compose up --build` (reads `.env`). The image is for
trying celeiro and for development; on servers, run nodes with systemd, where
they update themselves: [Running nodes](docs/running.md).

A Worker is deployed from its own `wrangler.jsonc`, built and bundled as
wrangler does, or from the Build Output of a `cloudflare.config.ts` project,
built by `cf build` as `cf deploy` does, with Durable Objects, D1, KV, R2, Queues, cron, Workflows, rate
limits, service bindings, Worker Loaders, static assets, vars and secrets.
Bindings workerd has no implementation of, such as `ai`, are refused. Not
supported yet: `wrangler.toml`; probably never: `secrets_store_secrets`. See
[Bindings, vars and secrets](docs/bindings.md).

## Commands

Two binaries: `celeirod`, the node, which also reads and writes the bucket
itself and is what a cluster runs; and `celeiro`, the CLI in [`cli/`](cli),
which deploys through the API from anywhere and needs no bucket credentials
([installing and using it](docs/api.md#the-cli)). The table is `celeirod`; `celeiro
deploy` does the same as `celeirod deploy` for a Worker's owner.

| | |
|---|---|
| `celeirod serve` | run a node: router on `:8080`, ops on `:8081`, workerd; polls the bucket for deploys |
| `celeirod deploy [script] [-c wrangler.jsonc] [--name N] [--host H...]` | upload a worker, its bindings and vars from its wrangler config |
| `celeirod secret put\|delete\|list --name N` | a worker's secrets (value of `put` on stdin), sealed under `CELEIRO_KMS` ([running](docs/running.md#secrets)) |
| `celeirod list [--label k=v]` / `celeirod delete <name>` | manage workers |
| `celeirod drain` / `celeirod undrain` | on a node: stop or resume asking for traffic (`/readyz`) |
| `celeirod bucket-check` | conformance check of the bucket |

## Docs

| | |
|---|---|
| [Scope](docs/scope.md) | goals, non-goals, workerd couplings, status |
| [Architecture](docs/architecture.md) | components, generations, bucket layout, crates |
| [How the cluster works](docs/cluster.md) | nodes, storage, local disk, deploys, leases |
| [Running nodes](docs/running.md) | systemd, ops port, ports, variables |
| [Backups](docs/backup.md) | backing up the bucket and restoring it |
| [Bindings, vars and secrets](docs/bindings.md) | `wrangler.jsonc` fields and per-binding differences |
| [SYS](docs/sys.md) | API for system Workers |
| [The API and its CLI](docs/api.md) | logins, Cloudflare's API paths, deploying from anywhere |
| [Metrics](docs/metrics.md) | the series pushed over OpenTelemetry |
| [Naming](docs/naming.md) | names, hosts and labels |
| [What it has held](docs/results.md) | scale, load and failover tests, and what broke |

`stress/` has a load test with hundreds of apps using every binding.

## License

MIT, see [LICENSE](LICENSE). The Docker image also contains
[workerd](https://github.com/cloudflare/workerd), which is Apache-2.0
licensed; its license is included in the image at
`/usr/share/doc/workerd/LICENSE`.
