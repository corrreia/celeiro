# Terraform

Each place celeiro runs has a module, `modules/<proxmox|aws|gcp|azure>/`,
that puts a cluster in a network you already have, and an example,
`<proxmox|aws|gcp|azure>/`, that makes the network and calls it. Every
module sets its nodes up with `modules/cloud-init/`, the same way
everywhere: the release's `celeiro` and `workerd`,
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
| Bucket | yours (RustFS, Garage, Ceph RGW, R2...) | S3 | Cloud Storage | Blob |
| Secrets (`CELEIRO_KMS`) | `local`, key in the state | KMS | Cloud KMS | Key Vault |
| Credentials | in `/etc/celeiro/env` | instance role, copied to `AWS_CREDENTIALS_FILE` by a timer | service account | account key from Key Vault at boot, by managed identity |
| Load balancer | none: DNS or your own | ALB, HTTPS with an ACM certificate | external Application LB, managed certificate | Standard LB, HTTP only |
| Cluster network | DHCP, or an IPv6 ULA (`cluster_ipv6_prefix`) | VPC | VPC, no public IPs | VNet |

The examples' defaults: a public load balancer, and a bucket and key of
their own.

## In your own network

Call the module from your own Terraform, at a release tag, with your
network, and build on its outputs:

```hcl
module "celeiro" {
  source = "github.com/corrreia/celeiro//deploy/terraform/modules/azure?ref=v0.6.1"

  resource_group_name = azurerm_resource_group.apps.name
  subnet_id           = azurerm_subnet.apps.id
  ssh_public_key      = file("~/.ssh/id_ed25519.pub")
  tags                = local.tags

  # Behind your Application Gateway instead of a load balancer of its own:
  load_balancer                        = "none"
  application_gateway_backend_pool_ids = [local.agw_celeiro_pool_id]
  router_cidrs                         = [local.agw_subnet]
  ops_cidrs                            = [local.agw_subnet] # probe /readyz on :8081
  env                                  = { CELEIRO_TRUSTED_PROXIES = local.agw_subnet }

  key_vault_id = azurerm_key_vault.platform.id # optional: a vault of yours
}

resource "azurerm_monitor_diagnostic_setting" "celeiro" {
  target_resource_id = module.celeiro.scale_set_id
  # ...
}
```

The modules take the same settings under the same names:

| | |
|---|---|
| Nodes | `name`, `node_count`, `arch`, `disk_gb`, the machine size (`instance_type`, `machine_type`, `vm_size`; `cores`/`memory_mb` on Proxmox), your own image (`ami_id`, `image`, `image_file_id`) |
| Release | none: the latest, then the cluster [updates itself](../../docs/running.md#updates); `github_mirror` for a mirror of github.com |
| Node setup | `env` (any `/etc/celeiro/env` setting), `extra_files`, `extra_packages` |
| Load balancer (clouds) | `load_balancer`: `public` (default), `internal` (AWS, Azure) or `none`, then yours: `target_group_arns` (AWS), `instance_group` output (Google), `*_backend_pool_ids` (Azure) |
| Who reaches the nodes (clouds) | `router_cidrs` (:8080), `ops_cidrs` (:8081), `ssh_cidrs` |
| Bucket and key (clouds) | made, or yours: `create_bucket = false`, `kms_key_arn` (AWS), `kms_key_id` (Google), `key_vault_id` (Azure) |
| Going back (AWS, Azure) | `bucket_history_days` (7): how long the bucket keeps what was deleted or overwritten ([backups](../../docs/backup.md)) |
| Dashboard and API | `dashboard_host` (and `api_host`): the cluster installs both, and the `setup_url` output makes the first admin |
| Labels | `tags` (`labels` on Google) on everything |
| Outputs | `bucket` and `kms` for `celeirod deploy` and `celeirod secret put`, the address, and ids to build on: the nodes' identity (role, service account, managed identity), their security group or network tag, the group of VMs, the load balancer |

What stays yours: the network, and the nodes' egress to the bucket, the key,
the release and whatever Workers fetch. On Azure a `public` load balancer
gives them egress; elsewhere, and with `internal` or `none`, it is a NAT
gateway, Cloud NAT, a firewall or public addresses. Each module's
`variables.tf` says the rest.

Pin `?ref=` and move it to upgrade. `scripts/check-terraform.sh` formats,
validates and plans every module and example against mocked providers
(`terraform test`), with no cloud account; CI runs it.

## The dashboard and the first admin

```hcl
dashboard_host = "dash.example.com" # a name of yours, pointed at the cluster
```

With it the nodes are told the hostname and the hash of a setup token
(`modules/bootstrap`); the first of them installs the API and the dashboard
from celeiro's release, and keeps them up to date. Once the name reaches the
cluster:

```sh
terraform output -raw setup_url   # https://dash.example.com/setup#token=...
```

Open it and choose the first admin's email and password. The link works
once; the token stays in the state, where it is of no use afterwards. Then
`celeiro login dash.example.com` from anywhere, with no access to the nodes
or the bucket ([docs/api.md](../../docs/api.md)). The link says `https`:
people sign in there, so give the cluster a certificate.

## Releases

A new node installs the latest `celeiro-linux-<amd64|arm64>.tar.gz` from
`https://github.com/corrreia/celeiro/releases/latest/download` (or
`github_mirror`), checked against its `.sha256`, into `/opt/celeiro`. Before
it serves, it goes to the version the cluster runs; from then on the cluster
updates itself ([docs/running.md](../../docs/running.md#updates)), so no
version is set here. A tag `v*` builds the releases
([`.github/workflows/release.yml`](../../.github/workflows/release.yml)).

## Health checks

Load balancers send traffic by `/readyz` on `:8081`; groups replace VMs by
`/livez` (or the VM's state on AWS). Never the other way: `/readyz` answers
503 while a node starts, drains or waits for its workerd to get the cluster
lease back, and a group acting on it would replace VMs that are about to
recover. `CELEIRO_DRAIN_SECONDS` is 15 behind
the clouds' balancers, long enough for their checks to see the 503.

## Changing a running cluster

Versions change through the cluster itself (`celeirod settings celeiro`, the
dashboard), not here. A changed setup (`env`, sizes) makes a new template;
the group replaces VMs one at a time (AWS: instance refresh; Google: one per
zone; Azure: rolling upgrade). On Proxmox the user data is ignored after
creation: change `/etc/celeiro/env` on the nodes, or replace them one at a
time (`terraform apply -replace='proxmox_virtual_environment_vm.node[0]'`).

## Use

```sh
cd deploy/terraform/aws
terraform init
terraform apply -var bucket_name=my-celeiro
```

Then deploy with the outputs: `CELEIRO_BUCKET`, and `CELEIRO_KMS` for
`celeirod secret put`, from a machine with credentials for the bucket. State
holds secrets (the Proxmox KMS key, the Azure account key): keep it in a
private, encrypted backend, and back it up: on Proxmox it may be the only
copy of the key that opens the Workers' secrets
([backups](../../docs/backup.md)).

Proxmox needs `PROXMOX_VE_API_TOKEN` and SSH to the node as root (through
your agent) to upload the user data as a snippet.
