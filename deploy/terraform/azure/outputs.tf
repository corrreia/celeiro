output "address" {
  description = "The load balancer's address: point your Workers' hostnames here (A record)."
  value       = module.celeiro.address
}

output "bucket" {
  description = "CELEIRO_BUCKET for celeiro deploy, with AZURE_STORAGE_ACCOUNT and its key."
  value       = module.celeiro.bucket
}

output "storage_account" {
  value = module.celeiro.storage_account
}

output "kms" {
  description = "CELEIRO_KMS for celeiro secret put."
  value       = module.celeiro.kms
}
