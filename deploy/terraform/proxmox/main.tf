# celeiro on Proxmox: ../modules/proxmox with the provider configured. There
# is no network to make: the VMs join var.bridge. To set the provider up
# your own way, call ../modules/proxmox yourself (README.md).

module "celeiro" {
  source               = "../modules/proxmox"
  proxmox_node         = var.proxmox_node
  name                 = var.name
  node_count           = var.node_count
  vm_id_start          = var.vm_id_start
  cores                = var.cores
  memory_mb            = var.memory_mb
  disk_gb              = var.disk_gb
  datastore            = var.datastore
  image_datastore      = var.image_datastore
  snippets_datastore   = var.snippets_datastore
  bridge               = var.bridge
  vlan_id              = var.vlan_id
  cluster_ipv6_prefix  = var.cluster_ipv6_prefix
  ssh_authorized_keys  = var.ssh_authorized_keys
  bucket               = var.bucket
  s3_endpoint          = var.s3_endpoint
  s3_region            = var.s3_region
  s3_access_key_id     = var.s3_access_key_id
  s3_secret_access_key = var.s3_secret_access_key
  github_mirror        = var.github_mirror
  env                  = var.env
  dashboard_host       = var.dashboard_host
  api_host             = var.api_host
}
