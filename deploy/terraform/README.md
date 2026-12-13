# Terraform

One directory per place celeiro runs, each on its own: `proxmox/`, `aws/`,
`gcp/`, `azure/`. Each builds a whole cluster, network included. They share
`modules/cloud-init/`, which sets up a node the same way everywhere: the
release's `celeiro` and `workerd`,
[`deploy/celeiro.service`](../celeiro.service), and `/etc/celeiro/env`.
For Azure, the cluster itself is also a module, `modules/azure/`, for a
network you already have ([below](#in-your-own-network)).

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

## In your own network

`modules/azure` takes an existing resource group and subnet, makes no VNet
and leaves the subnet's own rules alone: its network security group sits on
the nodes' NICs. Call it from your own Terraform, at a release tag:

```hcl
module "celeiro" {
  source              = "github.com/corrreia/celeiro//deploy/terraform/modules/azure?ref=v0.2.0"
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

  key_vault_id = azurerm_key_vault.platform.id # optional: a vault of yours, RBAC mode
}

# Then attach your own: role assignments, rules, diagnostics.
resource "azurerm_monitor_diagnostic_setting" "celeiro" {
  target_resource_id = module.celeiro.scale_set_id
  # ...
}
```

| | |
|---|---|
| `load_balancer` | `public` (default): its own, which also gives the nodes egress. `internal`: a private address in the subnet. `none`: yours, through `load_balancer_backend_pool_ids` or `application_gateway_backend_pool_ids` |
| Egress | without `public`, the subnet's: a NAT gateway or a firewall that lets the nodes reach the bucket, the vault, the release and whatever Workers fetch |
| `key_vault_id` | an existing vault; the module adds a key and a secret named after `name`, and gives the nodes' identity access to those two only. `grant_caller_vault_admin = false` if whoever runs Terraform already may write to it |
| `zones` | `["1", "2", "3"]`; `[]` where the region has none |
| Also | `tags`, `vm_size`, `arch`, `disk_type`, `storage_replication_type`, `extra_files`, `extra_packages`, `env` |
| Outputs | `address`, `bucket`, `kms`, and the ids to build on: `scale_set_id`, `identity`, `network_security_group_id`, `application_security_group_id`, `storage_account_id`, `key_vault_id`, `load_balancer_id`, `backend_pool_id` |

Pin `?ref=` and move it to upgrade. `terraform test` in `modules/azure`
plans each shape against a mocked Azure.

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
