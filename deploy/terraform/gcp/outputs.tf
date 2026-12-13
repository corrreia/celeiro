output "address" {
  description = "The load balancer's address: point your Workers' hostnames here (A record)."
  value       = module.celeiro.address
}

output "bucket" {
  description = "CELEIRO_BUCKET for celeiro deploy (with your own gcloud credentials)."
  value       = module.celeiro.bucket
}

output "kms" {
  description = "CELEIRO_KMS for celeiro secret put."
  value       = module.celeiro.kms
}
