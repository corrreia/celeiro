# terraform test: plans the example against a mocked Proxmox, no server needed.

mock_provider "proxmox" {}
mock_provider "random" {}

run "plans" {
  command = plan
  variables {
    proxmox_endpoint     = "https://pve.example:8006/"
    proxmox_node         = "pve1"
    vm_id_start          = 9200
    bucket               = "s3://celeiro"
    s3_endpoint          = "http://s3.internal:9000"
    s3_access_key_id     = "test"
    s3_secret_access_key = "test"
  }
  assert {
    condition     = length(module.celeiro.nodes) == 3
    error_message = "three nodes"
  }
}
