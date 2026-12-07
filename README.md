# cellar

Self-hosted Cloudflare Workers: a Rust platform around the real
[workerd](https://github.com/cloudflare/workerd) runtime, with all state in an
external S3-compatible store (RustFS, MinIO, R2, AWS, ...).

- **Every node is identical.** Run one, or many behind any load balancer (or
  DNS round-robin). Nodes don't talk to a coordinator; they read S3.
- **S3 is the source of truth.** A node's local disk is a disposable cache,
  rebuilt from S3 on start.

## Quick start

```sh
./scripts/fetch-workerd.sh            # pinned workerd into ./bin
cp .env.example .env                  # point at your S3 (bucket must exist)
set -a; . ./.env; set +a

cargo run -- s3-check                 # verify the backend (incl. conditional writes)
CELLAR_WORKERD_BIN=./bin/workerd cargo run -- serve

cargo run -- deploy examples/hello/worker.js --name hello --host hello.localhost
curl -H 'Host: hello.localhost' localhost:8080
```

Or with Docker: `docker compose up --build` (reads `.env`).

## Commands

| | |
|---|---|
| `cellar serve` | run a node: router on `:8080` + workerd, polls S3 for deploys |
| `cellar deploy <script> --name N --host H...` | upload a single ES module worker |
| `cellar list` / `cellar delete <name>` | manage workers |
| `cellar s3-check` | conformance check of the S3 backend |

## Layout

| crate | role |
|---|---|
| `cellar-cli` | the `cellar` binary |
| `cellar-router` | public HTTP ingress: Host → workerd unix socket |
| `cellar-runtime` | renders workerd capnp config, runs/swaps workerd generations |
| `cellar-storage` | S3 access, worker manifests, conformance checks |

S3 layout: `workers/<name>/manifest.json` (pointer) and
`workers/<name>/versions/<version>/<module>` (code). Code is written before the
manifest, so a node never sees a manifest pointing at missing code.

## Status (phase 0)

Works: deploy / redeploy / delete with zero-downtime reload, multiple nodes,
workerd crash restart, clean shutdown.

Not yet: bindings (R2, KV, D1, Durable Objects, Queues), multi-module bundles,
wrangler config, secrets, WebSockets, TLS, node discovery and S3 leases.
