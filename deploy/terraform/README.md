# Terraform

One module per place celeiro runs, each on its own: `proxmox/`, `aws/`,
`gcp/`, `azure/`. They share `modules/cloud-init/`, which sets up a node the
same way everywhere: the release's `celeiro` and `workerd`,
[`deploy/celeiro.service`](../celeiro.service), and `/etc/celeiro/env`.

VMs, not Kubernetes: celeiro and workerd already place Durable Objects,
forward requests and take over a dead node's objects. What is left is the
machines, and each cloud's own group of VMs does that: it replaces a dead
VM, rolls a new version one VM (or zone) at a time, and each stopping node
hands its objects over.

| | Proxmox | AWS | Google Cloud | Azure |
|---|---|---|---|---|
| Nodes | VMs from Debian's cloud image | Auto Scaling group | regional managed instance group | VM scale set |
| Image | Debian 13 | Debian 13 | Debian 13 (startup script, no cloud-init) | Debian 13 |
| Bucket | yours (RustFS, MinIO, R2...) | S3 | Cloud Storage | Blob |
| Secrets (`CELEIRO_KMS`) | `local`, key in the state | KMS | Cloud KMS | Key Vault |
| Credentials | in `/etc/celeiro/env` | instance role, copied to `AWS_CREDENTIALS_FILE` by a timer | service account | account key from Key Vault at boot, by managed identity |
| Load balancer | none: DNS or your own | ALB, HTTPS with an ACM certificate | external Application LB, managed certificate | Standard LB, HTTP only |
| Cluster network | DHCP, or an IPv6 ULA (`cluster_ipv6_prefix`) | VPC | VPC, no public IPs | VNet |

Every module: `node_count` (3), `celeiro_version`, `env` for any other
`/etc/celeiro/env` setting (`CELEIRO_OUTBOUND_ALLOW`...), and
`release_url`.

## Releases

Nodes install `celeiro-linux-<amd64|arm64>.tar.gz` from
`https://github.com/corrreia/celeiro/releases/download/v<celeiro_version>`,
checked against its `.sha256`. A tag `v*` builds them
([`.github/workflows/release.yml`](../../.github/workflows/release.yml)).
To install your own build, put the two files anywhere the nodes can reach
and set `release_url`:

```sh
docker build -t celeiro .
id=$(docker create celeiro); mkdir -p dist
docker cp $id:/usr/local/bin/celeiro dist/; docker cp $id:/usr/local/bin/workerd dist/
tar czf celeiro-linux-amd64.tar.gz -C dist celeiro workerd
sha256sum celeiro-linux-amd64.tar.gz > celeiro-linux-amd64.tar.gz.sha256
```

## Health checks

Load balancers send traffic by `/readyz` on `:8081`; groups replace VMs by
`/livez` (or the VM's state on AWS). Never the other way: `/readyz` answers
503 until the first deploy and while a node drains, and a group acting on it
would replace every VM of a new cluster. `CELEIRO_DRAIN_SECONDS` is 15 behind
the clouds' balancers, long enough for their checks to see the 503.

## Changing a running cluster

A changed setup (version, `env`) makes a new template; the group replaces
VMs one at a time (AWS: instance refresh; Google: one per zone; Azure:
rolling upgrade). On Proxmox the user data is ignored after creation: update
the nodes in place with `deploy/rolling-update.sh <version> <hosts>` and then
set `celeiro_version`, or replace them one at a time
(`terraform apply -replace='proxmox_virtual_environment_vm.node[0]'`).

## Use

```sh
cd deploy/terraform/aws
terraform init
terraform apply -var bucket_name=my-celeiro
```

Then deploy with the outputs: `CELEIRO_BUCKET`, and `CELEIRO_KMS` for
`celeiro secret put`, from a machine with credentials for the bucket. State
holds secrets (the Proxmox KMS key, the Azure account key): keep it in a
private, encrypted backend.

Proxmox needs `PROXMOX_VE_API_TOKEN` and SSH to the node as root (through
your agent) to upload the user data as a snippet.
