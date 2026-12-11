# Scope: what celeiro is for

workerd's cluster mode runs **one application** per cluster: every instance
runs the same configuration, and there is no account service, multi-tenant
scheduler or managed ingress ([workerd limitations](https://workerd.dev/docs/limitations/)).

**celeiro runs many Workers, owned by many people, on one cluster.** It is the
platform layer around workerd: a self-hosted "Workers for Platforms".

Everything else (the runtime, the bindings, the storage behind them, the
clustering of Durable Objects) is workerd's, used as is. See
[architecture.md](architecture.md) for who does what today.

## The rule

1. **Upstream first.** If workerd does it, or says it will, celeiro uses
   workerd's version and deletes its own.
2. **Never re-implement a Cloudflare binding.** celeiro wires workerd's
   bundled Workers (`kv.js`, `d1.js`, `queues.js`, ...) and ships no storage
   code. Its own bindings are fine when they expose the platform layer, with
   no Cloudflare equivalent: `env.SYS` is one.
3. **Thin couplings.** Every place that depends on workerd internals is listed
   below, with what replaces it upstream.
4. **Contribute what is generic.** A feature any workerd user would want goes
   upstream as a PR, not into celeiro.
5. **Same names, same data.** Where celeiro names or stores something workerd
   also names (Durable Object keys, store paths, what a wrangler field means,
   how `main` is bundled), it uses workerd's choice exactly, so moving a
   Worker to plain workerd moves its data with it.

## Goals (celeiro's own work)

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

workerd is not a hardened sandbox. While that holds, celeiro assumes **every
tenant's code is trusted**. Running untrusted tenants needs an isolation
boundary celeiro does not have yet (a workerd process or VM per tenant). Decide
this before advertising multi-tenancy to strangers.

## Couplings to workerd internals

Pinned to one workerd release. Re-check each row on every bump:
Read workerd's source at the pinned tag (`v` + `WORKERD_VERSION` in
`scripts/fetch-workerd.sh`), not its website, which lags.
`scripts/check-workerd.sh` looks for each name below in the pinned binary,
where the bundled Workers' source is embedded, and the tests of `ids.rs` and
`inventory.rs` cover the bucket layout.

| Where | Depends on | Exit when |
|---|---|---|
| `crates/celeiro-runtime/src/config.rs` | Bundled Worker paths, props and DO class names (`KVNamespace`, `D1Database`, `QueueShard`, `Schedule`) | Upstream wires bindings from config (`wrangler.json` / `worker.config.json`) in cluster mode; render that instead of capnp |
| `crates/celeiro-storage/src/wrangler.rs` | The fields and meanings of workerd's own wrangler reader (`server/cli/wrangler.rs`) | Same as above |
| `crates/celeiro-storage/src/bucket.rs`, `aws.rs` | workerd's bucket URLs (`s3://`, `gs://`, `az://`), the environment variables it reads for each, their defaults and precedence (`workerd.capnp`, `server/cluster/{s3,gcs,azure,aws_auth}.rs`) | celeiro keeps nothing outside `workerd/` in the bucket, or workerd's bucket client can be called as a library |
| `crates/celeiro-storage/src/workerd.rs` | Names both sides compute: `queues.js` shard names (`<queue>#<n>`, 1024 shards), the Workflows namespace key (`miniflare-workflows-<name>`) | Same as `ids.rs` |
| `crates/celeiro-sys/src/ids.rs` | How workerd derives a Durable Object's path in the bucket | workerd exposes per-object listing or storage usage |
| `crates/celeiro-sys/src/inventory.rs` | Bucket layout under `workerd/` | Same as above |
| `crates/celeiro-sys/src/telemetry.rs` | Span names and attributes (`kv_*`, `cloudflare.outcome`, ...) | workerd exports metrics, not only spans |

## What to delete when upstream ships

| Upstream change | celeiro removes |
|---|---|
| Config files with bindings work in cluster mode | Hand-written capnp for bindings in `config.rs`, and `wrangler.rs` if workerd's translation can be called per Worker |
| Per-object storage stats | `ids.rs`, most of `inventory.rs` |
| Metrics export | The counting half of `telemetry.rs` |
| Hot reload of deploys | Reconsider generations in `celeiro-runtime` (keep only if per-Worker swaps still need them) |

## Status

Works: deploy / redeploy / rollback / delete with hot reload,
multiple nodes, workerd crash restart, R2, KV, Durable Objects, D1, Queues,
Cron, Workflows, rate limits, service bindings, Worker Loaders, static assets,
bundling with esbuild, SYS, a dashboard Worker, health checks and
Prometheus metrics, on
S3-compatible stores (keys, a keys file, EKS Pod Identity or an ECS task role),
Google Cloud Storage (a service account key or the metadata server, so GKE
Workload Identity) or Azure Blob Storage (an account key or AKS Workload
Identity), all reached by workerd natively, with workerd's variables.
Secrets sealed at rest under a KMS key (local, AWS KMS, Cloud KMS or Key
Vault; the cloud ones tested only against local stand-ins of their APIs).

Not yet: TLS, Azure VM managed identity (workerd takes only Workload
Identity), admission
control (a burst on cold Durable Objects can overload the store), changing
`CELEIRO_KMS` once secrets are sealed.

## Next

Ordered by what makes celeiro a platform, not a runtime:

1. ~~Secrets and vars per Worker.~~ Done: `vars` are text/JSON bindings,
   secrets are `fromEnvironment` bindings fed by each node, as workerd's own
   reader does for the Secrets Store, and sealed at rest under a KMS key.
2. ~~Accept the same `wrangler.jsonc` workerd reads.~~ Done for the fields
   celeiro can serve (`crates/celeiro-storage/src/wrangler.rs`);
   `secrets_store_secrets` (one value per name across every owner) and
   environments are refused.
3. ~~Multi-module bundles (and bundling `main`, as wrangler and workerd do).~~
   Done, with `build.command`, `assets`, `services`, `worker_loaders`,
   `exports` and `version_metadata`.
4. TLS through the router (WebSockets pass through it).
5. Dashboard login; grants per tenant.
6. Quotas and admission control per tenant.
