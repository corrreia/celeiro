output "address" {
  description = "The load balancer's address: point your Workers' hostnames here (A record)."
  value       = module.celeiro.address
}

output "bucket" {
  description = "CELEIRO_BUCKET for celeirod deploy, with AZURE_STORAGE_ACCOUNT and its key."
  value       = module.celeiro.bucket
}

output "storage_account" {
  value = module.celeiro.storage_account
}

output "kms" {
  description = "CELEIRO_KMS for celeirod secret put."
  value       = module.celeiro.kms
}

output "setup_url" {
  description = "With dashboard_host or api_host: open it once the hostname reaches the cluster, to choose the first admin's email and password. It works once. `terraform output -raw setup_url`."
  value       = module.celeiro.setup_url
  sensitive   = true
}
