output "address" {
  description = "The load balancer's address: point your Workers' hostnames here (A record)."
  value       = azurerm_public_ip.lb.ip_address
}

output "bucket" {
  description = "CELEIRO_BUCKET for celeiro deploy, with AZURE_STORAGE_ACCOUNT and its key."
  value       = "az://${azurerm_storage_container.this.name}"
}

output "storage_account" {
  value = azurerm_storage_account.this.name
}

output "kms" {
  description = "CELEIRO_KMS for celeiro secret put."
  value       = "azure-keyvault-key://${azurerm_key_vault.this.name}/${azurerm_key_vault_key.secrets.name}"
}
