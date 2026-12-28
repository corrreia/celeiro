# Running nodes

A whole cluster on Proxmox, AWS, Google Cloud or Azure:
[deploy/terraform](../deploy/terraform/README.md). By hand, on servers with
systemd:

```sh
# binaries built for Debian trixie glibc, taken from the Docker image
docker build -t celeiro:dev . && cid=$(docker create celeiro:dev)
mkdir -p dist && docker cp $cid:/usr/local/bin/celeirod dist/ && docker cp $cid:/usr/local/bin/workerd dist/ && docker rm $cid

deploy/install-node.sh debian@node1 my.env   # repeat per node; all identical
```

`my.env` holds `CELEIRO_BUCKET` and the bucket's credentials (`.env.example`
lists every variable). The release goes to `/opt/celeiro/<version>`; the
unit (`deploy/celeiro.service`) runs it as user `celeiro`, listens on `:8080`
and `:8081`, and is restarted by systemd (workerd dies with it). `deploy/sysctl.conf`
makes calls to a node that lost power fail in seconds. From then on the node [updates itself](#updates).

Each node also has an ops port, `:8081`, for load balancers and uptime monitors:

- `GET /readyz`: 200 while this node should get requests, 503 while it
  starts, while no workerd answers (crashed, lost its lease) and while it
  stops. On a stop signal it answers 503 for `CELEIRO_DRAIN_SECONDS` (5)
  before stopping, so the load balancer moves away first. A part of the
  node that fails (the router, SYS, the heartbeat...) stops it the same
  way, handing its Durable Objects over. For load balancers and Kubernetes
  readiness probes.
- `GET /livez`: 200 while the process answers. For liveness probes, never
  `/readyz`: a node that drains, or whose workerd restarts for a second,
  would be killed for it.

Metrics aren't served: every node pushes them, with workerd's traces and
logs, to the collector in the cluster's settings ([metrics.md](metrics.md)).

`celeirod drain` on a node takes it out of service without stopping it;
`celeirod undrain` or a restart brings it back. Requests in flight finish. Both
use a unix socket in the data dir, so only the node's user and root can run
them (`docker exec <node> celeirod drain` in a container).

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
changed with `celeirod settings`, `env.SYS.settings` or the dashboard
([metrics](metrics.md#pushing-to-an-opentelemetry-collector)).

| variable | default | |
|---|---|---|
| `CELEIRO_CLUSTER_ADVERTISE` | the address this node reaches the store from | address the other nodes use for this node |
| `CELEIRO_CLUSTER_BIND` | the advertised address | address the cluster ports listen on |
| `CELEIRO_CLUSTER_PORT` | `7400` | first of the two cluster ports |
| `CELEIRO_CLUSTER_KEY` | generated into the bucket at `cluster/key` | shared secret, ≥32 bytes |
| `CELEIRO_CLUSTER_STOP_TIMEOUT` | `8` | seconds a stopping node gets to hand off its objects |
| `CELEIRO_SWAP_SPREAD` | `10` | seconds over which nodes, in turn by name, start the generation for a deploy, so objects move off one node at a time; `0`: all at once |
| `CELEIRO_OPS_LISTEN` | `0.0.0.0:8081` | `/livez` and `/readyz`; put it on the cluster address when Workers may reach private networks |
| `CELEIRO_OUTBOUND_ALLOW` | `public` | what Workers' `fetch()` and `connect()` reach: CIDRs, `public`, `private`, `local`, `network` (workerd's `allow`) |
| `CELEIRO_OUTBOUND_DENY` | none | CIDRs carved out of the allowed ones |
| `CELEIRO_OUTBOUND_CA` | none | PEM file of CAs trusted besides the browser ones |
| `CELEIRO_DASH_HOST`, `CELEIRO_API_HOST` | none | hostnames: the cluster installs the dashboard and the API itself ([system workers](#system-workers)) |
| `CELEIRO_SETUP_TOKEN_SHA256` | none | with them: the SHA-256 of the token that makes the first admin |
| `CELEIRO_DOCKER_SOCKET` | none | Docker's socket, for Durable Objects' containers; the node must share Docker's host network |
| `CELEIRO_CONTAINER_EGRESS_IMAGE` | `cloudflare/proxy-everything:main` | the sidecar workerd puts beside each container |
| `CELEIRO_KMS` | none | the KMS whose key seals workers' secrets ([below](#secrets)); without it they are `null` |
| `CELEIRO_DRAIN_SECONDS` | `5` | seconds `/readyz` answers 503 before a stop |
| `CELEIRO_TRUSTED_PROXIES` | none | load balancers whose `x-forwarded-for` gives `cf-connecting-ip` (addresses or CIDRs, comma-separated); otherwise it is the TCP peer's address |
| `CELEIRO_MAX_CONNECTIONS` | `10000` | client connections the router keeps open, WebSockets included; past it a new one gets 503. A client has 30 s to send a request's headers, and a kept-alive connection 30 s to start its next request |

## Updates

Deploying Workers touches no node. workerd and celeiro come from their
GitHub releases, and the nodes update themselves, one at a time, with no
downtime; a version that fails is undone and never taken again.

```sh
celeirod updates                          # what the cluster runs and moves to, failures, each node
celeirod settings workerd auto            # the default: each workerd release
celeirod settings celeiro manual 0.6.0    # the default is manual: move when you say
celeirod settings celeiro auto            # or each celeiro release
celeirod settings mirror https://artifacts.example.com/github   # instead of github.com
```

The dashboard's Settings page does the same, with an "Update to" button for
a new celeiro release.

Every `CELEIRO_UPDATE_INTERVAL` (600 s) the first node, by name, asks GitHub
for the latest releases (`/releases/latest`, which GitHub does not
rate-limit as it does its API). The version the cluster moves to goes in the
bucket (`cluster/workerd.json`, `cluster/celeiro.json`), and the nodes take
it in turn, `CELEIRO_UPDATE_SOAK` (900 s) apart: the first is a canary for
the rest. The first node to download a version records its SHA-256, and every
other node must get the same bytes. During a rollout nodes run two versions
side by side.

Nodes need HTTPS to `github.com` and `release-assets.githubusercontent.com`
(where release downloads redirect), or a mirror of github.com that serves
`<owner>/<repo>/releases/latest`, `…/releases/latest/download/…` and
`…/releases/download/…`, such as an Artifactory or Nexus proxy.

### workerd

workerd is released almost every day, V8's security fixes with it. A node
takes a new one only if it contains everything celeiro relies on
([couplings](scope.md#couplings-to-workerd-internals)) and runs. It then
starts a generation on it beside the live one, as on a deploy. If that
generation does not start, or workerd exits within the soak, the node goes
back and marks the version failed; the cluster waits for the next release.
`pinned <version>` and `off` (the workerd each node was installed with) are
strongly discouraged: they keep known vulnerabilities running. Versions go to
`$CELEIRO_DATA_DIR/workerd/`.

### celeiro

Only forwards: a release can change what is in the bucket, so going back a
version is not safe, and the fix for a bad release is the next one. Releases
are kept in `CELEIRO_INSTALL_DIR` (`/opt/celeiro`, set by
`deploy/celeiro.service`):

```
/opt/celeiro/0.6.0/       celeirod, celeiro (the same binary), workerd
/opt/celeiro/current  →   what systemd runs
/opt/celeiro/previous →   the release before
```

On its turn a node downloads the release, checks it against its `.sha256`
and that it runs, points `current` at it and restarts: it drains and hands
its Durable Objects over, as on any stop. Before each start systemd runs the
previous release's `celeirod update-guard`: when the new one has not become
ready in 3 starts (5 minutes each), the guard points `current` back, and the
node marks the version failed. A node installed anew goes to the version
the cluster runs before it serves, so new VMs need no version (Terraform
installs the latest release).

A node without `CELEIRO_INSTALL_DIR` (Docker, installed by hand) does not
update itself: it logs that a new version is out, and the dashboard lists
it. Change its image or binary yourself. Its workerd still updates, into the
data dir, so a container does not stay what its image says: the image
(`ghcr.io/corrreia/celeiro`) is for trying celeiro and for development, and
servers run the release under systemd. Updating from 0.5 needs one
install by hand (or new VMs): 0.5 has no updater.

### The node binary is `celeirod`

It was `celeiro` until this release; `celeiro` is now only
[the CLI that speaks the API](api.md). Taking this release needs nothing:
for one release the tarball carries the binary under both names, the image
has `celeiro` as a symlink to `celeirod`, and every release directory ends
up with both (an updater from before the rename writes `celeiro` only, and
`celeiro-install` fills `celeirod` in). So a unit file of either age starts a
node. 0.7.0 drops the old name, so before it, a node whose
`/etc/systemd/system/celeiro.service` predates the rename has to take the
new one: re-run `deploy/install-node.sh`, `terraform apply`, or copy
`deploy/celeiro.service` and `systemctl daemon-reload`.

### System workers

The API, the dashboard and the browser worker are workers like any other,
but celeiro can install them and keep them up to date:

```sh
celeirod system install api                                 # from this celeiro's release
celeirod system install dashboard --host dash.example.com   # the same; it calls the API, so that comes first
celeirod system install browser                             # Kitesurf, from its image
celeirod system status                                      # what celeiro keeps up to date
celeirod settings system off                                # stop updating them
```

A node told `CELEIRO_DASH_HOST` (and `CELEIRO_API_HOST`, for a hostname of
the API's own) installs the first two by itself, once: the first node, when
the cluster has neither. `CELEIRO_SETUP_TOKEN_SHA256` goes with them: the
hash of the token that makes the first admin ([api.md](api.md#installing-it)).

Each celeiro release carries the API and the dashboard built
(`celeiro-api.tar.gz`, `celeiro-dash.tar.gz`): once every node runs a new
celeiro, the first node deploys them, the API first,
whose API may need the new nodes. Kitesurf has no GitHub releases; it tags
its image, `ghcr.io/cloudflare/kitesurf`, almost every day. The first node
looks for a new tag every `CELEIRO_UPDATE_INTERVAL`, downloads the image's
layers (anonymously, as `docker pull` does; no Docker needed), and deploys
its `/opt/kitesurf` as the worker its `config.capnp` describes. If workerd
refuses the new version on any node, it rolls back to the last one and
never takes that version again.

Nodes need HTTPS to `ghcr.io` (and `pkg-containers.githubusercontent.com`)
for Kitesurf. celeiro manages a worker only if it installed it (a record in
`cluster/system/<role>.json`); an existing worker of that name becomes
managed and keeps its hosts, labels, SYS access and the values of its vars.
Each keeps its last three versions: Kitesurf's weigh 130 MB.

## Secrets

Workers' secrets sit in the bucket sealed by the cluster's data key
(`secrets/key.json`), which the KMS's master key seals in turn
([bindings](bindings.md)). Hyperdrive passwords and mTLS private keys are
sealed the same way. The first `celeirod secret put` creates the data
key. Nodes and whoever runs `celeirod secret put` set the same `CELEIRO_KMS`:

| `CELEIRO_KMS` | Master key | Access needed |
|---|---|---|
| `local` | `CELEIRO_KMS_KEY`: 32 bytes in base64 (`openssl rand -base64 32`), the same everywhere | none; for development, or with the key from your own secret store |
| `aws-kms://<region>/<key>` | an AWS KMS key by id, ARN or `alias/...`; `AWS_ENDPOINT_URL_KMS` for another endpoint | `kms:Encrypt` and `kms:Decrypt` on the key, through the bucket's key sources |
| `gcp-kms://projects/<p>/locations/<l>/keyRings/<r>/cryptoKeys/<k>` | a Cloud KMS key | `roles/cloudkms.cryptoKeyEncrypterDecrypter`, through the bucket's token sources |
| `azure-keyvault-key://<vault>/<key>` | an RSA key in Key Vault (RSA-OAEP-256) | wrap and unwrap on the key (Key Vault Crypto User), with `AZURE_CLIENT_ID`/`AZURE_TENANT_ID` and `AZURE_CLIENT_SECRET` or Workload Identity, else the VM's managed identity |

Losing the master key loses every secret: keep a copy of a `local` one
apart from the bucket ([backups](backup.md#losing-the-master-key)). Changing `CELEIRO_KMS` once the data
key exists is not supported yet: the data key stays sealed by the KMS that
made it.

Unlike Workers' secrets, which reach workerd through its environment, a
Hyperdrive password and an mTLS key are written to the generation's
directory (`secrets/`, mode 0600, readable by the node's user only), since
workerd takes them only from its config. They go when the generation does.
