output "address" {
  description = "The load balancer's address (public or private): point your Workers' hostnames here. Null without one."
  value = (
    var.load_balancer == "public" ? azurerm_public_ip.lb[0].ip_address :
    var.load_balancer == "internal" ? azurerm_lb.this[0].frontend_ip_configuration[0].private_ip_address : null
  )
}

output "bucket" {
  description = "CELEIRO_BUCKET for celeirod deploy, with AZURE_STORAGE_ACCOUNT and its key."
  value       = "az://${azurerm_storage_container.this.name}"
}

output "kms" {
  description = "CELEIRO_KMS for celeirod secret put."
  value       = "azure-keyvault-key://${local.vault}/${azurerm_key_vault_key.secrets.name}"
}

output "storage_account" {
  value = azurerm_storage_account.this.name
}

output "storage_account_id" {
  value = azurerm_storage_account.this.id
}

output "key_vault_id" {
  value = local.vault_id
}

output "scale_set_id" {
  value = azurerm_linux_virtual_machine_scale_set.node.id
}

output "identity" {
  description = "The nodes' managed identity, for your own role assignments."
  value = {
    id           = azurerm_user_assigned_identity.node.id
    principal_id = azurerm_user_assigned_identity.node.principal_id
    client_id    = azurerm_user_assigned_identity.node.client_id
  }
}

output "network_security_group_id" {
  description = "On the nodes' NICs: add rules of your own to it."
  value       = azurerm_network_security_group.node.id
}

output "application_security_group_id" {
  description = "Every node's NIC is in it: use it as a source or destination in your rules."
  value       = azurerm_application_security_group.node.id
}

output "load_balancer_id" {
  value = one(azurerm_lb.this[*].id)
}

output "backend_pool_id" {
  value = one(azurerm_lb_backend_address_pool.node[*].id)
}

output "setup_url" {
  description = "With dashboard_host or api_host: open it once the hostname reaches the cluster, to choose the first admin's email and password. It works once. `terraform output -raw setup_url`."
  value       = module.bootstrap.setup_url
  sensitive   = true
}
