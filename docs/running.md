# Running nodes

On servers with systemd:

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

Each node also has an ops port, `:8081`, for load balancers and Prometheus:

- `GET /readyz`: 200 while this node should get requests, 503 while it
  starts, while no workerd answers (crashed, lost its lease) and while it
  stops. On a stop signal it answers 503 for `CELEIRO_DRAIN_SECONDS` (5)
  before stopping, so the load balancer moves away first. For load
  balancers and Kubernetes readiness probes.
- `GET /livez`: 200 while the process answers. For liveness probes, never
  `/readyz`: a node that drains, or whose workerd restarts for a second,
  would be killed for it.
- `GET /metrics`: the whole cluster, the same on every node
  ([metrics.md](metrics.md)). Scrape one address, not every node.

To take a node out of service without stopping it (maintenance, a closer
look), run `celeiro drain` on it, and `celeiro undrain` to bring it back.
Requests in flight finish; a restart undrains it. Both go through a unix
socket in the data dir, so only the node's user and root can use them
(`docker exec <node> celeiro drain` in a container).

What a node needs:

| | |
|---|---|
| Inbound | `:8080` from the load balancer; `:8081` from the load balancer and Prometheus; TCP 7400 and 7401 from the other nodes |
| Outbound | the store; the internet for Workers' `fetch()` (workerd refuses private addresses) |
| Disk | fast and local; contents are disposable |

| variable | default | |
|---|---|---|
| `CELEIRO_CLUSTER_ADVERTISE` | the address this node reaches the store from | address the other nodes use for this node |
| `CELEIRO_CLUSTER_PORT` | `7400` | first of the two cluster ports |
| `CELEIRO_CLUSTER_KEY` | generated into the bucket at `cluster/key` | shared secret, ≥32 bytes |
| `CELEIRO_CLUSTER_STOP_TIMEOUT` | `8` | seconds a stopping node gets to hand off its objects |
| `CELEIRO_OPS_LISTEN` | `0.0.0.0:8081` | `/livez`, `/readyz` and `/metrics` |
| `CELEIRO_DRAIN_SECONDS` | `5` | seconds `/readyz` answers 503 before a stop |
| `CELEIRO_TRUSTED_PROXIES` | none | load balancers whose `x-forwarded-for` gives `cf-connecting-ip` (addresses or CIDRs, comma-separated); otherwise it is the TCP peer's address |

