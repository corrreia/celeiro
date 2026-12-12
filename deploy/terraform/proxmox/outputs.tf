output "nodes" {
  description = "Each node's name and the addresses the guest agent reports."
  value = {
    for vm in proxmox_virtual_environment_vm.node :
    vm.name => flatten(vm.ipv4_addresses)
  }
}

output "cluster_addresses" {
  description = "The ULA each node advertises, when cluster_ipv6_prefix is set."
  value       = local.ula
}

output "kms_key" {
  description = "CELEIRO_KMS_KEY: celeiro secret put needs it. Losing it loses every secret."
  value       = random_bytes.kms.base64
  sensitive   = true
}
