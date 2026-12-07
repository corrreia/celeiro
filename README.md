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
| `cellar-r2` | R2 bucket bindings: speaks workerd's R2 protocol, stores in S3 |

S3 layout: `workers/<name>/manifest.json` (pointer) and
`workers/<name>/versions/<version>/<module>` (code). Code is written before the
manifest, so a node never sees a manifest pointing at missing code.

## R2 bindings

```sh
cellar deploy worker.js --name app --host app.example.com --r2 BUCKET=photos
```

`env.BUCKET` is a full `R2Bucket`: get/head/put/delete/list, ranges,
conditionals (`onlyIf`), http/custom metadata, multipart uploads. Buckets are
shared by name across workers. Each R2 object is a plain S3 object at
`<prefix>r2/<bucket>/<key>`, so data is readable and writable with any S3 tool:

- HTTP metadata (content-type, cache-control, ...) uses native S3 headers.
- Custom metadata and `cacheExpiry` are packed into the `r2meta` user-metadata
  value (AWS caps user metadata at 2 KB; R2 allows 8 KB).
- `version` is the etag; checksums other than MD5 aren't verified or stored.
- Conditional puts are atomic: the condition is evaluated against a HEAD and
  the write is pinned to that state with `If-Match` / `If-None-Match: *`.
- Filesystem-backed stores (RustFS, MinIO) reject keys with `.`/`..` segments
  or `//`; those fail as "invalid object name". AWS and R2 accept them.

Test suite: deploy `examples/r2-test/worker.js` (see the header) and GET it.

## Status

Works: deploy / redeploy / delete with zero-downtime reload, multiple nodes,
workerd crash restart, clean shutdown, R2 bindings.

Not yet: KV, D1, Durable Objects, Queues, multi-module bundles, wrangler
config, secrets, WebSockets, TLS, node discovery and S3 leases, Azure Blob
backend (feasible: native conditional writes via object_store's Azure support
for cluster state; R2 data needs a second `Backend` impl).
