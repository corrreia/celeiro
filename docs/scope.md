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
| Ingress | Host → Worker routing, TLS, WebSockets | workerd ignores `routes`; it is not an ingress |
| Tenancy | Host ownership, names that can't inherit state, labels, quotas | No account model upstream |
| Secrets at rest | Workers' secrets sealed in the bucket under a KMS key (`kms.rs`) | workerd keeps no secret: it reads them from its environment, which `workerd deploy` deployments may not read at all (`server/cluster/compose.rs`) |
| Control plane | SYS API with grants, dashboard, auth | Cloudflare-side concept, not in workerd |
| Operations | Per-Worker and per-resource metrics, storage inventory, drain | workerd exports spans, keeps no counters |
| Packaging | Docker image, systemd, install scripts | Node supervision is left to the operator |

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

celeiro pins one workerd release. On every bump, re-check each row against
workerd's source at the pinned tag (`v` + `WORKERD_VERSION` in
`scripts/fetch-workerd.sh`); its website lags. `scripts/check-workerd.sh` looks
for each name in the pinned binary, which embeds the bundled Workers' source;
the tests of `ids.rs` and `inventory.rs` cover the bucket layout.

| Where | Depends on | Exit when |
|---|---|---|
| `crates/celeiro-runtime/src/config/` | Bundled Worker paths, props and DO class names (`KVNamespace`, `D1Database`, `QueueShard`, `Schedule`) | Upstream wires bindings from config (`wrangler.json` / `worker.config.json`) in cluster mode; render that instead of capnp |
| `crates/celeiro-storage/src/wrangler/` | The fields and meanings of workerd's own wrangler reader (`server/cli/wrangler.rs`) | Same as above |
| `crates/celeiro-runtime/src/outbound.rs` | The implicit `internet` service and its defaults (`server/config.rs`, `services/mod.rs`); the network filter's rules and address lists (`services/network.rs`), copied to refuse configs that expose the cluster | workerd refuses such configs itself |
| `crates/celeiro-storage/src/bucket.rs`, `aws.rs` | workerd's bucket URLs (`s3://`, `gs://`, `az://`), the environment variables it reads for each, their defaults and precedence (`workerd.capnp`, `server/cluster/{s3,gcs,azure,aws_auth}.rs`) | celeiro keeps nothing outside `workerd/` in the bucket, or workerd's bucket client can be called as a library |
| `crates/celeiro-storage/src/workerd.rs` | Names both sides compute: `queues.js` shard names (`<queue>#<n>`, 1024 shards), the Workflows namespace key (`miniflare-workflows-<name>`) | Same as `ids.rs` |
| `crates/celeiro-sys/src/ids.rs` | How workerd derives a Durable Object's path in the bucket | workerd exposes per-object listing or storage usage |
| `crates/celeiro-sys/src/inventory.rs` | Bucket layout under `workerd/` | Same as above |
| `crates/celeiro-sys/src/telemetry.rs` | Span names and attributes (`kv_*`, `cloudflare.outcome`, ...) | workerd exports metrics, not only spans |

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
  `wrangler.jsonc`: bundling with esbuild, `build.command`, multiple modules,
  `assets`, `vars`, `exports`, `version_metadata`;
- R2, KV, Durable Objects, D1, Queues, Cron, Workflows, rate limits, service
  bindings, Worker Loaders, static assets, WebSockets through the router;
- secrets per worker, sealed at rest under a KMS key (local, AWS KMS, Cloud
  KMS or Key Vault; the cloud ones tested only against local stand-ins of
  their APIs);
- multiple nodes, workerd crash restarts, drain, `/livez`, `/readyz`,
  Prometheus metrics, SYS and a dashboard Worker;
- S3-compatible stores (keys, a keys file, EKS Pod Identity, an ECS task
  role), Google Cloud Storage (a service account key or the metadata server,
  so GKE Workload Identity) and Azure Blob Storage (an account key or AKS
  Workload Identity), all reached by workerd with its own variables.

Refused: `secrets_store_secrets` (one value per name across every owner) and
environments (`env`).

Not yet: TLS, Azure VM managed identity (workerd takes only Workload
Identity), admission control (a burst on cold Durable Objects can overload
the store), changing `CELEIRO_KMS` once secrets are sealed.

## Next

1. TLS through the router.
2. Dashboard login; grants per tenant.
3. Quotas and admission control per tenant.
