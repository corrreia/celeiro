# Scope

workerd's cluster mode runs one application per cluster: every instance
runs the same configuration, with no accounts, multi-tenant scheduling or
ingress ([workerd limitations](https://workerd.dev/docs/limitations/)).
celeiro runs many Workers, owned by many people, on one cluster: a
self-hosted "Workers for Platforms". The runtime, bindings, storage and
clustering are workerd's ([architecture](architecture.md)).

## The rule

1. Upstream first: if workerd does it, or will, celeiro uses workerd's
   version and deletes its own.
2. Never re-implement a Cloudflare binding: wire workerd's bundled Workers
   (`kv.js`, `d1.js`, `queues.js`, ...). celeiro's own bindings expose the
   platform layer and have no Cloudflare equivalent (`env.SYS`).
3. Every dependency on workerd internals is listed below, with what replaces
   it upstream.
4. A feature any workerd user would want goes upstream as a PR.
5. Where celeiro names or stores something workerd also names (Durable Object
   keys, store paths, a wrangler field's meaning, how `main` is bundled), it
   uses workerd's choice exactly, so a Worker moved to plain workerd keeps its
   data.

## Goals

| Area | What | Why workerd won't |
|---|---|---|
| Many Workers per cluster | One config rendered from many manifests | A workerd cluster is one app |
| Per-Worker lifecycle | Deploy, version, rollback, delete, with no downtime | `workerd deploy` refuses Workers with KV, R2, D1, Queues, crons or Workflows (yet) and is read only at startup, all instances in lockstep; celeiro writes those bindings into the node config instead |
| Ingress | Host → Worker routing, WebSockets (TLS ends at the load balancer: `certificate_arn` and the like in `deploy/terraform`) | workerd ignores `routes`; it is not an ingress |
| Tenancy | Host ownership, names that can't inherit state, labels, quotas | No account model upstream |
| Secrets at rest | Workers' secrets sealed in the bucket under a KMS key (`kms.rs`) | workerd keeps no secret: it reads them from its environment, which `workerd deploy` deployments may not read at all (`server/cluster/compose.rs`) |
| Control plane | SYS API with grants, dashboard, auth | Cloudflare-side concept, not in workerd |
| Operations | Per-Worker and per-resource metrics, storage inventory, drain | workerd exports spans, keeps no counters |
| Packaging | systemd unit and install scripts, Terraform; a Docker image for trying it and for development | Node supervision is left to the operator |

## Non-goals

- Re-implementing or replacing a Cloudflare binding (KV, D1, R2, Queues,
  Cron, Workflows, rate limits).
- Patching or forking workerd.
- A clustering protocol of its own: placement, leases and forwarding are
  workerd's.
- Deploying to Cloudflare. celeiro runs the same code elsewhere; it is not a
  Wrangler replacement.

## Open question: untrusted code

workerd is not a hardened sandbox, so celeiro assumes every tenant's code is
trusted. Untrusted tenants need an isolation boundary celeiro does not have (a
workerd process or VM per tenant).

## Couplings to workerd internals

celeiro is released with one workerd (`PINNED_WORKERD` in
`crates/celeiro-runtime/src/updates.rs`), and nodes then follow workerd's
releases ([running.md](running.md#workerd)). On every bump, re-check
each row against workerd's source at the pinned tag; its website lags.
`crates/celeiro-runtime/src/couplings.rs` lists each name celeiro relies on;
a workerd binary embeds the bundled Workers' source, so each must appear in it.
Every node checks a new workerd so before it runs it, and so do
`celeirod check-workerd` (`scripts/check-workerd.sh`) and a daily workflow
against workerd's latest release. The tests of `ids.rs` and `inventory.rs`
cover the bucket layout, which the binary does not show.

| Where | Depends on | Exit when |
|---|---|---|
| `crates/celeiro-runtime/src/config/` | Bundled Worker paths, props and DO class names (`KVNamespace`, `D1Database`, `QueueShard`, `Schedule`) | Upstream wires bindings from config (`wrangler.json` / `worker.config.json`) in cluster mode; render that instead of capnp |
| `crates/celeiro-storage/src/wrangler/` | The fields and meanings of workerd's own wrangler reader (`server/cli/wrangler.rs`) | Same as above |
| `crates/celeiro-storage/src/wrangler/build_output.rs` | Cloudflare's Build Output Specification (`.cloudflare/output/v1/`, `@cloudflare/build-output-utils` and `@cloudflare/config`): its layout, schema and module rules; workerd does not read it | workerd reads a Build Output; call its reader instead |
| `crates/celeiro-runtime/src/outbound.rs` | The implicit `internet` service and its defaults (`server/config.rs`, `services/mod.rs`); the network filter's rules and address lists (`services/network.rs`), copied to refuse configs that expose the cluster | workerd refuses such configs itself |
| `crates/celeiro-storage/src/bucket.rs`, `aws.rs` | workerd's bucket URLs (`s3://`, `gs://`, `az://`), the environment variables it reads for each, their defaults and precedence (`workerd.capnp`, `server/cluster/{s3,gcs,azure,aws_auth}.rs`) | celeiro keeps nothing outside `workerd/` in the bucket, or workerd's bucket client can be called as a library |
| `crates/celeiro-storage/src/workerd.rs` | Names both sides compute: `queues.js` shard names (`<queue>#<n>`, 1024 shards), the Workflows namespace key (`miniflare-workflows-<name>`) | Same as `ids.rs` |
| `crates/celeiro-node/src/sys/ids.rs` | How workerd derives a Durable Object's path in the bucket | workerd exposes per-object listing or storage usage |
| `crates/celeiro-node/src/sys/inventory.rs` | Bucket layout under `workerd/` | Same as above |
| `crates/celeiro-runtime/src/config/worker.rs` (`cache_service`) | A `cache` service per Worker, named by its `cacheApiOutbound`, as workerd's wrangler reader gives one (`cache_service` in `server/cli/wrangler.rs`); in a cluster the instances share it, each emptying its share as it starts (`CacheDirectory` in `workerd.capnp`) | Same as `config/` |
| `crates/celeiro-runtime/src/lib.rs` (`check`) | workerd reports each error in a service's config or startup as `service <name>: ...`, at level `error` under `structuredLogging`, before it refuses to serve; a bucket service takes `localDisk` outside a cluster | workerd serves a config despite one Worker's errors, marking that Worker broken, as it does for cluster deployments (`server/config.rs`, `Reporter`) |
| [backup.md](backup.md) | What a copy of the bucket needs to open: `leader.json` names a session whose log and snapshots must be there (`server/cluster/{leader,log}.rs`), a node's alarms are adopted without its record in `nodes/` (`alarms.rs`), an R2 object's record is its user metadata (`server/r2/r2.js`) | workerd backs up or restores a cluster's bucket |
| `crates/celeiro-node/src/sys/telemetry.rs` | Span names and attributes (`kv_*`, `cloudflare.outcome`, ...) | workerd exports metrics, not only spans |
| `crates/celeiro-runtime/src/config/analytics.js` | The JSON workerd posts for `writeDataPoint()` (`AnalyticsEngineEvent` in `api/analytics-engine.capnp`: Data fields as bytes, `timestamp` in ns) to the service named after the dataset, needing `--experimental` | workerd keeps datasets itself |
| `crates/celeiro-cli/src/system.rs` (`kitesurf_package`) | Kitesurf's image (`ghcr.io/cloudflare/kitesurf`): the worker under `/opt/kitesurf`, the `config.capnp` its `scripts/workerd-config.mjs` generates (modules, `fromEnvironment` vars, `workerLoader`, an `AssetWorker` binding, the assets config) and the vars' defaults in `env.sh`; a line celeiro does not know fails the update | Kitesurf publishes a wrangler config or a Build Output |
| `crates/celeiro-runtime/src/config/browser.js` | The Browser Run binding's protocol, as `@cloudflare/puppeteer` speaks it (`/v1/devtools/browser`, `/v1/sessions`, `/v1/limits`), and Kitesurf's CDP endpoint (`/devtools/browser`) | workerd or Kitesurf implements the binding |
| `crates/celeiro-runtime/src/config/worker.rs` (containers, Hyperdrive) | `containerEngine.localDocker` and `DurableObjectNamespace.container`, which workerd documents for development; a Hyperdrive password embedded from a file (mode 0600 in the generation's directory), as workerd takes it only in the config | workerd's container engine targets production, or takes Hyperdrive passwords from its environment |
| `system/api`, `cli` | Cloudflare's API: the paths under `/client/v4`, the envelope, the script upload's multipart form (`metadata`, module parts), as `api.cloudflare.com` and `cf` have them; workerd has no API. Cloudflare's Forge (`@cloudflare/forge`, early) reads the description for the CLI | workerd, or a Cloudflare project, ships a control-plane API to implement or a CLI that takes another base URL and a subset of the API |
| `crates/celeiro-node/src/otlp.rs` | `tracing.otlp` with `exportLogs`: workerd's OTLP/JSON exports, forwarded with celeiro's resource attributes; workerd takes one collector | workerd sends to several collectors, or adds resource attributes from config |

## What to delete when upstream ships

| Upstream change | celeiro removes |
|---|---|
| Config files with bindings work in cluster mode | Hand-written capnp for bindings in `config/`, and `wrangler/` if workerd's translation can be called per Worker |
| Per-object storage stats | `ids.rs`, most of `inventory.rs` |
| Metrics export | The counting half of `telemetry.rs` |
| Hot reload of deploys | Reconsider generations in `celeiro-runtime` (keep only if per-Worker swaps still need them) |

## Status

Works:

- deploy, redeploy, rollback and delete with hot reload, from a worker's
  `wrangler.jsonc` or the Build Output of a `cf` project: bundling with esbuild, `build.command`, multiple modules,
  `assets`, `vars` (also changed outside a deploy, with `keep_vars`),
  `exports`, `version_metadata`;
- R2, KV, Durable Objects, D1, Queues, Cron, Workflows, rate limits, service
  bindings, Worker Loaders, static assets, WebSockets through the router;
- Tail Workers, Hyperdrive, mTLS certificates, Analytics Engine (queried
  with SQL through SYS), Browser Run on Kitesurf, and Containers on each
  node's Docker;
- secrets per worker, sealed at rest under a KMS key (local, AWS KMS, Cloud
  KMS or Key Vault; the cloud ones tested only against local stand-ins of
  their APIs);
- multiple nodes, workerd crash restarts, drain, `/livez`, `/readyz`,
  OpenTelemetry push (workerd's traces and logs, and celeiro's metrics,
  each node its own) to a collector named in the cluster's settings, SYS and a dashboard
  Worker;
- an API with logins (Better Auth), shaped as Cloudflare's, a CLI that
  deploys through it without the bucket's credentials, and the dashboard on
  it, behind its login; a cluster made by deploy/terraform installs them
  itself and gives the link that makes the first admin ([api.md](api.md));
- S3-compatible stores (keys, a keys file, EKS Pod Identity, an ECS task
  role), Google Cloud Storage (a service account key or the metadata server,
  so GKE Workload Identity) and Azure Blob Storage (an account key or AKS
  Workload Identity), all reached by workerd with its own variables;
- updates: nodes follow workerd's releases and take celeiro's (each, or
  the one an admin picks), from GitHub or a mirror, one node at a time with
  no downtime, undoing and recording a version that fails.

- a Worker that workerd refuses to start (a missing module, a top-level
  throw) is left out of the generation, or kept at the version the node
  served before, instead of keeping every node on its old generation, or a
  fresh node down: `celeirod list`, the dashboard and the heartbeat name it.

Refused: `secrets_store_secrets` (one value per name across every owner),
unless empty; bindings workerd has no implementation of (`ai`,
`vectorize`, ...). Ignored: environments (`env`), as by `wrangler deploy`
without `--env`.

Not yet: Azure VM managed identity (workerd takes only Workload
Identity), admission control (a burst on cold Durable Objects can overload
the store), changing `CELEIRO_KMS` once secrets are sealed.

## Next

1. Accounts in the core: every Worker, host and resource belongs to one;
   resource names are per account; bindings to another account's Workers or
   resources are refused.
2. Roles per account, and tokens scoped to one. Today: one account, admins
   and users, who manage every Worker but the cluster's own ([api.md](api.md)).
3. Quotas and admission control per account.
