# terraform test: plans the module against a mocked Proxmox, no server needed.

mock_provider "proxmox" {}
mock_provider "random" {}

# The KMS key, known at plan time so user_data is.
override_resource {
  target          = random_bytes.kms
  override_during = plan
  values          = { base64 = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=" }
}

variables {
  proxmox_node         = "pve1"
  vm_id_start          = 9200
  bucket               = "s3://celeiro"
  s3_endpoint          = "http://s3.internal:9000"
  s3_access_key_id     = "test"
  s3_secret_access_key = "test"
}

run "defaults" {
  command = plan
  assert {
    condition     = length(proxmox_virtual_environment_vm.node) == 3 && proxmox_virtual_environment_vm.node[2].vm_id == 9202
    error_message = "three VMs, ids from vm_id_start"
  }
  assert {
    condition     = length(proxmox_download_file.debian) == 1 && length(output.cluster_addresses) == 0
    error_message = "Debian's image, DHCP only"
  }
  assert {
    condition     = strcontains(module.cloud_init[0].user_data, "https://github.com/corrreia/celeiro/releases/latest/download")
    error_message = "the latest release, from GitHub"
  }
  assert {
    condition     = strcontains(module.cloud_init[1].user_data, "\"hostname\": \"celeiro-2\"")
    error_message = "each VM named after itself"
  }
  assert {
    condition     = strcontains(module.cloud_init[0].user_data, "net.ipv4.tcp_retries2 = 5")
    error_message = "calls to a node that lost power fail in seconds"
  }
}

run "own_image_ula_and_extras" {
  command = plan
  variables {
    image_file_id       = "local:iso/corp-debian-13.img"
    cluster_ipv6_prefix = "fd12:3456:789a::/64"
    tags                = ["prod"]
    extra_packages      = ["prometheus-node-exporter"]
    github_mirror       = "https://mirror.internal/github"
  }
  assert {
    condition     = length(proxmox_download_file.debian) == 0 && proxmox_virtual_environment_vm.node[0].disk[0].file_id == var.image_file_id
    error_message = "your image"
  }
  assert {
    condition     = tolist(output.cluster_addresses) == tolist(["fd12:3456:789a::11", "fd12:3456:789a::12", "fd12:3456:789a::13"])
    error_message = "a ULA per node"
  }
  assert {
    condition     = strcontains(module.cloud_init[1].user_data, "CELEIRO_CLUSTER_ADVERTISE=fd12:3456:789a::12") && strcontains(module.cloud_init[0].user_data, "prometheus-node-exporter") && strcontains(module.cloud_init[0].user_data, "mirror.internal")
    error_message = "the node's ULA, your package, your mirror"
  }
  assert {
    condition     = toset(proxmox_virtual_environment_vm.node[0].tags) == toset(["celeiro", "prod"])
    error_message = "tags"
  }
}

run "rejects_a_global_prefix" {
  command = plan
  variables {
    cluster_ipv6_prefix = "2001:db8::/64"
  }
  expect_failures = [var.cluster_ipv6_prefix]
}
