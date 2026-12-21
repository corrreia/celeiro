output "nodes" {
  description = "Each node's name and its IPv4 addresses, as the guest agent reports them."
  value = {
    for vm in proxmox_virtual_environment_vm.node :
    vm.name => [for a in flatten(vm.ipv4_addresses) : a if !startswith(a, "127.")]
  }
}

output "cluster_addresses" {
  description = "The ULA each node advertises, when cluster_ipv6_prefix is set."
  value       = local.ula
}

output "kms_key" {
  description = "CELEIRO_KMS_KEY: celeirod secret put needs it. Losing it loses every secret."
  value       = random_bytes.kms.base64
  sensitive   = true
}

output "setup_url" {
  description = "With dashboard_host or api_host: open it once the hostname reaches the cluster, to choose the first admin's email and password. It works once. `terraform output -raw setup_url`."
  value       = module.bootstrap.setup_url
  sensitive   = true
}
