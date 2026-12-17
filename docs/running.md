# Running nodes

A whole cluster on Proxmox, AWS, Google Cloud or Azure:
[deploy/terraform](../deploy/terraform/README.md). By hand, on servers with
systemd:

```sh
# binaries built for Debian trixie glibc, taken from the Docker image
docker build -t celeiro:dev . && cid=$(docker create celeiro:dev)
mkdir -p dist && docker cp $cid:/usr/local/bin/celeiro dist/ && docker cp $cid:/usr/local/bin/workerd dist/ && docker rm $cid

deploy/install-node.sh debian@node1 my.env   # repeat per node; all identical
```

`my.env` holds `CELEIRO_BUCKET` and the bucket's credentials (`.env.example`
lists every variable). The unit (`deploy/celeiro.service`) runs as user `celeiro`,
listens on `:8080` and `:8081`, and is restarted by systemd (workerd dies
with it).

Each node also has an ops port, `:8081`, for load balancers and uptime monitors:

- `GET /readyz`: 200 while this node should get requests, 503 while it
  starts, while no workerd answers (crashed, lost its lease) and while it
  stops. On a stop signal it answers 503 for `CELEIRO_DRAIN_SECONDS` (5)
  before stopping, so the load balancer moves away first. For load
  balancers and Kubernetes readiness probes.
- `GET /livez`: 200 while the process answers. For liveness probes, never
  `/readyz`: a node that drains, or whose workerd restarts for a second,
  would be killed for it.

Metrics aren't served: every node pushes them, with workerd's traces and
logs, to the collector in the cluster's settings ([metrics.md](metrics.md)).

`celeiro drain` on a node takes it out of service without stopping it;
`celeiro undrain` or a restart brings it back. Requests in flight finish. Both
use a unix socket in the data dir, so only the node's user and root can run
them (`docker exec <node> celeiro drain` in a container).

Network and disk:

| | |
|---|---|
| Inbound | `:8080` from the load balancer; `:8081` from the load balancer (and an uptime monitor, if any); TCP 7400 and 7401 from the other nodes |
| Outbound | the store; the internet for Workers' `fetch()` (private addresses only with `CELEIRO_OUTBOUND_ALLOW`) |
| Cluster network | IPv6 ULA, apart from any network Workers may reach ([cluster.md](cluster.md#keep-the-cluster-on-ipv6-workers-networks-on-ipv4)) |
| Disk | fast and local; contents are disposable |

What a node needs before it can read the bucket is set in its environment,
below. Settings that can change while the cluster runs, such as the
OpenTelemetry collector, are kept in the bucket (`cluster/settings.json`) and
changed with `celeiro settings`, `env.SYS.settings` or the dashboard
([metrics](metrics.md#pushing-to-an-opentelemetry-collector)).

| variable | default | |
|---|---|---|
| `CELEIRO_CLUSTER_ADVERTISE` | the address this node reaches the store from | address the other nodes use for this node |
| `CELEIRO_CLUSTER_BIND` | the advertised address | address the cluster ports listen on |
| `CELEIRO_CLUSTER_PORT` | `7400` | first of the two cluster ports |
| `CELEIRO_CLUSTER_KEY` | generated into the bucket at `cluster/key` | shared secret, ≥32 bytes |
| `CELEIRO_CLUSTER_STOP_TIMEOUT` | `8` | seconds a stopping node gets to hand off its objects |
| `CELEIRO_OPS_LISTEN` | `0.0.0.0:8081` | `/livez` and `/readyz`; put it on the cluster address when Workers may reach private networks |
| `CELEIRO_OUTBOUND_ALLOW` | `public` | what Workers' `fetch()` and `connect()` reach: CIDRs, `public`, `private`, `local`, `network` (workerd's `allow`) |
| `CELEIRO_OUTBOUND_DENY` | none | CIDRs carved out of the allowed ones |
| `CELEIRO_OUTBOUND_CA` | none | PEM file of CAs trusted besides the browser ones |
| `CELEIRO_DOCKER_SOCKET` | none | Docker's socket, for Durable Objects' containers; the node must share Docker's host network |
| `CELEIRO_CONTAINER_EGRESS_IMAGE` | `cloudflare/proxy-everything:main` | the sidecar workerd puts beside each container |
| `CELEIRO_KMS` | none | the KMS whose key seals workers' secrets ([below](#secrets)); without it they are `null` |
| `CELEIRO_DRAIN_SECONDS` | `5` | seconds `/readyz` answers 503 before a stop |
| `CELEIRO_TRUSTED_PROXIES` | none | load balancers whose `x-forwarded-for` gives `cf-connecting-ip` (addresses or CIDRs, comma-separated); otherwise it is the TCP peer's address |

## Updating

Deploying Workers touches no node. A new celeiro release replaces the
binaries on every node and restarts each, one at a time: the node drains,
hands its Durable Objects over and comes back. One release works in a
cluster with the one before it; when a change to the bucket's contents
prevents that, its release notes say so.

- Cloud groups (AWS, Google Cloud, Azure): set `celeiro_version` and
  `terraform apply`; the group replaces its VMs
  ([deploy/terraform](../deploy/terraform/README.md#changing-a-running-cluster)).
- Proxmox and hand-installed nodes:
  `deploy/rolling-update.sh 0.1.1 debian@node1 debian@node2 debian@node3`.
  It restarts a node only while every other one answers `/readyz`, waits
  for it to answer again, and stops at the first that does not. Then set
  `celeiro_version` to match, so that new VMs get the same release.

Nodes never update themselves.

## Secrets

Workers' secrets sit in the bucket sealed by the cluster's data key
(`secrets/key.json`), which the KMS's master key seals in turn
([bindings](bindings.md)). Hyperdrive passwords and mTLS private keys are
sealed the same way. The first `celeiro secret put` creates the data
key. Nodes and whoever runs `celeiro secret put` set the same `CELEIRO_KMS`:

| `CELEIRO_KMS` | Master key | Access needed |
|---|---|---|
| `local` | `CELEIRO_KMS_KEY`: 32 bytes in base64 (`openssl rand -base64 32`), the same everywhere | none; for development, or with the key from your own secret store |
| `aws-kms://<region>/<key>` | an AWS KMS key by id, ARN or `alias/...`; `AWS_ENDPOINT_URL_KMS` for another endpoint | `kms:Encrypt` and `kms:Decrypt` on the key, through the bucket's key sources |
| `gcp-kms://projects/<p>/locations/<l>/keyRings/<r>/cryptoKeys/<k>` | a Cloud KMS key | `roles/cloudkms.cryptoKeyEncrypterDecrypter`, through the bucket's token sources |
| `azure-keyvault-key://<vault>/<key>` | an RSA key in Key Vault (RSA-OAEP-256) | wrap and unwrap on the key (Key Vault Crypto User), with `AZURE_CLIENT_ID`/`AZURE_TENANT_ID` and `AZURE_CLIENT_SECRET` or Workload Identity, else the VM's managed identity |

Losing the master key loses every secret. Changing `CELEIRO_KMS` once the data
key exists is not supported yet: the data key stays sealed by the KMS that
made it.

Unlike Workers' secrets, which reach workerd through its environment, a
Hyperdrive password and an mTLS key are written to the generation's
directory (`secrets/`, mode 0600, readable by the node's user only), since
workerd takes them only from its config. They go when the generation does.
