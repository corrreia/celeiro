# celeiro on Proxmox: node_count Debian 13 VMs from the cloud image, each
# configured by cloud-init. No provider block: ../../proxmox configures it
# and calls this. The bucket is yours (RustFS, Garage...); secrets
# are sealed with a local KMS key kept in this state. No load balancer: point
# DNS or your own balancer at the nodes' :8080, health check /readyz on :8081.

terraform {
  required_version = ">= 1.9"
  required_providers {
    proxmox = { source = "bpg/proxmox", version = "~> 0.125" }
    random  = { source = "hashicorp/random", version = "~> 3.6" }
  }
}

locals {
  ula = var.cluster_ipv6_prefix == null ? [] : [for i in range(var.node_count) : cidrhost(var.cluster_ipv6_prefix, 17 + i)]
}

resource "random_bytes" "kms" {
  length = 32
}

resource "proxmox_download_file" "debian" {
  count        = var.image_file_id == null ? 1 : 0
  node_name    = var.proxmox_node
  datastore_id = var.image_datastore
  content_type = "iso"
  file_name    = "debian-13-genericcloud-amd64.img"
  url          = "https://cloud.debian.org/images/cloud/trixie/latest/debian-13-genericcloud-amd64.qcow2"
  overwrite    = false
}

# The dashboard and the API, installed by the first node, and the first admin's link.
module "bootstrap" {
  source         = "../bootstrap"
  dashboard_host = var.dashboard_host
  api_host       = var.api_host
}

module "cloud_init" {
  source              = "../cloud-init"
  count               = var.node_count
  github_mirror       = var.github_mirror
  ssh_authorized_keys = var.ssh_authorized_keys
  hostname            = "${var.name}-${count.index + 1}"
  packages            = concat(["qemu-guest-agent"], var.extra_packages)
  files               = var.extra_files
  before_start        = ["systemctl enable --now qemu-guest-agent"]
  env = merge(
    {
      CELEIRO_BUCKET        = var.bucket
      AWS_ENDPOINT_URL      = var.s3_endpoint
      AWS_REGION            = var.s3_region
      AWS_ACCESS_KEY_ID     = var.s3_access_key_id
      AWS_SECRET_ACCESS_KEY = var.s3_secret_access_key
      CELEIRO_KMS           = "local"
      CELEIRO_KMS_KEY       = random_bytes.kms.base64
      CELEIRO_NODE_NAME     = "${var.name}-${count.index + 1}"
    },
    var.cluster_ipv6_prefix == null ? {} : {
      CELEIRO_CLUSTER_ADVERTISE = local.ula[count.index]
      CELEIRO_OPS_LISTEN        = "[${local.ula[count.index]}]:8081"
    },
    module.bootstrap.env,
    var.env,
  )
}

resource "proxmox_virtual_environment_file" "user_data" {
  count        = var.node_count
  node_name    = var.proxmox_node
  datastore_id = var.snippets_datastore
  content_type = "snippets"
  source_raw {
    file_name = "${var.name}-${count.index + 1}-user-data.yaml"
    data      = module.cloud_init[count.index].user_data
  }
}

resource "proxmox_virtual_environment_vm" "node" {
  count     = var.node_count
  node_name = var.proxmox_node
  vm_id     = var.vm_id_start + count.index
  name      = "${var.name}-${count.index + 1}"
  tags      = distinct(concat(["celeiro"], var.tags))

  agent {
    enabled = true
  }
  cpu {
    cores = var.cores
    type  = "host"
  }
  memory {
    dedicated = var.memory_mb
  }
  disk {
    datastore_id = var.datastore
    file_id      = var.image_file_id != null ? var.image_file_id : proxmox_download_file.debian[0].id
    interface    = "scsi0"
    size         = var.disk_gb
    discard      = "on"
    ssd          = true
  }
  network_device {
    bridge  = var.bridge
    vlan_id = var.vlan_id
  }
  operating_system {
    type = "l26"
  }
  serial_device {}

  initialization {
    datastore_id      = var.datastore
    user_data_file_id = proxmox_virtual_environment_file.user_data[count.index].id
    ip_config {
      ipv4 {
        address = "dhcp"
      }
      dynamic "ipv6" {
        for_each = var.cluster_ipv6_prefix == null ? [] : [1]
        content {
          address = "${local.ula[count.index]}/${split("/", var.cluster_ipv6_prefix)[1]}"
        }
      }
    }
  }

  # Changing the user data recreates nothing: roll nodes one at a time.
  lifecycle {
    ignore_changes = [initialization[0].user_data_file_id]
  }
}
